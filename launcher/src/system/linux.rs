//! Linux devices through kernel interfaces, standard D-Bus (`zbus`),
//! Runtime 1's `libasound.so.2` + `libpipewire-0.3.so.0`, and fallback CLI tools:
//! sysfs for the battery and backlight, PipeWire / ALSA hardware mixer for
//! volume, iwd for Wi-Fi, BlueZ for Bluetooth, and systemd for ssh, network
//! time and power.
//!
//! On Gizlet OS, Wi-Fi and ssh are switched and the time zone is set with
//! `gizlet-switch`, which keeps the choice on the data partition so it holds
//! again after a reboot.

use super::timezone::{valid_zone, AutoZone};
use super::wifi_ip::profiles::{self, known_name};
use super::util::{columns, on_path, run, run_for, run_for_eof_stdin, run_status_for, strip_ansi};
use super::*;
use gizlet_launcher::machine::{charge_state, is_inflow};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const SWITCH: &str = "/usr/lib/gizlet/gizlet-switch";
const USB_MODE: &str = "/usr/lib/gizlet/gizlet-usb-mode";
const USB_DEVICE_LEGACY: &str = "/usr/lib/gizlet/gizlet-usb-device";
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

    /// Finds the best active iwd station `(station_path, iface_name, connected_network_path, state)`
    /// in a single `GetManagedObjects` call, using `select_station` to prefer a connected
    /// station when multiple wireless interfaces exist.
    /// Returns `None` if D-Bus is unreachable, `Some(None)` if iwd has no stations yet.
    pub fn iwd_active_station() -> Option<Option<(String, String, Option<String>, String)>> {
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
        let state = stations
            .iter()
            .find(|(p, _, _)| p == &station_path)
            .map(|(_, _, s)| s.clone())
            .unwrap_or_default();
        let connected = objects
            .iter()
            .find(|(p, _)| p.as_str() == station_path)
            .and_then(|(_, ifaces)| ifaces.get("net.connman.iwd.Station"))
            .and_then(|st| st.get("ConnectedNetwork"))
            .and_then(|v| <&ObjectPath<'_>>::try_from(v).ok())
            .map(|p| p.as_str().to_string());
        Some(Some((station_path, iface, connected, state)))
    }

    /// Station path, network path and whether iwd has finished network configuration.
    pub fn iwd_station_info(iface: &str) -> Option<(String, Option<String>, bool)> {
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
            let ready = st.get("State").and_then(|v| <&str>::try_from(v).ok()) == Some("connected");
            return Some((path.as_str().to_string(), connected, ready));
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
    pub fn bluez_devices(
        paired_only: bool,
        cfg: Option<&gizlet_launcher::bt_remote::config::RemoteConfig>,
    ) -> Option<Vec<BtDevice>> {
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
            let appearance = props
                .get("Appearance")
                .and_then(|v| u16::try_from(v).ok().or_else(|| u32::try_from(v).ok().map(|n| n as u16)));
            let modalias = props.get("Modalias").and_then(|v| <&str>::try_from(v).ok());
            let battery_percent = ifaces
                .get("org.bluez.Battery1")
                .and_then(|b| b.get("Percentage"))
                .and_then(|v| u8::try_from(v).ok());
            let uuids: Vec<String> = props
                .get("UUIDs")
                .and_then(|v| <&Array<'_>>::try_from(v).ok())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| <&str>::try_from(item).ok().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let force_remote =
                cfg.is_some_and(|c| gizlet_launcher::bt_remote::config::is_forced_remote(c, address));
            out.push(gizlet_launcher::bluetooth::from_dbus_properties(
                gizlet_launcher::bluetooth::DbusDeviceProps {
                    address,
                    name,
                    alias,
                    icon,
                    paired,
                    trusted,
                    connected,
                    uuids: &uuids,
                    appearance,
                    modalias,
                    battery_percent,
                    force_remote,
                },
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
        usb_ports: GizletUsbPorts::detect().map(|p| Box::new(p) as Box<dyn UsbPorts>),
        clock: GizletClock::detect().map(|c| Box::new(c) as Box<dyn Clock>),
        host: GizletHost::detect().map(|h| Box::new(h) as Box<dyn Host>),
        power: LinuxPower::detect().map(|p| Box::new(p) as Box<dyn Power>),
        freq: LinuxFreqScaling::detect().map(|f| Box::new(f) as Box<dyn FreqScaling>),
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
        let inflow = is_inflow(current);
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

/// The shared library's [`gizlet_launcher::backlight::Backlight`], as a [`Level`].
pub(crate) struct SysfsBacklight(gizlet_launcher::backlight::Backlight);

impl SysfsBacklight {
    pub(crate) fn detect() -> Result<SysfsBacklight, Missing> {
        use gizlet_launcher::backlight::{Backlight, Missing as Gone};
        Backlight::detect().map(SysfsBacklight).map_err(|missing| match missing {
            Gone::NoHardware => Missing::NoHardware,
            Gone::Error(error) => Missing::Error(error),
        })
    }

    #[cfg(feature = "gizlet-os")]
    pub(crate) fn set_toward(&mut self, value: f32, direction: i8) -> Result<f32, String> {
        self.0.set_toward(value, direction)
    }
}

impl Level for SysfsBacklight {
    fn get(&mut self) -> Option<f32> {
        self.0.get()
    }

    fn is_blanked(&self) -> bool {
        self.0.is_blanked()
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        self.0.set(value)
    }

    fn step(&mut self, delta: f32, min: f32) -> Result<(), String> {
        self.0.step(delta, min)
    }
}

/// Output volume delegating to the shared raylib-free `gizlet_launcher::audio_volume::AudioVolume`
/// (onboard ALSA mixer + PipeWire LADSPA boost and PipeWire Bluetooth/USB sink volume).
struct AudioVolume(gizlet_launcher::audio_volume::AudioVolume);

impl AudioVolume {
    fn detect() -> Result<AudioVolume, Missing> {
        gizlet_launcher::audio_volume::AudioVolume::detect()
            .map(AudioVolume)
            .map_err(|missing| match missing {
                gizlet_launcher::audio_volume::AudioMissing::NoHardware => Missing::NoHardware,
                gizlet_launcher::audio_volume::AudioMissing::NoService(s) => Missing::NoService(s),
                gizlet_launcher::audio_volume::AudioMissing::Error(e) => Missing::Error(e),
            })
    }
}

impl Level for AudioVolume {
    fn get(&mut self) -> Option<f32> {
        gizlet_launcher::audio_volume::VolumeLevel::get(&mut self.0)
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        gizlet_launcher::audio_volume::VolumeLevel::set(&mut self.0, value)
    }

    fn apply_audio_tuning(
        &mut self,
        tuning: AudioTuning,
        write_hardware: bool,
        logical_volume: Option<f32>,
    ) -> Result<(), String> {
        if write_hardware {
            self.0.apply_tuning_at(tuning, logical_volume)
        } else {
            self.0.set_tuning(tuning);
            Ok(())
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
            Some(Some((_, iface, _, _))) => return Ok(iface),
            Some(None) => {}
            None => {
                if let Some((_, iface, _)) = Self::dbus_active_station() {
                    return Ok(iface);
                }
            }
        }
        Self::sysfs_iface().ok_or_else(|| "no Wi-Fi adapter".into())
    }

    /// Best active iwd station as `(object path, interface name, state)`, preferring a
    /// connected station when multiple wireless interfaces exist.
    fn dbus_active_station() -> Option<(String, String, String)> {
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
        let (path, iface) = select_station(&stations)?;
        let state = stations
            .iter()
            .find(|(p, _, _)| p == &path)
            .map(|(_, _, s)| s.clone())
            .unwrap_or_default();
        Some((path, iface, state))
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

    fn association(iface: &str) -> Option<(String, bool)> {
        if let Some((_, path, ready)) = dbus::iwd_station_info(iface) {
            return Some((path?, ready));
        }
        let station = Self::dbus_station(iface)?;
        let path = Self::dbus_connected(&station)?;
        let state = busctl(&["get-property", IWD_BUS, &station, "net.connman.iwd.Station", "State"]).ok()?;
        Some((path, busctl_values(&state).get(1).is_some_and(|s| s == "connected")))
    }

    /// Keep every step on the same adapter. With multiple adapters the best
    /// station can change immediately after Disconnect.
    fn join_saved(iface: &str, ssid: &str, plan: &profiles::Join, active: bool) -> Result<(), String> {
        let target = |path: &str| {
            path.rsplit_once('_').is_some_and(|(_, kind)| kind == plan.security)
                && network_object(path).is_some_and(|(name, _)| name == ssid)
        };
        if active && !Self::association(iface).is_some_and(|(path, _)| target(&path)) {
            return Err("Wi-Fi network changed".into());
        }
        if plan.needs_auto && !plan.auto_enabled {
            return Err("IP settings on this open network require autoconnect".into());
        }
        if active && !plan.needs_auto {
            Self::iwctl(&["station", iface, "disconnect"], 10)?;
        }
        if !active || !plan.needs_auto {
            // Specify the saved security type in case two APs share a name.
            Self::iwctl(&["station", iface, "connect", ssid, plan.security], 40)?;
        }
        if plan.needs_auto {
            // In iwd 3.8 explicit Connect skips .open settings. Recreating
            // just this station lets iwd autoconnect using the saved profile.
            // Even if the down request times out, always request power back on.
            if !Self::association(iface).is_some_and(|(path, _)| target(&path)) {
                return Err("Wi-Fi network changed".into());
            }
            let power = |state: &str| Self::iwctl(&["device", iface, "set-property", "Powered", state], 5);
            let down = power("off");
            power("on").or_else(|_| power("on"))?;
            down?;
        }

        // Connect returns before DHCP or duplicate-address detection. Wait on
        // the radio worker for this exact network and its requested IPv4.
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if process::current_tracker().is_some_and(|t| t.is_shutting_down()) {
                break;
            }
            if let Some((path, true)) = Self::association(iface) {
                if !target(&path) {
                    return Err("Another Wi-Fi network connected".into());
                }
                if plan.address_ready(iface, &gizlet_launcher::network::links()) {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err("Wi-Fi did not obtain the expected IPv4 address".into())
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

/// Maps iwd's `Station.State` + `ConnectedNetwork` SSID into a [`WifiLink`].
///
/// iwd already populates `ConnectedNetwork` during `connecting` / `connecting (netconfig)`
/// before DHCP completes; only `State == "connected"` counts as connected (`link.ssid`).
fn wifi_link_from_iwd(iwd_state: Option<&str>, ssid: Option<String>, signal: Option<u8>) -> WifiLink {
    let ssid = ssid.filter(|s| !s.is_empty());
    match iwd_state.map(str::trim) {
        Some("connected") => WifiLink { ssid, connecting: None, ip: None, signal },
        Some(s) if s == "roaming" || s == "connecting" || s.starts_with("connecting") => {
            WifiLink { ssid: None, connecting: ssid, ip: None, signal: None }
        }
        _ => WifiLink::default(),
    }
}

/// Parses `iwctl station <iface> show` output into a [`WifiLink`], honouring `State`.
fn parse_iwctl_station_show(out: &str) -> WifiLink {
    let mut iwd_state: Option<String> = None;
    let mut ssid: Option<String> = None;
    let mut signal: Option<u8> = None;
    for line in out.lines() {
        // The name is the rest of the line, with its spaces.
        if let Some(name) = line.trim().strip_prefix("Connected network") {
            ssid = Some(name.trim().to_string()).filter(|n| !n.is_empty());
            continue;
        }
        match columns(line).as_slice() {
            [k, v] if k == "State" => {
                iwd_state = Some(v.clone());
            }
            [k, v] if k == "RSSI" => {
                let dbm: i32 = v.trim_end_matches(" dBm").trim().parse().unwrap_or(-100);
                signal = Some(signal_percent(dbm));
            }
            _ => {}
        }
    }
    wifi_link_from_iwd(iwd_state.as_deref(), ssid, signal)
}

impl Iwd {
    fn station_state(&self) -> Result<WifiState, String> {
        let on = Self::running();
        if !on {
            return Ok(WifiState { on, adapter: Self::sysfs_iface().is_some(), link: WifiLink::default() });
        }
        match dbus::iwd_active_station() {
            Some(Some((station, _, connected, iwd_state))) => {
                let ssid = connected.as_deref().and_then(network_object).map(|(ssid, _)| ssid);
                let signal = if iwd_state == "connected" {
                    connected.as_deref().and_then(|path| {
                        let networks = dbus::iwd_ordered_networks(&station)
                            .or_else(|| Self::dbus_networks(&station))
                            .unwrap_or_default();
                        networks.iter().find(|(p, _)| p == path).map(|(_, dbm)| signal_percent(*dbm))
                    })
                } else {
                    None
                };
                return Ok(WifiState {
                    on: true,
                    adapter: true,
                    link: wifi_link_from_iwd(Some(&iwd_state), ssid, signal),
                });
            }
            Some(None) => {}
            None => {
                if let Some((station, _, iwd_state)) = Self::dbus_active_station() {
                    let connected = Self::dbus_connected(&station);
                    let ssid = connected.as_deref().and_then(network_object).map(|(ssid, _)| ssid);
                    let signal = if iwd_state == "connected" {
                        connected.as_deref().and_then(|path| {
                            let networks = Self::dbus_networks(&station).unwrap_or_default();
                            networks.iter().find(|(p, _)| p == path).map(|(_, dbm)| signal_percent(*dbm))
                        })
                    } else {
                        None
                    };
                    return Ok(WifiState {
                        on: true,
                        adapter: true,
                        link: wifi_link_from_iwd(Some(&iwd_state), ssid, signal),
                    });
                }
            }
        }
        let iface = Self::sysfs_iface();
        let mut state = WifiState { on: true, adapter: iface.is_some(), link: WifiLink::default() };
        let Some(iface) = iface else { return Ok(state) };
        // iwd needs a moment after starting before it lists the station.
        let Ok(out) = Self::iwctl(&["station", &iface, "show"], 5) else { return Ok(state) };
        state.link = parse_iwctl_station_show(&out);
        Ok(state)
    }
}

impl Wifi for Iwd {
    fn state(&mut self) -> Result<WifiState, String> {
        let mut state = self.station_state()?;
        state.link.ip = state.link.active_ssid().and_then(|ssid| self.read_ip(ssid));
        Ok(state)
    }

    fn read_ip(&self, ssid: &str) -> Option<WifiIp> {
        profiles::load(Path::new(IWD_NETWORKS), ssid)
    }

    fn save_ip(&mut self, ssid: &str, ip: &WifiIp) -> std::io::Result<()> {
        profiles::save(Path::new(IWD_NETWORKS), ssid, ip)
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
            .and_then(|(s, _, _)| dbus::iwd_ordered_networks(&s))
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

    fn rejoin(&mut self, ssid: &str, active: bool) -> IpOutcome {
        let Some(plan) = profiles::join(Path::new(IWD_NETWORKS), ssid) else { return IpOutcome::ReconnectFailed };
        if plan.needs_auto && !plan.auto_enabled {
            return IpOutcome::NeedsAutoConnect;
        }
        let result = Self::station().and_then(|iface| Self::join_saved(&iface, ssid, &plan, active));
        if result.is_ok() { IpOutcome::Connected } else { IpOutcome::ReconnectFailed }
    }

    fn connect(&mut self, ssid: &str, passphrase: Option<&str>) -> Result<(), String> {
        let iface = Self::station()?;
        if passphrase.is_none() {
            if let Some(plan) = profiles::join(Path::new(IWD_NETWORKS), ssid) {
                if plan.needs_auto || plan.ip.manual.is_some() || !plan.ip.dns.is_empty() {
                    return Self::join_saved(&iface, ssid, &plan, false);
                }
            }
        }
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

/// Bluetooth through BlueZ D-Bus (`zbus`, with `bluetoothctl`/`btmgmt` fallback) and PipeWire.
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
                    // BlueZ 5.82 btmgmt attaches epoll to fd 0 in bt_shell_attach();
                    // /dev/null fails epoll_ctl with EPERM and hangs forever, whereas
                    // an immediately closed pipe at EOF satisfies epoll and returns ~25 ms.
                    run_for_eof_stdin(Duration::from_secs(3), "btmgmt", &["--index", &index_str, "info"])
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

    fn device_info(
        cfg: &gizlet_launcher::bt_remote::config::RemoteConfig,
        address: &str,
        fallback_name: &str,
        paired_hint: bool,
    ) -> BtDevice {
        let force_remote = gizlet_launcher::bt_remote::config::is_forced_remote(cfg, address);
        match Self::bluetoothctl(&["info", address], 3) {
            Ok(out) => {
                let mut dev = gizlet_launcher::bluetooth::parse_bluetoothctl_info_with_override(
                    &out,
                    address,
                    force_remote,
                );
                if dev.name == dev.address && !fallback_name.is_empty() && fallback_name != address {
                    dev.name = fallback_name.to_string();
                    dev.has_name = true;
                }
                dev
            }
            Err(_) => {
                let name = if fallback_name.is_empty() {
                    address.to_ascii_uppercase()
                } else {
                    fallback_name.to_string()
                };
                BtDevice {
                    address: address.to_ascii_uppercase(),
                    name,
                    kind: if force_remote { DeviceKind::Remote } else { DeviceKind::Unknown },
                    paired: paired_hint,
                    has_name: !fallback_name.is_empty() && fallback_name != address,
                    ..BtDevice::default()
                }
            }
        }
    }

    fn wait_for_audio_sync(&self, address: &str) {
        let cfg = gizlet_launcher::bt_remote::config::RemoteConfig::load(&self.device_dir);
        let info = Self::device_info(&cfg, address, "", true);
        if info.kind == DeviceKind::Remote || info.has_voice_mic {
            let _ = gizlet_launcher::bt_remote::ensure_running(&gizlet_launcher::apps::prefix());
            gizlet_launcher::bt_remote::send_one_shot(&gizlet_launcher::bt_remote::DaemonCommand::Reload);
        }
        if !gizlet_launcher::pipewire::current_audio_ready(&self.device_dir) {
            return;
        }
        if info.kind == DeviceKind::Speaker {
            for _ in 0..15 {
                if let Ok(graph) = gizlet_launcher::pipewire::query_graph() {
                    if let Some(sink) = graph.active_bluetooth_sink() {
                        if let gizlet_launcher::pipewire::SinkKind::Bluetooth { mac, .. } = &sink.kind {
                            if mac.eq_ignore_ascii_case(address) {
                                return;
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }

    fn connect_idempotent(address: &str) -> Result<(), String> {
        if let Err(err) = Self::bluetoothctl(&["connect", address], 20) {
            if !err.contains("AlreadyConnected") {
                return Err(err);
            }
        }
        Ok(())
    }

    fn find_device_path_and_name(conn: &mut gizlet_launcher::dbus::Connection, address: &str, hci_idx: usize) -> (String, String) {
        use gizlet_launcher::dbus::Value;
        let canonical = address.to_ascii_uppercase();
        if let Ok(reply) = conn.call("org.bluez", "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", Vec::new()) {
            if let Some(objs) = reply.body.first().and_then(Value::as_dict_entries) {
                for (path_v, ifaces) in objs {
                    let Some(path) = path_v.as_str() else { continue };
                    let Some(props) = ifaces.dict_get("org.bluez.Device1") else { continue };
                    if props.dict_get("Address").and_then(Value::as_str).is_some_and(|a| a.eq_ignore_ascii_case(&canonical)) {
                        let name = props
                            .dict_get("Name")
                            .or_else(|| props.dict_get("Alias"))
                            .and_then(Value::as_str)
                            .unwrap_or(&canonical)
                            .to_string();
                        return (path.to_string(), name);
                    }
                }
            }
        }
        let dev_seg = canonical.replace(':', "_");
        (format!("/org/bluez/hci{hci_idx}/dev_{dev_seg}"), canonical)
    }

    fn pair_via_dbus_display_agent(
        address: &str,
        hci_idx: usize,
        cancel: &std::sync::atomic::AtomicBool,
        on_passkey: &mut dyn FnMut(Option<BtPasskey>),
    ) -> Result<(), String> {
        use gizlet_launcher::dbus::{Connection, MsgType, Value};
        use std::sync::atomic::Ordering;

        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let mut conn = Connection::connect_system(false).map_err(|e| format!("D-Bus connect failed: {e}"))?;
        let (dev_path, dev_name) = Self::find_device_path_and_name(&mut conn, address, hci_idx);
        const AGENT_PATH: &str = "/gizlet/bt/agent";

        conn.call(
            "org.bluez",
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RegisterAgent",
            vec![Value::ObjectPath(AGENT_PATH.into()), Value::String("DisplayOnly".into())],
        )
        .map_err(|e| format!("RegisterAgent failed: {e}"))?;
        let _ = conn.call(
            "org.bluez",
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RequestDefaultAgent",
            vec![Value::ObjectPath(AGENT_PATH.into())],
        );

        let pair_serial = conn
            .send_call("org.bluez", &dev_path, "org.bluez.Device1", "Pair", Vec::new())
            .map_err(|e| format!("Pair call failed: {e}"))?;

        let started = std::time::Instant::now();
        let mut showing_passkey = false;
        let result = loop {
            if cancel.load(Ordering::Acquire) {
                let _ = conn.call("org.bluez", &dev_path, "org.bluez.Device1", "CancelPairing", Vec::new());
                on_passkey(None);
                break Err("cancelled".into());
            }
            let limit = Duration::from_secs(if showing_passkey { 60 } else { 25 });
            if started.elapsed() > limit {
                let _ = conn.call("org.bluez", &dev_path, "org.bluez.Device1", "CancelPairing", Vec::new());
                on_passkey(None);
                break Err("pairing timed out".into());
            }

            match conn.try_next_message(60) {
                Ok(None) => continue,
                Ok(Some(msg)) => {
                    if msg.reply_serial == Some(pair_serial) {
                        on_passkey(None);
                        if msg.msg_type == MsgType::MethodReturn {
                            break Ok(());
                        }
                        let err_name = msg.error_name.as_deref().unwrap_or("");
                        let detail = msg.body.first().and_then(Value::as_str).unwrap_or(err_name);
                        if err_name.contains("AlreadyExists") || detail.contains("AlreadyExists") {
                            break Ok(());
                        }
                        break Err(format!("{err_name}: {detail}"));
                    }
                    if msg.msg_type == MsgType::MethodCall && msg.path.as_deref() == Some(AGENT_PATH) {
                        let member = msg.member.as_deref().unwrap_or("");
                        match member {
                            "DisplayPasskey" => {
                                if let (Some(pk), Some(entered)) = (
                                    msg.body.get(1).and_then(Value::as_u32),
                                    msg.body.get(2).and_then(Value::as_u16),
                                ) {
                                    showing_passkey = true;
                                    on_passkey(Some(BtPasskey {
                                        address: address.to_ascii_uppercase(),
                                        name: dev_name.clone(),
                                        passkey: format!("{pk:06}"),
                                        entered,
                                    }));
                                }
                                let _ = conn.reply_method_return(msg.serial, msg.sender.as_deref(), Vec::new());
                            }
                            "DisplayPinCode" => {
                                if let Some(pin) = msg.body.get(1).and_then(Value::as_str) {
                                    showing_passkey = true;
                                    on_passkey(Some(BtPasskey {
                                        address: address.to_ascii_uppercase(),
                                        name: dev_name.clone(),
                                        passkey: pin.to_string(),
                                        entered: 0,
                                    }));
                                }
                                let _ = conn.reply_method_return(msg.serial, msg.sender.as_deref(), Vec::new());
                            }
                            "RequestConfirmation" | "AuthorizeService" => {
                                let _ = conn.reply_method_return(msg.serial, msg.sender.as_deref(), Vec::new());
                            }
                            "Cancel" | "Release" => {
                                on_passkey(None);
                                let _ = conn.reply_method_return(msg.serial, msg.sender.as_deref(), Vec::new());
                            }
                            _ => {
                                let _ = conn.reply_error(
                                    msg.serial,
                                    msg.sender.as_deref(),
                                    "org.bluez.Error.Rejected",
                                    "DisplayOnly agent",
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    on_passkey(None);
                    break Err(format!("D-Bus error during pairing: {e}"));
                }
            }
        };

        let _ = conn.call(
            "org.bluez",
            "/org/bluez",
            "org.bluez.AgentManager1",
            "UnregisterAgent",
            vec![Value::ObjectPath(AGENT_PATH.into())],
        );
        result
    }
}

impl Bluetooth for Bluez {
    fn state(&mut self) -> Result<BtState, String> {
        let adapter = self.read_adapter().map(|(_, info)| info);
        let audio_ready = gizlet_launcher::pipewire::current_audio_ready(&self.device_dir);
        let Some(adapter) = adapter else {
            return Ok(BtState {
                adapter: None,
                audio_ready,
                active_sink: None,
                devices: Vec::new(),
            });
        };
        if !Self::running() {
            return Ok(BtState {
                adapter: Some(adapter),
                audio_ready,
                active_sink: None,
                devices: Vec::new(),
            });
        }
        let cfg = gizlet_launcher::bt_remote::config::RemoteConfig::load(&self.device_dir);
        let mut devices = if let Some(dbus_devs) = dbus::bluez_devices(true, Some(&cfg)) {
            dbus_devs
        } else {
            let Ok(out) = Self::bluetoothctl(&["devices", "Paired"], 5) else {
                return Ok(BtState {
                    adapter: Some(adapter),
                    audio_ready,
                    active_sink: None,
                    devices: Vec::new(),
                });
            };
            gizlet_launcher::bluetooth::parse_bluetoothctl_devices(&out)
                .into_iter()
                .map(|(addr, fallback)| {
                    let mut dev = Self::device_info(&cfg, &addr, &fallback, true);
                    dev.paired = true;
                    dev
                })
                .collect()
        };
        let has_connected_speaker = devices.iter().any(|d| d.connected && d.kind == DeviceKind::Speaker);
        let active_sink = if audio_ready && has_connected_speaker {
            gizlet_launcher::pipewire::query_graph().ok().and_then(|g| {
                let sink = g.active_bluetooth_sink()?;
                let gizlet_launcher::pipewire::SinkKind::Bluetooth { mac, codec } = &sink.kind else {
                    return None;
                };
                Some(gizlet_launcher::bluetooth::ActiveBtAudio {
                    sink_name: sink.name.clone(),
                    mac: mac.clone(),
                    codec: codec.clone(),
                    sample_rate: sink.sample_rate,
                })
            })
        } else {
            None
        };
        for dev in &mut devices {
            dev.paired = true;
            dev.audio_output = dev.connected
                && active_sink
                    .as_ref()
                    .is_some_and(|s| s.mac.eq_ignore_ascii_case(&dev.address));
        }
        devices.sort_by(|a, b| {
            (!a.audio_output, !a.connected, a.kind.sort_rank(), a.name.to_lowercase())
                .cmp(&(!b.audio_output, !b.connected, b.kind.sort_rank(), b.name.to_lowercase()))
        });
        Ok(BtState {
            adapter: Some(adapter),
            audio_ready,
            active_sink,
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
        let _ = Self::bluetoothctl(&["--timeout", "12", "scan", "on"], 18);
        let cfg = gizlet_launcher::bt_remote::config::RemoteConfig::load(&self.device_dir);
        let all: Vec<BtDevice> = if let Some(dbus_devs) = dbus::bluez_devices(false, Some(&cfg)) {
            dbus_devs.into_iter().filter(|d| !d.paired).collect()
        } else {
            let out = Self::bluetoothctl(&["devices"], 5)?;
            gizlet_launcher::bluetooth::parse_bluetoothctl_devices(&out)
                .into_iter()
                .map(|(addr, fallback)| Self::device_info(&cfg, &addr, &fallback, false))
                .filter(|d| !d.paired)
                .collect()
        };
        Ok(gizlet_launcher::bluetooth::filter_and_sort_nearby(all, adapter.br_edr))
    }

    fn scan_guided(
        &mut self,
        cancel: &std::sync::atomic::AtomicBool,
        on_update: &mut dyn FnMut(Vec<BtDevice>),
    ) -> Result<Vec<BtDevice>, String> {
        use std::sync::atomic::Ordering;

        let Some((hci_idx, adapter)) = self.read_adapter() else {
            return Err("no Bluetooth adapter".into());
        };
        if !Self::running() {
            return Err("Bluetooth service is not running".into());
        }
        let _ = Self::bluetoothctl(&["power", "on"], 3);

        let mut dbus_conn = gizlet_launcher::dbus::Connection::connect_system(false).ok();
        let adapter_path = format!("/org/bluez/hci{hci_idx}");
        if let Some(ref mut c) = dbus_conn {
            let _ = c.call("org.bluez", &adapter_path, "org.bluez.Adapter1", "StartDiscovery", Vec::new());
        } else {
            let _ = Self::bluetoothctl(&["scan", "on"], 3);
        }

        let cfg = gizlet_launcher::bt_remote::config::RemoteConfig::load(&self.device_dir);
        let started = std::time::Instant::now();
        let mut last_snapshot: Vec<BtDevice> = Vec::new();
        while started.elapsed() < Duration::from_secs(30) && !cancel.load(Ordering::Acquire) {
            let candidates: Option<Vec<BtDevice>> = if let Some(dbus_devs) = dbus::bluez_devices(false, Some(&cfg)) {
                Some(
                    dbus_devs
                        .into_iter()
                        .filter(|d| !d.paired && d.kind != DeviceKind::Speaker)
                        .collect(),
                )
            } else if let Ok(out) = Self::bluetoothctl(&["devices"], 4) {
                Some(
                    gizlet_launcher::bluetooth::parse_bluetoothctl_devices(&out)
                        .into_iter()
                        .map(|(addr, fallback)| Self::device_info(&cfg, &addr, &fallback, false))
                        .filter(|d| !d.paired && d.kind != DeviceKind::Speaker)
                        .collect(),
                )
            } else {
                None
            };
            if let Some(all) = candidates {
                let list = gizlet_launcher::bluetooth::filter_and_sort_nearby(all, adapter.br_edr);
                if list != last_snapshot {
                    last_snapshot = list.clone();
                    on_update(list);
                }
            }
            for _ in 0..15 {
                if cancel.load(Ordering::Acquire) || started.elapsed() >= Duration::from_secs(30) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        if let Some(ref mut c) = dbus_conn {
            let _ = c.call("org.bluez", &adapter_path, "org.bluez.Adapter1", "StopDiscovery", Vec::new());
        } else {
            let _ = Self::bluetoothctl(&["scan", "off"], 3);
        }
        Ok(last_snapshot)
    }

    fn pair_and_connect(
        &mut self,
        address: &str,
        cancel: &std::sync::atomic::AtomicBool,
        on_passkey: &mut dyn FnMut(Option<BtPasskey>),
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;

        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let _ = Self::bluetoothctl(&["power", "on"], 3);
        let hci_idx = self.read_adapter().map(|(i, _)| i).unwrap_or(0);
        match Self::pair_via_dbus_display_agent(address, hci_idx, cancel, on_passkey) {
            Ok(()) => {}
            Err(err) if err.starts_with("D-Bus connect failed") => {
                if cancel.load(Ordering::Acquire) {
                    return Err("cancelled".into());
                }
                if let Err(b_err) = Self::bluetoothctl(&["--agent", "NoInputNoOutput", "pair", address], 20) {
                    if !b_err.contains("AlreadyExists") {
                        return Err(b_err);
                    }
                }
            }
            Err(err) => return Err(err),
        }
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        Self::bluetoothctl(&["trust", address], 5)?;
        Self::connect_idempotent(address)?;
        self.wait_for_audio_sync(address);
        Ok(())
    }

    fn connect(&mut self, address: &str) -> Result<(), String> {
        let _ = Self::bluetoothctl(&["power", "on"], 3);
        Self::connect_idempotent(address)?;
        self.wait_for_audio_sync(address);
        Ok(())
    }

    fn disconnect(&mut self, address: &str) -> Result<(), String> {
        Self::bluetoothctl(&["disconnect", address], 10)?;
        Ok(())
    }

    fn forget(&mut self, address: &str) -> Result<(), String> {
        Self::bluetoothctl(&["remove", address], 10)?;
        let mut cfg = gizlet_launcher::bt_remote::config::RemoteConfig::load(&self.device_dir);
        if cfg.remove(address) {
            let _ = cfg.save(&self.device_dir);
            gizlet_launcher::bt_remote::send_one_shot(&gizlet_launcher::bt_remote::DaemonCommand::Reload);
        }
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
        let on = gizlet_launcher::profiles::system_device_path("settings/switches/ssh").exists();
        let running = active("ssh");
        let keys = running.then(|| {
            fs::read_to_string(SSH_KEYS)
                .map(|t| t.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')).count())
                .unwrap_or(0)
        });
        let password = fs::read_to_string(gizlet_launcher::profiles::system_device_path("settings/ssh/password"))
            .ok()
            .filter(|p| !p.is_empty());
        Ok(SshState { on, running, keys, password })
    }

    fn set(&mut self, on: bool) -> Result<(), String> {
        switch("ssh", on)
    }

    fn set_password(&mut self, password: &str) -> Result<(), String> {
        run(SWITCH, &["ssh-password", password]).map(|_| ())
    }
}

#[derive(serde::Deserialize)]
struct UsbModeStatusJson {
    #[serde(default)]
    ports: Vec<UsbPortJson>,
}

#[derive(serde::Deserialize)]
struct UsbPortJson {
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    supported_modes: Vec<String>,
    #[serde(default)]
    default_mode: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    configured_mode: String,
    #[serde(default)]
    internal_role: Option<String>,
    #[serde(default)]
    quiesce_wifi: bool,
    #[serde(default)]
    controllers: Vec<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    iface: Option<String>,
    #[serde(default)]
    udc_state: Option<String>,
    #[serde(default)]
    cable_connected: bool,
    #[serde(default)]
    ipv4: Option<String>,
    #[serde(default)]
    ipv6_ll: Option<String>,
    #[serde(default)]
    gamepad_available: bool,
}

#[derive(serde::Deserialize)]
struct LegacyUsbDeviceStatusJson {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    iface: Option<String>,
    #[serde(default)]
    udc_state: Option<String>,
    #[serde(default)]
    cable_connected: bool,
    #[serde(default)]
    ipv4: Option<String>,
    #[serde(default)]
    ipv6_ll: Option<String>,
    #[serde(default)]
    gamepad_available: bool,
}

enum UsbPortsBackend {
    ModeHelper(PathBuf),
    /// Backward-compatibility backend for existing cards that received a
    /// Launcher OTA update while still running a read-only base with only
    /// `/usr/lib/gizlet/gizlet-usb-device`.
    LegacyDeviceHelper(PathBuf),
}

struct GizletUsbPorts {
    backend: UsbPortsBackend,
}

impl GizletUsbPorts {
    fn parse_ports(raw: &str) -> Result<Vec<UsbPortState>, String> {
        let parsed: UsbModeStatusJson =
            serde_json::from_str(raw.trim()).map_err(|e| e.to_string())?;
        let relay = gizlet_launcher::usb_relay::read_status().filter(|r| r.connected);
        Ok(parsed
            .ports
            .into_iter()
            .map(|p| {
                let supported_modes: Vec<UsbPortMode> = p
                    .supported_modes
                    .iter()
                    .filter_map(|m| UsbPortMode::parse(m))
                    .collect();
                let default_mode = UsbPortMode::parse(&p.default_mode)
                    .or_else(|| supported_modes.first().copied())
                    .unwrap_or(UsbPortMode::Disabled);
                let mode = UsbPortMode::parse(&p.mode).unwrap_or(default_mode);
                let configured_mode =
                    UsbPortMode::parse(&p.configured_mode).unwrap_or(default_mode);
                let is_dev = mode == UsbPortMode::Device;
                UsbPortState {
                    id: p.id,
                    label: if p.label.is_empty() { "otg".into() } else { p.label },
                    supported_modes,
                    default_mode,
                    mode,
                    configured_mode,
                    internal_role: p.internal_role,
                    quiesce_wifi: p.quiesce_wifi,
                    controllers: p.controllers,
                    error: p.error,
                    iface: p.iface,
                    udc_state: p.udc_state,
                    cable_connected: p.cable_connected,
                    ipv4: p.ipv4,
                    ipv6_ll: p.ipv6_ll,
                    relay_host: if is_dev { relay.as_ref().map(|r| r.host.clone()) } else { None },
                    relay_sharing: is_dev && relay.as_ref().is_some_and(|r| r.sharing),
                    gamepad_available: is_dev && (p.gamepad_available || gizlet_launcher::usb_gamepad::hid_available()),
                }
            })
            .collect())
    }

    fn parse_legacy_ports(raw: &str) -> Result<Vec<UsbPortState>, String> {
        let parsed: LegacyUsbDeviceStatusJson =
            serde_json::from_str(raw.trim()).map_err(|e| e.to_string())?;
        if !parsed.available {
            return Ok(Vec::new());
        }
        let awaiting_unplug = parsed.mode == "awaiting_unplug";
        let is_dev = parsed.mode == "device" || awaiting_unplug;
        let mode = if is_dev { UsbPortMode::Device } else { UsbPortMode::Host };
        let relay = gizlet_launcher::usb_relay::read_status().filter(|r| r.connected);
        Ok(vec![UsbPortState {
            id: "port-otg".into(),
            label: "otg".into(),
            supported_modes: vec![UsbPortMode::Host, UsbPortMode::Device],
            default_mode: UsbPortMode::Host,
            mode,
            configured_mode: mode,
            internal_role: None,
            quiesce_wifi: false,
            controllers: Vec::new(),
            error: awaiting_unplug.then(|| "cable_attached".into()),
            iface: parsed.iface,
            udc_state: parsed.udc_state,
            cable_connected: parsed.cable_connected,
            ipv4: parsed.ipv4,
            ipv6_ll: parsed.ipv6_ll,
            relay_host: if is_dev { relay.as_ref().map(|r| r.host.clone()) } else { None },
            relay_sharing: is_dev && relay.as_ref().is_some_and(|r| r.sharing),
            gamepad_available: is_dev && gizlet_launcher::usb_gamepad::hid_available(),
        }])
    }

    fn detect() -> Result<GizletUsbPorts, Missing> {
        Self::detect_with(Path::new(USB_MODE), Path::new(USB_DEVICE_LEGACY))
    }

    fn detect_with(mode_helper: &Path, legacy_helper: &Path) -> Result<GizletUsbPorts, Missing> {
        if mode_helper.exists() {
            let helper = mode_helper.to_string_lossy().into_owned();
            let out = match run(&helper, &["status"]) {
                Ok(out) => out,
                Err(err) => {
                    eprintln!("Gizlet launcher: gizlet-usb-mode status failed: {err}");
                    return Err(Missing::Error(err));
                }
            };
            let ports = match Self::parse_ports(&out) {
                Ok(ports) => ports,
                Err(err) => {
                    eprintln!(
                        "Gizlet launcher: gizlet-usb-mode status returned invalid JSON ({err}): {}",
                        out.trim()
                    );
                    return Err(Missing::Error(err));
                }
            };
            if ports.is_empty() {
                return Err(Missing::NoHardware);
            }
            return Ok(GizletUsbPorts { backend: UsbPortsBackend::ModeHelper(mode_helper.to_path_buf()) });
        }

        if legacy_helper.exists() {
            let helper = legacy_helper.to_string_lossy().into_owned();
            let out = match run(&helper, &["status"]) {
                Ok(out) => out,
                Err(err) => {
                    eprintln!("Gizlet launcher: gizlet-usb-device status failed: {err}");
                    return Err(Missing::Error(err));
                }
            };
            let ports = match Self::parse_legacy_ports(&out) {
                Ok(ports) => ports,
                Err(err) => {
                    eprintln!(
                        "Gizlet launcher: gizlet-usb-device status returned invalid JSON ({err}): {}",
                        out.trim()
                    );
                    return Err(Missing::Error(err));
                }
            };
            if ports.is_empty() {
                return Err(Missing::NoHardware);
            }
            return Ok(GizletUsbPorts {
                backend: UsbPortsBackend::LegacyDeviceHelper(legacy_helper.to_path_buf()),
            });
        }

        Err(Missing::NoHardware)
    }
}

impl UsbPorts for GizletUsbPorts {
    fn state(&mut self) -> Result<Vec<UsbPortState>, String> {
        match &self.backend {
            UsbPortsBackend::ModeHelper(path) => {
                let helper = path.to_string_lossy().into_owned();
                let out = run(&helper, &["status"])?;
                Self::parse_ports(&out)
            }
            UsbPortsBackend::LegacyDeviceHelper(path) => {
                let helper = path.to_string_lossy().into_owned();
                let out = run(&helper, &["status"])?;
                let parsed: LegacyUsbDeviceStatusJson =
                    serde_json::from_str(out.trim()).map_err(|e| e.to_string())?;
                if parsed.mode == "awaiting_unplug" {
                    let _ = run_status_for(Duration::from_secs(5), &helper, &["poll-unplug"]);
                    let refreshed = run(&helper, &["status"])?;
                    return Self::parse_legacy_ports(&refreshed);
                }
                Self::parse_legacy_ports(&out)
            }
        }
    }

    fn set_mode(&mut self, port_id: &str, mode: UsbPortMode) -> Result<(), UsbModeError> {
        match &self.backend {
            UsbPortsBackend::ModeHelper(path) => {
                let helper = path.to_string_lossy().into_owned();
                let mode_str = mode.as_str();
                let (status, _out, err) =
                    run_status_for(Duration::from_secs(25), &helper, &["set", port_id, mode_str])
                        .map_err(UsbModeError::Message)?;
                if status.success() {
                    return Ok(());
                }
                let stderr = err.trim();
                match stderr {
                    "usb_hub_conflict" => return Err(UsbModeError::UsbHubConflict),
                    "unsupported_onboard_device" => {
                        return Err(UsbModeError::UnsupportedOnboardDevice)
                    }
                    "device_cable_attached" => return Err(UsbModeError::DeviceCableAttached),
                    "wifi_quiesce_failed" => return Err(UsbModeError::WifiQuiesceFailed),
                    _ => {}
                }
                match status.code() {
                    Some(4) => Err(UsbModeError::CableAttached),
                    Some(6) => Err(UsbModeError::WifiQuiesceFailed),
                    Some(8) => Err(UsbModeError::StorageBusy),
                    Some(9) => Err(UsbModeError::UsbHubConflict),
                    Some(10) => Err(UsbModeError::UnsupportedOnboardDevice),
                    Some(11) => Err(UsbModeError::DeviceCableAttached),
                    Some(3) => Err(UsbModeError::UnsupportedMode),
                    Some(5) => {
                        if stderr.is_empty()
                            || matches!(stderr, "no_role_switch" | "no_udc" | "role_switch_failed")
                        {
                            Err(UsbModeError::NoHardware)
                        } else {
                            Err(UsbModeError::Message(stderr.to_string()))
                        }
                    }
                    _ => Err(UsbModeError::Message(if stderr.is_empty() {
                        format!("gizlet-usb-mode set {port_id} {mode_str} failed")
                    } else {
                        stderr.to_string()
                    })),
                }
            }
            UsbPortsBackend::LegacyDeviceHelper(path) => {
                let helper = path.to_string_lossy().into_owned();
                let arg = match mode {
                    UsbPortMode::Device => "on",
                    UsbPortMode::Host => "off",
                    UsbPortMode::Disabled => return Err(UsbModeError::UnsupportedMode),
                };
                let (status, _out, err) =
                    run_status_for(Duration::from_secs(25), &helper, &[arg])
                        .map_err(UsbModeError::Message)?;
                if status.success() {
                    return Ok(());
                }
                let stderr = err.trim();
                match status.code() {
                    Some(4) if mode == UsbPortMode::Host => Err(UsbModeError::CableAttached),
                    Some(3) => Err(UsbModeError::NoHardware),
                    _ => Err(UsbModeError::Message(if stderr.is_empty() {
                        format!("gizlet-usb-device {arg} failed")
                    } else {
                        stderr.to_string()
                    })),
                }
            }
        }
    }
}

/// The time zone through `gizlet-switch`; manual time, RTC sync and NTP mode
/// through `gizlet_launcher::manual_time` so OTA updates work without rootfs changes.
struct GizletClock {
    prefix: PathBuf,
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
        let prefix = PathBuf::from(gizlet_launcher::profiles::system_data_root());
        Ok(GizletClock {
            auto: AutoZone::new(prefix.join("device/settings")),
            prefix,
        })
    }

    fn apply_automatic(&self, network: &[Link], stored: &str) -> AutoTimeZone {
        use gizlet_launcher::{network, sites};

        let usb_online = gizlet_launcher::usb_relay::read_status().is_some_and(|r| r.connected && r.sharing);
        if network.is_empty() && !usb_online {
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
        let cfg = gizlet_launcher::manual_time::load_config(&self.prefix);
        let stored = fs::read_to_string(self.prefix.join("device/settings/timezone"))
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
            synced: cfg.auto_sync && Path::new(TIME_SYNCED).exists(),
            auto_sync: cfg.auto_sync,
            can_set_time: unsafe { libc::geteuid() } == 0,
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

    fn set_time(&mut self, epoch_secs: i64) -> Result<bool, String> {
        use gizlet_launcher::manual_time;

        if !manual_time::is_valid_epoch(epoch_secs) {
            return Err(format!("timestamp out of supported range: {epoch_secs}"));
        }
        if !Path::new("/run/gizlet-data.ready").is_file() {
            return Err("the data partition is not mounted".into());
        }
        let was_auto = manual_time::load_config(&self.prefix).auto_sync;
        // Stop NTP before updating the kernel wall clock so it cannot race and overwrite it.
        if let Err(err) = manual_time::set_timesyncd_active(false) {
            eprintln!("gizlet: cannot stop systemd-timesyncd before setting manual time: {err}");
        }
        let rtc_synced = manual_time::apply_system_time(epoch_secs)?;
        crate::clock::invalidate_time();
        let cfg = manual_time::ClockConfig {
            auto_sync: false,
            saved_epoch: Some(epoch_secs),
            rtc_synced,
        };
        if let Err(err) = manual_time::save_config(&self.prefix, &cfg) {
            return Err(format!("clock set, but failed to persist settings: {err}"));
        }
        manual_time::mark_restored(&manual_time::clock_stamp_path(&self.prefix));
        Ok(was_auto)
    }

    fn set_auto_sync(&mut self, on: bool) -> Result<(), String> {
        use gizlet_launcher::manual_time;

        if !Path::new("/run/gizlet-data.ready").is_file() {
            return Err("the data partition is not mounted".into());
        }
        if on {
            let previous = manual_time::load_config(&self.prefix);
            let cfg = manual_time::ClockConfig { auto_sync: true, saved_epoch: None, rtc_synced: false };
            // Clear the time-manual marker before starting systemd-timesyncd so its
            // ConditionPathExists drop-in allows startup immediately.
            manual_time::save_config(&self.prefix, &cfg).map_err(|e| e.to_string())?;
            if let Err(err) = manual_time::set_timesyncd_active(true) {
                let _ = manual_time::save_config(&self.prefix, &previous);
                return Err(err);
            }
        } else {
            let now = manual_time::current_unix_epoch();
            let saved_epoch = manual_time::is_valid_epoch(now).then_some(now);
            let rtc_synced = saved_epoch.is_some_and(|t| {
                manual_time::read_rtc_utc().is_some_and(|r| (r - t).abs() <= 60)
            });
            let cfg = manual_time::ClockConfig { auto_sync: false, saved_epoch, rtc_synced };
            manual_time::save_config(&self.prefix, &cfg).map_err(|e| e.to_string())?;
            if let Err(err) = manual_time::set_timesyncd_active(false) {
                eprintln!("gizlet: cannot stop systemd-timesyncd: {err}");
            }
        }
        manual_time::mark_restored(&manual_time::clock_stamp_path(&self.prefix));
        crate::clock::invalidate_time();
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
        if matches!(action, PowerAction::Sleep | PowerAction::Reboot | PowerAction::PowerOff) {
            let prefix = PathBuf::from(gizlet_launcher::profiles::system_data_root());
            gizlet_launcher::manual_time::save_current_if_manual(&prefix);
        }
        let args: &[&str] = match action {
            PowerAction::Sleep => &["kill", "--kill-whom=main", "--signal=SIGUSR1", "gizlet-power.service"],
            PowerAction::Reboot => &["reboot"],
            PowerAction::PowerOff => &["poweroff"],
        };
        run("systemctl", args).map(|_| ())
    }
}

struct LinuxFreqScaling {
    state: FreqState,
}

impl LinuxFreqScaling {
    fn detect() -> Option<Self> {
        gizlet_launcher::freq::detect_on_device().map(|state| Self { state })
    }
}

impl FreqScaling for LinuxFreqScaling {
    fn state(&mut self) -> FreqState {
        self.state.clone()
    }

    fn save(&mut self, ranges: FreqRanges) -> Result<(), String> {
        let mut next = self.state.clone();
        if !next.apply_configured(ranges) {
            return Err("invalid clock frequency range for this board".into());
        }
        if next.is_default() {
            gizlet_launcher::freq::reset_on_device().map_err(|e| e.to_string())?;
        } else {
            gizlet_launcher::freq::save_on_device(&next).map_err(|e| e.to_string())?;
        }
        self.state = next;
        Ok(())
    }

    fn refresh(&mut self) {
        let _ = gizlet_launcher::freq::refresh_on_device(&mut self.state);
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

    #[test]
    fn falls_back_to_legacy_usb_device_helper_for_ota_on_older_base() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "gizlet-legacy-usb-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let state_file = dir.join("mode");
        let cable_file = dir.join("cable");
        fs::write(&state_file, "host\n").unwrap();
        fs::write(&cable_file, "0\n").unwrap();

        let legacy_script = dir.join("gizlet-usb-device");
        let body = format!(
            r#"#!/bin/sh
set -eu
STATE="{state}"
CABLE="{cable}"
case "${{1:-}}" in
    status)
        m=$(cat "$STATE")
        c=$(cat "$CABLE")
        cb=false
        [ "$c" = "1" ] && cb=true
        printf '{{"available":true,"mode":"%s","iface":"usb0","udc_state":"configured","cable_connected":%s,"ipv4":"169.254.1.2","ipv6_ll":"fe80::2"}}\n' "$m" "$cb"
        ;;
    on)
        printf 'device\n' > "$STATE"
        ;;
    off)
        if [ "$(cat "$CABLE")" = "1" ]; then
            printf 'awaiting_unplug\n' > "$STATE"
            echo 'cable_attached' >&2
            exit 4
        fi
        printf 'host\n' > "$STATE"
        ;;
    poll-unplug)
        if [ "$(cat "$STATE")" = "awaiting_unplug" ] && [ "$(cat "$CABLE")" = "0" ]; then
            printf 'host\n' > "$STATE"
        fi
        ;;
    *)
        exit 2
        ;;
esac
"#,
            state = state_file.display(),
            cable = cable_file.display(),
        );
        fs::write(&legacy_script, body).unwrap();
        fs::set_permissions(&legacy_script, fs::Permissions::from_mode(0o755)).unwrap();

        let missing_new = dir.join("gizlet-usb-mode-absent");
        let mut ports = GizletUsbPorts::detect_with(&missing_new, &legacy_script).unwrap();

        let initial = ports.state().unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].id, "port-otg");
        assert_eq!(initial[0].mode, UsbPortMode::Host);
        assert_eq!(initial[0].supported_modes, vec![UsbPortMode::Host, UsbPortMode::Device]);

        // Disabled is unsupported on legacy gizlet-usb-device bases.
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Disabled),
            Err(UsbModeError::UnsupportedMode)
        );

        // Switch to Device mode succeeds via `gizlet-usb-device on`.
        ports.set_mode("port-otg", UsbPortMode::Device).unwrap();
        let dev_state = ports.state().unwrap();
        assert_eq!(dev_state[0].mode, UsbPortMode::Device);
        assert_eq!(dev_state[0].ipv4.as_deref(), Some("169.254.1.2"));

        // Switching back to Host while cable is attached returns CableAttached and awaits unplug.
        fs::write(&cable_file, "1\n").unwrap();
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Host),
            Err(UsbModeError::CableAttached)
        );
        let waiting = ports.state().unwrap();
        assert_eq!(waiting[0].mode, UsbPortMode::Device);
        assert_eq!(waiting[0].error.as_deref(), Some("cable_attached"));

        // Once unplugged, status() invokes poll-unplug and recovers cleanly to Host.
        fs::write(&cable_file, "0\n").unwrap();
        let recovered = ports.state().unwrap();
        assert_eq!(recovered[0].mode, UsbPortMode::Host);
        assert_eq!(recovered[0].error, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn usb_ports_mode_helper_distinguishes_onboard_conflict_errors() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "gizlet-usb-mode-errors-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let err_file = dir.join("err");
        let mode_script = dir.join("gizlet-usb-mode");
        let body = format!(
            r#"#!/bin/sh
set -eu
ERR="{err}"
case "${{1:-}}" in
    status)
        e=$(cat "$ERR" 2>/dev/null || true)
        if [ -n "$e" ]; then
            ej="\"$e\""
        else
            ej="null"
        fi
        printf '{{"ports":[{{"id":"port-otg","label":"otg","supported_modes":["disabled","host","device"],"default_mode":"disabled","mode":"disabled","configured_mode":"disabled","internal_role":"wifi","quiesce_wifi":true,"onboard_device":"hub 1a40:0101","controllers":["ff300000.usb"],"error":%s,"iface":null,"udc_state":null,"cable_connected":false,"ipv4":null,"ipv6_ll":null,"gamepad_available":false}}]}}\n' "$ej"
        ;;
    set)
        e=$(cat "$ERR" 2>/dev/null || true)
        case "$e" in
            usb_hub_conflict)
                echo 'usb_hub_conflict' >&2
                exit 9
                ;;
            unsupported_onboard_device)
                echo 'unsupported_onboard_device' >&2
                exit 10
                ;;
            device_cable_attached)
                echo 'device_cable_attached' >&2
                exit 11
                ;;
            wifi_quiesce_failed)
                echo 'wifi_quiesce_failed' >&2
                exit 6
                ;;
            not_host)
                echo 'not_host' >&2
                exit 5
                ;;
            *)
                exit 0
                ;;
        esac
        ;;
    *)
        exit 2
        ;;
esac
"#,
            err = err_file.display(),
        );
        fs::write(&mode_script, body).unwrap();
        fs::set_permissions(&mode_script, fs::Permissions::from_mode(0o755)).unwrap();

        let missing_legacy = dir.join("gizlet-usb-device-absent");
        let mut ports = GizletUsbPorts::detect_with(&mode_script, &missing_legacy).unwrap();

        fs::write(&err_file, "usb_hub_conflict").unwrap();
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Device),
            Err(UsbModeError::UsbHubConflict)
        );
        assert_eq!(ports.state().unwrap()[0].error.as_deref(), Some("usb_hub_conflict"));

        fs::write(&err_file, "unsupported_onboard_device").unwrap();
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Device),
            Err(UsbModeError::UnsupportedOnboardDevice)
        );
        assert_eq!(
            ports.state().unwrap()[0].error.as_deref(),
            Some("unsupported_onboard_device")
        );

        fs::write(&err_file, "device_cable_attached").unwrap();
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Device),
            Err(UsbModeError::DeviceCableAttached)
        );
        assert_eq!(
            ports.state().unwrap()[0].error.as_deref(),
            Some("device_cable_attached")
        );

        fs::write(&err_file, "wifi_quiesce_failed").unwrap();
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Device),
            Err(UsbModeError::WifiQuiesceFailed)
        );

        fs::write(&err_file, "not_host").unwrap();
        assert_eq!(
            ports.set_mode("port-otg", UsbPortMode::Device),
            Err(UsbModeError::Message("not_host".into()))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wifi_link_from_iwd_requires_connected_state_for_ssid() {
        let connected = wifi_link_from_iwd(Some("connected"), Some("Home".into()), Some(84));
        assert_eq!(connected.ssid.as_deref(), Some("Home"));
        assert_eq!(connected.connecting, None);
        assert_eq!(connected.signal, Some(84));
        assert_eq!(connected.active_ssid(), Some("Home"));

        for pending in ["connecting", "connecting (netconfig)", "roaming"] {
            let link = wifi_link_from_iwd(Some(pending), Some("SKYdai1".into()), Some(92));
            assert_eq!(link.ssid, None, "state {pending:?} must not populate connected ssid");
            assert_eq!(link.connecting.as_deref(), Some("SKYdai1"));
            assert_eq!(link.signal, None);
            assert_eq!(link.active_ssid(), Some("SKYdai1"));
        }

        for idle in [Some("disconnected"), Some("disconnecting"), None] {
            let link = wifi_link_from_iwd(idle, Some("SKYdai1".into()), Some(92));
            assert_eq!(link, WifiLink::default());
        }
    }

    #[test]
    fn parse_iwctl_station_show_distinguishes_connecting_from_connected() {
        // Exact state seen during an iwd DHCP loop: Connected network is already
        // populated while State is still `connecting` / `connecting (netconfig)`.
        let connecting_out = "\
                                 Station: wlan0
--------------------------------------------------------------------------------
  Settable  Property              Value
--------------------------------------------------------------------------------
            Scanning              no
            State                 connecting (netconfig)
            Connected network     SKYdai1
            ConnectedBss          aa:bb:cc:dd:ee:ff
            Frequency             2437
            RSSI                  -54 dBm
";
        let link = parse_iwctl_station_show(connecting_out);
        assert_eq!(link.ssid, None);
        assert_eq!(link.connecting.as_deref(), Some("SKYdai1"));
        assert_eq!(link.signal, None);

        let connected_out = "\
                                 Station: wlan0
--------------------------------------------------------------------------------
  Settable  Property              Value
--------------------------------------------------------------------------------
            Scanning              no
            State                 connected
            Connected network     My Home WiFi
            RSSI                  -60 dBm
";
        let link = parse_iwctl_station_show(connected_out);
        assert_eq!(link.ssid.as_deref(), Some("My Home WiFi"));
        assert_eq!(link.connecting, None);
        assert_eq!(link.signal, Some(80));
    }
}
