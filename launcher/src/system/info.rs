//! What the System and Storage pages show about the machine.

#[cfg(target_os = "linux")]
use super::Missing;
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub model: Option<String>,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub cpus: usize,
    pub memory_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Storage {
    pub total: u64,
    pub used: u64,
    pub available: u64,
}

pub use gizlet_launcher::machine::hostname;

#[cfg(target_os = "macos")]
fn sysctl(name: &str) -> Option<String> {
    super::util::run("sysctl", &["-n", name]).ok().map(|s| s.trim().to_string())
}

impl Info {
    pub fn detect() -> Info {
        let mut info = Info {
            arch: std::env::consts::ARCH.to_string(),
            cpus: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            ..Info::default()
        };
        info.kernel = gizlet_launcher::machine::kernel();
        info.model = gizlet_launcher::machine::model();
        #[cfg(target_os = "linux")]
        {
            info.os = std::fs::read_to_string("/etc/os-release")
                .ok()
                .and_then(|t| {
                    t.lines()
                        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                        .map(|v| v.trim_matches('"').to_string())
                })
                .unwrap_or_else(|| "Linux".into());
            info.memory_bytes = std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
                let kb: u64 = t.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
                Some(kb * 1024)
            });
        }
        #[cfg(target_os = "macos")]
        {
            info.os = super::util::run("sw_vers", &["-productVersion"])
                .map(|v| format!("macOS {}", v.trim()))
                .unwrap_or_else(|_| "macOS".into());
            info.memory_bytes = sysctl("hw.memsize").and_then(|v| v.parse().ok());
        }
        #[cfg(windows)]
        {
            info.os = "Windows".into();
        }
        info
    }
}

#[cfg(unix)]
pub fn storage(root: &Path) -> Option<Storage> {
    #[cfg(target_os = "linux")]
    if cfg!(feature = "gizlet-os") && gizlet_launcher::storage_v2::is_system_data_root(root) {
        return mounted_storage(gizlet_launcher::profiles::system_data_root()).ok();
    }
    let mut dir = root;
    // The folder may not exist yet; report the disk it will be on.
    while !dir.exists() {
        dir = dir.parent()?;
    }
    filesystem_storage(&std::fs::File::open(dir).ok()?)
}

/// Capacity of the TF1 exFAT user volume (`/media/tf1`) when 4-partition storage-v2 is active.
#[cfg(unix)]
pub fn tf1_storage(prefix: &Path) -> Option<Storage> {
    let tf1 = gizlet_launcher::storage_v2::detect_tf1(prefix)?;
    #[cfg(target_os = "linux")]
    if cfg!(feature = "gizlet-os")
        && tf1.public_root == Path::new(gizlet_launcher::storage_v2::TF1_PUBLIC_ROOT)
    {
        return mounted_storage(gizlet_launcher::storage_v2::TF1_PUBLIC_ROOT).ok();
    }
    storage(&tf1.public_root)
}

#[cfg(not(unix))]
pub fn tf1_storage(_prefix: &Path) -> Option<Storage> {
    None
}

#[cfg(not(unix))]
pub fn storage(_root: &Path) -> Option<Storage> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn mounted_storage(path: &str) -> Result<Storage, Missing> {
    use std::os::fd::AsRawFd;

    let file = std::fs::File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Missing::NoHardware,
        _ => Missing::Error(error.to_string()),
    })?;
    let read_error = |error: std::io::Error| Missing::Error(error.to_string());
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).map_err(read_error)?;
    let mount_id = fdinfo.lines().find_map(|line| line.strip_prefix("mnt_id:")).map(str::trim)
        .ok_or_else(|| Missing::Error("missing mount ID".into()))?;
    let mounts = std::fs::read("/proc/self/mountinfo").map_err(read_error)?;
    if !is_mounted_at(&String::from_utf8_lossy(&mounts), path, mount_id) {
        return Err(Missing::NoHardware);
    }
    filesystem_storage(&file).ok_or_else(|| Missing::Error("unreadable filesystem capacity".into()))
}

#[cfg(target_os = "linux")]
fn is_mounted_at(mounts: &str, path: &str, mount_id: &str) -> bool {
    mounts.lines().any(|line| {
        let mut fields = line.split_ascii_whitespace();
        fields.next() == Some(mount_id) && fields.nth(3) == Some(path)
    })
}

#[cfg(unix)]
fn filesystem_storage(file: &std::fs::File) -> Option<Storage> {
    use std::os::fd::AsRawFd;

    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(file.as_raw_fd(), &mut stats) } != 0 {
        return None;
    }
    storage_from_blocks(stats.f_blocks as u64, stats.f_bfree as u64, stats.f_bavail as u64, stats.f_frsize as u64)
}

#[cfg(unix)]
fn storage_from_blocks(blocks: u64, free: u64, available: u64, block_size: u64) -> Option<Storage> {
    let total = blocks.checked_mul(block_size)?;
    (total > 0).then(|| Storage {
        total,
        used: blocks.saturating_sub(free) * block_size,
        available: available.min(free).min(blocks) * block_size,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn reserved_blocks_are_free_but_not_available() {
        let storage = storage_from_blocks(100, 40, 35, 4096).unwrap();
        assert_eq!(storage.total, 100 * 4096);
        assert_eq!(storage.used, 60 * 4096);
        assert_eq!(storage.available, 35 * 4096);
        assert!(storage_from_blocks(0, 0, 0, 4096).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn requires_the_data_directory_to_be_a_mount_point() {
        let mounts = "21 1 179:2 / / ro - ext4 /dev/mmcblk0p2 ro\n\
            38 21 179:3 / /data rw - ext4 /dev/mmcblk0p3 rw";
        assert!(is_mounted_at(mounts, "/data", "38"));
        assert!(!is_mounted_at(mounts, "/data", "21"));
        assert!(!is_mounted_at(mounts, "/data/device", "38"));
        assert!(mounted_storage("/").is_ok());
    }
}
