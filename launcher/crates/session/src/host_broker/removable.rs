//! Storage policy shared by the host proxy and a desktop session's private
//! mount worker. Names and mount paths come from the kernel and the board's
//! udev rules. A client can select an issued volume ID, never a path, device
//! or unit.

use super::{Ctx, Error};
use gizlet_packages::permissions::{Mode, Permission};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod mounts;
#[cfg(target_os = "linux")]
pub(crate) use linux::{enter, Session};

#[cfg(any(test, target_os = "linux"))]
pub(crate) const TREE: &str = "/run/gizlet/desktop-media";

/// Check the actual result after cloning the worker namespace, before adding
/// any writable group. Require a slave export and an empty, private /media.
#[cfg(any(test, target_os = "linux"))]
fn isolated(table: &str) -> bool {
    let mut export = false;
    let mut raw = false;
    for line in table.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let mut fields = left.split_ascii_whitespace();
        let Some(path) = fields.nth(4) else { continue };
        if path.starts_with("/media/") {
            return false;
        }
        if path != TREE && path != "/media" {
            continue;
        }
        let Some(opts) = fields.next() else {
            return false;
        };
        if !right.starts_with("tmpfs ")
            || fields.clone().any(|f| f.starts_with("shared:"))
            || !["nodev", "nosuid", "noexec"]
                .iter()
                .all(|o| opts.split(',').any(|v| v == *o))
        {
            return false;
        }
        let slave = fields.any(|f| f.starts_with("master:"));
        match path {
            TREE if !export && slave => export = true,
            "/media" if !raw && !slave => raw = true,
            _ => return false,
        }
    }
    export && raw
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    SharedOnly,
    Read,
    Exchange,
}

pub(crate) fn access(ctx: &Ctx) -> Option<Access> {
    ctx.desktop_session?;
    if ctx.kids || ctx.mode == Mode::Preview {
        Some(Access::SharedOnly)
    } else if ctx.effective.contains(&Permission::FsExternal) {
        Some(Access::Exchange)
    } else {
        Some(Access::Read)
    }
}

// Native programs can also speak the host protocol. Do not let a desktop
// process turn a narrow exchange bind into arbitrary root file operations.
pub(super) fn check_method(ctx: &Ctx, method: &str) -> Result<(), Error> {
    if ctx.desktop_session.is_some() && method.starts_with("fs.external.") {
        if ctx.kids {
            return Err(Error::kids("external storage is off in kids mode"));
        }
        if access(ctx) != Some(Access::Exchange)
            || !matches!(method, "fs.external.volumes" | "fs.external.eject")
        {
            return Err(Error::denied(Permission::FsExternal));
        }
    }
    Ok(())
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mount {
    id: u64,
    dev: String,
    path: String,
    node: String,
    disk: String,
    exchange: bool,
}

#[cfg(any(test, target_os = "linux"))]
fn disk(node: &str) -> Option<&str> {
    let digits = |v: &str| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit());
    if let Some(mmc) = node.strip_prefix("mmcblk") {
        let (n, part) = mmc
            .split_once('p')
            .map_or((mmc, None), |(n, p)| (n, Some(p)));
        return (digits(n) && part.is_none_or(digits)).then_some(&node[..6 + n.len()]);
    }
    let sd = node.strip_prefix("sd")?;
    let n = sd.bytes().take_while(u8::is_ascii_lowercase).count();
    let part = &sd[n..];
    ((1..=3).contains(&n) && (part.is_empty() || digits(part))).then_some(&node[..2 + n])
}

#[cfg(any(test, target_os = "linux"))]
impl Mount {
    fn parse(line: &str) -> Option<Self> {
        let (left, right) = line.split_once(" - ")?;
        let mut fields = left.split_ascii_whitespace();
        let id = fields.next()?.parse().ok()?;
        let dev = fields.nth(1)?;
        let (major, minor) = dev.split_once(':')?;
        major.parse::<u32>().ok()?;
        minor.parse::<u32>().ok()?;
        if fields.next()? != "/" {
            return None;
        }
        let path = fields.next()?;
        let name = path.strip_prefix("/media/")?;
        if matches!(name, "" | "tf1" | "emmc")
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return None;
        }
        let options = fields.next()?;
        let has = |option| options.split(',').any(|o| o == option);
        if !["nosuid", "nodev", "noexec"].into_iter().all(has) {
            return None;
        }
        let mut fs = right.split_ascii_whitespace();
        let kind = fs.next()?;
        let node = fs.next()?.strip_prefix("/dev/")?;
        let disk = disk(node)?;
        if disk.starts_with("sd") {
            if !has("ro") || !matches!(kind, "vfat" | "exfat" | "ext4" | "ntfs3") {
                return None;
            }
        } else if !matches!(kind, "vfat" | "exfat" | "ext2" | "ext3" | "ext4" | "ntfs3") {
            return None;
        }
        let exchange = disk.starts_with("mmcblk")
            && matches!(kind, "vfat" | "exfat" | "ntfs3")
            && has("rw")
            && fs.next()?.split(',').any(|o| o == "gid=19999");
        Some(Self {
            id,
            dev: dev.into(),
            path: path.into(),
            node: node.into(),
            disk: disk.into(),
            exchange,
        })
    }

    fn slot(&self, properties: &str, sequence: u64) -> Option<String> {
        let role = |value| {
            properties
                .lines()
                .any(|p| p.strip_prefix("E:") == Some(value))
        };
        if self.disk.starts_with("mmcblk")
            && [
                "GIZLET_DISK_ROLE=tf2",
                "R36_DISK_ROLE=tf2",
                "RK3566_DISK_ROLE=tf2",
                "SUNXI_DISK_ROLE=tf2",
            ]
            .into_iter()
            .any(role)
        {
            return Some("tf2".into());
        }
        let name = format!("usb-{}", self.node);
        (self.disk.starts_with("sd")
            && self.path == format!("/media/{name}")
            // Root's USB helper records this exact attachment only after its
            // driver, device, mountpoint and read-only checks have succeeded.
            && properties.trim() == format!("{sequence}:{}", self.id))
        .then_some(name)
    }

    fn token(&self, sequence: u64) -> String {
        format!("{}-{}-{sequence}", self.node, self.id)
    }

    fn has_other_mount(&self, table: &str) -> bool {
        table.lines().any(|line| {
            let Some((left, right)) = line.split_once(" - ") else {
                return false;
            };
            let mut fields = left.split_ascii_whitespace();
            let id = fields.next().and_then(|v| v.parse::<u64>().ok());
            let dev = fields.nth(1);
            let source = right
                .split_ascii_whitespace()
                .nth(1)
                .and_then(|s| s.strip_prefix("/dev/"));
            id != Some(self.id)
                && (dev == Some(&self.dev) || source.and_then(disk) == Some(&self.disk))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USB: &str = "142 23 8:17 / /media/usb-sdb1 ro,nosuid,nodev,noexec,nosymfollow shared:11 - exfat /dev/sdb1 ro,fmask=0333,dmask=0222";
    const TF2: &str = "77 23 179:12 / /media/roms rw,nosuid,nodev,noexec - ext4 /dev/mmcblk1p4 rw";

    #[test]
    fn isolation_requires_one_way_propagation_and_no_raw_media() {
        let table = "3 1 0:1 / /media rw,nosuid,nodev,noexec - tmpfs tmpfs rw\n4 2 0:2 / /run/gizlet/desktop-media rw,nosuid,nodev,noexec master:16 - tmpfs tmpfs rw";
        assert!(isolated(table));
        for invalid in [
            table.replace("master:16", ""),
            table.replace("master:16", "shared:3 master:16"),
            table
                .replace(" /media rw", " /media rw,dev")
                .replace("nodev,", ""),
            table.replace(
                " /media rw,nosuid,nodev,noexec -",
                " /media rw,nosuid,nodev,noexec master:3 -",
            ),
            format!("{table}\n{USB}"),
            format!("{table}\n{TF2}"),
            format!("{table}\n{table}"),
        ] {
            assert!(!isolated(&invalid), "{invalid}");
        }
    }

    #[test]
    fn recognized_roles_and_storage_types() {
        let usb = Mount::parse(USB).unwrap();
        assert_eq!(usb.slot("17:142\n", 17).as_deref(), Some("usb-sdb1"));
        assert_eq!(usb.slot("17:141", 17), None);
        assert_eq!(usb.slot("17:142", 18), None);
        assert_eq!(usb.slot("E:R36_DISK_ROLE=tf2", 17), None);
        assert!(!usb.exchange);
        assert!(Mount::parse(&USB.replace("exfat", "ntfs3")).is_some());
        assert!(Mount::parse(&USB.replace("ro,", "rw,")).is_none());
        let fat = TF2
            .replace("ext4", "exfat")
            .replace("p4 rw", "p4 rw,gid=19999");
        assert!(Mount::parse(&fat).unwrap().exchange);
        assert!(
            !Mount::parse(&fat.replace("gid=19999", "gid=0"))
                .unwrap()
                .exchange
        );
        assert!(!Mount::parse(&fat.replace("rw,", "ro,")).unwrap().exchange);
        let ntfs = TF2
            .replace("ext4", "ntfs3")
            .replace("p4 rw", "p4 rw,gid=19999");
        assert!(Mount::parse(&ntfs).unwrap().exchange);
        assert!(
            !Mount::parse(&ntfs.replace("gid=19999", "gid=0"))
                .unwrap()
                .exchange
        );
        assert!(!Mount::parse(&ntfs.replace("rw,", "ro,").replace(",gid=19999", "")).unwrap().exchange);
        let tf2 = Mount::parse(TF2).unwrap();
        for driver in ["GIZLET", "R36", "RK3566", "SUNXI"] {
            assert_eq!(
                tf2.slot(&format!("E:{driver}_DISK_ROLE=tf2"), 1).as_deref(),
                Some("tf2")
            );
        }
        assert_eq!(tf2.slot("E:GIZLET_DISK_ROLE=emmc", 1), None);
        assert_eq!(tf2.slot("E:R36_DISK_ROLE=emmc", 1), None);
        assert_eq!(tf2.slot("E:OTHER_DISK_ROLE=tf2", 1), None);
        assert!(!tf2.exchange);
    }

    #[test]
    fn ignores_unmanaged_or_unsafe_mounts() {
        for invalid in [
            USB.replace("/media/usb-sdb1", "/media/tf1"),
            USB.replace("/media/usb-sdb1", "/media/emmc/p2"),
            USB.replace("/media/usb-sdb1", "/data/device"),
            USB.replace("/media/usb-sdb1", "/media/../home"),
            USB.replace(" / /media", " /other /media"),
            USB.replace("nodev,", ""),
            USB.replace("nosuid,", ""),
            USB.replace("noexec,", ""),
            USB.replace("exfat", "tmpfs"),
            USB.replace("/dev/sdb1", "/dev/loop7"),
            USB.replace("8:17", "../udev"),
        ] {
            assert!(Mount::parse(&invalid).is_none(), "{invalid}");
        }
        let wrong = Mount::parse(&USB.replace("usb-sdb1", "usb-sdc1")).unwrap();
        assert!(wrong.slot("17:142", 17).is_none());
    }

    #[test]
    fn whole_device_identity_and_stale_tokens() {
        for (node, expected) in [
            ("sda", "sda"),
            ("sdaa123", "sdaa"),
            ("mmcblk12p4", "mmcblk12"),
            ("mmcblk0", "mmcblk0"),
        ] {
            assert_eq!(disk(node), Some(expected));
        }
        for name in [
            "",
            "sda/..",
            "sda2foo",
            "sd2",
            "mmcblk1boot0",
            "mmcblk1p",
            "mmcblk3rpmb",
        ] {
            assert_eq!(disk(name), None);
        }
        let usb = Mount::parse(USB).unwrap();
        assert_ne!(usb.token(5), usb.token(6));
        assert_ne!(
            usb.token(5),
            Mount::parse(&USB.replace("142 ", "143 ")).unwrap().token(5)
        );
        assert!(!usb.has_other_mount(&format!("{USB}\n{TF2}")));
        assert!(usb.has_other_mount("151 23 8:18 / /different rw - ext4 /dev/sdb2 rw"));
        assert!(usb.has_other_mount("151 23 8:17 /subdir /another rw - exfat /dev/root rw"));
        assert!(!usb.has_other_mount("151 23 8:33 / /different rw - ext4 /dev/sdc1 rw"));
        assert!(Mount::parse(TF2)
            .unwrap()
            .has_other_mount("151 23 179:9 / /mnt rw - ext4 /dev/mmcblk1p1 rw"));
    }
}
