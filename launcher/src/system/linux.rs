//! Linux devices through kernel interfaces, standard D-Bus (`zbus`),
//! Runtime 1's `libasound.so.2`, and fallback CLI tools: sysfs for the battery
//! and backlight, ALSA mixer / BlueALSA for volume, iwd for Wi-Fi, BlueZ for
//! Bluetooth, and systemd for ssh, network time and power.
//!
//! On Gizlet OS, Wi-Fi and ssh are switched and the time zone is set with
//! `gizlet-switch`, which keeps the choice on the data partition so it holds
//! again after a reboot.

use super::timezone::{valid_zone, AutoZone};
use super::util::{columns, on_path, run, run_for, strip_ansi};
use super::*;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const SWITCH: &str = "/usr/lib/gizlet/gizlet-switch";
const SWITCH_DIR: &str = "/data/device/settings/switches";
const SSH_PASSWORD_FILE: &str = "/data/device/settings/ssh/password";
const TIMEZONE_FILE: &str = "/data/device/settings/timezone";
const SSH_KEYS: &str = "/run/gizlet-ssh/authorized_keys";

/// Shared blocking system D-Bus connection (`zbus`) for zero-fork queries to
/// `org.freedesktop.systemd1`, `net.connman.iwd`, and `org.bluez`.
mod dbus {
    use super::*;
    use zbus::blocking::Connection;
    use zbus::zvariant::{Array, ObjectPath, OwnedObjectPath, OwnedValue};

    type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

    static CONN: OnceLock<Mutex<Option<Connection>>> = OnceLock::new();

    fn connect_system() -> Option<Connection> {
        zbus::blocking::connection::Builder::system()
            .and_then(|b| b.method_timeout(Duration::from_secs(5)).build())
            .ok()
    }

    fn with_conn<T>(f: impl Fn(&Connection) -> zbus::Result<T>) -> Option<T> {
        let lock = CONN.get_or_init(|| Mutex::new(None));
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = connect_system();
        }
        if let Some(conn) = guard.as_ref() {
            match f(conn) {
                Ok(val) => return Some(val),
                Err(zbus::Error::InputOutput(ref e))
                    if e.kind() != std::io::ErrorKind::TimedOut =>
                {
                    *guard = connect_system();
                    if let Some(conn) = guard.as_ref() {
                        return f(conn).ok();
                    }
                }
                Err(zbus::Error::Connection(_, _)) => {
                    *guard = connect_system();
                    if let Some(conn) = guard.as_ref() {
                        return f(conn).ok();
                    }
                }
                Err(_) => return None,
            }
        }
        None
    }

    /// Queries `org.freedesktop.systemd1` for whether `unit` (e.g. `"iwd"` or
    /// `"ssh.service"`) has `ActiveState == "active"`. Returns `None` if D-Bus
    /// is unreachable so the caller can fall back to `systemctl`.
    pub fn unit_active(unit: &str) -> Option<bool> {
        let unit_name = if unit.contains('.') { unit.to_string() } else { format!("{unit}.service") };
        with_conn(|conn| {
            let reply = match conn.call_method(
                Some("org.freedesktop.systemd1"),
                "/org/freedesktop/systemd1",
                Some("org.freedesktop.systemd1.Manager"),
                "GetUnit",
                &(unit_name.as_str(),),
            ) {
                Ok(m) => m,
                Err(zbus::Error::MethodError(name, _, _))
                    if name.as_str().ends_with("NoSuchUnit") =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e),
            };
            let path: OwnedObjectPath = reply.body().deserialize()?;
            let prop = conn.call_method(
                Some("org.freedesktop.systemd1"),
                &path,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.freedesktop.systemd1.Unit", "ActiveState"),
            )?;
            let val: OwnedValue = prop.body().deserialize()?;
            Ok(<&str>::try_from(&val).ok() == Some("active"))
        })
    }

    fn managed_objects(bus: &str) -> Option<ManagedObjects> {
        with_conn(|conn| {
            let reply = conn.call_method(
                Some(bus),
                "/",
                Some("org.freedesktop.DBus.ObjectManager"),
                "GetManagedObjects",
                &(),
            )?;
            reply.body().deserialize::<ManagedObjects>()
        })
    }

    /// Finds the best active iwd station `(station_path, iface_name, connected_network_path)`
    /// in a single `GetManagedObjects` call, using `select_station` to prefer a connected
    /// station when multiple wireless interfaces exist.
    /// Returns `None` if D-Bus is unreachable, `Some(None)` if iwd has no stations yet.
    pub fn iwd_active_station() -> Option<Option<(String, String, Option<String>)>> {
        let objects = managed_objects(IWD_BUS)?;
        let mut stations = Vec::new();
        for (path, ifaces) in &objects {
            let Some(dev) = ifaces.get("net.connman.iwd.Device") else { continue };
            let Some(st) = ifaces.get("net.connman.iwd.Station") else { continue };
            let Some(iface) = dev.get("Name").and_then(|v| <&str>::try_from(v).ok()) else { continue };
            let Some(state) = st.get("State").and_then(|v| <&str>::try_from(v).ok()) else { continue };
            stations.push((path.as_str().to_string(), iface.to_string(), state.to_string()));
        }
        let Some((station_path, iface)) = select_station(&stations) else {
            return Some(None);
        };
        let connected = objects
            .iter()
            .find(|(p, _)| p.as_str() == station_path)
            .and_then(|(_, ifaces)| ifaces.get("net.connman.iwd.Station"))
            .and_then(|st| st.get("ConnectedNetwork"))
            .and_then(|v| <&ObjectPath<'_>>::try_from(v).ok())
            .map(|p| p.as_str().to_string());
        Some(Some((station_path, iface, connected)))
    }

    /// Finds the iwd station path for `iface` and its connected network path (if any)
    /// in a single `GetManagedObjects` call.
    pub fn iwd_station_info(iface: &str) -> Option<(String, Option<String>)> {
        let objects = managed_objects(IWD_BUS)?;
        for (path, ifaces) in &objects {
            let Some(dev) = ifaces.get("net.connman.iwd.Device") else { continue };
            let Some(st) = ifaces.get("net.connman.iwd.Station") else { continue };
            let name = dev.get("Name").and_then(|v| <&str>::try_from(v).ok());
            if name != Some(iface) {
                continue;
            }
            let connected = st
                .get("ConnectedNetwork")
                .and_then(|v| <&ObjectPath<'_>>::try_from(v).ok())
                .map(|p| p.as_str().to_string());
            return Some((path.as_str().to_string(), connected));
        }
        None
    }

    /// Calls `net.connman.iwd.Station.GetOrderedNetworks` over D-Bus; returns
    /// `(network_object_path, rssi_dbm)` pairs.
    pub fn iwd_ordered_networks(station: &str) -> Option<Vec<(String, i32)>> {
        with_conn(|conn| {
            let reply = conn.call_method(
                Some(IWD_BUS),
                station,
                Some("net.connman.iwd.Station"),
                "GetOrderedNetworks",
                &(),
            )?;
            let list: Vec<(OwnedObjectPath, i16)> = reply.body().deserialize()?;
            Ok(list
                .into_iter()
                .map(|(p, rssi)| (p.as_str().to_string(), i32::from(rssi) / 100))
                .collect())
        })
    }

    /// Reads all BlueZ devices in one `GetManagedObjects` D-Bus call (0 `bluetoothctl` forks).
    pub fn bluez_devices(paired_only: bool) -> Option<Vec<BtDevice>> {
        let objects = managed_objects("org.bluez")?;
        let mut out = Vec::new();
        for ifaces in objects.values() {
            let Some(props) = ifaces.get("org.bluez.Device1") else { continue };
            let Some(address) = props.get("Address").and_then(|v| <&str>::try_from(v).ok()) else {
                continue;
            };
            let paired = props.get("Paired").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
            if paired_only && !paired {
                continue;
            }
            let trusted = props.get("Trusted").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
            let connected = props.get("Connected").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
            let name = props.get("Name").and_then(|v| <&str>::try_from(v).ok());
            let alias = props.get("Alias").and_then(|v| <&str>::try_from(v).ok());
            let icon = props.get("Icon").and_then(|v| <&str>::try_from(v).ok());
            let uuids: Vec<String> = props
                .get("UUIDs")
                .and_then(|v| <&Array<'_>>::try_from(v).ok())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| <&str>::try_from(item).ok().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            out.push(gizlet_launcher::bluetooth::from_dbus_properties(
                address, name, alias, icon, paired, trusted, connected, &uuids,
            ));
        }
        Some(out)
    }
}

pub fn devices() -> Devices {
    Devices {
        battery: Box::new(SysfsBattery),
        backlight: SysfsBacklight::detect().map(|b| Box::new(b) as Box<dyn Level>),
        volume: AudioVolume::detect().map(|v| Box::new(v) as Box<dyn Level>),
        wifi: Iwd::detect().map(|w| Box::new(w) as Box<dyn Wifi>),
        bluetooth: Bluez::detect().map(|b| Box::new(b) as Box<dyn Bluetooth>),
        ssh: Sshd::detect().map(|s| Box::new(s) as Box<dyn Ssh>),
        clock: GizletClock::detect().map(|c| Box::new(c) as Box<dyn Clock>),
        host: GizletHost::detect().map(|h| Box::new(h) as Box<dyn Host>),
        power: LinuxPower::detect().map(|p| Box::new(p) as Box<dyn Power>),
        simulated: false,
        load: LoadMeter::default(),
    }
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn class_dirs(class: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(Path::new("/sys/class").join(class))
        .map(|it| it.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn active(unit: &str) -> bool {
    if let Some(is_active) = dbus::unit_active(unit) {
        return is_active;
    }
    run("systemctl", &["is-active", "--quiet", unit]).is_ok()
}

fn switch(name: &str, on: bool) -> Result<(), String> {
    run_for(Duration::from_secs(30), SWITCH, &[name, if on { "on" } else { "off" }]).map(|_| ())
}

/// Detected on every read in a single `/sys/class/power_supply` pass: a battery
/// driver may bind after the launcher starts.
struct SysfsBattery;

impl BatterySource for SysfsBattery {
    fn read(&mut self) -> Result<Battery, Missing> {
        let mut battery_dir: Option<PathBuf> = None;
        let mut supply_online = false;
        for d in class_dirs("power_supply") {
            if read_trim(&d.join("scope")).as_deref() == Some("Device") {
                continue;
            }
            let kind = read_trim(&d.join("type"));
            if kind.as_deref() == Some("Battery") {
                if battery_dir.is_none() && d.join("capacity").exists() {
                    battery_dir = Some(d);
                }
            } else if read_trim(&d.join("online")).as_deref() == Some("1") {
                supply_online = true;
            }
        }
        let dir = battery_dir.ok_or(Missing::NoHardware)?;
        let percent = read_trim(&dir.join("capacity"))
            .and_then(|c| c.parse::<u16>().ok())
            .ok_or_else(|| Missing::Error("capacity unreadable".into()))?
            .min(100) as u8;
        let num = |name: &str| read_trim(&dir.join(name)).and_then(|v| v.parse::<i64>().ok());
        let first = |names: &[&str]| names.iter().find_map(|n| num(n));
        // Read current once and reuse for both inflow detection and gauge estimation.
        let current = first(&["current_avg", "current_now"]);
        let inflow = current.is_some_and(|c| c > 0);
        let charge = charge_state(read_trim(&dir.join("status")).as_deref(), supply_online, inflow);
        let gauge = Gauge {
            current,
            volts: first(&["voltage_avg", "voltage_now"]),
            power: first(&["power_avg", "power_now"]),
            charge: num("charge_now"),
            time_to_empty: first(&["time_to_empty_avg", "time_to_empty_now"]),
        };
        let minutes_left = if charge == Charge::Discharging { gauge.minutes_left() } else { None };
        Ok(Battery { percent, charge, power_mw: gauge.power_mw(), minutes_left })
    }
}

/// A battery gauge's readings in sysfs units: µA, µV, µW, µAh and seconds.
/// The sign of the current and power differs between drivers.
#[derive(Default)]
struct Gauge {
    current: Option<i64>,
    volts: Option<i64>,
    power: Option<i64>,
    charge: Option<i64>,
    time_to_empty: Option<i64>,
}

impl Gauge {
    /// Less current is the gauge's noise, or the charger carrying the load:
    /// the R36S's RK817 reads 0–40 mA then, and 70–100 mA on battery
    /// running the launcher.
    const MIN_CURRENT_UA: i64 = 50_000;
    /// That current at a cell's 3 V, for gauges that report power.
    const MIN_POWER_UW: i64 = 150_000;

    fn current(&self) -> Option<i64> {
        self.current.map(i64::abs).filter(|c| *c >= Gauge::MIN_CURRENT_UA)
    }

    fn power_mw(&self) -> Option<u32> {
        let uw = self.power.map(i64::abs).filter(|p| *p >= Gauge::MIN_POWER_UW).or_else(|| Some(self.current()? * self.volts? / 1_000_000))?;
        Some((uw / 1000).clamp(0, u32::MAX as i64) as u32)
    }

    /// The driver's own estimate, or the charge left at the present current.
    fn minutes_left(&self) -> Option<u32> {
        let minutes = self.time_to_empty.filter(|s| *s > 0).map(|s| s / 60).or_else(|| Some(self.charge? * 60 / self.current()?))?;
        Some(minutes.clamp(0, u32::MAX as i64) as u32)
    }
}

struct SysfsBacklight {
    path: PathBuf,
    file: Option<File>,
    max: u32,
}

impl SysfsBacklight {
    fn detect() -> Result<SysfsBacklight, Missing> {
        let dir = class_dirs("backlight").into_iter().next().ok_or(Missing::NoHardware)?;
        let max = read_trim(&dir.join("max_brightness"))
            .and_then(|m| m.parse().ok())
            .filter(|m| *m > 0)
            .ok_or_else(|| Missing::Error("max_brightness unreadable".into()))?;
        let path = dir.join("brightness");
        let file = OpenOptions::new().read(true).write(true).open(&path).ok();
        Ok(SysfsBacklight { path, file, max })
    }

    fn ensure_file(&mut self) -> Option<&mut File> {
        if self.file.is_none() {
            self.file = OpenOptions::new().read(true).write(true).open(&self.path).ok();
        }
        self.file.as_mut()
    }
}

impl Level for SysfsBacklight {
    fn get(&mut self) -> Option<f32> {
        if let Some(file) = self.ensure_file() {
            let mut buf = [0u8; 32];
            if file.seek(SeekFrom::Start(0)).is_ok() {
                if let Ok(n) = file.read(&mut buf) {
                    if let Ok(s) = std::str::from_utf8(&buf[..n]) {
                        if let Ok(v) = s.trim().parse::<u32>() {
                            return Some(v as f32 / self.max as f32);
                        }
                    }
                }
            }
            self.file = None;
        }
        let v: u32 = read_trim(&self.path)?.parse().ok()?;
        Some(v as f32 / self.max as f32)
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        // Never fully dark: a black screen looks like a dead device.
        let raw = ((value * self.max as f32).round() as u32).clamp((self.max / 20).max(1), self.max);
        let text = raw.to_string();
        if let Some(file) = self.ensure_file() {
            if file.seek(SeekFrom::Start(0)).is_ok() && file.write_all(text.as_bytes()).is_ok() {
                return Ok(());
            }
            self.file = None;
        }
        fs::write(&self.path, text).map_err(|e| format!("backlight: {e}"))
    }
}

pub(super) struct Amixer {
    card: String,
    control: String,
    /// The decibels the volume runs along, from the control's range; without
    /// one, it is set by percentage.
    curve: Option<Curve>,
}

/// Equal steps in decibels sound equally large: 0 is silent, and above it the
/// level runs evenly from `top - span` to `top`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Curve {
    top: f32,
    span: f32,
}

impl Curve {
    /// Full volume stays this far below the control's maximum: the R36S's
    /// speaker distorts at its 0 dB.
    const HEADROOM_DB: f32 = 10.0;
    /// The widest range used. The R36S's `Master` spans 95 dB, half of it
    /// too quiet to hear.
    const SPAN_DB: f32 = 40.0;
    /// A narrower usable range is set by percentage instead.
    const MIN_SPAN_DB: f32 = 12.0;

    /// The curve for a control from `min` to `max` dB.
    fn new(min: f32, max: f32) -> Option<Curve> {
        let top = max - Curve::HEADROOM_DB;
        let span = Curve::SPAN_DB.min(top - min);
        (span >= Curve::MIN_SPAN_DB).then_some(Curve { top, span })
    }

    /// The decibels for a 0–1 level, or None for silence at 0.
    fn db(self, value: f32) -> Option<f32> {
        (value > 0.0).then(|| self.top - self.span * (1.0 - value.min(1.0)))
    }

    /// The 0–1 level for decibels; louder than the top reads as 1.
    fn level(self, db: f32) -> f32 {
        (1.0 - (self.top - db) / self.span).clamp(0.0, 1.0)
    }
}

impl Amixer {
    const PREFERRED: [&'static str; 6] = ["Master", "Playback", "PCM", "Speaker", "Headphone", "DAC"];

    pub(super) fn detect() -> Result<Amixer, Missing> {
        let cards = read_trim(Path::new("/proc/asound/cards")).unwrap_or_default();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(Missing::NoHardware);
        }
        if !on_path("amixer") {
            return Err(Missing::NoService("alsa-utils"));
        }
        let card = cards
            .lines()
            .find_map(|line| {
                let first = line.split_whitespace().next()?;
                first.bytes().all(|b| b.is_ascii_digit()).then(|| first.to_string())
            })
            .unwrap_or_else(|| "0".to_string());
        // Always address the hardware card explicitly so `/run/gizlet-asound.conf`
        // setting `ctl.!default "bluealsa"` never redirects hardware mixer calls.
        let list = run("amixer", &["-c", &card, "scontrols"]).map_err(Missing::Error)?;
        let names: Vec<String> = list.lines().filter_map(|l| l.split('\'').nth(1).map(String::from)).collect();
        let control = Self::PREFERRED
            .iter()
            .find_map(|p| names.iter().find(|n| n.as_str() == *p))
            .or_else(|| names.first())
            .cloned()
            .ok_or(Missing::NoHardware)?;
        let curve = [format!("name={control} Playback Volume"), format!("name={control} Volume")]
            .iter()
            .find_map(|id| run("amixer", &["-c", &card, "cget", id]).ok().and_then(|out| db_range(&out)))
            .and_then(|(min, max)| Curve::new(min, max));
        Ok(Amixer { card, control, curve })
    }
}

/// The first `[NUMBER<suffix>` in amixer's output, such as `[70%]` or `[-28.69dB]`.
fn bracket(out: &str, suffix: &str) -> Option<f32> {
    out.split('[').find_map(|p| p.split_once(suffix).map(|(n, _)| n)).and_then(|n| n.parse().ok())
}

/// A control's decibel range from `amixer cget`: its `dBminmax`, `dBlinear`
/// or `dBscale` line, the last with the raw range from the type line.
fn db_range(out: &str) -> Option<(f32, f32)> {
    let field = |line: &str, key: &str| -> Option<f32> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.split(|c| c == ',' || c == ' ').next()?.trim_end_matches("dB").parse().ok()
    };
    let db = out.lines().find(|l| l.contains("| dB"))?;
    let min = field(db, "-min=")?;
    if db.contains("dBscale-") {
        let raw = out.lines().find(|l| l.contains("type=INTEGER"))?;
        let steps = field(raw, ",max=")? - field(raw, ",min=")?;
        return Some((min, min + field(db, ",step=")? * steps));
    }
    Some((min, field(db, ",max=")?))
}

impl Level for Amixer {
    fn get(&mut self) -> Option<f32> {
        let out = run("amixer", &["-c", &self.card, "sget", &self.control]).ok()?;
        let pct = bracket(&out, "%]")?;
        match (self.curve, bracket(&out, "dB]")) {
            (Some(_), Some(_)) if pct == 0.0 => Some(0.0),
            (Some(curve), Some(db)) => Some(curve.level(db)),
            _ => Some(pct / 100.0),
        }
    }
    fn set(&mut self, value: f32) -> Result<(), String> {
        let level = match self.curve {
            _ if value <= 0.0 => "0%".into(),
            Some(curve) => format!("{:.2}dB", curve.db(value).unwrap_or(curve.top)),
            None => format!("{}%", (value * 100.0).round() as u32),
        };
        run("amixer", &["-q", "-c", &self.card, "--", "sset", &self.control, &level]).map(|_| ())
    }
}

/// Direct in-process ALSA hardware mixer via Runtime 1's `libasound.so.2`,
/// avoiding 60–80 ms `amixer` forks for both Settings sliders and hardware volume keys.
struct AlsaMixer {
    lib: *mut libc::c_void,
    mixer: *mut libc::c_void,
    elem: *mut libc::c_void,
    raw_min: libc::c_long,
    raw_max: libc::c_long,
    curve: Option<Curve>,
    fn_close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    fn_handle_events: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    fn_get_vol: unsafe extern "C" fn(*mut libc::c_void, libc::c_int, *mut libc::c_long) -> libc::c_int,
    fn_set_vol_all: unsafe extern "C" fn(*mut libc::c_void, libc::c_long) -> libc::c_int,
    fn_get_db: unsafe extern "C" fn(*mut libc::c_void, libc::c_int, *mut libc::c_long) -> libc::c_int,
    fn_set_db_all: unsafe extern "C" fn(*mut libc::c_void, libc::c_long, libc::c_int) -> libc::c_int,
}

unsafe impl Send for AlsaMixer {}

impl Drop for AlsaMixer {
    fn drop(&mut self) {
        unsafe {
            if !self.mixer.is_null() {
                (self.fn_close)(self.mixer);
            }
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

impl AlsaMixer {
    unsafe fn sym<T>(lib: *mut libc::c_void, name: &str) -> Option<T> {
        let cname = CString::new(name).ok()?;
        let ptr = libc::dlsym(lib, cname.as_ptr());
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&ptr))
        }
    }

    fn detect(card: &str) -> Option<AlsaMixer> {
        unsafe {
            let lib_name = CString::new("libasound.so.2").ok()?;
            let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let open_res = (|| -> Option<AlsaMixer> {
                type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, libc::c_int) -> libc::c_int;
                type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                type AttachFn = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_char) -> libc::c_int;
                type RegFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, *mut *mut libc::c_void) -> libc::c_int;
                type LoadFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                type FirstFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
                type NextFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
                type NameFn = unsafe extern "C" fn(*mut libc::c_void) -> *const libc::c_char;
                type HasVolFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                type RangeFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_long, *mut libc::c_long) -> libc::c_int;

                let fn_open: OpenFn = Self::sym(lib, "snd_mixer_open")?;
                let fn_close: CloseFn = Self::sym(lib, "snd_mixer_close")?;
                let fn_attach: AttachFn = Self::sym(lib, "snd_mixer_attach")?;
                let fn_reg: RegFn = Self::sym(lib, "snd_mixer_selem_register")?;
                let fn_load: LoadFn = Self::sym(lib, "snd_mixer_load")?;
                let fn_handle_events: CloseFn = Self::sym(lib, "snd_mixer_handle_events")?;
                let fn_first: FirstFn = Self::sym(lib, "snd_mixer_first_elem")?;
                let fn_next: NextFn = Self::sym(lib, "snd_mixer_elem_next")?;
                let fn_name: NameFn = Self::sym(lib, "snd_mixer_selem_get_name")?;
                let fn_has_vol: HasVolFn = Self::sym(lib, "snd_mixer_selem_has_playback_volume")?;
                let fn_vol_range: RangeFn = Self::sym(lib, "snd_mixer_selem_get_playback_volume_range")?;
                let fn_db_range: RangeFn = Self::sym(lib, "snd_mixer_selem_get_playback_dB_range")?;
                let fn_get_vol = Self::sym(lib, "snd_mixer_selem_get_playback_volume")?;
                let fn_set_vol_all = Self::sym(lib, "snd_mixer_selem_set_playback_volume_all")?;
                let fn_get_db = Self::sym(lib, "snd_mixer_selem_get_playback_dB")?;
                let fn_set_db_all = Self::sym(lib, "snd_mixer_selem_set_playback_dB_all")?;

                let mut mixer: *mut libc::c_void = std::ptr::null_mut();
                if fn_open(&mut mixer, 0) < 0 || mixer.is_null() {
                    return None;
                }
                let dev = CString::new(format!("hw:{card}")).ok()?;
                if fn_attach(mixer, dev.as_ptr()) < 0
                    || fn_reg(mixer, std::ptr::null_mut(), std::ptr::null_mut()) < 0
                    || fn_load(mixer) < 0
                {
                    fn_close(mixer);
                    return None;
                }
                let mut candidates: Vec<(String, *mut libc::c_void)> = Vec::new();
                let mut cur = fn_first(mixer);
                while !cur.is_null() {
                    if fn_has_vol(cur) != 0 {
                        let ptr = fn_name(cur);
                        if !ptr.is_null() {
                            if let Ok(name) = CStr::from_ptr(ptr).to_str() {
                                candidates.push((name.to_string(), cur));
                            }
                        }
                    }
                    cur = fn_next(cur);
                }
                let elem = Amixer::PREFERRED
                    .iter()
                    .find_map(|p| candidates.iter().find(|(n, _)| n.as_str() == *p).map(|(_, e)| *e))
                    .or_else(|| candidates.first().map(|(_, e)| *e));
                let Some(elem) = elem else {
                    fn_close(mixer);
                    return None;
                };
                let (mut raw_min, mut raw_max) = (0 as libc::c_long, 0 as libc::c_long);
                if fn_vol_range(elem, &mut raw_min, &mut raw_max) < 0 || raw_max <= raw_min {
                    fn_close(mixer);
                    return None;
                }
                let (mut db_min, mut db_max) = (0 as libc::c_long, 0 as libc::c_long);
                let curve = if fn_db_range(elem, &mut db_min, &mut db_max) == 0 {
                    Curve::new(db_min as f32 / 100.0, db_max as f32 / 100.0)
                } else {
                    None
                };
                Some(AlsaMixer {
                    lib,
                    mixer,
                    elem,
                    raw_min,
                    raw_max,
                    curve,
                    fn_close,
                    fn_handle_events,
                    fn_get_vol,
                    fn_set_vol_all,
                    fn_get_db,
                    fn_set_db_all,
                })
            })();
            if open_res.is_none() {
                libc::dlclose(lib);
            }
            open_res
        }
    }
}

impl Level for AlsaMixer {
    fn get(&mut self) -> Option<f32> {
        unsafe {
            let _ = (self.fn_handle_events)(self.mixer);
            let mut raw: libc::c_long = 0;
            if (self.fn_get_vol)(self.elem, 0, &mut raw) < 0 {
                return None;
            }
            if raw <= self.raw_min {
                return Some(0.0);
            }
            if let Some(curve) = self.curve {
                let mut centi_db: libc::c_long = 0;
                if (self.fn_get_db)(self.elem, 0, &mut centi_db) == 0 {
                    return Some(curve.level(centi_db as f32 / 100.0));
                }
            }
            Some(((raw - self.raw_min) as f32 / (self.raw_max - self.raw_min) as f32).clamp(0.0, 1.0))
        }
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        unsafe {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.0 {
                let rc = (self.fn_set_vol_all)(self.elem, self.raw_min);
                return if rc == 0 { Ok(()) } else { Err(format!("alsa volume mute failed ({rc})")) };
            }
            if let Some(curve) = self.curve {
                let db = curve.db(v).unwrap_or(curve.top);
                let centi_db = (db * 100.0).round() as libc::c_long;
                let rc = (self.fn_set_db_all)(self.elem, centi_db, 0);
                if rc == 0 {
                    return Ok(());
                }
            }
            let raw = self.raw_min + (((self.raw_max - self.raw_min) as f32) * v).round() as libc::c_long;
            let rc = (self.fn_set_vol_all)(self.elem, raw.clamp(self.raw_min, self.raw_max));
            if rc == 0 { Ok(()) } else { Err(format!("alsa volume set failed ({rc})")) }
        }
    }
}

enum HardwareMixer {
    Direct(AlsaMixer),
    Cli(Amixer),
}

impl HardwareMixer {
    fn detect() -> Result<HardwareMixer, Missing> {
        let cards = read_trim(Path::new("/proc/asound/cards")).unwrap_or_default();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(Missing::NoHardware);
        }
        let card = cards
            .lines()
            .find_map(|line| {
                let first = line.split_whitespace().next()?;
                first.bytes().all(|b| b.is_ascii_digit()).then(|| first.to_string())
            })
            .unwrap_or_else(|| "0".to_string());
        if let Some(direct) = AlsaMixer::detect(&card) {
            return Ok(HardwareMixer::Direct(direct));
        }
        Amixer::detect().map(HardwareMixer::Cli)
    }
}

impl Level for HardwareMixer {
    fn get(&mut self) -> Option<f32> {
        match self {
            HardwareMixer::Direct(m) => m.get(),
            HardwareMixer::Cli(m) => m.get(),
        }
    }
    fn set(&mut self, value: f32) -> Result<(), String> {
        match self {
            HardwareMixer::Direct(m) => m.set(value),
            HardwareMixer::Cli(m) => m.set(value),
        }
    }
}

/// Output volume that follows the active audio target: BlueALSA A2DP volume
/// while `/run/gizlet-asound.conf` routes sound to a connected Bluetooth
/// speaker, otherwise the onboard ALSA hardware mixer.
pub(super) struct AudioVolume {
    hardware: Option<HardwareMixer>,
}

impl AudioVolume {
    pub(super) fn detect() -> Result<AudioVolume, Missing> {
        match HardwareMixer::detect() {
            Ok(hw) => Ok(AudioVolume { hardware: Some(hw) }),
            Err(missing) => {
                if gizlet_launcher::bluetooth::active_routed_pcm().is_some() {
                    Ok(AudioVolume { hardware: None })
                } else {
                    Err(missing)
                }
            }
        }
    }
}

impl Level for AudioVolume {
    fn get(&mut self) -> Option<f32> {
        if let Some(pcm) = gizlet_launcher::bluetooth::active_routed_pcm() {
            if let Ok(out) = run_for(Duration::from_secs(3), gizlet_launcher::bluetooth::BLUEALSA_CLI, &["volume", &pcm.path]) {
                if let Some(level) = gizlet_launcher::bluetooth::parse_bluealsa_volume(&out) {
                    return Some(level);
                }
            }
        }
        self.hardware.as_mut()?.get()
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        if let Some(pcm) = gizlet_launcher::bluetooth::active_routed_pcm() {
            let cli = gizlet_launcher::bluetooth::BLUEALSA_CLI;
            if value <= 0.0 {
                let _ = run_for(Duration::from_secs(3), cli, &["volume", &pcm.path, "0"]);
                return run_for(Duration::from_secs(3), cli, &["mute", &pcm.path, "on"]).map(|_| ());
            }
            let _ = run_for(Duration::from_secs(3), cli, &["mute", &pcm.path, "off"]);
            let level = gizlet_launcher::bluetooth::format_bluealsa_volume(value).to_string();
            return run_for(Duration::from_secs(3), cli, &["volume", &pcm.path, &level]).map(|_| ());
        }
        match self.hardware.as_mut() {
            Some(hw) => hw.set(value),
            None => Err("no audio device".into()),
        }
    }
}

/// Wi-Fi through iwd: its D-Bus objects, read with busctl, for exact network
/// names, and its command-line client for the rest.
struct Iwd {
    switchable: bool,
}

impl Iwd {
    fn detect() -> Result<Iwd, Missing> {
        if !on_path("iwctl") {
            return Err(if on_path("nmcli") { Missing::ManagedBySystem } else { Missing::NoService("iwd") });
        }
        Ok(Iwd { switchable: Path::new(SWITCH).exists() })
    }

    fn sysfs_iface() -> Option<String> {
        class_dirs("net")
            .into_iter()
            .find(|d| d.join("wireless").exists() || d.join("phy80211").exists())
            .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
    }

    fn running() -> bool {
        !on_path("systemctl") || active("iwd")
    }

    /// iwctl waits forever for an iwd that is not running, so callers check first.
    fn iwctl(args: &[&str], limit: u64) -> Result<String, String> {
        run_for(Duration::from_secs(limit), "iwctl", args).map(|s| strip_ansi(&s))
    }

    fn station() -> Result<String, String> {
        if !Self::running() {
            return Err("Wi-Fi is off".into());
        }
        match dbus::iwd_active_station() {
            Some(Some((_, iface, _))) => return Ok(iface),
            Some(None) => {}
            None => {
                if let Some((_, iface)) = Self::dbus_active_station() {
                    return Ok(iface);
                }
            }
        }
        Self::sysfs_iface().ok_or_else(|| "no Wi-Fi adapter".into())
    }

    /// Best active iwd station as `(object path, interface name)`, preferring a
    /// connected station when multiple wireless interfaces exist.
    fn dbus_active_station() -> Option<(String, String)> {
        let tree = busctl(&["--list", "tree", IWD_BUS]).ok()?;
        let stations: Vec<(String, String, String)> = dbus_device_paths(&tree)
            .into_iter()
            .filter_map(|path| {
                let state = busctl(&["get-property", IWD_BUS, path, "net.connman.iwd.Station", "State"]).ok()?;
                let state = busctl_values(&state).get(1)?.clone();
                let name = busctl(&["get-property", IWD_BUS, path, "net.connman.iwd.Device", "Name"]).ok()?;
                let iface = busctl_values(&name).get(1)?.clone();
                Some((path.to_string(), iface, state))
            })
            .collect();
        select_station(&stations)
    }

    /// iwd's station object for `iface`, such as `/net/connman/iwd/0/4`.
    fn dbus_station(iface: &str) -> Option<String> {
        let tree = busctl(&["--list", "tree", IWD_BUS]).ok()?;
        dbus_device_paths(&tree).into_iter().find_map(|path| {
            let name = busctl(&["get-property", IWD_BUS, path, "net.connman.iwd.Device", "Name"]).ok()?;
            (busctl_values(&name).get(1).map(String::as_str) == Some(iface)).then(|| path.to_string())
        })
    }

    /// The networks iwd sees from `station`, strongest first: (object path, signal in dBm).
    fn dbus_networks(station: &str) -> Option<Vec<(String, i32)>> {
        let out = busctl(&["call", IWD_BUS, station, "net.connman.iwd.Station", "GetOrderedNetworks"]).ok()?;
        // a(on) COUNT "PATH" SIGNAL ...; the signal is in hundredths of a dBm.
        let values = busctl_values(&out);
        Some(values.get(2..)?.chunks(2).filter_map(|c| Some((c.first()?.clone(), c.get(1)?.parse::<i32>().ok()? / 100))).collect())
    }

    fn dbus_connected(station: &str) -> Option<String> {
        let out = busctl(&["get-property", IWD_BUS, station, "net.connman.iwd.Station", "ConnectedNetwork"]).ok()?;
        busctl_values(&out).get(1).cloned()
    }

    /// The saved networks, from iwd's own files: their names are exact,
    /// where iwctl's table loses repeated spaces. iwctl is the fallback.
    fn known() -> Vec<String> {
        if let Ok(dir) = fs::read_dir(IWD_NETWORKS) {
            return dir.flatten().filter_map(|e| known_name(&e.file_name().to_string_lossy())).collect();
        }
        Self::iwctl(&["known-networks", "list"], 10)
            .map(|out| table_rows(&out).into_iter().filter_map(|(_, row)| columns(&row).into_iter().next()).collect())
            .unwrap_or_default()
    }
}

const IWD_NETWORKS: &str = "/var/lib/iwd";
const IWD_BUS: &str = "net.connman.iwd";

fn busctl(args: &[&str]) -> Result<String, String> {
    run_for(Duration::from_secs(5), "busctl", args)
}

/// The values busctl prints, such as `s "wlan0"` or `a(on) 1 "/x" -5100`:
/// words, and double-quoted strings with C escapes undone.
fn busctl_values(out: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut chars = out.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '"' {
            chars.next();
            let mut v = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => v.extend(chars.next()),
                    c => v.push(c),
                }
            }
            values.push(v);
        } else {
            let mut v = String::new();
            while let Some(&c) = chars.peek().filter(|c| !c.is_whitespace()) {
                v.push(c);
                chars.next();
            }
            values.push(v);
        }
    }
    values
}

/// Device object paths in `busctl --list tree net.connman.iwd` (`/net/connman/iwd/<phy>/<dev>`).
fn dbus_device_paths(tree: &str) -> Vec<&str> {
    tree.lines()
        .map(str::trim)
        .filter(|p| {
            let Some(rest) = p.strip_prefix("/net/connman/iwd/") else { return false };
            let mut parts = rest.split('/');
            matches!(
                (parts.next(), parts.next(), parts.next()),
                (Some(phy), Some(dev), None)
                    if !phy.is_empty()
                        && phy.bytes().all(|b| b.is_ascii_digit())
                        && !dev.is_empty()
                        && dev.bytes().all(|b| b.is_ascii_digit())
            )
        })
        .collect()
}

/// Choose the preferred iwd station from `(object_path, iface_name, state)` tuples:
/// connected first, then connecting/roaming, then alphabetically by interface name.
fn select_station(stations: &[(String, String, String)]) -> Option<(String, String)> {
    let rank = |state: &str| match state {
        "connected" => 0u8,
        "connecting" | "roaming" => 1u8,
        _ => 2u8,
    };
    stations
        .iter()
        .filter(|(_, iface, _)| !iface.is_empty())
        .min_by(|(_, iface_a, state_a), (_, iface_b, state_b)| {
            rank(state_a).cmp(&rank(state_b)).then_with(|| iface_a.cmp(iface_b))
        })
        .map(|(path, iface, _)| (path.clone(), iface.clone()))
}

/// A network object `/net/connman/iwd/0/4/HEX_TYPE`: its SSID, exactly, from
/// the hex bytes, and whether it is secured.
fn network_object(path: &str) -> Option<(String, bool)> {
    let (hex, kind) = path.rsplit('/').next()?.rsplit_once('_')?;
    (hex.len() % 2 == 0 && !hex.is_empty()).then_some(())?;
    let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect();
    Some((String::from_utf8(bytes?).ok()?, kind != "open"))
}

fn signal_percent(dbm: i32) -> u8 {
    ((dbm + 100) * 2).clamp(0, 100) as u8
}

/// The SSID of an iwd network file: `NAME.psk`, or `=HEX.psk` for a name
/// with other characters than letters, digits, space, `-` and `_`.
fn known_name(file: &str) -> Option<String> {
    let (stem, kind) = file.rsplit_once('.')?;
    if !matches!(kind, "psk" | "open" | "8021x") || stem.is_empty() {
        return None;
    }
    let Some(hex) = stem.strip_prefix('=') else { return Some(stem.to_string()) };
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| hex.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()))
        .collect();
    bytes.and_then(|b| String::from_utf8(b).ok())
}

/// Rows below the last dashed separator of an iwctl table, for when iwd's
/// D-Bus objects cannot be read. The first column starts where the header's
/// first title does: what comes before it is the connected marker, and the
/// rest is the row as printed, so a name may start with `>` or a space. The
/// table pads names, so trailing spaces in one cannot be told apart.
fn table_rows(out: &str) -> Vec<(bool, String)> {
    let lines: Vec<&str> = out.lines().collect();
    let separator = |l: &&str| l.trim_start().starts_with("----");
    let start = lines.iter().rposition(separator).map_or(0, |i| i + 1);
    let column = lines[..start.saturating_sub(1)]
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty() && !separator(l))
        .and_then(|h| h.chars().position(|c| !c.is_whitespace()));
    lines[start..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match column {
            Some(c) if l.chars().count() > c => {
                let marker: String = l.chars().take(c).collect();
                (marker.contains('>'), l.chars().skip(c).collect::<String>().trim_end().to_string())
            }
            _ => {
                let t = l.trim_start();
                (t.starts_with('>'), t.trim_start_matches('>').trim().to_string())
            }
        })
        .collect()
}

/// A `get-networks` row: name, security and signal. Security and signal are
/// single words, so they are taken from the right and the name keeps every
/// space inside it.
fn network_row(row: &str) -> Option<(String, String, String)> {
    let (rest, signal) = row.trim_end().rsplit_once(char::is_whitespace)?;
    let (ssid, security) = rest.trim_end().rsplit_once(char::is_whitespace)?;
    let ssid = ssid.trim_end();
    (!ssid.trim().is_empty()).then(|| (ssid.to_string(), security.to_string(), signal.to_string()))
}

impl Wifi for Iwd {
    fn state(&mut self) -> Result<WifiState, String> {
        let on = Self::running();
        if !on {
            return Ok(WifiState { on, adapter: Self::sysfs_iface().is_some(), link: WifiLink::default() });
        }
        match dbus::iwd_active_station() {
            Some(Some((station, _, connected))) => {
                let mut state = WifiState { on: true, adapter: true, link: WifiLink::default() };
                if let Some(path) = connected {
                    state.link.ssid = network_object(&path).map(|(ssid, _)| ssid);
                    let networks = dbus::iwd_ordered_networks(&station)
                        .or_else(|| Self::dbus_networks(&station))
                        .unwrap_or_default();
                    state.link.signal = networks.iter().find(|(p, _)| *p == path).map(|(_, dbm)| signal_percent(*dbm));
                }
                return Ok(state);
            }
            Some(None) => {}
            None => {
                if let Some((station, _)) = Self::dbus_active_station() {
                    let mut state = WifiState { on: true, adapter: true, link: WifiLink::default() };
                    if let Some(path) = Self::dbus_connected(&station) {
                        state.link.ssid = network_object(&path).map(|(ssid, _)| ssid);
                        let networks = Self::dbus_networks(&station).unwrap_or_default();
                        state.link.signal = networks.iter().find(|(p, _)| *p == path).map(|(_, dbm)| signal_percent(*dbm));
                    }
                    return Ok(state);
                }
            }
        }
        let iface = Self::sysfs_iface();
        let mut state = WifiState { on: true, adapter: iface.is_some(), link: WifiLink::default() };
        let Some(iface) = iface else { return Ok(state) };
        // iwd needs a moment after starting before it lists the station.
        let Ok(out) = Self::iwctl(&["station", &iface, "show"], 5) else { return Ok(state) };
        for line in out.lines() {
            // The name is the rest of the line, with its spaces.
            if let Some(name) = line.trim().strip_prefix("Connected network") {
                state.link.ssid = Some(name.trim().to_string()).filter(|n| !n.is_empty());
                continue;
            }
            match columns(line).as_slice() {
                [k, v] if k == "RSSI" => {
                    let dbm: i32 = v.trim_end_matches(" dBm").trim().parse().unwrap_or(-100);
                    state.link.signal = Some(signal_percent(dbm));
                }
                _ => {}
            }
        }
        Ok(state)
    }

    fn power(&mut self, on: bool) -> Result<(), String> {
        if !self.switchable {
            return Err("this system starts Wi-Fi itself".into());
        }
        switch("wifi", on)?;
        // Wait for USB Wi-Fi (for example R36S V30 LDO9 or R36MAX2 USB mux) to
        // enumerate and for iwd to register the station before returning the
        // next snapshot. `iwctl station list` exits 0 even with zero adapters.
        if on {
            for _ in 0..24 {
                let ready = match dbus::iwd_active_station() {
                    Some(Some(_)) => true,
                    Some(None) => false,
                    None => Self::dbus_active_station().is_some(),
                };
                if ready
                    || Self::sysfs_iface().is_some_and(|iface| Self::iwctl(&["station", &iface, "show"], 3).is_ok())
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        Ok(())
    }

    fn scan(&mut self) -> Result<Vec<WifiNetwork>, String> {
        let iface = Self::station()?;
        // A scan already in progress is fine; its results are read below.
        let _ = Self::iwctl(&["station", &iface, "scan"], 10);
        std::thread::sleep(Duration::from_secs(3));
        let known = Self::known();
        if let Some(networks) = dbus::iwd_station_info(&iface)
            .and_then(|(s, _)| dbus::iwd_ordered_networks(&s))
            .or_else(|| Self::dbus_station(&iface).and_then(|s| Self::dbus_networks(&s)))
        {
            return Ok(networks
                .into_iter()
                .filter_map(|(path, dbm)| {
                    let (ssid, secured) = network_object(&path)?;
                    Some(WifiNetwork { known: known.contains(&ssid), ssid, signal: signal_percent(dbm), secured })
                })
                .collect());
        }
        let out = Self::iwctl(&["station", &iface, "get-networks"], 10)?;
        Ok(table_rows(&out)
            .into_iter()
            .filter_map(|(_, row)| {
                let (ssid, security, signal) = network_row(&row)?;
                Some(WifiNetwork {
                    known: known.contains(&ssid),
                    ssid,
                    signal: (signal.chars().filter(|c| *c == '*').count() as u8 * 25).min(100),
                    secured: security != "open",
                })
            })
            .collect())
    }

    fn connect(&mut self, ssid: &str, passphrase: Option<&str>) -> Result<(), String> {
        let iface = Self::station()?;
        let mut args = Vec::new();
        if let Some(p) = passphrase {
            args.extend(["--passphrase", p]);
        }
        args.extend(["station", &iface, "connect", ssid]);
        Self::iwctl(&args, 40).map(|_| ())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        let iface = Self::station()?;
        Self::iwctl(&["station", &iface, "disconnect"], 10).map(|_| ())
    }

    fn forget(&mut self, ssid: &str) -> Result<(), String> {
        Self::station()?;
        Self::iwctl(&["known-networks", ssid, "forget"], 10).map(|_| ())
    }
}

/// Bluetooth through BlueZ D-Bus (`zbus`, with `bluetoothctl`/`btmgmt` fallback) and BlueALSA.
struct Bluez {
    device_dir: PathBuf,
    /// Cached `btmgmt` BR/EDR capability keyed by `(hci_index, usb_id)` so `btmgmt` is never forked every 4 s.
    br_edr_cache: Option<(usize, Option<(String, String)>, bool)>,
}

impl Bluez {
    fn detect() -> Result<Bluez, Missing> {
        if !on_path("bluetoothctl") {
            return Err(Missing::NoService("bluez"));
        }
        let device_dir = gizlet_launcher::apps::Library::new(gizlet_launcher::apps::prefix()).device_dir().to_path_buf();
        Ok(Bluez { device_dir, br_edr_cache: None })
    }

    fn running() -> bool {
        !on_path("systemctl") || active("bluetooth")
    }

    fn bluetoothctl(args: &[&str], limit: u64) -> Result<String, String> {
        run_for(Duration::from_secs(limit), "bluetoothctl", args).map(|s| strip_ansi(&s))
    }

    /// Reads the first `hciN` controller from sysfs and caches BR/EDR capability per adapter.
    fn read_adapter(&mut self) -> Option<(usize, AdapterInfo)> {
        let dir = class_dirs("bluetooth").into_iter().find(|d| {
            d.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("hci"))
        })?;
        let hci_name = dir.file_name()?.to_string_lossy().into_owned();
        let index = hci_name.strip_prefix("hci")?.parse::<usize>().ok()?;

        // USB controllers expose idVendor/idProduct on either `device` (esp32_usb)
        // or its parent `device/..` (btusb, where `device` is the USB interface).
        let dev = fs::canonicalize(dir.join("device")).unwrap_or_else(|_| dir.join("device"));
        let mut usb_candidates = vec![dev.clone()];
        if let Some(parent) = dev.parent() {
            usb_candidates.push(parent.to_path_buf());
        }
        let usb_dir = usb_candidates.into_iter().find(|p| p.join("idVendor").is_file() && p.join("idProduct").is_file());
        let usb_id = usb_dir.as_ref().and_then(|p| {
            let vid = read_trim(&p.join("idVendor"))?.to_ascii_lowercase();
            let pid = read_trim(&p.join("idProduct"))?.to_ascii_lowercase();
            Some((vid, pid))
        });
        let product = usb_dir
            .as_ref()
            .and_then(|p| gizlet_launcher::usb::read_descriptor_string(&p.join("product")));

        let (max2_v, max2_p) = gizlet_launcher::bluetooth::MAX2_ONBOARD_USB;
        let (esp_v, esp_p) = gizlet_launcher::bluetooth::ESP_HOSTED_USB;
        let onboard_max2 = matches!(usb_id.as_ref(), Some((v, p)) if v == max2_v && p == max2_p);
        let is_esp_hosted = matches!(usb_id.as_ref(), Some((v, p)) if v == esp_v && p == esp_p);

        let name = if onboard_max2 {
            "AIC8800DC".into()
        } else if let Some(prod) = product {
            prod
        } else if is_esp_hosted {
            "ESP32-S31 · ESP-Hosted".into()
        } else if let Some((ref v, ref p)) = usb_id {
            format!("{v}:{p}")
        } else {
            hci_name
        };

        let br_edr = match &self.br_edr_cache {
            Some((cached_idx, cached_usb, cached_br)) if *cached_idx == index && *cached_usb == usb_id => *cached_br,
            _ => {
                let index_str = index.to_string();
                let probed = if on_path("btmgmt") {
                    run_for(Duration::from_secs(3), "btmgmt", &["--index", &index_str, "info"])
                        .map(|out| gizlet_launcher::bluetooth::parse_btmgmt_br_edr(&out))
                        .unwrap_or(!onboard_max2)
                } else {
                    !onboard_max2
                };
                self.br_edr_cache = Some((index, usb_id.clone(), probed));
                probed
            }
        };

        Some((index, AdapterInfo { name, br_edr, onboard_max2, usb_id }))
    }

    fn device_info(address: &str, fallback_name: &str, paired_hint: bool) -> BtDevice {
        match Self::bluetoothctl(&["info", address], 3) {
            Ok(out) => {
                let mut dev = gizlet_launcher::bluetooth::parse_bluetoothctl_info(&out, address);
                if dev.name == dev.address && !fallback_name.is_empty() && fallback_name != address {
                    dev.name = fallback_name.to_string();
                }
                dev
            }
            Err(_) => BtDevice {
                address: address.to_ascii_uppercase(),
                name: if fallback_name.is_empty() { address.to_ascii_uppercase() } else { fallback_name.to_string() },
                kind: DeviceKind::Unknown,
                paired: paired_hint,
                connected: false,
                trusted: false,
                audio_output: false,
            },
        }
    }

    fn wait_for_audio_sync(&self, address: &str) {
        if !gizlet_launcher::bluetooth::current_audio_ready(&self.device_dir) {
            gizlet_launcher::bluetooth::sync_audio_output(&self.device_dir);
            return;
        }
        let info = Self::device_info(address, "", true);
        if info.kind == DeviceKind::Speaker {
            for _ in 0..10 {
                if let Some(pcm) = gizlet_launcher::bluetooth::sync_audio_output_prefer(&self.device_dir, Some(address)) {
                    if pcm.mac.eq_ignore_ascii_case(address) {
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
        gizlet_launcher::bluetooth::sync_audio_output_prefer(&self.device_dir, Some(address));
    }
}

impl Bluetooth for Bluez {
    fn state(&mut self) -> Result<BtState, String> {
        let adapter = self.read_adapter().map(|(_, info)| info);
        let audio_ready = gizlet_launcher::bluetooth::current_audio_ready(&self.device_dir);
        let Some(adapter) = adapter else {
            let active_pcm = if Path::new(gizlet_launcher::bluetooth::ASOUND_CONF).exists() {
                gizlet_launcher::bluetooth::sync_audio_output(&self.device_dir)
            } else {
                None
            };
            return Ok(BtState {
                adapter: None,
                audio_ready,
                active_pcm: active_pcm.map(|p| p.path),
                devices: Vec::new(),
            });
        };
        if !Self::running() {
            let active_pcm = if Path::new(gizlet_launcher::bluetooth::ASOUND_CONF).exists() {
                gizlet_launcher::bluetooth::sync_audio_output(&self.device_dir)
            } else {
                None
            };
            return Ok(BtState {
                adapter: Some(adapter),
                audio_ready,
                active_pcm: active_pcm.map(|p| p.path),
                devices: Vec::new(),
            });
        }
        let mut devices = if let Some(dbus_devs) = dbus::bluez_devices(true) {
            dbus_devs
        } else {
            let Ok(out) = Self::bluetoothctl(&["devices", "Paired"], 5) else {
                return Ok(BtState {
                    adapter: Some(adapter),
                    audio_ready,
                    active_pcm: None,
                    devices: Vec::new(),
                });
            };
            gizlet_launcher::bluetooth::parse_bluetoothctl_devices(&out)
                .into_iter()
                .map(|(addr, fallback)| {
                    let mut dev = Self::device_info(&addr, &fallback, true);
                    dev.paired = true;
                    dev
                })
                .collect()
        };
        // Only spawn bluealsa-cli when a Bluetooth speaker is connected (and audio
        // routing is ready) or an existing `/run/gizlet-asound.conf` may need updating/cleanup.
        let has_connected_speaker = devices.iter().any(|d| d.connected && d.kind == DeviceKind::Speaker);
        let has_asound = Path::new(gizlet_launcher::bluetooth::ASOUND_CONF).exists();
        let active_pcm = if (audio_ready && has_connected_speaker) || has_asound {
            gizlet_launcher::bluetooth::sync_audio_output(&self.device_dir)
        } else {
            None
        };
        for dev in &mut devices {
            dev.paired = true;
            dev.audio_output = dev.connected
                && active_pcm.as_ref().is_some_and(|p| p.mac.eq_ignore_ascii_case(&dev.address));
        }
        devices.sort_by(|a, b| {
            (!a.audio_output, !a.connected, a.kind != DeviceKind::Speaker, a.name.to_lowercase())
                .cmp(&(!b.audio_output, !b.connected, b.kind != DeviceKind::Speaker, b.name.to_lowercase()))
        });
        Ok(BtState {
            adapter: Some(adapter),
            audio_ready,
            active_pcm: active_pcm.map(|p| p.path),
            devices,
        })
    }

    fn scan(&mut self) -> Result<Vec<BtDevice>, String> {
        let Some((_, adapter)) = self.read_adapter() else {
            return Err("no Bluetooth adapter".into());
        };
        if !Self::running() {
            return Err("Bluetooth service is not running".into());
        }
        let _ = Self::bluetoothctl(&["power", "on"], 3);
        let _ = Self::bluetoothctl(&["--timeout", "6", "scan", "on"], 12);
        let mut nearby: Vec<BtDevice> = if let Some(all) = dbus::bluez_devices(false) {
            all.into_iter()
                .filter(|dev| !dev.paired && (adapter.br_edr || dev.kind != DeviceKind::Speaker))
                .collect()
        } else {
            let out = Self::bluetoothctl(&["devices"], 5)?;
            gizlet_launcher::bluetooth::parse_bluetoothctl_devices(&out)
                .into_iter()
                .map(|(addr, fallback)| Self::device_info(&addr, &fallback, false))
                .filter(|dev| !dev.paired && (adapter.br_edr || dev.kind != DeviceKind::Speaker))
                .collect()
        };
        nearby.sort_by(|a, b| {
            (a.kind == DeviceKind::Unknown, a.name == a.address, a.name.to_lowercase())
                .cmp(&(b.kind == DeviceKind::Unknown, b.name == b.address, b.name.to_lowercase()))
        });
        nearby.truncate(24);
        Ok(nearby)
    }

    fn pair_and_connect(&mut self, address: &str) -> Result<(), String> {
        let _ = Self::bluetoothctl(&["power", "on"], 3);
        if let Err(err) = Self::bluetoothctl(&["--agent", "NoInputNoOutput", "pair", address], 20) {
            if !err.contains("AlreadyExists") {
                return Err(err);
            }
        }
        Self::bluetoothctl(&["trust", address], 5)?;
        Self::bluetoothctl(&["connect", address], 20)?;
        self.wait_for_audio_sync(address);
        Ok(())
    }

    fn connect(&mut self, address: &str) -> Result<(), String> {
        let _ = Self::bluetoothctl(&["power", "on"], 3);
        Self::bluetoothctl(&["connect", address], 20)?;
        self.wait_for_audio_sync(address);
        Ok(())
    }

    fn disconnect(&mut self, address: &str) -> Result<(), String> {
        Self::bluetoothctl(&["disconnect", address], 10)?;
        gizlet_launcher::bluetooth::sync_audio_output(&self.device_dir);
        Ok(())
    }

    fn forget(&mut self, address: &str) -> Result<(), String> {
        Self::bluetoothctl(&["remove", address], 10)?;
        gizlet_launcher::bluetooth::sync_audio_output(&self.device_dir);
        Ok(())
    }
}

struct Sshd;

impl Sshd {
    fn detect() -> Result<Sshd, Missing> {
        if !Path::new(SWITCH).exists() {
            return Err(Missing::ManagedBySystem);
        }
        if !Path::new("/usr/sbin/sshd").exists() {
            return Err(Missing::NoService("openssh-server"));
        }
        Ok(Sshd)
    }
}

impl Ssh for Sshd {
    fn state(&mut self) -> Result<SshState, String> {
        let on = Path::new(SWITCH_DIR).join("ssh").exists();
        let running = active("ssh");
        let keys = running.then(|| {
            fs::read_to_string(SSH_KEYS)
                .map(|t| t.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')).count())
                .unwrap_or(0)
        });
        let password = fs::read_to_string(SSH_PASSWORD_FILE).ok().filter(|p| !p.is_empty());
        Ok(SshState { on, running, keys, password })
    }

    fn set(&mut self, on: bool) -> Result<(), String> {
        switch("ssh", on)
    }

    fn set_password(&mut self, password: &str) -> Result<(), String> {
        run(SWITCH, &["ssh-password", password]).map(|_| ())
    }
}

/// The time zone through `gizlet-switch`; elsewhere the system sets it.
struct GizletClock {
    auto: AutoZone,
}

/// systemd-timesyncd creates this once it has set the clock from the network.
const TIME_SYNCED: &str = "/run/systemd/timesync/synchronized";
const LOCAL_TIME: &str = "/run/gizlet-localtime";
const ZONE_INFO: &str = "/usr/share/zoneinfo";

impl GizletClock {
    fn detect() -> Result<GizletClock, Missing> {
        if !Path::new(SWITCH).exists() {
            return Err(Missing::ManagedBySystem);
        }
        Ok(GizletClock { auto: AutoZone::new("/data/device/settings".into()) })
    }

    fn apply_automatic(&self, network: &[Link], stored: &str) -> AutoTimeZone {
        use gizlet_launcher::{network, sites};

        if network.is_empty() {
            return AutoTimeZone::Unavailable;
        }
        let Some(selection) = sites::cached_on(&gizlet_launcher::apps::prefix(), network::key(network)) else {
            return AutoTimeZone::Detecting;
        };
        let directory = Path::new(ZONE_INFO);
        let Some(zone) = selection.time_zone().filter(|zone| valid_zone(directory, zone)) else {
            return AutoTimeZone::Unavailable;
        };
        let applied = fs::read_link(LOCAL_TIME).is_ok_and(|path| path == directory.join(zone));
        if stored != zone || !self.auto.is_linked() {
            if !Path::new("/run/gizlet-data.ready").is_file() {
                return AutoTimeZone::Failed("the data partition is not mounted".into());
            }
            match self.auto.update(zone) {
                Ok(true) => {}
                Ok(false) => return AutoTimeZone::Unavailable,
                Err(error) => return AutoTimeZone::Failed(error.to_string()),
            }
        }
        if !applied {
            if let Err(error) = run(SWITCH, &["apply-timezone"]) {
                return AutoTimeZone::Failed(error);
            }
            crate::clock::invalidate_tz();
        }
        AutoTimeZone::Applied
    }
}

impl Clock for GizletClock {
    fn state(&mut self, network: &[Link]) -> Result<ClockState, String> {
        let stored = fs::read_to_string(TIMEZONE_FILE)
            .ok()
            .and_then(|text| text.lines().next().map(str::trim).map(String::from))
            .filter(|z| valid_zone(Path::new(ZONE_INFO), z))
            .unwrap_or_else(|| "Etc/UTC".into());
        let automatic = self.auto.enabled().then(|| self.apply_automatic(network, &stored));
        let zone = fs::read_link(LOCAL_TIME).ok()
            .and_then(|path| path.strip_prefix(ZONE_INFO).ok()?.to_str().map(str::to_owned))
            .unwrap_or(stored);
        Ok(ClockState {
            zone,
            automatic: automatic.filter(|_| self.auto.enabled()),
            synced: Path::new(TIME_SYNCED).exists(),
        })
    }

    fn set_zone(&mut self, zone: &str) -> Result<(), String> {
        if zone == AUTO_TIME_ZONE {
            if !Path::new("/run/gizlet-data.ready").is_file() {
                return Err("the data partition is not mounted".into());
            }
            let current = run(SWITCH, &["timezone"])?;
            return self.auto.enable(current.trim()).map_err(|error| error.to_string());
        }
        run(SWITCH, &["timezone", zone])?;
        crate::clock::invalidate_tz();
        Ok(())
    }
}

/// The name through `gizlet-switch`, which keeps it on the data partition;
/// systemd-resolved announces it as `NAME.local`. Elsewhere the system names itself.
struct GizletHost;

impl GizletHost {
    fn detect() -> Option<GizletHost> {
        Path::new(SWITCH).exists().then_some(GizletHost)
    }
}

impl Host for GizletHost {
    fn name(&mut self) -> String {
        info::hostname()
    }

    fn set_name(&mut self, name: &str) -> Result<(), String> {
        run(SWITCH, &["hostname", name]).map(|_| ())
    }
}

/// Power control is offered when the launcher runs as root, as the system's shell.
struct LinuxPower;

impl LinuxPower {
    fn detect() -> Option<LinuxPower> {
        (unsafe { libc::geteuid() } == 0 && on_path("systemctl")).then_some(LinuxPower)
    }
}

impl Power for LinuxPower {
    /// Sleep when the kernel can suspend to RAM and gizlet-power, which does
    /// it, runs (it needs a backlight).
    fn actions(&self) -> Vec<PowerAction> {
        let can_sleep = read_trim(Path::new("/sys/power/state")).is_some_and(|s| s.split(' ').any(|w| w == "mem"))
            && active("gizlet-power");
        let mut actions = if can_sleep { vec![PowerAction::Sleep] } else { Vec::new() };
        actions.extend([PowerAction::Reboot, PowerAction::PowerOff]);
        actions
    }

    /// gizlet-power puts the device to sleep, so the press that wakes it
    /// reaches no app.
    fn run(&mut self, action: PowerAction) -> Result<(), String> {
        let args: &[&str] = match action {
            PowerAction::Sleep => &["kill", "--kill-whom=main", "--signal=SIGUSR1", "gizlet-power.service"],
            PowerAction::Reboot => &["reboot"],
            PowerAction::PowerOff => &["poweroff"],
        };
        run("systemctl", args).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_the_time_left_only_from_a_real_draw() {
        // The R36S's RK817 on battery, running the launcher.
        let r36s = Gauge { current: Some(-80_000), volts: Some(3_900_000), charge: Some(2_644_328), ..Gauge::default() };
        assert_eq!(r36s.power_mw(), Some(312));
        assert_eq!(r36s.minutes_left(), Some(1983), "33 hours");
        // Right after a boot, a few hundred µA: no 160-day estimate and no 0.00 W.
        let settling = Gauge { current: Some(688), ..r36s };
        assert_eq!((settling.power_mw(), settling.minutes_left()), (None, None));
        let noise = Gauge { current: Some(37_668), ..r36s };
        assert_eq!((noise.power_mw(), noise.minutes_left()), (None, None));

        // The driver's own estimate and power stand, at any current.
        let reported = Gauge { power: Some(-1_600_000), time_to_empty: Some(9000), ..settling };
        assert_eq!((reported.power_mw(), reported.minutes_left()), (Some(1600), Some(150)));
        let tiny = Gauge { power: Some(2_000), ..settling };
        assert_eq!(tiny.power_mw(), None);
        assert_eq!(Gauge { time_to_empty: Some(0), ..r36s }.minutes_left(), Some(1983), "0 is no estimate");
        assert_eq!(Gauge::default().minutes_left(), None);
    }

    #[test]
    fn sets_the_volume_along_decibels() {
        let out = "  Limits: Playback 0 - 255\n  Front Left: Playback 178 [70%] [-28.69dB] Capture 178 [70%] [-28.69dB]\n";
        assert_eq!(bracket(out, "%]"), Some(70.0));
        assert_eq!(bracket(out, "dB]"), Some(-28.69));
        assert_eq!(bracket("Front Left: Playback 3 [5%]", "dB]"), None);

        // The R36S's Master.
        let r36s = "numid=2,iface=MIXER,name='Master Playback Volume'\n  ; type=INTEGER,access=rw---R--,values=2,min=0,max=255,step=0\n  : values=178,178\n  | dBminmax-min=-95.00dB,max=0.00dB\n";
        assert_eq!(db_range(r36s), Some((-95.0, 0.0)));
        let scale = "  ; type=INTEGER,access=rw---R--,values=2,min=0,max=63,step=0\n  | dBscale-min=-46.50dB,step=0.75dB,mute=1\n";
        assert_eq!(db_range(scale), Some((-46.5, 0.75)));
        assert_eq!(db_range("  ; type=INTEGER,access=rw------,values=2,min=0,max=31,step=0\n"), None);

        let curve = Curve::new(-95.0, 0.0).unwrap();
        assert_eq!(curve, Curve { top: -10.0, span: 40.0 }, "full volume leaves headroom");
        assert_eq!(curve.db(0.0), None, "0 is silent");
        assert_eq!(curve.db(0.5), Some(-30.0));
        for step in 1..=20 {
            let v = step as f32 / 20.0;
            assert!((curve.level(curve.db(v).unwrap()) - v).abs() < 1e-5, "{v} round-trips");
            // amixer sets the nearest of the R36S's 0.37 dB steps: the slider still shows the same percent.
            for off in [-0.18, 0.18] {
                assert_eq!((curve.level(curve.db(v).unwrap() + off) * 100.0).round(), (v * 100.0).round(), "{v} {off}");
            }
        }
        assert_eq!(curve.level(0.0), 1.0, "louder than the top, as set over ssh");
        assert_eq!(curve.level(-95.0), 0.0);

        // A narrower control keeps its lowest step above its minimum, so a step up from silence holds.
        let narrow = Curve::new(-30.0, 0.0).unwrap();
        assert_eq!(narrow, Curve { top: -10.0, span: 20.0 });
        assert!(narrow.db(0.05).unwrap() > -30.0);
        assert_eq!(Curve::new(-15.0, 0.0), None, "too narrow: by percentage");
    }

    #[test]
    fn parses_iwctl_networks_table() {
        let out = "\
                               Available networks
--------------------------------------------------------------------------------
      Network name                      Security            Signal
--------------------------------------------------------------------------------
  \u{1b}[0m>\u{1b}[0m   Home Net                          psk                 ****
      Cafe                              open                **
      Home  Net 5G                      psk                 \u{1b}[1;90m*\u{1b}[0m***
      >Home                             psk                 **
       Lead                             open                *
";
        let rows = table_rows(&strip_ansi(out));
        assert_eq!(rows.len(), 5);
        assert!(rows[0].0 && !rows[1].0);
        let net = |i: usize| network_row(&rows[i].1).unwrap();
        assert_eq!(net(0), ("Home Net".to_string(), "psk".into(), "****".into()));
        assert_eq!(net(1), ("Cafe".to_string(), "open".into(), "**".into()));
        // Repeated spaces stay in the name.
        assert_eq!(net(2).0, "Home  Net 5G");
        // A name that starts with > is not the connected marker, and a leading space stays.
        assert!(!rows[3].0);
        assert_eq!(net(3).0, ">Home");
        assert_eq!(net(4).0, " Lead");
    }

    #[test]
    fn reads_iwd_dbus_objects() {
        let out = r#"a(on) 2 "/net/connman/iwd/0/4/3e486f6d6520_psk" -5100 "/net/connman/iwd/0/4/e5b08fe7b1b3_open" -7000"#;
        let v = busctl_values(out);
        assert_eq!(v.len(), 6);
        assert_eq!(network_object(&v[2]), Some((">Home ".to_string(), true)));
        assert_eq!(network_object(&v[4]), Some(("小米".to_string(), false)));
        assert_eq!(v[3].parse::<i32>().unwrap() / 100, -51);
        assert_eq!(busctl_values(r#"s "a \"b\"""#), ["s", "a \"b\""]);
        assert_eq!(network_object("/net/connman/iwd/0/4"), None);
    }

    #[test]
    fn selects_active_iwd_station_from_dbus_tree() {
        let tree = "\
/
/net
/net/connman
/net/connman/iwd
/net/connman/iwd/known_networks
/net/connman/iwd/known_networks/686f6d65_psk
/net/connman/iwd/0
/net/connman/iwd/0/4
/net/connman/iwd/0/4/686f6d65_psk
/net/connman/iwd/1/7
";
        assert_eq!(dbus_device_paths(tree), vec!["/net/connman/iwd/0/4", "/net/connman/iwd/1/7"]);

        let stations = vec![
            ("/net/connman/iwd/0/4".to_string(), "wlan0".to_string(), "disconnected".to_string()),
            ("/net/connman/iwd/1/7".to_string(), "wlan1".to_string(), "connected".to_string()),
        ];
        assert_eq!(
            select_station(&stations),
            Some(("/net/connman/iwd/1/7".to_string(), "wlan1".to_string()))
        );

        let connecting = vec![
            ("/net/connman/iwd/0/4".to_string(), "wlan0".to_string(), "disconnected".to_string()),
            ("/net/connman/iwd/1/7".to_string(), "wlan1".to_string(), "connecting".to_string()),
        ];
        assert_eq!(
            select_station(&connecting),
            Some(("/net/connman/iwd/1/7".to_string(), "wlan1".to_string()))
        );

        let tied = vec![
            ("/net/connman/iwd/1/7".to_string(), "wlan1".to_string(), "disconnected".to_string()),
            ("/net/connman/iwd/0/4".to_string(), "wlan0".to_string(), "disconnected".to_string()),
            ("/net/connman/iwd/2/9".to_string(), String::new(), "connected".to_string()),
        ];
        assert_eq!(
            select_station(&tied),
            Some(("/net/connman/iwd/0/4".to_string(), "wlan0".to_string()))
        );
        assert_eq!(select_station(&[]), None);
    }

    #[test]
    fn names_iwd_network_files() {
        assert_eq!(known_name("Home  Net.psk").as_deref(), Some("Home  Net"));
        assert_eq!(known_name("Cafe.open").as_deref(), Some("Cafe"));
        // "小米" in UTF-8.
        assert_eq!(known_name("=e5b08fe7b1b3.psk").as_deref(), Some("小米"));
        assert_eq!(known_name("notes.txt"), None);
        assert_eq!(known_name("=zz.psk"), None);
    }
}
