//! Serialized mounting of the FAT16 `GIZLETBOOT` partition via the base system's
//! `/usr/lib/gizlet/gizlet-mount-boot` helper, shared by hardware diagnostics,
//! boot-time clock mode settings, and OTA clock resets.

#[cfg(all(target_os = "linux", unix))]
use std::fs::{self, File, OpenOptions};
#[cfg(all(target_os = "linux", unix))]
use std::io;
#[cfg(all(target_os = "linux", unix))]
use std::os::fd::AsRawFd;
#[cfg(all(target_os = "linux", unix))]
use std::path::{Path, PathBuf};
#[cfg(all(target_os = "linux", unix))]
use std::process::{Command, Stdio};

/// Lock file shared with `/usr/lib/gizlet/save-boot-log` and `gizlet-mount-boot`.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_LOCK_PATH: &str = "/run/gizlet-bootfs.lock";

/// Mount directory shared with `/usr/lib/gizlet/save-boot-log`.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_MOUNT_DIR: &str = "/run/gizlet-bootfs";

/// Base-system helper that runs `fsck.fat` if needed and mounts partition 1.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_MOUNT_HELPER: &str = "/usr/lib/gizlet/gizlet-mount-boot";

/// Returns `true` when running as root on Gizlet OS where `gizlet-mount-boot` exists.
#[cfg(all(target_os = "linux", unix))]
pub fn should_mount_bootfs() -> bool {
    Path::new(BOOTFS_MOUNT_HELPER).is_file() && crate::accounts::is_root()
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn should_mount_bootfs() -> bool {
    false
}

/// Exclusive flock + mount guard for `GIZLETBOOT`. Flushes (`sync -f`) when
/// mounted read-write and unmounts on drop.
#[cfg(all(target_os = "linux", unix))]
pub struct BootfsMountGuard {
    _lock: File,
    mount_dir: PathBuf,
    rw: bool,
    mounted: bool,
}

#[cfg(all(target_os = "linux", unix))]
impl BootfsMountGuard {
    pub fn mount(mode: &str) -> io::Result<Self> {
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

        let mut mount_cmd = Command::new(BOOTFS_MOUNT_HELPER);
        mount_cmd
            .arg(&mount_dir)
            .arg(mode)
            .stdin(Stdio::null());
        let out = crate::process::isolate_child(&mut mount_cmd).output()?;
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

    pub fn path(&self) -> &Path {
        &self.mount_dir
    }
}

#[cfg(all(target_os = "linux", unix))]
impl Drop for BootfsMountGuard {
    fn drop(&mut self) {
        if self.mounted {
            if self.rw {
                let mut sync_cmd = Command::new("sync");
                sync_cmd
                    .arg("-f")
                    .arg(&self.mount_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let _ = crate::process::isolate_child(&mut sync_cmd).status();
            }
            let mut umount_cmd = Command::new("umount");
            umount_cmd
                .arg(&self.mount_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let ok = crate::process::isolate_child(&mut umount_cmd)
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                let mut lazy_cmd = Command::new("umount");
                lazy_cmd
                    .args(["-l"])
                    .arg(&self.mount_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let _ = crate::process::isolate_child(&mut lazy_cmd).status();
            }
            self.mounted = false;
        }
    }
}
