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
    {
        let mut cmd = std::process::Command::new("sysctl");
        cmd.args(["-n", "hw.model"]);
        return crate::process::isolate_child(&mut cmd)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
    }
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

/// Positive battery current threshold (µA) required before `Not charging`
/// or an online supply counts as active inflow, filtering ADC zero-point drift
/// and tiny trickle noise (shared with `rayui`).
pub const INFLOW_DEADBAND_UA: i64 = 50_000;

/// Returns whether a battery current sample (µA, positive = into battery) is
/// above the inflow noise deadband.
pub fn is_inflow(current_ua: Option<i64>) -> bool {
    current_ua.is_some_and(|c| c > INFLOW_DEADBAND_UA)
}

/// Whether the battery is taking power in. The Settings battery page and the
/// status bar use it, and so does Wi-Fi Access (`/api/info`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Charge {
    Charging,
    Discharging,
    Full,
    /// On external power but not charging, as when the charger is too weak.
    Plugged,
}

/// The battery's state from its `status`. "Not charging" means external
/// power, and the R36S's RK817 reports it, with its charger offline, while it
/// charges: then the current flowing in decides.
pub fn charge_state(status: Option<&str>, supply_online: bool, inflow: bool) -> Charge {
    match status {
        Some("Charging") => Charge::Charging,
        Some("Full") => Charge::Full,
        Some("Not charging") if inflow => Charge::Charging,
        Some("Not charging") => Charge::Plugged,
        _ if supply_online && inflow => Charge::Charging,
        _ if supply_online => Charge::Plugged,
        _ => Charge::Discharging,
    }
}

/// The battery's charge as Wi-Fi Access reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryLevel {
    pub percent: u8,
    /// On external power: charging, full or plugged in.
    pub charging: bool,
}

/// The battery the status bar shows, from `root` (`/sys/class/power_supply`):
/// the first `Battery` supply with a `capacity` that is not a device's own
/// (`scope` `Device`, as a controller's). None without one.
pub fn battery_level(root: &std::path::Path) -> Option<BatteryLevel> {
    let read = |path: std::path::PathBuf| std::fs::read_to_string(path).ok().map(|s| s.trim().to_string());
    let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).collect();
    dirs.sort();
    let mut battery = None;
    let mut supply_online = false;
    for dir in dirs {
        if read(dir.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        if read(dir.join("type")).as_deref() == Some("Battery") {
            if battery.is_none() && dir.join("capacity").exists() {
                battery = Some(dir);
            }
        } else if read(dir.join("online")).as_deref() == Some("1") {
            supply_online = true;
        }
    }
    let dir = battery?;
    let percent = read(dir.join("capacity"))?.parse::<u16>().ok()?.min(100) as u8;
    let current = ["current_avg", "current_now"].iter().find_map(|n| read(dir.join(n)).and_then(|v| v.parse::<i64>().ok()));
    let charge = charge_state(read(dir.join("status")).as_deref(), supply_online, is_inflow(current));
    Some(BatteryLevel { percent, charging: charge != Charge::Discharging })
}

#[cfg(test)]
mod charge_tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn supply(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        for (file, value) in files {
            fs::write(dir.join(file), format!("{value}\n")).unwrap();
        }
    }

    #[test]
    fn reads_the_battery_level() {
        let root = std::env::temp_dir().join(format!("gizlet-battery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert_eq!(battery_level(&root), None, "no battery");
        assert_eq!(battery_level(&root.join("missing")), None);
        // A controller's battery is not the handheld's.
        supply(&root, "a-pad", &[("type", "Battery"), ("scope", "Device"), ("capacity", "12")]);
        assert_eq!(battery_level(&root), None);
        // The RK817 while it charges: "Not charging", with current flowing in.
        supply(&root, "battery", &[("type", "Battery"), ("capacity", "82"), ("status", "Not charging"), ("current_now", "350000")]);
        assert_eq!(battery_level(&root), Some(BatteryLevel { percent: 82, charging: true }));
        supply(&root, "battery", &[("status", "Discharging"), ("current_now", "-420000"), ("capacity", "140")]);
        assert_eq!(battery_level(&root), Some(BatteryLevel { percent: 100, charging: false }));
        supply(&root, "usb", &[("type", "USB"), ("online", "1")]);
        supply(&root, "battery", &[("status", "Full"), ("current_now", "0")]);
        assert_eq!(battery_level(&root), Some(BatteryLevel { percent: 100, charging: true }));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reads_the_charge_state() {
        assert_eq!(charge_state(Some("Charging"), false, false), Charge::Charging);
        assert_eq!(charge_state(Some("Full"), true, false), Charge::Full);
        // The RK817 while it charges, and with a charger too weak to.
        assert_eq!(charge_state(Some("Not charging"), false, true), Charge::Charging);
        assert_eq!(charge_state(Some("Not charging"), false, false), Charge::Plugged);
        assert_eq!(charge_state(Some("Discharging"), true, true), Charge::Charging);
        assert_eq!(charge_state(Some("Discharging"), false, false), Charge::Discharging);
        // AXP717 reports a ~450 mA positive bias while Discharging with no online supply.
        assert_eq!(charge_state(Some("Discharging"), false, is_inflow(Some(450_000))), Charge::Discharging, "status wins without a supply");
        assert_eq!(charge_state(None, false, false), Charge::Discharging);

        assert!(!is_inflow(None));
        assert!(!is_inflow(Some(-100_000)));
        assert!(!is_inflow(Some(0)));
        assert!(!is_inflow(Some(INFLOW_DEADBAND_UA)));
        assert!(is_inflow(Some(INFLOW_DEADBAND_UA + 1)));
        assert_eq!(charge_state(Some("Not charging"), false, is_inflow(Some(35_000))), Charge::Plugged);
        assert_eq!(charge_state(Some("Not charging"), false, is_inflow(Some(120_000))), Charge::Charging);
    }
}
