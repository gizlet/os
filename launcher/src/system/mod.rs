//! The device around the launcher. Every peripheral is detected at runtime;
//! what is missing is reported as [`Missing`], so a page can say so instead
//! of failing.
//!
//! Device access runs on one worker thread: pages send [`Request`]s and poll
//! [`Event`]s once a frame, so slow commands such as a Wi-Fi scan never stop
//! drawing. `GIZLET_FAKE_DEVICES=1` simulates every device, for working on
//! the interface on a computer.

mod fake;
mod info;
mod load;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub mod volume_keys;
#[cfg(not(target_os = "linux"))]
mod other;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod timezone;
mod util;

pub use info::{Info, Storage};
pub use gizlet_launcher::bluetooth::{AdapterInfo, BtDevice, BtState, DeviceKind};
pub use gizlet_launcher::network::{Kind as LinkKind, Link};
pub use gizlet_launcher::usb::UsbDevice;
pub use load::{Load, LoadMeter};

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// Why a device cannot be used.
#[derive(Clone, Debug, PartialEq)]
pub enum Missing {
    /// No such hardware was found.
    NoHardware,
    /// The hardware exists but the named system component is absent.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NoService(&'static str),
    /// The operating system manages this itself, as on a desktop.
    ManagedBySystem,
    /// Detected but failing.
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Charge {
    Charging,
    Discharging,
    Full,
    /// On external power but not charging, as when the charger is too weak.
    Plugged,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub charge: Charge,
    /// Milliwatts leaving the battery, or entering it while charging, when the
    /// gauge reports them.
    pub power_mw: Option<u32>,
    /// Minutes until empty at the present draw, while on battery.
    pub minutes_left: Option<u32>,
}

impl Battery {
    /// On external power: charging, full or plugged in.
    pub fn charging(self) -> bool {
        self.charge != Charge::Discharging
    }
}

/// The battery's state from its `status`. "Not charging" means external
/// power, and the R36S's RK817 reports it, with its charger offline, while it
/// charges: then the current flowing in decides.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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

#[cfg(test)]
mod charge_tests {
    use super::*;

    #[test]
    fn reads_the_charge_state() {
        assert_eq!(charge_state(Some("Charging"), false, false), Charge::Charging);
        assert_eq!(charge_state(Some("Full"), true, false), Charge::Full);
        // The RK817 while it charges, and with a charger too weak to.
        assert_eq!(charge_state(Some("Not charging"), false, true), Charge::Charging);
        assert_eq!(charge_state(Some("Not charging"), false, false), Charge::Plugged);
        assert_eq!(charge_state(Some("Discharging"), true, true), Charge::Charging);
        assert_eq!(charge_state(Some("Discharging"), false, false), Charge::Discharging);
        assert_eq!(charge_state(Some("Discharging"), false, true), Charge::Discharging, "status wins without a supply");
        assert_eq!(charge_state(None, false, false), Charge::Discharging);
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct WifiLink {
    pub ssid: Option<String>,
    /// 0–100.
    pub signal: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct WifiState {
    /// The Wi-Fi service is running.
    pub on: bool,
    /// A wireless adapter is present.
    pub adapter: bool,
    pub link: WifiLink,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WifiNetwork {
    pub ssid: String,
    /// 0–100.
    pub signal: u8,
    pub secured: bool,
    pub known: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SshState {
    /// Turned on in the launcher; it starts again at boot.
    pub on: bool,
    pub running: bool,
    /// Public keys accepted, once the server has started.
    pub keys: Option<usize>,
    /// root's password for ssh logins, when one is set.
    pub password: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ClockState {
    /// The time zone, as a name under /usr/share/zoneinfo such as `Asia/Shanghai`.
    pub zone: String,
    pub automatic: Option<AutoTimeZone>,
    /// Network time (systemd-timesyncd) has set the clock since boot.
    pub synced: bool,
}

pub const AUTO_TIME_ZONE: &str = "auto";

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub enum AutoTimeZone {
    Detecting,
    Unavailable,
    Applied,
    Failed(String),
}

impl ClockState {
    pub fn zone_selection(&self) -> &str {
        if self.automatic.is_some() { AUTO_TIME_ZONE } else { &self.zone }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Sleep,
    Reboot,
    PowerOff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollTier {
    /// Home / Games / Apps / Store: lightweight 4 s polling; heavy USB/SSH/Clock/Storage every 20 s.
    Idle,
    /// Settings open: full refresh on enter and every 4 s while active.
    Settings,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Refresh,
    SetTier(PollTier),
    WifiPower(bool),
    WifiScan,
    WifiConnect { ssid: String, passphrase: Option<String> },
    WifiDisconnect,
    WifiForget(String),
    BtScan,
    BtPair(String),
    BtConnect(String),
    BtDisconnect(String),
    BtForget(String),
    SetBrightness(f32),
    SetVolume(f32),
    Ssh(bool),
    SshPassword(String),
    TimeZone(String),
    /// A name for the device, or an empty one to go back to the default.
    Hostname(String),
    Power(PowerAction),
}

#[derive(Clone, Debug)]
pub enum Event {
    Snapshot(Box<Snapshot>),
    /// Fast-lane brightness update without waiting on or triggering a slow radio snapshot.
    Brightness { value: Result<f32, Missing>, sets: u64 },
    /// Fast-lane volume update without waiting on or triggering a slow radio snapshot.
    VolumeLevel { value: Result<f32, Missing>, sets: u64 },
    /// The output volume was just set, so a sound played now is heard at the new level.
    Volume,
    WifiNetworks(Result<Vec<WifiNetwork>, String>),
    WifiConnect { ssid: String, result: Result<(), String> },
    BtNearby(Result<Vec<BtDevice>, String>),
    BtAction { address: String, result: Result<(), String> },
    Failed(String),
}

/// Everything the pages show about the device.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub battery: Result<Battery, Missing>,
    pub brightness: Result<f32, Missing>,
    pub volume: Result<f32, Missing>,
    pub wifi: Result<WifiState, Missing>,
    pub bluetooth: Result<BtState, Missing>,
    pub ssh: Result<SshState, Missing>,
    pub clock: Result<ClockState, Missing>,
    pub power: Vec<PowerAction>,
    pub info: Info,
    pub load: Load,
    /// The device's name now; `NAME.local` on the network where it can be renamed.
    pub hostname: String,
    /// The launcher can rename the device.
    pub can_rename: bool,
    /// The connected interfaces, physical ones first.
    pub network: Vec<Link>,
    /// Connected USB peripherals, excluding internal root hubs.
    pub usb: Vec<UsbDevice>,
    pub storage: Option<Storage>,
    pub simulated: bool,
    /// The `SetBrightness` and `SetVolume` requests the worker had received
    /// when it took this snapshot. A page that has sent more keeps its own
    /// value: the snapshot was read before the latest change reached the device.
    pub brightness_sets: u64,
    pub volume_sets: u64,
}

impl Snapshot {
    /// The address to reach the device at: the first connection's.
    pub fn ip(&self) -> Option<String> {
        self.network.iter().find_map(Link::address).map(|address| address.to_string())
    }
}

pub trait BatterySource: Send {
    fn read(&mut self) -> Result<Battery, Missing>;
}

/// A 0–1 control such as the backlight or the output volume.
pub trait Level: Send {
    fn get(&mut self) -> Option<f32>;
    fn set(&mut self, value: f32) -> Result<(), String>;
}

pub trait Wifi: Send {
    fn state(&mut self) -> Result<WifiState, String>;
    fn power(&mut self, on: bool) -> Result<(), String>;
    fn scan(&mut self) -> Result<Vec<WifiNetwork>, String>;
    fn connect(&mut self, ssid: &str, passphrase: Option<&str>) -> Result<(), String>;
    fn disconnect(&mut self) -> Result<(), String>;
    fn forget(&mut self, ssid: &str) -> Result<(), String>;
}

pub trait Bluetooth: Send {
    fn state(&mut self) -> Result<BtState, String>;
    fn scan(&mut self) -> Result<Vec<BtDevice>, String>;
    fn pair_and_connect(&mut self, address: &str) -> Result<(), String>;
    fn connect(&mut self, address: &str) -> Result<(), String>;
    fn disconnect(&mut self, address: &str) -> Result<(), String>;
    fn forget(&mut self, address: &str) -> Result<(), String>;
}

pub trait Ssh: Send {
    fn state(&mut self) -> Result<SshState, String>;
    fn set(&mut self, on: bool) -> Result<(), String>;
    fn set_password(&mut self, password: &str) -> Result<(), String>;
}

pub trait Power: Send {
    fn actions(&self) -> Vec<PowerAction>;
    fn run(&mut self, action: PowerAction) -> Result<(), String>;
}

pub trait Clock: Send {
    fn state(&mut self, network: &[Link]) -> Result<ClockState, String>;
    fn set_zone(&mut self, zone: &str) -> Result<(), String>;
}

/// The device's name, kept across reboots.
pub trait Host: Send {
    fn name(&mut self) -> String;
    /// Sets a name [`valid_hostname`] accepts, or the default for an empty one.
    fn set_name(&mut self, name: &str) -> Result<(), String>;
}

/// One DNS label, as `gizlet-switch hostname` accepts it once lowercased: 1 to
/// 63 letters, digits and hyphens, neither starting nor ending with a hyphen.
pub fn valid_hostname(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

pub struct Devices {
    pub battery: Box<dyn BatterySource>,
    pub backlight: Result<Box<dyn Level>, Missing>,
    pub volume: Result<Box<dyn Level>, Missing>,
    pub wifi: Result<Box<dyn Wifi>, Missing>,
    pub bluetooth: Result<Box<dyn Bluetooth>, Missing>,
    pub ssh: Result<Box<dyn Ssh>, Missing>,
    pub clock: Result<Box<dyn Clock>, Missing>,
    /// None where the system names itself.
    pub host: Option<Box<dyn Host>>,
    pub power: Option<Box<dyn Power>>,
    pub simulated: bool,
    pub load: LoadMeter,
}

impl Devices {
    fn detect() -> Devices {
        if std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1") {
            return fake::devices();
        }
        #[cfg(target_os = "linux")]
        return linux::devices();
        #[cfg(not(target_os = "linux"))]
        return other::devices();
    }
}

use std::sync::{Arc, Mutex};

enum FastCmd {
    SetBrightness(f32),
    SetVolume(f32),
    /// Records an out-of-process volume change (e.g. hardware volume keys) in
    /// `SharedLevels` without re-writing the mixer, keeping `volume_sets` in
    /// lockstep with `App::volume_sent`.
    ExternalVolume(f32),
    Power(PowerAction),
    SyncVolume,
    /// Re-reads hardware backlight and volume into `SharedLevels` so external
    /// changes (volume keys, SSH `amixer`, sysfs) never stay stale.
    RefreshLevels,
}

enum Dispatch {
    Dual {
        fast: Sender<FastCmd>,
        slow: Sender<Request>,
    },
    #[cfg(test)]
    Test(Sender<Request>),
}

/// The handle to the dual-lane device workers:
/// - **Fast Control Lane** (`system-fast`): backlight, volume, and power (< 1 ms, never blocked by radio scans).
/// - **Slow Radio/Monitor Lane** (`system-slow`): Wi-Fi, Bluetooth, SSH, Clock, USB, Storage, Battery.
pub struct System {
    dispatch: Dispatch,
    rx: Receiver<Event>,
}

impl System {
    #[cfg(test)]
    pub fn for_test() -> (Self, Receiver<Request>) {
        let (tx, requests) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        (Self { dispatch: Dispatch::Test(tx), rx }, requests)
    }

    /// Detects devices and starts both fast and slow workers. `storage_root` is the folder whose disk is reported.
    pub fn start(storage_root: PathBuf) -> System {
        let (fast_tx, fast_rx) = mpsc::channel::<FastCmd>();
        let (slow_tx, slow_rx) = mpsc::channel::<Request>();
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let fast_tx_for_slow = fast_tx.clone();
        std::thread::Builder::new()
            .name("system-init".into())
            .spawn(move || start_workers(Devices::detect(), storage_root, fast_rx, slow_rx, fast_tx_for_slow, ev_tx))
            .expect("spawn the system workers");
        System { dispatch: Dispatch::Dual { fast: fast_tx, slow: slow_tx }, rx: ev_rx }
    }

    pub fn send(&self, request: Request) {
        match &self.dispatch {
            #[cfg(test)]
            Dispatch::Test(tx) => {
                let _ = tx.send(request);
            }
            Dispatch::Dual { fast, slow } => match request {
                Request::SetBrightness(v) => {
                    let _ = fast.send(FastCmd::SetBrightness(v));
                }
                Request::SetVolume(v) => {
                    let _ = fast.send(FastCmd::SetVolume(v));
                }
                Request::Power(action) => {
                    let _ = fast.send(FastCmd::Power(action));
                }
                other => {
                    let _ = slow.send(other);
                }
            },
        }
    }

    /// Synchronizes an out-of-process volume change (such as `gizlet-volume-keys`)
    /// into the fast worker's cached `SharedLevels` so subsequent snapshots never
    /// revert the slider to a stale level.
    #[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
    pub fn sync_external_volume(&self, level: f32) {
        match &self.dispatch {
            Dispatch::Dual { fast, .. } => {
                let _ = fast.send(FastCmd::ExternalVolume(level));
            }
            #[cfg(test)]
            Dispatch::Test(_) => {}
        }
    }

    pub fn poll(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }
}

/// A snapshot taken now, for `--probe`.
pub fn probe(storage_root: PathBuf) -> Snapshot {
    snapshot(&mut Devices::detect(), &Info::detect(), &storage_root)
}

const REFRESH: Duration = Duration::from_secs(4);
/// On Idle pages, heavy subsystems (USB/SSH/Clock/Storage/Hostname) refresh every 5 ticks (20 s).
const IDLE_HEAVY_TICKS: u32 = 5;

struct SharedLevels {
    brightness: Result<f32, Missing>,
    volume: Result<f32, Missing>,
    brightness_sets: u64,
    volume_sets: u64,
}

struct FastDevices {
    backlight: Result<Box<dyn Level>, Missing>,
    volume: Result<Box<dyn Level>, Missing>,
    power: Option<Box<dyn Power>>,
}

struct SlowDevices {
    battery: Box<dyn BatterySource>,
    wifi: Result<Box<dyn Wifi>, Missing>,
    bluetooth: Result<Box<dyn Bluetooth>, Missing>,
    ssh: Result<Box<dyn Ssh>, Missing>,
    clock: Result<Box<dyn Clock>, Missing>,
    host: Option<Box<dyn Host>>,
    power_actions: Vec<PowerAction>,
    simulated: bool,
    load: LoadMeter,
}

struct CachedHeavy {
    usb: Vec<UsbDevice>,
    ssh: Result<SshState, Missing>,
    clock: Result<ClockState, Missing>,
    hostname: String,
    storage: Option<Storage>,
    populated: bool,
}

impl Default for CachedHeavy {
    fn default() -> Self {
        Self {
            usb: Vec::new(),
            ssh: Err(Missing::NoHardware),
            clock: Err(Missing::NoHardware),
            hostname: String::new(),
            storage: None,
            populated: false,
        }
    }
}

fn level(dev: &mut Result<Box<dyn Level>, Missing>) -> Result<f32, Missing> {
    match dev {
        Ok(l) => l.get().ok_or(Missing::Error("unreadable".into())),
        Err(m) => Err(m.clone()),
    }
}

fn snapshot(dev: &mut Devices, info: &Info, storage_root: &std::path::Path) -> Snapshot {
    let wifi = match &mut dev.wifi {
        Ok(w) => w.state().map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    // Read Bluetooth before volume so `/run/gizlet-asound.conf` reflects any
    // speaker that connected or disconnected before we sample the output level.
    let bluetooth = match &mut dev.bluetooth {
        Ok(b) => b.state().map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    let network = if dev.simulated { fake::network(&wifi) } else { gizlet_launcher::network::links() };
    let clock = match &mut dev.clock {
        Ok(c) => c.state(&network).map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    Snapshot {
        battery: dev.battery.read(),
        brightness: level(&mut dev.backlight),
        volume: level(&mut dev.volume),
        network,
        usb: if dev.simulated { fake::usb_devices() } else { gizlet_launcher::usb::devices() },
        wifi,
        bluetooth,
        ssh: match &mut dev.ssh {
            Ok(s) => s.state().map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        },
        clock,
        power: dev.power.as_ref().map(|p| p.actions()).unwrap_or_default(),
        info: info.clone(),
        load: dev.load.read(dev.simulated),
        // Read each time: it may be changed over ssh, or by a Wi-Fi adapter appearing.
        hostname: dev.host.as_mut().map_or_else(info::hostname, |h| h.name()),
        can_rename: dev.host.is_some(),
        storage: if dev.simulated { Some(fake::STORAGE) } else { info::storage(storage_root) },
        simulated: dev.simulated,
        brightness_sets: 0,
        volume_sets: 0,
    }
}

fn slow_snapshot(
    dev: &mut SlowDevices,
    info: &Info,
    storage_root: &std::path::Path,
    levels: &Arc<Mutex<SharedLevels>>,
    heavy: &mut CachedHeavy,
    full_heavy: bool,
) -> Snapshot {
    let wifi = match &mut dev.wifi {
        Ok(w) => w.state().map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    let bluetooth = match &mut dev.bluetooth {
        Ok(b) => b.state().map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    let network = if dev.simulated { fake::network(&wifi) } else { gizlet_launcher::network::links() };
    if full_heavy || !heavy.populated {
        heavy.clock = match &mut dev.clock {
            Ok(c) => c.state(&network).map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        };
        heavy.usb = if dev.simulated { fake::usb_devices() } else { gizlet_launcher::usb::devices() };
        heavy.ssh = match &mut dev.ssh {
            Ok(s) => s.state().map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        };
        heavy.hostname = dev.host.as_mut().map_or_else(info::hostname, |h| h.name());
        heavy.storage = if dev.simulated { Some(fake::STORAGE) } else { info::storage(storage_root) };
        heavy.populated = true;
    }
    let (brightness, volume, brightness_sets, volume_sets) = {
        let g = levels.lock().unwrap_or_else(|e| e.into_inner());
        (g.brightness.clone(), g.volume.clone(), g.brightness_sets, g.volume_sets)
    };
    Snapshot {
        battery: dev.battery.read(),
        brightness,
        volume,
        network,
        usb: heavy.usb.clone(),
        wifi,
        bluetooth,
        ssh: heavy.ssh.clone(),
        clock: heavy.clock.clone(),
        power: dev.power_actions.clone(),
        info: info.clone(),
        load: dev.load.read(dev.simulated),
        hostname: heavy.hostname.clone(),
        can_rename: dev.host.is_some(),
        storage: heavy.storage,
        simulated: dev.simulated,
        brightness_sets,
        volume_sets,
    }
}

fn unavailable(m: &Missing) -> String {
    match m {
        Missing::NoService(s) => format!("{s} is missing"),
        Missing::Error(e) => e.clone(),
        _ => "unavailable".into(),
    }
}

fn start_workers(
    mut dev: Devices,
    storage_root: PathBuf,
    fast_rx: Receiver<FastCmd>,
    slow_rx: Receiver<Request>,
    fast_tx: Sender<FastCmd>,
    ev_tx: Sender<Event>,
) {
    let initial_brightness = level(&mut dev.backlight);
    let initial_volume = level(&mut dev.volume);
    let power_actions = dev.power.as_ref().map(|p| p.actions()).unwrap_or_default();
    let levels = Arc::new(Mutex::new(SharedLevels {
        brightness: initial_brightness,
        volume: initial_volume,
        brightness_sets: 0,
        volume_sets: 0,
    }));
    let fast_dev = FastDevices {
        backlight: dev.backlight,
        volume: dev.volume,
        power: dev.power,
    };
    let slow_dev = SlowDevices {
        battery: dev.battery,
        wifi: dev.wifi,
        bluetooth: dev.bluetooth,
        ssh: dev.ssh,
        clock: dev.clock,
        host: dev.host,
        power_actions,
        simulated: dev.simulated,
        load: dev.load,
    };
    let fast_levels = Arc::clone(&levels);
    let fast_ev = ev_tx.clone();
    let _ = std::thread::Builder::new()
        .name("system-fast".into())
        .spawn(move || fast_worker(fast_dev, fast_rx, fast_levels, fast_ev));
    slow_worker(slow_dev, storage_root, slow_rx, fast_tx, levels, ev_tx);
}

fn fast_worker(
    mut dev: FastDevices,
    rx: Receiver<FastCmd>,
    levels: Arc<Mutex<SharedLevels>>,
    tx: Sender<Event>,
) {
    loop {
        let Ok(first) = rx.recv() else { return };
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        let last_brightness = batch.iter().rposition(|r| matches!(r, FastCmd::SetBrightness(_)));
        let last_volume = batch.iter().rposition(|r| matches!(r, FastCmd::SetVolume(_) | FastCmd::ExternalVolume(_)));
        let b_inc = batch.iter().filter(|r| matches!(r, FastCmd::SetBrightness(_))).count() as u64;
        let v_inc = batch.iter().filter(|r| matches!(r, FastCmd::SetVolume(_) | FastCmd::ExternalVolume(_))).count() as u64;
        let (b_sets, v_sets) = {
            let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
            g.brightness_sets += b_inc;
            g.volume_sets += v_inc;
            (g.brightness_sets, g.volume_sets)
        };
        for (i, cmd) in batch.into_iter().enumerate() {
            match cmd {
                FastCmd::SetBrightness(v) if Some(i) == last_brightness => {
                    let v = v.clamp(0.0, 1.0);
                    let err = dev.backlight.as_mut().ok().and_then(|l| l.set(v).err());
                    let actual = level(&mut dev.backlight);
                    let report = if err.is_none() { actual.clone().or(Ok(v)) } else { actual };
                    {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        g.brightness = report.clone();
                    }
                    if let Some(msg) = err {
                        if tx.send(Event::Failed(msg)).is_err() {
                            return;
                        }
                    }
                    if tx.send(Event::Brightness { value: report, sets: b_sets }).is_err() {
                        return;
                    }
                }
                FastCmd::SetVolume(v) if Some(i) == last_volume => {
                    let v = v.clamp(0.0, 1.0);
                    let set_res = match dev.volume.as_mut() {
                        Ok(l) => Some(l.set(v)),
                        Err(_) => None,
                    };
                    let actual = level(&mut dev.volume);
                    let report = match &set_res {
                        Some(Ok(())) => actual.clone().or(Ok(v)),
                        _ => actual,
                    };
                    {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        g.volume = report.clone();
                    }
                    if let Some(res) = set_res {
                        let ev = res.map_or_else(Event::Failed, |()| Event::Volume);
                        if tx.send(ev).is_err() {
                            return;
                        }
                    }
                    if tx.send(Event::VolumeLevel { value: report, sets: v_sets }).is_err() {
                        return;
                    }
                }
                FastCmd::ExternalVolume(v) if Some(i) == last_volume => {
                    let v = v.clamp(0.0, 1.0);
                    let report = Ok(v);
                    {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        g.volume = report.clone();
                    }
                    if tx.send(Event::VolumeLevel { value: report, sets: v_sets }).is_err() {
                        return;
                    }
                }
                FastCmd::SetBrightness(_) | FastCmd::SetVolume(_) | FastCmd::ExternalVolume(_) => {}
                FastCmd::SyncVolume => {
                    let actual = level(&mut dev.volume);
                    let sets = {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        g.volume = actual.clone();
                        g.volume_sets
                    };
                    if tx.send(Event::VolumeLevel { value: actual, sets }).is_err() {
                        return;
                    }
                }
                FastCmd::RefreshLevels => {
                    let b_actual = level(&mut dev.backlight);
                    let v_actual = level(&mut dev.volume);
                    let (b_changed, v_changed, cur_b_sets, cur_v_sets) = {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        let b_changed = g.brightness != b_actual;
                        let v_changed = g.volume != v_actual;
                        g.brightness = b_actual.clone();
                        g.volume = v_actual.clone();
                        (b_changed, v_changed, g.brightness_sets, g.volume_sets)
                    };
                    if b_changed && tx.send(Event::Brightness { value: b_actual, sets: cur_b_sets }).is_err() {
                        return;
                    }
                    if v_changed && tx.send(Event::VolumeLevel { value: v_actual, sets: cur_v_sets }).is_err() {
                        return;
                    }
                }
                FastCmd::Power(action) => {
                    let failed = match dev.power.as_mut() {
                        Some(p) => p.run(action).err(),
                        None => Some("power control is unavailable".into()),
                    };
                    if let Some(msg) = failed {
                        if tx.send(Event::Failed(msg)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn slow_worker(
    mut dev: SlowDevices,
    storage_root: PathBuf,
    rx: Receiver<Request>,
    fast_tx: Sender<FastCmd>,
    levels: Arc<Mutex<SharedLevels>>,
    tx: Sender<Event>,
) {
    let info = Info::detect();
    let mut heavy = CachedHeavy::default();
    let initial = slow_snapshot(&mut dev, &info, &storage_root, &levels, &mut heavy, true);
    let mut last_bt_pcm = initial.bluetooth.as_ref().ok().and_then(|b| b.active_pcm.clone());
    if tx.send(Event::Snapshot(Box::new(initial))).is_err() {
        return;
    }
    let mut tier = PollTier::Idle;
    let mut tick: u32 = 0;
    loop {
        let first = match rx.recv_timeout(REFRESH) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                tick = tick.wrapping_add(1);
                let full_heavy = tier == PollTier::Settings || tick % IDLE_HEAVY_TICKS == 0;
                if full_heavy {
                    let _ = fast_tx.send(FastCmd::RefreshLevels);
                }
                let s = slow_snapshot(&mut dev, &info, &storage_root, &levels, &mut heavy, full_heavy);
                let pcm = s.bluetooth.as_ref().ok().and_then(|b| b.active_pcm.clone());
                if pcm != last_bt_pcm {
                    last_bt_pcm = pcm;
                    let _ = fast_tx.send(FastCmd::SyncVolume);
                }
                if tx.send(Event::Snapshot(Box::new(s))).is_err() {
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        let mut refresh = false;
        let mut full_heavy = false;
        for req in batch {
            let failed = |r: Result<(), String>| r.err().map(Event::Failed);
            let event = match req {
                Request::Refresh => {
                    refresh = true;
                    full_heavy = true;
                    let _ = fast_tx.send(FastCmd::RefreshLevels);
                    None
                }
                Request::SetTier(next) => {
                    let entering_settings = next == PollTier::Settings && tier != PollTier::Settings;
                    tier = next;
                    if entering_settings {
                        refresh = true;
                        full_heavy = true;
                        let _ = fast_tx.send(FastCmd::RefreshLevels);
                    }
                    None
                }
                Request::SetBrightness(_) | Request::SetVolume(_) | Request::Power(_) => None,
                Request::WifiPower(on) => {
                    refresh = true;
                    match &mut dev.wifi {
                        Ok(w) => failed(w.power(on)),
                        Err(m) => Some(Event::Failed(unavailable(m))),
                    }
                }
                Request::WifiScan => Some(Event::WifiNetworks(match &mut dev.wifi {
                    Ok(w) => w.scan(),
                    Err(m) => Err(unavailable(m)),
                })),
                Request::WifiConnect { ssid, passphrase } => {
                    refresh = true;
                    let result = match &mut dev.wifi {
                        Ok(w) => w.connect(&ssid, passphrase.as_deref()),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(Event::WifiConnect { ssid, result })
                }
                Request::WifiDisconnect => {
                    refresh = true;
                    dev.wifi.as_mut().ok().and_then(|w| failed(w.disconnect()))
                }
                Request::WifiForget(ssid) => {
                    refresh = true;
                    dev.wifi.as_mut().ok().and_then(|w| failed(w.forget(&ssid)))
                }
                Request::BtScan => Some(Event::BtNearby(match &mut dev.bluetooth {
                    Ok(b) => b.scan(),
                    Err(m) => Err(unavailable(m)),
                })),
                Request::BtPair(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.pair_and_connect(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(Event::BtAction { address, result })
                }
                Request::BtConnect(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.connect(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(Event::BtAction { address, result })
                }
                Request::BtDisconnect(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.disconnect(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(Event::BtAction { address, result })
                }
                Request::BtForget(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.forget(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(Event::BtAction { address, result })
                }
                Request::Ssh(on) => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.ssh {
                        Ok(s) => failed(s.set(on)),
                        Err(m) => Some(Event::Failed(unavailable(m))),
                    }
                }
                Request::SshPassword(password) => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.ssh {
                        Ok(s) => failed(s.set_password(&password)),
                        Err(m) => Some(Event::Failed(unavailable(m))),
                    }
                }
                Request::TimeZone(zone) => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.clock {
                        Ok(c) => failed(c.set_zone(&zone)),
                        Err(m) => Some(Event::Failed(unavailable(m))),
                    }
                }
                Request::Hostname(name) => {
                    refresh = true;
                    full_heavy = true;
                    match dev.host.as_mut() {
                        Some(h) => failed(h.set_name(&name)),
                        None => Some(Event::Failed("the system names this device itself".into())),
                    }
                }
            };
            if let Some(event) = event {
                if tx.send(event).is_err() {
                    return;
                }
            }
        }
        if refresh {
            let s = slow_snapshot(&mut dev, &info, &storage_root, &levels, &mut heavy, full_heavy);
            let pcm = s.bluetooth.as_ref().ok().and_then(|b| b.active_pcm.clone());
            if pcm != last_bt_pcm {
                last_bt_pcm = pcm;
                let _ = fast_tx.send(FastCmd::SyncVolume);
            }
            if tx.send(Event::Snapshot(Box::new(s))).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_lane_coalesces_levels_and_does_not_block_behind_slow_scan() {
        struct SlowBt;
        impl Bluetooth for SlowBt {
            fn state(&mut self) -> Result<BtState, String> {
                Ok(BtState::default())
            }
            fn scan(&mut self) -> Result<Vec<BtDevice>, String> {
                std::thread::sleep(Duration::from_millis(450));
                Ok(Vec::new())
            }
            fn pair_and_connect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn connect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn disconnect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn forget(&mut self, _: &str) -> Result<(), String> { Ok(()) }
        }

        let mut dev = fake::devices();
        dev.bluetooth = Ok(Box::new(SlowBt));
        let (fast_tx, fast_rx) = mpsc::channel();
        let (slow_tx, slow_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let fast_tx_for_slow = fast_tx.clone();
        let sys_thread = std::thread::spawn(move || {
            start_workers(dev, std::env::temp_dir(), fast_rx, slow_rx, fast_tx_for_slow, ev_tx);
        });
        // Wait for initial snapshot so workers are running.
        assert!(matches!(ev_rx.recv_timeout(Duration::from_secs(5)), Ok(Event::Snapshot(_))));

        // Start a 450 ms slow Bluetooth scan, then immediately adjust brightness & volume.
        slow_tx.send(Request::BtScan).unwrap();
        let started = std::time::Instant::now();
        for v in [0.3, 0.35, 0.4] {
            fast_tx.send(FastCmd::SetBrightness(v)).unwrap();
        }
        fast_tx.send(FastCmd::SetVolume(0.6)).unwrap();

        let mut got_brightness = None;
        let mut got_volume = None;
        let mut heard = false;
        while got_brightness != Some((Ok(0.4), 3)) || got_volume != Some((Ok(0.6), 1)) || !heard {
            match ev_rx.recv_timeout(Duration::from_secs(5)).expect("fast lane event") {
                Event::Brightness { value, sets } => got_brightness = Some((value, sets)),
                Event::VolumeLevel { value, sets } => got_volume = Some((value, sets)),
                Event::Volume => heard = true,
                _ => {}
            }
        }
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "fast control lane must complete while slow BtScan is still running (took {:?})",
            started.elapsed()
        );
        drop(fast_tx);
        drop(slow_tx);
        sys_thread.join().unwrap();
    }

    #[test]
    fn external_volume_and_refresh_levels_keep_shared_cache_in_sync() {
        use std::sync::atomic::{AtomicU32, Ordering};
        struct AtomicLevel(Arc<AtomicU32>);
        impl Level for AtomicLevel {
            fn get(&mut self) -> Option<f32> {
                Some(f32::from_bits(self.0.load(Ordering::Acquire)))
            }
            fn set(&mut self, value: f32) -> Result<(), String> {
                self.0.store(value.to_bits(), Ordering::Release);
                Ok(())
            }
        }

        let hw_vol = Arc::new(AtomicU32::new(0.5_f32.to_bits()));
        let mut dev = fake::devices();
        dev.volume = Ok(Box::new(AtomicLevel(Arc::clone(&hw_vol))));
        let (fast_tx, fast_rx) = mpsc::channel();
        let (slow_tx, slow_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let fast_tx_for_slow = fast_tx.clone();
        let sys_thread = std::thread::spawn(move || {
            start_workers(dev, std::env::temp_dir(), fast_rx, slow_rx, fast_tx_for_slow, ev_tx);
        });
        assert!(matches!(ev_rx.recv_timeout(Duration::from_secs(5)), Ok(Event::Snapshot(_))));

        // Simulate hardware volume keys changing the mixer to 0.75 in another process.
        hw_vol.store(0.75_f32.to_bits(), Ordering::Release);
        fast_tx.send(FastCmd::ExternalVolume(0.75)).unwrap();
        let ev = ev_rx.recv_timeout(Duration::from_secs(5)).expect("external volume event");
        assert!(matches!(ev, Event::VolumeLevel { value: Ok(v), sets: 1 } if (v - 0.75).abs() < 1e-5));

        // Subsequent slow snapshot must carry the updated 0.75 volume, never stale 0.50.
        slow_tx.send(Request::Refresh).unwrap();
        let mut saw_snap = false;
        while !saw_snap {
            if let Event::Snapshot(s) = ev_rx.recv_timeout(Duration::from_secs(5)).expect("snapshot") {
                assert!(matches!(s.volume, Ok(v) if (v - 0.75).abs() < 1e-5), "got {:?}", s.volume);
                assert_eq!(s.volume_sets, 1);
                saw_snap = true;
            }
        }

        // Simulate an external SSH `amixer` change to 0.25 with no volume-key IPC.
        hw_vol.store(0.25_f32.to_bits(), Ordering::Release);
        fast_tx.send(FastCmd::RefreshLevels).unwrap();
        let ev = ev_rx.recv_timeout(Duration::from_secs(5)).expect("refreshed volume event");
        assert!(matches!(ev, Event::VolumeLevel { value: Ok(v), .. } if (v - 0.25).abs() < 1e-5));

        drop(fast_tx);
        drop(slow_tx);
        sys_thread.join().unwrap();
    }

    #[test]
    fn accepts_one_dns_label() {
        for name in ["gizlet-a1b2", "r36s", "a", &"a".repeat(63)] {
            assert!(valid_hostname(name), "{name}");
        }
        for name in ["", "-x", "x-", "a_b", "Ab", "a.b", "小米", &"a".repeat(64)] {
            assert!(!valid_hostname(name), "{name}");
        }
    }
}
