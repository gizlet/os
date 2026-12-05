//! What the machine is called and what it is: the Settings → System page
//! shows both, and the device tells its gizlet.io account the same.

/// The name the system has now.
pub fn hostname() -> String {
    #[cfg(unix)]
    return uname().2;
    #[cfg(windows)]
    return std::env::var("COMPUTERNAME").unwrap_or_default();
    #[cfg(not(any(unix, windows)))]
    return String::new();
}

/// The kernel's name and release, such as `Linux 6.12.1`; empty where there is none to ask.
pub fn kernel() -> String {
    #[cfg(unix)]
    {
        let (sysname, release, _) = uname();
        format!("{sysname} {release}")
    }
    #[cfg(not(unix))]
    String::new()
}

/// The machine's model: the device tree's on a handheld (`R36MAX2 (1024x768)`),
/// the firmware's product name on a PC, `hw.model` on a Mac.
pub fn model() -> Option<String> {
    #[cfg(target_os = "linux")]
    return read_trim("/sys/firmware/devicetree/base/model").or_else(|| read_trim("/sys/class/dmi/id/product_name"));
    #[cfg(target_os = "macos")]
    return std::process::Command::new("sysctl")
        .args(["-n", "hw.model"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return None;
}

#[cfg(target_os = "linux")]
fn read_trim(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string())
        .filter(|s| !s.is_empty())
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
