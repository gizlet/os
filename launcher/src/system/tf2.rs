//! TF2 on the device worker. The board's udev rule identifies the slot, including
//! on boards with internal eMMC. Never infer it from an MMC number or a scan root.

use super::Storage;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Card {
    node: String,
    // Linux allocates a new disk sequence even when the next card reuses the node.
    diskseq: u64,
    driver: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mount {
    id: u64,
    path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Mounted(Mount),
    Ejected,
    // A failed or interrupted mount can still be completing in systemd.
    Retry,
}

/// Captured with the displayed row. An old request must never toggle a new card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    card: Card,
    status: Status,
}

impl Target {
    pub fn mounted(&self) -> bool {
        matches!(self.status, Status::Mounted(_))
    }

    pub fn safe_to_remove(&self) -> bool {
        self.status == Status::Ejected
    }

    pub(super) fn verify(&self, after: Option<&State>) -> Result<(), Error> {
        let next = &after.ok_or(Error::Changed)?.target;
        if self.card != next.card {
            Err(Error::Changed)
        } else if self.mounted() == next.mounted() || (self.mounted() && !next.safe_to_remove()) {
            Err(Error::Failed)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug)]
pub struct State {
    pub target: Target,
    pub storage: Option<Storage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Changed,
    Failed,
}

#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub(super) use device::{change, probe};

#[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
pub(super) fn probe(_: &Path, _: Option<&State>) -> Option<State> {
    None
}

#[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
pub(super) fn change(_: &Path, _: &Target) -> Result<(), Error> {
    Err(Error::Changed)
}

#[cfg(any(test, all(target_os = "linux", feature = "gizlet-os")))]
fn disk(node: &str) -> Option<&str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    let (name, part) = node.split_once('p').map_or((node, None), |(d, p)| (d, Some(p)));
    (digits(name.strip_prefix("mmcblk")?) && part.is_none_or(digits)).then_some(name)
}

#[cfg(any(test, all(target_os = "linux", feature = "gizlet-os")))]
fn driver(properties: &str) -> Option<&'static str> {
    properties.lines().find_map(|line| match line {
        "GIZLET_DISK_ROLE=tf2" => Some("gizlet"),
        "R36_DISK_ROLE=tf2" => Some("r36"),
        "RK3566_DISK_ROLE=tf2" => Some("rk3566"),
        "SUNXI_DISK_ROLE=tf2" => Some("sunxi"),
        _ => None,
    })
}

#[cfg(any(test, all(target_os = "linux", feature = "gizlet-os")))]
fn media_mount(line: &str) -> Option<(&str, &str, Mount)> {
    let (left, right) = line.split_once(" - ")?;
    let mut fields = left.split_ascii_whitespace();
    let id = fields.next()?.parse().ok()?;
    let dev = fields.nth(1)?;
    if fields.next()? != "/" {
        return None;
    }
    let path = fields.next()?;
    let name = path.strip_prefix("/media/")?;
    if name.is_empty()
        || name == "tf1"
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return None;
    }
    let mut fs = right.split_ascii_whitespace();
    if !matches!(fs.next()?, "vfat" | "exfat" | "ext2" | "ext3" | "ext4" | "ntfs3") {
        return None;
    }
    let node = fs.next()?.strip_prefix("/dev/")?;
    disk(node)?;
    Some((node, dev, Mount { id, path: path.into() }))
}

#[cfg(any(test, all(target_os = "linux", feature = "gizlet-os")))]
fn another_mount(mounts: &str, node: &str, except: Option<u64>) -> bool {
    mounts.lines().any(|line| {
        let Some((left, right)) = line.split_once(" - ") else {
            return false;
        };
        let id = left.split_ascii_whitespace().next().and_then(|v| v.parse().ok());
        let source = right
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|v| v.strip_prefix("/dev/"));
        id != except && source.and_then(disk) == disk(node)
    })
}

#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
mod device {
    use super::*;
    use crate::system::util::run_for;
    use gizlet_base::{users, profiles};
    use gizlet_packages::local_assets::jobs;
    use std::ffi::CString;
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::Duration;

    // The Launcher restarts after every game. Keep only the ejected device's
    // identity for this boot. Never accept a path or unit name from the marker.
    const MARKER: &str = "/run/gizlet/tf2-state";

    fn remember(card: &Card, state: &str) -> Result<(), Error> {
        let text = format!("{state} {} {}", card.node, card.diskseq);
        gizlet_base::write_atomic(Path::new(MARKER), text.as_bytes()).map_err(|_| Error::Failed)
    }

    fn mounts() -> Result<String, Error> {
        let bytes = fs::read("/proc/self/mountinfo").map_err(|_| Error::Failed)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn sequence(node: &str) -> Option<u64> {
        fs::read_to_string(format!("/sys/class/block/{}/diskseq", disk(node)?))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn identify(node: &str, dev: Option<&str>) -> Option<Card> {
        let diskseq = sequence(node)?;
        let path = format!("/sys/class/block/{node}");
        if let Some(dev) = dev {
            if fs::read_to_string(format!("{path}/dev")).ok()?.trim() != dev {
                return None;
            }
        }
        let props = run_for(Duration::from_secs(2), "udevadm", &["info", "--query=property", &path]).ok()?;
        let driver = driver(&props)?;
        (sequence(node) == Some(diskseq)).then(|| Card {
            node: node.into(),
            diskseq,
            driver,
        })
    }

    fn current(mounts: &str, cached: Option<&State>) -> Option<Target> {
        // Reuse a validated role on periodic capacity refreshes only. Actions
        // always re-query udev, even if the device name has not changed.
        let card_for = |node: &str, dev: Option<&str>| {
            cached
                .map(|s| &s.target.card)
                .filter(|c| c.node == node && sequence(node) == Some(c.diskseq))
                .cloned()
                .or_else(|| identify(node, dev))
        };
        for (node, dev, mount) in mounts.lines().filter_map(media_mount) {
            if let Some(card) = card_for(node, Some(dev)) {
                return Some(Target {
                    card,
                    status: Status::Mounted(mount),
                });
            }
        }
        let marker = fs::read_to_string(MARKER).ok()?;
        let (state, device) = marker.split_once(' ')?;
        let (node, seq) = device.split_once(' ')?;
        let card = card_for(node, None)?;
        if card.diskseq != seq.parse::<u64>().ok()? || another_mount(mounts, node, None) {
            return None;
        }
        let status = match state {
            "ejected" => Status::Ejected,
            "retry" => Status::Retry,
            _ => return None,
        };
        Some(Target { card, status })
    }

    pub(in crate::system) fn probe(prefix: &Path, cached: Option<&State>) -> Option<State> {
        if !gizlet_base::paths::is_system_data_root(prefix) || !users::is_root() {
            return None;
        }
        let target = current(&mounts().ok()?, cached)?;
        let storage = match &target.status {
            Status::Mounted(m) => super::super::info::mounted_storage(&m.path).ok(),
            _ => None,
        };
        Some(State { target, storage })
    }

    fn remount(card: &Card) -> Result<(), Error> {
        if identify(&card.node, None).as_ref() != Some(card) {
            return Err(Error::Changed);
        }
        // systemctl timing out does not cancel the job in PID 1. Withdraw the
        // safe-to-remove state before submitting it, even across Launcher exits.
        remember(card, "retry")?;
        // Reuse the installed board helper's partition choice, configuration and
        // mount options. Its oneshot can succeed without mounting anything.
        let unit = format!("{}-disk@{}.service", card.driver, card.node);
        run_for(
            Duration::from_secs(20),
            "systemctl",
            &["start", "--no-ask-password", &unit],
        )
        .map_err(|_| Error::Failed)?;
        let mounted = current(&mounts()?, None).is_some_and(|t| t.mounted() && t.card == *card);
        if !mounted {
            return Err(Error::Failed);
        }
        let _ = fs::remove_file(MARKER);
        Ok(())
    }

    fn check_released(card: &Card) -> Result<(), Error> {
        // A private app mount namespace or a bind mount can retain the filesystem
        // even after the host unmount succeeds. Claim the *whole* disk exclusively
        // before telling the user it is safe to pull, including on partitioned cards.
        let name = disk(&card.node).ok_or(Error::Changed)?;
        let _claim = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW)
            .open(format!("/dev/{name}"))
            .map_err(io_error)?;
        if sequence(&card.node) != Some(card.diskseq) {
            return Err(Error::Changed);
        }
        remember(card, "ejected")
    }

    fn io_error(e: io::Error) -> Error {
        match e.raw_os_error() {
            Some(libc::EBUSY) => Error::Busy,
            Some(libc::ENOENT | libc::ENODEV | libc::ENXIO) => Error::Changed,
            _ => Error::Failed,
        }
    }

    pub(in crate::system) fn change(prefix: &Path, target: &Target) -> Result<(), Error> {
        let table = mounts()?;
        if !gizlet_base::paths::is_system_data_root(prefix)
            || !users::is_root()
            || current(&table, None).as_ref() != Some(target)
        {
            return Err(Error::Changed);
        }
        let card = &target.card;
        let Status::Mounted(mount) = &target.status else {
            return remount(card);
        };
        if another_mount(&table, &card.node, Some(mount.id))
            || jobs::snapshot(prefix)
                .map_err(|_| Error::Busy)?
                .is_some_and(|job| job.is_running())
        {
            return Err(Error::Busy);
        }
        let path = CString::new(mount.path.as_str()).map_err(|_| Error::Failed)?;
        let dir = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&mount.path)
            .map_err(io_error)?;
        let fd = dir.as_raw_fd();
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).map_err(io_error)?;
        if !info
            .lines()
            .any(|l| l.strip_prefix("mnt_id:").and_then(|v| v.trim().parse().ok()) == Some(mount.id))
        {
            return Err(Error::Changed);
        }
        // SAFETY: the directory owns fd until syncfs returns. Drop it before umount.
        if unsafe { libc::syncfs(fd) } != 0 {
            return Err(io_error(io::Error::last_os_error()));
        }
        // If the Launcher exits between umount and the exclusive claim, the
        // next session can still remount but must not promise a safe removal.
        remember(card, "retry")?;
        if sequence(&card.node) != Some(card.diskseq)
            || !mounts()?
                .lines()
                .filter_map(media_mount)
                .any(|(node, _, m)| node == card.node && m == *mount)
        {
            return Err(Error::Changed);
        }
        drop(dir);
        // The systemd mount has LazyUnmount=yes for physical removal. A user
        // eject must instead return EBUSY on any open file or working directory.
        // SAFETY: path is NUL-terminated and stays live for the syscall.
        if unsafe { libc::umount2(path.as_ptr(), libc::UMOUNT_NOFOLLOW) } != 0 {
            return Err(io_error(io::Error::last_os_error()));
        }
        if let Err(e) = check_released(card) {
            if e != Error::Changed {
                remount(card)?;
            }
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn fixture(mounted: bool) -> State {
    State {
        target: Target {
            card: Card {
                node: "mmcblk1p1".into(),
                diskseq: 42,
                driver: "r36",
            },
            status: if mounted {
                Status::Mounted(Mount {
                    id: 103,
                    path: "/media/tf2".into(),
                })
            } else {
                Status::Ejected
            },
        },
        storage: mounted.then_some(Storage {
            total: 128 << 30,
            used: 96 << 30,
            available: 32 << 30,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tf2_slot_is_identified_by_the_board_not_the_mmc_number() {
        assert_eq!(driver("DEVNAME=/dev/mmcblk0p2\nGIZLET_DISK_ROLE=tf2\n"), Some("gizlet"));
        assert_eq!(driver("DEVNAME=/dev/mmcblk0p2\nR36_DISK_ROLE=tf2\n"), Some("r36"));
        assert_eq!(driver("RK3566_DISK_ROLE=tf2"), Some("rk3566"));
        assert_eq!(driver("SUNXI_DISK_ROLE=tf2"), Some("sunxi"));
        for other in [
            "GIZLET_DISK_ROLE=emmc",
            "R36_DISK_ROLE=emmc",
            "ID_FS_LABEL=tf2",
            "OTHER_DISK_ROLE=tf2",
            "GIZLET_DISK_ROLE=tf21",
            "R36_DISK_ROLE=tf21",
        ] {
            assert_eq!(driver(other), None);
        }
        for bad in [
            "mmcblk",
            "mmcblk1p",
            "mmcblk1boot0",
            "mmcblk1p1.service",
            "../mmcblk1",
            "sda1",
        ] {
            assert_eq!(disk(bad), None);
        }
        assert_eq!(disk("mmcblk12p34"), Some("mmcblk12"));
        assert_eq!(disk("mmcblk1"), Some("mmcblk1"));
    }

    #[test]
    fn tf2_accepts_custom_paths_and_whole_cards_but_excludes_internal_or_stacked_mounts() {
        let line = "103 25 179:9 / /media/ROMs_2 rw shared:4 - exfat /dev/mmcblk1p1 rw";
        let (node, dev, mount) = media_mount(line).unwrap();
        assert_eq!(
            (node, dev, mount.id, mount.path.as_str()),
            ("mmcblk1p1", "179:9", 103, "/media/ROMs_2")
        );
        assert!(media_mount("8 1 179:8 / /media/tf2 rw - vfat /dev/mmcblk1 rw").is_some());
        assert!(media_mount("9 1 179:9 / /media/tf2 rw - ntfs3 /dev/mmcblk1p1 rw,gid=19999").is_some());
        assert!(media_mount("10 1 179:9 / /media/tf2 ro - ntfs3 /dev/mmcblk1p1 ro").is_some());
        for root in [
            "/media/tf1",
            "/media/emmc/p1",
            "/var/lib/gizlet",
            "/media/../data",
            "/media/",
            "/",
        ] {
            assert!(media_mount(&line.replace("/media/ROMs_2", root)).is_none());
        }
        assert!(media_mount(&line.replace(" / ", " /roms ")).is_none());
        assert!(media_mount(&line.replace("mmcblk1p1", "sda1")).is_none());
        assert!(!another_mount(line, node, Some(mount.id)));
        assert!(another_mount(line, node, None));
        let mounts = format!("{line}\n105 25 179:10 / /data rw - ext4 /dev/mmcblk1p2 rw");
        assert!(another_mount(&mounts, node, Some(mount.id)));
        assert!(!another_mount(&mounts, "mmcblk11p1", None));
    }

    #[test]
    fn tf2_success_requires_the_same_insertion_and_a_verified_state_change() {
        let mounted = fixture(true);
        let ejected = fixture(false);
        let mut replacement = ejected.clone();
        replacement.target.card.diskseq += 1;
        assert_eq!(mounted.target.verify(None), Err(Error::Changed));
        assert_eq!(mounted.target.verify(Some(&replacement)), Err(Error::Changed));
        assert_eq!(mounted.target.verify(Some(&mounted)), Err(Error::Failed));
        assert_eq!(mounted.target.verify(Some(&ejected)), Ok(()));
        assert_eq!(ejected.target.verify(Some(&ejected)), Err(Error::Failed));
        assert_eq!(ejected.target.verify(Some(&mounted)), Ok(()));
        let mut new_mount = mounted.clone();
        let Status::Mounted(ref mut mount) = new_mount.target.status else {
            unreachable!()
        };
        mount.id += 1;
        assert_ne!(mounted.target, new_mount.target);
        let mut retry = ejected.clone();
        retry.target.status = Status::Retry;
        assert!(!retry.target.safe_to_remove());
        assert_eq!(mounted.target.verify(Some(&retry)), Err(Error::Failed));
        assert_eq!(retry.target.verify(Some(&mounted)), Ok(()));
    }
}
