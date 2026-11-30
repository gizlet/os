//! What the System and Storage pages show about the machine.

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

fn read_trim(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string())
        .filter(|s| !s.is_empty())
}

/// The name the system has now.
pub fn hostname() -> String {
    #[cfg(unix)]
    return uname().2;
    #[cfg(windows)]
    return std::env::var("COMPUTERNAME").unwrap_or_default();
    #[cfg(not(any(unix, windows)))]
    return String::new();
}

#[cfg(unix)]
fn uname() -> (String, String, String) {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return Default::default();
    }
    let s = |f: &[libc::c_char]| unsafe { std::ffi::CStr::from_ptr(f.as_ptr()) }.to_string_lossy().into_owned();
    (s(&u.sysname), s(&u.release), s(&u.nodename))
}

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
        #[cfg(unix)]
        {
            let (sysname, release, _) = uname();
            info.kernel = format!("{sysname} {release}");
        }
        #[cfg(target_os = "linux")]
        {
            info.model = read_trim("/sys/firmware/devicetree/base/model")
                .or_else(|| read_trim("/sys/class/dmi/id/product_name"));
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
            info.model = sysctl("hw.model");
            info.os = super::util::run("sw_vers", &["-productVersion"])
                .map(|v| format!("macOS {}", v.trim()))
                .unwrap_or_else(|_| "macOS".into());
            info.memory_bytes = sysctl("hw.memsize").and_then(|v| v.parse().ok());
        }
        #[cfg(windows)]
        {
            info.os = "Windows".into();
        }
        let _ = read_trim;
        info
    }
}

/// The first IPv4 address of an interface that is up, other than loopback.
#[cfg(unix)]
pub fn local_ip() -> Option<String> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return None;
    }
    let mut found = None;
    let mut cur = list;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        let up = ifa.ifa_flags & libc::IFF_UP as u32 != 0;
        let loopback = ifa.ifa_flags & libc::IFF_LOOPBACK as u32 != 0;
        if !up || loopback || ifa.ifa_addr.is_null() {
            continue;
        }
        if unsafe { (*ifa.ifa_addr).sa_family } as i32 != libc::AF_INET {
            continue;
        }
        let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
        found = Some(std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).to_string());
        break;
    }
    unsafe { libc::freeifaddrs(list) };
    found
}

#[cfg(not(unix))]
pub fn local_ip() -> Option<String> {
    None
}

#[cfg(unix)]
pub fn storage(root: &Path) -> Option<Storage> {
    #[cfg(target_os = "linux")]
    if cfg!(feature = "gizlet-os") && root == Path::new(gizlet_launcher::profiles::DATA_ROOT) {
        return mounted_storage(gizlet_launcher::profiles::DATA_ROOT).ok();
    }
    let mut dir = root;
    // The folder may not exist yet; report the disk it will be on.
    while !dir.exists() {
        dir = dir.parent()?;
    }
    filesystem_storage(&std::fs::File::open(dir).ok()?)
}

#[cfg(not(unix))]
pub fn storage(_root: &Path) -> Option<Storage> {
    None
}

pub fn tf2_storage() -> Result<Storage, Missing> {
    #[cfg(target_os = "linux")]
    if cfg!(feature = "gizlet-os") {
        return mounted_storage("/media/tf2");
    }
    Err(Missing::NoHardware)
}

#[cfg(target_os = "linux")]
fn mounted_storage(path: &str) -> Result<Storage, Missing> {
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
    fn rejects_the_root_filesystem_when_the_card_is_unmounted() {
        let mounts = "21 1 179:2 / / ro - ext4 /dev/mmcblk0p2 ro\n\
            38 21 179:3 / /data rw - ext4 /dev/mmcblk0p3 rw\n\
            42 21 179:9 / /media/tf2 rw - exfat /dev/mmcblk1p1 rw";
        assert!(is_mounted_at(mounts, "/data", "38"));
        assert!(is_mounted_at(mounts, "/media/tf2", "42"));
        assert!(!is_mounted_at(mounts, "/media/tf2", "21"));
        assert!(!is_mounted_at(mounts, "/data", "21"));
        assert!(!is_mounted_at(mounts, "/media/tf2/roms", "42"));
        assert!(mounted_storage("/").is_ok());
    }
}
