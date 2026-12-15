//! Saving the text export: the latest copy in the data partition, and a
//! timestamped one in `GIZLETBOOT/diagnostics/`, mounting the boot partition
//! when needed and keeping the newest few.

use std::fs;
#[cfg(all(target_os = "linux", unix))]
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(all(target_os = "linux", unix))]
use std::process::{Command, Stdio};

use super::model::{HardwareReport, SavedSnapshot};

/// Maximum retained timestamped snapshots under `GIZLETBOOT/diagnostics/`.
const MAX_BOOT_SNAPSHOTS: usize = 8;

/// Lock file shared with `/usr/lib/gizlet/save-boot-log` and `gizlet-mount-boot`.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_LOCK_PATH: &str = "/run/gizlet-bootfs.lock";

/// Mount directory shared with `/usr/lib/gizlet/save-boot-log`.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_MOUNT_DIR: &str = "/run/gizlet-bootfs";

/// Base-system helper that runs fsck.fat if needed and mounts partition 1.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_MOUNT_HELPER: &str = "/usr/lib/gizlet/gizlet-mount-boot";

/// Saves a rendered report to `<prefix>/device/diagnostics/hw-report-latest.txt`
/// and, when on Gizlet OS (or when `boot_dir_override` is set), atomically writes
/// a timestamped copy under `GIZLETBOOT/diagnostics/hw-YYYYMMDD-HHMMSS.txt`.
pub fn save_snapshot(
    report: &HardwareReport,
    prefix: &Path,
    boot_dir_override: Option<&Path>,
) -> io::Result<SavedSnapshot> {
    let text = report.render_text();
    let bytes = text.len();

    let data_dir = prefix.join("device/diagnostics");
    fs::create_dir_all(&data_dir)?;
    let data_path = data_dir.join("hw-report-latest.txt");
    crate::write_atomic(&data_path, text.as_bytes())?;

    let stamp = compact_timestamp(&report.meta.captured_at_utc);
    let filename = format!("hw-{stamp}.txt");

    let (boot_path, boot_warning) = if let Some(boot_dir) = boot_dir_override {
        match write_boot_snapshot(boot_dir, &filename, text.as_bytes()) {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else if should_mount_bootfs() {
        match save_to_gizletboot(&filename, text.as_bytes()) {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };

    Ok(SavedSnapshot {
        data_path,
        boot_path,
        bytes,
        boot_warning,
    })
}

fn compact_timestamp(iso_utc: &str) -> String {
    let digits: String = iso_utc.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 14 {
        format!("{}-{}", &digits[0..8], &digits[8..14])
    } else {
        "snapshot".into()
    }
}

fn write_boot_snapshot(boot_dir: &Path, filename: &str, content: &[u8]) -> io::Result<PathBuf> {
    let diag_dir = boot_dir.join("diagnostics");
    fs::create_dir_all(&diag_dir)?;
    let dest = diag_dir.join(filename);
    crate::write_atomic(&dest, content)?;
    prune_old_boot_snapshots(&diag_dir, MAX_BOOT_SNAPSHOTS);
    Ok(PathBuf::from("GIZLETBOOT/diagnostics").join(filename))
}

fn prune_old_boot_snapshots(diag_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(diag_dir) else {
        return;
    };
    let mut names: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_file() {
                return None;
            }
            let name = e.file_name().to_str()?.to_string();
            if name.starts_with("hw-") && name.ends_with(".txt") {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    // Timestamped names sort chronologically; keep the newest `keep`.
    names.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in names.into_iter().skip(keep) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(all(target_os = "linux", unix))]
pub(super) fn should_mount_bootfs() -> bool {
    Path::new(BOOTFS_MOUNT_HELPER).is_file() && crate::accounts::is_root()
}

#[cfg(not(all(target_os = "linux", unix)))]
pub(super) fn should_mount_bootfs() -> bool {
    false
}

#[cfg(all(target_os = "linux", unix))]
pub(super) struct BootfsMountGuard {
    _lock: File,
    mount_dir: PathBuf,
    rw: bool,
    mounted: bool,
}

#[cfg(all(target_os = "linux", unix))]
impl BootfsMountGuard {
    pub(super) fn mount(mode: &str) -> io::Result<Self> {
        use std::fs::OpenOptions;
        use std::os::fd::AsRawFd;

        if let Some(parent) = Path::new(BOOTFS_LOCK_PATH).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(BOOTFS_LOCK_PATH)?;
        loop {
            let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }

        let mount_dir = PathBuf::from(BOOTFS_MOUNT_DIR);
        fs::create_dir_all(&mount_dir)?;

        let out = Command::new(BOOTFS_MOUNT_HELPER)
            .arg(&mount_dir)
            .arg(mode)
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if detail.is_empty() {
                format!("gizlet-mount-boot {mode} exited with {}", out.status)
            } else {
                format!("gizlet-mount-boot {mode} exited with {}: {detail}", out.status)
            };
            return Err(io::Error::new(io::ErrorKind::Other, msg));
        }
        Ok(Self {
            _lock: lock,
            mount_dir,
            rw: mode == "rw",
            mounted: true,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.mount_dir
    }
}

#[cfg(all(target_os = "linux", unix))]
impl Drop for BootfsMountGuard {
    fn drop(&mut self) {
        if self.mounted {
            if self.rw {
                let _ = Command::new("sync")
                    .arg("-f")
                    .arg(&self.mount_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let ok = Command::new("umount")
                .arg(&self.mount_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                let _ = Command::new("umount")
                    .args(["-l"])
                    .arg(&self.mount_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            self.mounted = false;
        }
    }
}

#[cfg(all(target_os = "linux", unix))]
fn save_to_gizletboot(filename: &str, content: &[u8]) -> io::Result<PathBuf> {
    let guard = BootfsMountGuard::mount("rw")?;
    write_boot_snapshot(guard.path(), filename, content)
}

#[cfg(not(all(target_os = "linux", unix)))]
fn save_to_gizletboot(_filename: &str, _content: &[u8]) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "GIZLETBOOT mount is only available on Gizlet OS",
    ))
}
