//! USB storage is mounted by the system. Never infer a drive from a leftover
//! directory, a user-controlled label, or a device name alone.

use super::{MountedVolumes, ScanRunError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A particular attachment, independent of the filesystem UUID used for caching.
/// sd names can be reused immediately after unplugging a drive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbMount {
    name: String,
    diskseq: u64,
    mount_id: u64,
    /// Revalidate the key as well as the mount when a clone or TF card arrives.
    key: String,
}

fn disk_name(name: &str) -> Option<&str> {
    let disk = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let letters = disk.strip_prefix("sd")?;
    (!letters.is_empty()
        && letters.bytes().all(|c| c.is_ascii_lowercase())
        && !name[disk.len()..].starts_with('0'))
    .then_some(disk)
}

fn media_name(root: &Path) -> Option<&str> {
    let name = root.to_str()?.strip_prefix("/media/usb-")?;
    disk_name(name).map(|_| name)
}

pub(super) fn is_usb_root(root: &Path) -> bool {
    media_name(root).is_some()
}

impl UsbMount {
    fn parse(line: &str, diskseq: &impl Fn(&str) -> Option<u64>) -> Option<Self> {
        let (left, right) = line.split_once(" - ")?;
        let mut fields = left.split_whitespace();
        let mount_id = fields.next()?.parse().ok()?;
        if fields.nth(2)? != "/" {
            return None;
        }
        let name = media_name(Path::new(fields.next()?))?;
        let opts = fields.next()?;
        let mut fs = right.split_whitespace();
        if !matches!(fs.next()?, "vfat" | "exfat" | "ext4" | "ntfs3")
            || fs.next()?.strip_prefix("/dev/")? != name
            || !["ro", "nodev", "nosuid", "noexec"]
                .iter()
                .all(|required| opts.split(',').any(|v| v == *required))
        {
            return None;
        }
        Some(Self {
            name: name.into(),
            diskseq: diskseq(disk_name(name)?)?,
            mount_id,
            key: String::new(),
        })
    }

    pub fn disk(&self) -> &str {
        self.name.trim_end_matches(|c: char| c.is_ascii_digit())
    }

    pub fn root(&self) -> PathBuf {
        Path::new("/media").join(format!("usb-{}", self.name))
    }

    /// The system helper rechecks the disk and mount generation under its lock
    /// before unmounting every managed partition of this drive.
    pub fn eject(&self) -> bool {
        let mut cmd = std::process::Command::new("/usr/lib/gizlet/gizlet-usb-eject");
        cmd.arg(&self.name)
            .arg(format!("{}:{}", self.diskseq, self.mount_id));
        gizlet_base::process::isolate_child(&mut cmd)
            .status()
            .is_ok_and(|s| s.success())
    }
}

impl MountedVolumes {
    /// Build a single snapshot from the same mount table for TF, eMMC and USB.
    pub fn from_mountinfo(
        text: &str,
        uuid: impl FnMut(&str) -> Option<String>,
        label: impl FnMut(&str) -> Option<String>,
        diskseq: impl Fn(&str) -> Option<u64>,
        boot_id: &str,
    ) -> Self {
        let mut mounted = Self::from_volumes(super::parse_linux_mountinfo(text, uuid, label));
        mounted.track_usb(text, diskseq, boot_id, None);
        mounted
    }

    pub(super) fn track_usb(
        &mut self,
        text: &str,
        diskseq: impl Fn(&str) -> Option<u64>,
        boot_id: &str,
        state: Option<&Path>,
    ) {
        if !text.contains(" /media/usb-") {
            return;
        }
        for line in text.lines().filter(|s| s.contains(" /media/usb-")) {
            let Some(mut mount) = UsbMount::parse(line, &diskseq) else {
                continue;
            };
            let root = mount.root();
            let Some(i) = self.volumes.iter().position(|v| v.mount_root == root) else {
                continue;
            };
            let key = &self.volumes[i].key;
            // A missing UUID or a simultaneously mounted clone must never borrow
            // another disk's cache (including the internal TF card). Use a key
            // valid only for this attachment. The user can still index it manually.
            // Keep the attachment-specific key after the first disk is removed.
            // Both the Launcher and the systemd scan worker see the same marker
            // in the helper's private tmpfs directory until eject or unplug.
            let marker = state.map(|dir| {
                dir.join(format!(
                    "{}.index-{}-{}",
                    mount.name, mount.diskseq, mount.mount_id
                ))
            });
            if marker.as_ref().is_some_and(|p| p.is_file())
                || !key.starts_with("uuid:")
                || self.volumes.iter().enumerate().any(|(j, other)| {
                    i != j
                        && other.key == *key
                        && (media_name(&other.mount_root).is_none() || j < i)
                })
            {
                if let Some(path) = marker {
                    if let Err(e) = std::fs::File::create_new(&path) {
                        if e.kind() != std::io::ErrorKind::AlreadyExists {
                            eprintln!("cannot keep temporary USB identity for {}: {e}", mount.name);
                        }
                    }
                }
                self.volumes[i].key = format!(
                    "usb:{boot_id}:{}:{}:{}",
                    mount.diskseq, mount.mount_id, mount.name
                );
            }
            mount.key.clone_from(&self.volumes[i].key);
            self.usb.push(mount);
        }
    }

    pub fn usb_mount(&self, path: &Path) -> Option<&UsbMount> {
        let name = media_name(path)?;
        self.usb.iter().find(|m| m.name == name)
    }

    /// One eject action per disk even when the disk has multiple partitions.
    pub fn usb_drives(&self) -> impl Iterator<Item = &UsbMount> {
        let mut seen = std::collections::BTreeSet::new();
        self.usb.iter().filter(move |m| seen.insert(m.disk()))
    }

    pub fn usb_for_roots(&self, roots: &[PathBuf]) -> Vec<UsbMount> {
        self.usb
            .iter()
            .filter(|m| roots.iter().any(|r| r.starts_with(m.root())))
            .cloned()
            .collect()
    }

    pub(super) fn check_usb(&self, expected: &[UsbMount]) -> Result<(), ScanRunError> {
        if expected.iter().all(|m| self.usb.contains(m)) {
            Ok(())
        } else {
            Err(ScanRunError::Message(
                "USB drive disconnected or changed".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_assets::parse_linux_mountinfo;

    fn snapshot(text: &str, seq: u64) -> MountedVolumes {
        let volumes = parse_linux_mountinfo(
            text,
            |src| match src {
                "/dev/sda1" => Some("ABC1-0001".into()),
                "/dev/sda2" => Some("ABC1-0002".into()),
                _ => None,
            },
            |_| None,
        );
        let mut mounted = MountedVolumes::from_volumes(volumes);
        mounted.track_usb(text, |_| Some(seq), "boot", None);
        mounted
    }

    const MOUNTS: &str = "41 1 8:1 / /media/usb-sda1 ro,nodev,noexec,nosuid - vfat /dev/sda1 ro\n\
        42 1 8:2 / /media/usb-sda2 ro,nodev,nosuid,noexec - ntfs3 /dev/sda2 ro\n\
        43 1 8:16 / /media/usb-sdb ro,nodev,nosuid,noexec - exfat /dev/sdb ro\n\
        44 1 8:33 / /media/usb-sdc1 ro - ext4 /dev/mmcblk0p1 ro\n\
        45 1 8:49 /sub /media/usb-sdd1 ro - ext4 /dev/sdd1 ro\n\
        46 1 8:65 / /media/usb-sde1 rw - ext4 /dev/sde1 rw\n\
        47 1 8:81 / /media/usb-sdf1 ro - tmpfs /dev/sdf1 ro\n\
        48 1 8:97 / /media/usb-sdg1/x ro - ext4 /dev/sdg1 ro";

    #[test]
    fn only_managed_mounts_are_scannable_and_each_disk_ejects_once() {
        let mounted = snapshot(MOUNTS, 10);
        let roots = mounted.default_scan_roots_with_tf1(Path::new("/nonexistent"), None);
        let usb: Vec<_> = roots.iter().filter_map(|r| media_name(r)).collect();
        assert_eq!(usb, ["sda1", "sda2", "sdb"]);
        assert_eq!(
            mounted.usb_drives().map(UsbMount::disk).collect::<Vec<_>>(),
            ["sda", "sdb"]
        );
        assert_eq!(mounted.volumes[0].key, "uuid:ABC1-0001");
        assert!(mounted.volumes[2].key.starts_with("usb:boot:"));
        assert!(!snapshot(MOUNTS, 11).is_volume_mounted(&mounted.volumes[2].key));
        assert_eq!(disk_name("sdaa12"), Some("sdaa"));
        for invalid in [
            "sd",
            "sd1",
            "sdAA",
            "sdab0",
            "sda3b",
            "sd../../../x",
            "mmcblk0",
        ] {
            assert_eq!(disk_name(invalid), None);
        }
    }

    #[test]
    fn a_cloned_usb_uuid_cannot_override_an_attached_tf_card() {
        let mounts = "41 1 8:1 / /media/usb-sda1 ro,nodev,nosuid,noexec - ext4 /dev/sda1 ro\n\
            51 1 179:65 / /media/tf2 rw - ext4 /dev/mmcblk1p1 rw";
        let snapshot = MountedVolumes::from_mountinfo(
            mounts,
            |_| Some("CLONE".into()),
            |_| None,
            |_| Some(73),
            "boot",
        );
        assert_eq!(snapshot.volumes[0].key, "usb:boot:73:41:sda1");
        assert!(snapshot.is_volume_mounted("usb:boot:73:41:sda1"));
        assert_eq!(
            snapshot.find_volume("uuid:CLONE").unwrap().mount_root,
            Path::new("/media/tf2")
        );
        let removed = snapshot.usb_for_roots(&["/media/usb-sda1".into()]);
        assert!(MountedVolumes::default().check_usb(&removed).is_err());
    }

    #[test]
    fn removing_first_clone_keeps_second_usb_index_until_replug() {
        let dir = std::env::temp_dir().join(format!("gizlet-usb-clone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = "41 1 8:1 / /media/usb-sda1 ro,nodev,nosuid,noexec - vfat /dev/sda1 ro";
        let second = "51 1 8:17 / /media/usb-sdb1 ro,nodev,nosuid,noexec - vfat /dev/sdb1 ro";
        let detect = |text: &str, seq| {
            let mut m = MountedVolumes::from_volumes(parse_linux_mountinfo(
                text,
                |_| Some("CLONE".into()),
                |_| None,
            ));
            m.track_usb(text, |_| Some(seq), "boot", Some(&dir));
            m
        };
        let pair = detect(&format!("{first}\n{second}"), 7);
        assert_eq!(pair.volumes[0].key, "uuid:CLONE");
        let key = &pair.volumes[1].key;
        assert!(key.starts_with("usb:"));
        let remaining = detect(second, 7);
        assert_eq!(&remaining.volumes[0].key, key);
        assert!(!remaining.is_volume_mounted("uuid:CLONE"));
        assert_eq!(detect(second, 8).volumes[0].key, "uuid:CLONE");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unplug_or_name_reuse_invalidates_pending_usb_scans() {
        let mounted = snapshot(MOUNTS, 10);
        let expected = mounted.usb_for_roots(&["/media/usb-sda1/roms".into()]);
        assert_eq!(expected.len(), 1);
        assert!(mounted.check_usb(&expected).is_ok());
        assert!(snapshot("", 10).check_usb(&expected).is_err());
        assert!(snapshot(MOUNTS, 11).check_usb(&expected).is_err());
        assert!(snapshot(&MOUNTS.replace("41 1", "91 1"), 10)
            .check_usb(&expected)
            .is_err());
    }
}
