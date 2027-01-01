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
pub mod tf2;
#[cfg(target_os = "linux")]
mod linux;
/// The backlight, for the system UI service's menu.
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub(crate) use linux::SysfsBacklight as Backlight;
#[cfg(not(target_os = "linux"))]
mod other;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod timezone;
mod util;
mod wifi_ip;
pub use wifi_ip::{IpField, StaticIp, WifiIp};

pub use gizlet_base::network::{Kind as LinkKind, Link};
pub use gizlet_device::audio_tuning::{AudioTuning, AudioTuningState};
pub use gizlet_device::bluetooth::{ActiveBtAudio, AdapterInfo, BtDevice, BtState, DeviceKind};
pub use gizlet_device::freq::{FreqBound, FreqDomain, FreqDomainState, FreqRange, FreqRanges, FreqState};
pub use gizlet_device::usb::UsbDevice;
pub use gizlet_device::usb_audio::UsbAudioCard;
pub use gizlet_diagnostics::audio::LocalAudioOutput;
pub use gizlet_diagnostics::usb_route::UsbRouteReport;
pub use info::{Info, Storage};
pub use load::{Load, LoadMeter};

use gizlet_base::process::{self, ChildTracker};
use gizlet_base::BgWriter;
use gizlet_device::device_levels::{LevelPersister, SavedVolume};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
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

/// How the battery is charging; shared with Wi-Fi Access (`gizlet_base::machine`).
pub use gizlet_base::machine::Charge;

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


#[derive(Clone, Debug, PartialEq, Default)]
pub struct WifiLink {
    /// Connected SSID once iwd reports `State == "connected"` (network config complete).
    pub ssid: Option<String>,
    /// SSID currently associating or awaiting DHCP/netconfig (`State == "connecting"` / `"roaming"`).
    pub connecting: Option<String>,
    /// The saved profile, independent of the addresses currently assigned.
    pub ip: Option<WifiIp>,
    /// 0–100.
    pub signal: Option<u8>,
}

impl WifiLink {
    /// The SSID currently connected, or actively connecting / awaiting DHCP.
    pub fn active_ssid(&self) -> Option<&str> {
        self.ssid.as_deref().or(self.connecting.as_deref())
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UsbPortMode {
    Disabled,
    #[default]
    Host,
    Device,
}

impl UsbPortMode {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Host => "host",
            Self::Device => "device",
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "disabled" => Some(Self::Disabled),
            "host" => Some(Self::Host),
            "device" => Some(Self::Device),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbPortState {
    pub id: String,
    pub label: String,
    pub supported_modes: Vec<UsbPortMode>,
    pub default_mode: UsbPortMode,
    pub mode: UsbPortMode,
    pub configured_mode: UsbPortMode,
    pub internal_role: Option<String>,
    /// True on R36S V30 where entering Device mode must soft-disconnect
    /// onboard RTL8188EU on an idle bus (unplug cable before switching).
    pub quiesce_wifi: bool,
    pub controllers: Vec<String>,
    pub error: Option<String>,
    pub iface: Option<String>,
    pub udc_state: Option<String>,
    pub cable_connected: bool,
    pub ipv4: Option<String>,
    pub ipv6_ll: Option<String>,
    pub relay_host: Option<String>,
    pub relay_sharing: bool,
    pub gamepad_available: bool,
}

impl Default for UsbPortState {
    fn default() -> Self {
        Self {
            id: "port-otg".into(),
            label: "otg".into(),
            supported_modes: vec![UsbPortMode::Disabled, UsbPortMode::Host, UsbPortMode::Device],
            default_mode: UsbPortMode::Host,
            mode: UsbPortMode::Host,
            configured_mode: UsbPortMode::Host,
            internal_role: None,
            quiesce_wifi: false,
            controllers: Vec::new(),
            error: None,
            iface: None,
            udc_state: None,
            cable_connected: false,
            ipv4: None,
            ipv6_ll: None,
            relay_host: None,
            relay_sharing: false,
            gamepad_available: false,
        }
    }
}

impl UsbPortState {
    pub fn is_switchable(&self) -> bool {
        self.supported_modes.len() > 1
    }

    pub fn shares_wifi(&self) -> bool {
        self.internal_role.as_deref() == Some("wifi")
    }

    pub fn is_device(&self) -> bool {
        self.mode == UsbPortMode::Device
    }

    pub fn matches_device(&self, dev: &UsbDevice) -> bool {
        let Some(path) = dev.sysfs_path.as_deref() else {
            return false;
        };
        self.controllers
            .iter()
            .any(|ctrl| path.contains(&format!("/{ctrl}/")))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum UsbModeError {
    /// Host mode blocked because a computer USB cable is attached (5V conflict guard).
    CableAttached,
    /// Device mode blocked because an external OTG cable or peripheral is attached.
    DeviceCableAttached,
    /// Shared OTG bus Wi-Fi failed to soft-disconnect (restored to safe disabled state).
    WifiQuiesceFailed,
    /// An onboard USB hub occupies the shared OTG bus; Device mode is unsupported.
    UsbHubConflict,
    /// An onboard USB device on the shared OTG bus does not support soft-disconnect.
    UnsupportedOnboardDevice,
    /// A drive on this host controller is still mounted.
    StorageBusy,
    UnsupportedMode,
    NoHardware,
    Message(String),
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

#[derive(Clone, Debug, PartialEq)]
pub struct ClockState {
    /// The time zone, as a name under /usr/share/zoneinfo such as `Asia/Shanghai`.
    pub zone: String,
    pub automatic: Option<AutoTimeZone>,
    /// Network time (systemd-timesyncd) has set the clock since boot.
    pub synced: bool,
    /// Whether automatic network time sync (systemd-timesyncd) is enabled.
    pub auto_sync: bool,
    /// Whether the Launcher can set the system clock directly (root on Linux, or simulated).
    pub can_set_time: bool,
}

impl Default for ClockState {
    fn default() -> Self {
        Self {
            zone: String::new(),
            automatic: None,
            synced: false,
            auto_sync: true,
            can_set_time: false,
        }
    }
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
    WifiReadIp(String),
    WifiSaveIp { ssid: String, ip: WifiIp, connect: bool },
    WifiDisconnect,
    WifiForget(String),
    BtScan,
    BtGuidedScanStart,
    BtGuidedScanStop,
    BtPair(String),
    BtCancelPair,
    BtConnect(String),
    BtDisconnect(String),
    BtForget(String),
    SetBrightness(f32),
    StepBrightness { delta: f32, min: f32 },
    SetVolume(f32),
    SetAudioTuning(AudioTuning),
    SetAudioTuningAt { tuning: AudioTuning, volume: Option<f32> },
    SyncAudioTuning(AudioTuning),
    RefreshAudioTuning,
    Ssh(bool),
    SshPassword(String),
    SetUsbPortMode { port_id: String, mode: UsbPortMode },
    Tf2(tf2::Target),
    TimeZone(String),
    SetTime { epoch_secs: i64 },
    SetTimeAutoSync(bool),
    /// A name for the device, or an empty one to go back to the default.
    Hostname(String),
    SaveFreq(FreqRanges),
    RefreshFreq,
    SetWifiPowerSave(bool),
    RefreshWifiPowerSave,
    Power(PowerAction),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtPasskey {
    pub address: String,
    pub name: String,
    pub passkey: String,
    pub entered: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpOutcome {
    Saved,
    Connected,
    SaveFailed,
    ReconnectFailed,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NeedsAutoConnect,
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
    WifiIpRead { ssid: String, ip: Option<WifiIp> },
    WifiIpSaved { ssid: String, outcome: IpOutcome },
    BtNearby(Result<Vec<BtDevice>, String>),
    BtGuidedNearby { result: Result<Vec<BtDevice>, String>, finished: bool },
    BtPasskey(Option<BtPasskey>),
    BtAction { address: String, result: Result<(), String> },
    UsbPortSettled,
    Tf2Settled { state: Option<tf2::State>, result: Result<(), tf2::Error> },
    UsbPortError { #[allow(dead_code)] port_id: String, error: UsbModeError },
    FreqSettled { result: Result<(), String> },
    WifiPowerSaveState(gizlet_device::wifi_power_save::State),
    WifiPowerSaveSettled { requested: bool, result: Result<gizlet_device::wifi_power_save::State, String> },
    TimeSettled { result: Result<(), String>, auto_sync_turned_off: bool },
    TimeAutoSyncSettled { auto_sync: bool, result: Result<(), String> },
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
    pub usb_ports: Result<Vec<UsbPortState>, Missing>,
    pub clock: Result<ClockState, Missing>,
    pub power: Vec<PowerAction>,
    pub freq: Option<FreqState>,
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
    pub usb_route: Option<UsbRouteReport>,
    pub usb_audio: Option<UsbAudioCard>,
    pub local_audio: Option<LocalAudioOutput>,
    /// True when the base system + Runtime 1 provide the PipeWire audio stack
    /// (always true in simulated or non-Gizlet OS builds).
    pub audio_ready: bool,
    pub audio_tuning: Option<AudioTuningState>,
    pub storage: Option<Storage>,
    pub tf1_storage: Option<Storage>,
    pub tf2: Option<tf2::State>,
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

    /// The first USB port currently active in Device mode (CDC-NCM computer link).
    pub fn active_usb_device_port(&self) -> Option<&UsbPortState> {
        self.usb_ports
            .as_ref()
            .ok()?
            .iter()
            .find(|p| p.is_device())
    }

    /// Whether any physical USB port is currently in Device mode.
    pub fn any_usb_device(&self) -> bool {
        self.active_usb_device_port().is_some()
    }

    /// The first port sharing its bus with onboard Wi-Fi that is not in Disabled mode.
    pub fn shared_wifi_blocked_port(&self) -> Option<&UsbPortState> {
        self.usb_ports
            .as_ref()
            .ok()?
            .iter()
            .find(|p| p.shares_wifi() && p.mode != UsbPortMode::Disabled)
    }

    /// Whether the handheld currently has internet access via USB Computer Mode:
    /// either through Gizlet Desktop's zero-config `usb-relay` sharing or via a
    /// routable (non-link-local) IPv4/IPv6 address assigned to the USB gadget NIC.
    pub fn usb_internet(&self) -> bool {
        let Some(u) = self.active_usb_device_port() else {
            return false;
        };
        if u.relay_sharing {
            return true;
        }
        let iface = u.iface.as_deref().unwrap_or("usb0");
        self.network.iter().any(|link| {
            link.name == iface
                && link.addresses.iter().any(|addr| match addr {
                    std::net::IpAddr::V4(v4) => {
                        !v4.is_link_local() && !v4.is_loopback() && !v4.is_unspecified()
                    }
                    std::net::IpAddr::V6(v6) => {
                        !v6.is_loopback()
                            && !v6.is_unspecified()
                            && v6.segments()[0] & 0xffc0 != 0xfe80
                    }
                })
        })
    }

    /// Whether any routable network link or USB reverse internet sharing is active.
    ///
    /// Plain direct-cable USB gadget links carrying only an IPv4 link-local
    /// (`169.254.x.x`) address without Gizlet Desktop relay sharing or host DHCP
    /// do not count as internet connectivity.
    pub fn has_network(&self) -> bool {
        if self.usb_internet() || gizlet_base::network::usb_routable(&self.network) {
            return true;
        }
        let gadget = self
            .active_usb_device_port()
            .and_then(|u| u.iface.as_deref());
        self.network.iter().any(|link| {
            Some(link.name.as_str()) != gadget && !gizlet_base::network::is_usb_gadget(link)
        })
    }
}

pub trait BatterySource: Send {
    fn read(&mut self) -> Result<Battery, Missing>;
}

/// A 0–1 control such as the backlight or the output volume.
pub trait Level: Send {
    fn get(&mut self) -> Option<f32>;
    fn is_blanked(&self) -> bool {
        false
    }
    fn set(&mut self, value: f32) -> Result<(), String>;
    /// Adjusts the level relatively by `delta` (`±0.05` or `±0.10`) with floor `min`.
    /// Coarse hardware controls override this so stepping moves by at least one hardware tick.
    fn step(&mut self, delta: f32, min: f32) -> Result<(), String> {
        if !delta.is_finite() || delta == 0.0 {
            return Ok(());
        }
        let min = min.clamp(0.0, 1.0);
        let current = self.get().unwrap_or(0.5);
        if (delta < 0.0 && current <= min) || (delta > 0.0 && current >= 1.0) {
            return Ok(());
        }
        let target = (((current + delta) * 20.0).round() / 20.0).clamp(min, 1.0);
        self.set(target)
    }
    fn apply_audio_tuning(
        &mut self,
        _tuning: AudioTuning,
        _write_hardware: bool,
        _logical_volume: Option<f32>,
    ) -> Result<(), String> {
        Ok(())
    }
}

pub trait Wifi: Send {
    fn state(&mut self) -> Result<WifiState, String>;
    fn power(&mut self, on: bool) -> Result<(), String>;
    fn scan(&mut self) -> Result<Vec<WifiNetwork>, String>;
    fn connect(&mut self, ssid: &str, passphrase: Option<&str>) -> Result<(), String>;
    fn disconnect(&mut self) -> Result<(), String>;
    fn forget(&mut self, ssid: &str) -> Result<(), String>;
    fn read_ip(&self, ssid: &str) -> Option<WifiIp>;
    fn save_ip(&mut self, ssid: &str, ip: &WifiIp) -> std::io::Result<()>;

    fn apply_ip(&mut self, ssid: &str, ip: &WifiIp, connect: bool) -> IpOutcome {
        if ip.validate().is_err() || self.save_ip(ssid, ip).is_err() {
            return IpOutcome::SaveFailed;
        }
        if !connect {
            return IpOutcome::Saved;
        }
        // A scan or another connection may have completed while editing.
        // Never tear down a different network to apply an old request.
        let Ok(state) = self.state() else { return IpOutcome::ReconnectFailed };
        let active = state.link.active_ssid();
        if active.is_some_and(|current| current != ssid) {
            return IpOutcome::Saved;
        }
        self.rejoin(ssid, active.is_some())
    }

    fn rejoin(&mut self, ssid: &str, active: bool) -> IpOutcome {
        if active && self.disconnect().is_err() {
            return IpOutcome::ReconnectFailed;
        }
        if self.connect(ssid, None).is_ok() { IpOutcome::Connected } else { IpOutcome::ReconnectFailed }
    }
}

pub trait Bluetooth: Send {
    fn state(&mut self) -> Result<BtState, String>;
    fn scan(&mut self) -> Result<Vec<BtDevice>, String>;
    fn scan_guided(
        &mut self,
        cancel: &AtomicBool,
        on_update: &mut dyn FnMut(Vec<BtDevice>),
    ) -> Result<Vec<BtDevice>, String>;
    fn pair_and_connect(
        &mut self,
        address: &str,
        cancel: &AtomicBool,
        on_passkey: &mut dyn FnMut(Option<BtPasskey>),
    ) -> Result<(), String>;
    fn connect(&mut self, address: &str) -> Result<(), String>;
    fn disconnect(&mut self, address: &str) -> Result<(), String>;
    fn forget(&mut self, address: &str) -> Result<(), String>;
}

pub trait Ssh: Send {
    fn state(&mut self) -> Result<SshState, String>;
    fn set(&mut self, on: bool) -> Result<(), String>;
    fn set_password(&mut self, password: &str) -> Result<(), String>;
}

pub trait UsbPorts: Send {
    fn state(&mut self) -> Result<Vec<UsbPortState>, String>;
    fn set_mode(&mut self, port_id: &str, mode: UsbPortMode) -> Result<(), UsbModeError>;
}

pub trait Power: Send {
    fn actions(&self) -> Vec<PowerAction>;
    fn run(&mut self, action: PowerAction) -> Result<(), String>;
}

pub trait FreqScaling: Send {
    fn state(&mut self) -> FreqState;
    fn save(&mut self, ranges: FreqRanges) -> Result<(), String>;
    fn refresh(&mut self) {}
}

pub trait Clock: Send {
    fn state(&mut self, network: &[Link]) -> Result<ClockState, String>;
    fn set_zone(&mut self, zone: &str) -> Result<(), String>;
    fn set_time(&mut self, epoch_secs: i64) -> Result<bool, String>;
    fn set_auto_sync(&mut self, on: bool) -> Result<(), String>;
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
    pub usb_ports: Result<Box<dyn UsbPorts>, Missing>,
    pub clock: Result<Box<dyn Clock>, Missing>,
    /// None where the system names itself.
    pub host: Option<Box<dyn Host>>,
    pub power: Option<Box<dyn Power>>,
    pub freq: Option<Box<dyn FreqScaling>>,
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

enum FastCmd {
    SetBrightness(f32),
    StepBrightness { delta: f32, min: f32 },
    SetVolume(f32),
    ApplyAudioTuning { tuning: AudioTuning, write_hardware: bool, logical_volume: Option<f32> },
    /// Records an out-of-process volume change (e.g. hardware volume keys) in
    /// `SharedLevels` without re-writing the mixer, keeping `volume_sets` in
    /// lockstep with `App::volume_sent`.
    ExternalVolume(f32),
    Power(PowerAction),
    SyncVolume,
    /// Re-reads hardware backlight and volume into `SharedLevels` so external
    /// changes (volume keys, SSH `amixer`, sysfs) never stay stale.
    RefreshLevels,
    /// Barrier that flushes `BgWriter` after all preceding fast commands finish.
    Flush(Sender<()>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventTag {
    None,
    Guided(u64),
    Pair(u64),
}

struct WorkerEvent {
    tag: EventTag,
    event: Event,
}

impl WorkerEvent {
    fn plain(event: Event) -> Self {
        Self { tag: EventTag::None, event }
    }
}

struct SlowEnvelope {
    op_id: u64,
    cancel: Arc<AtomicBool>,
    request: Request,
}

#[derive(Default)]
struct OpSlot {
    active_id: u64,
    cancel: Option<Arc<AtomicBool>>,
}

impl OpSlot {
    fn begin(&mut self, id: u64) -> (u64, Arc<AtomicBool>) {
        if let Some(prev) = self.cancel.take() {
            prev.store(true, Ordering::Release);
        }
        let flag = Arc::new(AtomicBool::new(false));
        self.active_id = id;
        self.cancel = Some(Arc::clone(&flag));
        (id, flag)
    }

    fn cancel(&mut self) {
        if let Some(prev) = self.cancel.take() {
            prev.store(true, Ordering::Release);
        }
        self.active_id = 0;
    }

    fn matches(&self, id: u64) -> bool {
        id != 0 && self.active_id == id
    }
}

#[derive(Default)]
struct OpTracker {
    next_id: u64,
    guided: OpSlot,
    pair: OpSlot,
}

impl OpTracker {
    fn begin_guided(&mut self) -> (u64, Arc<AtomicBool>) {
        self.next_id += 1;
        self.guided.begin(self.next_id)
    }

    fn begin_pair(&mut self) -> (u64, Arc<AtomicBool>) {
        self.next_id += 1;
        self.pair.begin(self.next_id)
    }

    fn allows(&self, tag: EventTag) -> bool {
        match tag {
            EventTag::None => true,
            EventTag::Guided(id) => self.guided.matches(id),
            EventTag::Pair(id) => self.pair.matches(id),
        }
    }
}

#[derive(Default)]
struct FreqPending {
    count: usize,
    closed: bool,
}

/// Tracks queued/in-flight `SetFreqMode` requests so shutdown paths can drain
/// `GIZLETBOOT` writes without blocking when no clock mode change is pending.
#[derive(Clone, Default)]
struct FreqTracker {
    inner: Arc<(Mutex<FreqPending>, Condvar)>,
}

impl FreqTracker {
    fn begin(&self) {
        let (lock, _) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.count += 1;
    }

    fn finish(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.count = g.count.saturating_sub(1);
        if g.count == 0 {
            cv.notify_all();
        }
    }

    fn close(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        cv.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let (lock, cv) = &*self.inner;
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.count == 0 || g.closed {
            return;
        }
        let _ = cv.wait_timeout_while(g, timeout, |state| state.count > 0 && !state.closed);
    }
}

struct CloseFreqOnDrop(FreqTracker);

impl Drop for CloseFreqOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Clone, Default)]
struct WorkerDone {
    inner: Arc<(Mutex<usize>, Condvar)>,
}

impl WorkerDone {
    fn new(count: usize) -> Self {
        Self { inner: Arc::new((Mutex::new(count), Condvar::new())) }
    }

    fn inc(&self) {
        let (lock, _) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
    }

    fn finish(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.saturating_sub(1);
        if *g == 0 {
            cv.notify_all();
        }
    }

    fn wait(&self, timeout: Duration) {
        let (lock, cv) = &*self.inner;
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *g == 0 {
            return;
        }
        let _ = cv.wait_timeout_while(g, timeout, |remaining| *remaining > 0);
    }
}

struct WorkerGuard(WorkerDone);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.finish();
    }
}

enum Dispatch {
    Dual {
        fast: Sender<FastCmd>,
        slow: Sender<SlowEnvelope>,
    },
    #[cfg(test)]
    Test(Sender<Request>),
}

/// The handle to the dual-lane device workers:
/// - **Fast Control Lane** (`system-fast`): backlight, volume, and power (< 1 ms, never blocked by radio scans).
/// - **Slow Radio/Monitor Lane** (`system-slow`): Wi-Fi, Bluetooth, SSH, Clock, USB, Storage, Battery.
pub struct System {
    dispatch: Option<Dispatch>,
    rx: Receiver<WorkerEvent>,
    ops: Arc<Mutex<OpTracker>>,
    fast_dirty: AtomicBool,
    freq_pending: FreqTracker,
    child_tracker: Arc<ChildTracker>,
    workers_done: WorkerDone,
}

impl System {
    #[cfg(test)]
    pub fn for_test() -> (Self, Receiver<Request>) {
        let (tx, requests) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        (
            Self {
                dispatch: Some(Dispatch::Test(tx)),
                rx,
                ops: Arc::new(Mutex::new(OpTracker::default())),
                fast_dirty: AtomicBool::new(false),
                freq_pending: FreqTracker::default(),
                child_tracker: Arc::new(ChildTracker::new()),
                workers_done: WorkerDone::new(0),
            },
            requests,
        )
    }

    /// Detects devices on the initialization worker and starts both fast and slow workers. `storage_root` is the folder whose disk is reported.
    pub fn start(storage_root: PathBuf, bg_writer: Arc<BgWriter>) -> System {
        Self::start_with_detector(Devices::detect, storage_root, Some(bg_writer), None)
    }

    #[cfg(test)]
    fn start_with_devices(devices: Devices, storage_root: PathBuf) -> System {
        Self::start_with_detector(move || devices, storage_root, None, None)
    }

    #[cfg(test)]
    fn start_with_devices_and_persister(
        devices: Devices,
        storage_root: PathBuf,
        bg_writer: Arc<BgWriter>,
        persister: LevelPersister,
    ) -> System {
        Self::start_with_detector(move || devices, storage_root, Some(bg_writer), Some(persister))
    }

    #[cfg(test)]
    pub(crate) fn start_fake_with_persister(
        storage_root: PathBuf,
        bg_writer: Arc<BgWriter>,
        persister: LevelPersister,
    ) -> System {
        Self::start_with_devices_and_persister(fake::devices(), storage_root, bg_writer, persister)
    }

    fn start_with_detector(
        detect: impl FnOnce() -> Devices + Send + 'static,
        storage_root: PathBuf,
        bg_writer: Option<Arc<BgWriter>>,
        persister_override: Option<LevelPersister>,
    ) -> System {
        let (fast_tx, fast_rx) = mpsc::channel::<FastCmd>();
        let (slow_tx, slow_rx) = mpsc::channel::<SlowEnvelope>();
        let (ev_tx, ev_rx) = mpsc::channel::<WorkerEvent>();
        let ops = Arc::new(Mutex::new(OpTracker::default()));
        let freq_pending = FreqTracker::default();
        let worker_freq_pending = freq_pending.clone();
        let fast_tx_for_slow = fast_tx.clone();
        let child_tracker = Arc::new(ChildTracker::new());
        let worker_tracker = Arc::clone(&child_tracker);
        let workers_done = WorkerDone::new(1);
        let init_done = workers_done.clone();
        std::thread::Builder::new()
            .name("system-init".into())
            .spawn(move || {
                let _done_guard = WorkerGuard(init_done.clone());
                let _tracker_scope = process::enter_tracker(Arc::clone(&worker_tracker));
                if worker_tracker.is_shutting_down() {
                    return;
                }
                start_workers_tagged(
                    detect(),
                    storage_root,
                    bg_writer,
                    persister_override,
                    fast_rx,
                    slow_rx,
                    fast_tx_for_slow,
                    ev_tx,
                    worker_freq_pending,
                    Some(worker_tracker),
                    Some(init_done),
                )
            })
            .expect("spawn the system workers");
        System {
            dispatch: Some(Dispatch::Dual { fast: fast_tx, slow: slow_tx }),
            rx: ev_rx,
            ops,
            fast_dirty: AtomicBool::new(false),
            freq_pending,
            child_tracker,
            workers_done,
        }
    }

    pub fn send(&self, request: Request) {
        let Some(dispatch) = &self.dispatch else { return };
        match dispatch {
            #[cfg(test)]
            Dispatch::Test(tx) => {
                let _ = tx.send(request);
            }
            Dispatch::Dual { fast, slow } => match request {
                Request::SetBrightness(v) => {
                    self.fast_dirty.store(true, Ordering::Release);
                    let _ = fast.send(FastCmd::SetBrightness(v));
                }
                Request::StepBrightness { delta, min } => {
                    self.fast_dirty.store(true, Ordering::Release);
                    let _ = fast.send(FastCmd::StepBrightness { delta, min });
                }
                Request::SetVolume(v) => {
                    self.fast_dirty.store(true, Ordering::Release);
                    let _ = fast.send(FastCmd::SetVolume(v));
                }
                Request::SetAudioTuning(tuning) => {
                    self.fast_dirty.store(true, Ordering::Release);
                    let _ = fast.send(FastCmd::ApplyAudioTuning {
                        tuning,
                        write_hardware: true,
                        logical_volume: None,
                    });
                    let _ = slow.send(SlowEnvelope {
                        op_id: 0,
                        cancel: Arc::new(AtomicBool::new(false)),
                        request: Request::SyncAudioTuning(tuning),
                    });
                }
                Request::SetAudioTuningAt { tuning, volume } => {
                    self.fast_dirty.store(true, Ordering::Release);
                    let _ = fast.send(FastCmd::ApplyAudioTuning {
                        tuning,
                        write_hardware: true,
                        logical_volume: volume,
                    });
                    let _ = slow.send(SlowEnvelope {
                        op_id: 0,
                        cancel: Arc::new(AtomicBool::new(false)),
                        request: Request::SyncAudioTuning(tuning),
                    });
                }
                Request::SyncAudioTuning(tuning) => {
                    // Only synchronize cached snapshot metadata on the slow lane;
                    // leave the fast volume mixer on its current curve until
                    // `SetAudioTuning` / `SetAudioTuningAt` applies hardware.
                    let _ = slow.send(SlowEnvelope {
                        op_id: 0,
                        cancel: Arc::new(AtomicBool::new(false)),
                        request: Request::SyncAudioTuning(tuning),
                    });
                }
                Request::Power(action) => {
                    let _ = fast.send(FastCmd::Power(action));
                }
                Request::BtPair(_) => {
                    let (op_id, cancel) = self.ops.lock().unwrap_or_else(|e| e.into_inner()).begin_pair();
                    let _ = slow.send(SlowEnvelope { op_id, cancel, request });
                }
                Request::BtCancelPair => {
                    let mut g = self.ops.lock().unwrap_or_else(|e| e.into_inner());
                    g.pair.cancel();
                }
                Request::BtGuidedScanStart => {
                    let (op_id, cancel) = self.ops.lock().unwrap_or_else(|e| e.into_inner()).begin_guided();
                    let _ = slow.send(SlowEnvelope { op_id, cancel, request });
                }
                Request::BtGuidedScanStop => {
                    let mut g = self.ops.lock().unwrap_or_else(|e| e.into_inner());
                    g.guided.cancel();
                }
                other @ Request::SaveFreq(_) => {
                    self.freq_pending.begin();
                    if slow
                        .send(SlowEnvelope {
                            op_id: 0,
                            cancel: Arc::new(AtomicBool::new(false)),
                            request: other,
                        })
                        .is_err()
                    {
                        self.freq_pending.finish();
                    }
                }
                other => {
                    let _ = slow.send(SlowEnvelope {
                        op_id: 0,
                        cancel: Arc::new(AtomicBool::new(false)),
                        request: other,
                    });
                }
            },
        }
    }

    /// Waits for any queued brightness/volume commands in `system-fast` to be
    /// applied and flushed through `BgWriter`. Returns immediately when no
    /// level commands were sent since the last flush.
    pub fn flush_fast(&self, timeout: Duration) {
        if !self.fast_dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Some(Dispatch::Dual { fast, .. }) = &self.dispatch {
            let (tx, rx) = mpsc::channel();
            if fast.send(FastCmd::Flush(tx)).is_ok() {
                let _ = rx.recv_timeout(timeout);
            }
        }
    }

    /// Waits for any queued or in-flight `SetFreqMode` writes on `system-slow`
    /// to finish persisting to `GIZLETBOOT`. Returns immediately when idle.
    pub fn flush_freq(&self, timeout: Duration) {
        self.freq_pending.wait(timeout);
    }

    /// Synchronizes an out-of-process volume change (such as `gizlet-volume-keys`)
    /// into the fast worker's cached `SharedLevels` so subsequent snapshots never
    /// revert the slider to a stale level.
    #[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
    pub fn sync_external_volume(&self, level: f32) {
        match &self.dispatch {
            Some(Dispatch::Dual { fast, .. }) => {
                let _ = fast.send(FastCmd::ExternalVolume(level));
            }
            #[cfg(test)]
            Some(Dispatch::Test(_)) => {}
            None => {}
        }
    }

    pub fn poll(&self) -> Vec<Event> {
        let g = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        self.rx
            .try_iter()
            .filter(|we| g.allows(we.tag))
            .map(|we| we.event)
            .collect()
    }
}

impl Drop for System {
    fn drop(&mut self) {
        self.child_tracker.cancel_all();
        let _ = self.dispatch.take();
        // Bound waiting so an unrelated D-Bus timeout cannot stall launching a game,
        // while normal/killed subprocess cleanup finishes and reaps within a few ms.
        self.workers_done.wait(Duration::from_millis(100));
    }
}

#[cfg(test)]
#[derive(Default)]
struct WorkerCancel {
    bt_pair: Arc<AtomicBool>,
    guided_scan: Arc<AtomicBool>,
}

/// A snapshot taken now, for `--probe`.
pub fn probe(storage_root: PathBuf) -> Snapshot {
    snapshot(&mut Devices::detect(), &Info::detect(), &storage_root)
}

const REFRESH: Duration = Duration::from_secs(4);
/// The periodic snapshot runs helpers (`amixer`, `pw-dump`, `gizlet-usb-mode`, `systemctl`)
/// that keep the CPUs busy for a moment. While the interface reacts to the controls or
/// animates, it waits for a still moment, checking this often, for at most `MAX_DEFER`.
const BUSY_RECHECK: Duration = Duration::from_millis(250);
const MAX_DEFER: Duration = Duration::from_secs(8);
/// How long after the last input or animation the interface counts as busy.
const BUSY_FOR: Duration = Duration::from_secs(1);

static UI_BUSY_AT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static UI_EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn ui_now_ms() -> u64 {
    UI_EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// The interface handled input or animated this frame: the periodic snapshot waits.
pub fn note_ui_busy() {
    UI_BUSY_AT_MS.store(ui_now_ms(), std::sync::atomic::Ordering::Relaxed);
}

fn ui_busy() -> bool {
    let at = UI_BUSY_AT_MS.load(std::sync::atomic::Ordering::Relaxed);
    at != 0 && ui_now_ms().saturating_sub(at) < BUSY_FOR.as_millis() as u64
}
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
    usb_ports: Result<Box<dyn UsbPorts>, Missing>,
    clock: Result<Box<dyn Clock>, Missing>,
    host: Option<Box<dyn Host>>,
    freq: Option<Box<dyn FreqScaling>>,
    power_actions: Vec<PowerAction>,
    simulated: bool,
    load: LoadMeter,
}

struct CachedHeavy {
    usb: Vec<UsbDevice>,
    usb_route: Option<UsbRouteReport>,
    ssh: Result<SshState, Missing>,
    usb_ports: Result<Vec<UsbPortState>, Missing>,
    clock: Result<ClockState, Missing>,
    hostname: String,
    audio_tuning: Option<AudioTuningState>,
    storage: Option<Storage>,
    tf1_storage: Option<Storage>,
    tf2: Option<tf2::State>,
    populated: bool,
}

impl Default for CachedHeavy {
    fn default() -> Self {
        Self {
            usb: Vec::new(),
            usb_route: None,
            ssh: Err(Missing::NoHardware),
            usb_ports: Err(Missing::NoHardware),
            clock: Err(Missing::NoHardware),
            hostname: String::new(),
            audio_tuning: None,
            storage: None,
            tf1_storage: None,
            tf2: None,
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

fn wifi_ready_key(simulated: bool, snap: &Snapshot) -> Option<(Vec<String>, bool)> {
    if simulated {
        return None;
    }
    let ifaces = gizlet_device::wifi_power_save::wifi_interfaces();
    if ifaces.is_empty() {
        return None;
    }
    let connected = matches!(&snap.wifi, Ok(w) if w.link.ssid.is_some());
    Some((ifaces, connected))
}

fn wifi_needs_reconcile(
    prev: Option<&(Vec<String>, bool)>,
    next: Option<&(Vec<String>, bool)>,
) -> bool {
    let Some((next_ifaces, next_connected)) = next else {
        return false;
    };
    let Some((prev_ifaces, prev_connected)) = prev else {
        return true;
    };
    if next_ifaces.iter().any(|iface| !prev_ifaces.contains(iface)) {
        return true;
    }
    *next_connected && !*prev_connected
}

fn active_usb_audio() -> Option<UsbAudioCard> {
    let existing = gizlet_device::pipewire::query_graph().ok().and_then(|g| {
        let sink = g.active_usb_sink()?;
        match &sink.kind {
            gizlet_device::pipewire::SinkKind::Usb { card: Some(c), vid_pid: Some(id) } => {
                Some((*c, id.clone()))
            }
            _ => None,
        }
    });
    gizlet_device::usb_audio::active_playback_card_prefer(
        existing.as_ref().map(|(c, id)| (*c, id.as_str())),
    )
}

fn current_audio_ready(simulated: bool, storage_root: &std::path::Path) -> bool {
    if simulated || !cfg!(all(target_os = "linux", feature = "gizlet-os")) {
        return true;
    }
    gizlet_device::pipewire::current_audio_ready(&storage_root.join("device"))
}

fn current_audio_tuning(simulated: bool, storage_root: &std::path::Path) -> Option<AudioTuningState> {
    if simulated {
        return Some(fake::audio_tuning(storage_root));
    }
    #[cfg(target_os = "linux")]
    {
        gizlet_device::audio_tuning::detect_on_device(storage_root)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = storage_root;
        None
    }
}

fn snapshot(dev: &mut Devices, info: &Info, storage_root: &std::path::Path) -> Snapshot {
    let wifi = match &mut dev.wifi {
        Ok(w) => w.state().map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    let bluetooth = match &mut dev.bluetooth {
        Ok(b) => b.state().map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    let usb_audio = if dev.simulated { None } else { active_usb_audio() };
    let audio_ready = current_audio_ready(dev.simulated, storage_root);
    let network = if dev.simulated { fake::network(&wifi) } else { gizlet_base::network::links() };
    let clock = match &mut dev.clock {
        Ok(c) => c.state(&network).map_err(Missing::Error),
        Err(m) => Err(m.clone()),
    };
    Snapshot {
        battery: dev.battery.read(),
        brightness: level(&mut dev.backlight),
        volume: level(&mut dev.volume),
        network,
        usb: if dev.simulated { fake::usb_devices() } else { gizlet_device::usb::devices() },
        usb_route: if dev.simulated { Some(fake::usb_route()) } else { Some(gizlet_diagnostics::usb_route::probe()) },
        usb_audio,
        local_audio: if dev.simulated { Some(fake::LOCAL_AUDIO) } else { gizlet_diagnostics::audio::detect_local_output() },
        audio_ready,
        audio_tuning: current_audio_tuning(dev.simulated, storage_root),
        wifi,
        bluetooth,
        ssh: match &mut dev.ssh {
            Ok(s) => s.state().map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        },
        usb_ports: match &mut dev.usb_ports {
            Ok(p) => p.state().map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        },
        clock,
        power: dev.power.as_ref().map(|p| p.actions()).unwrap_or_default(),
        freq: dev.freq.as_mut().map(|f| f.state()),
        info: info.clone(),
        load: dev.load.read(dev.simulated),
        // Read each time: it may be changed over ssh, or by a Wi-Fi adapter appearing.
        hostname: dev.host.as_mut().map_or_else(info::hostname, |h| h.name()),
        can_rename: dev.host.is_some(),
        storage: if dev.simulated { Some(fake::STORAGE) } else { info::storage(storage_root) },
        tf1_storage: if dev.simulated { None } else { info::tf1_storage(storage_root) },
        tf2: if dev.simulated { None } else { tf2::probe(storage_root, None) },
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
    let network = if dev.simulated { fake::network(&wifi) } else { gizlet_base::network::links() };
    let usb_active = matches!(&heavy.usb_ports, Ok(ports) if ports.iter().any(UsbPortState::is_device));
    if full_heavy || !heavy.populated || usb_active {
        heavy.usb_ports = match &mut dev.usb_ports {
            Ok(p) => p.state().map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        };
    }
    if full_heavy || !heavy.populated {
        heavy.clock = match &mut dev.clock {
            Ok(c) => c.state(&network).map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        };
        heavy.usb = if dev.simulated { fake::usb_devices() } else { gizlet_device::usb::devices() };
        heavy.usb_route = if dev.simulated { Some(fake::usb_route()) } else { Some(gizlet_diagnostics::usb_route::probe()) };
        heavy.ssh = match &mut dev.ssh {
            Ok(s) => s.state().map_err(Missing::Error),
            Err(m) => Err(m.clone()),
        };
        heavy.hostname = dev.host.as_mut().map_or_else(info::hostname, |h| h.name());
        heavy.audio_tuning = current_audio_tuning(dev.simulated, storage_root);
        heavy.storage = if dev.simulated { Some(fake::STORAGE) } else { info::storage(storage_root) };
        heavy.tf1_storage = if dev.simulated { None } else { info::tf1_storage(storage_root) };
        heavy.tf2 = if dev.simulated { None } else { tf2::probe(storage_root, heavy.tf2.as_ref()) };
        heavy.populated = true;
    }
    let (brightness, volume, brightness_sets, volume_sets) = {
        let g = levels.lock().unwrap_or_else(|e| e.into_inner());
        (g.brightness.clone(), g.volume.clone(), g.brightness_sets, g.volume_sets)
    };
    let usb_audio = if dev.simulated { None } else { active_usb_audio() };
    let audio_ready = current_audio_ready(dev.simulated, storage_root);
    Snapshot {
        battery: dev.battery.read(),
        brightness,
        volume,
        network,
        usb: heavy.usb.clone(),
        usb_route: heavy.usb_route.clone(),
        usb_audio,
        local_audio: if dev.simulated { Some(fake::LOCAL_AUDIO) } else { gizlet_diagnostics::audio::detect_local_output() },
        audio_ready,
        audio_tuning: heavy.audio_tuning.clone(),
        wifi,
        bluetooth,
        ssh: heavy.ssh.clone(),
        usb_ports: heavy.usb_ports.clone(),
        clock: heavy.clock.clone(),
        power: dev.power_actions.clone(),
        freq: dev.freq.as_mut().map(|f| f.state()),
        info: info.clone(),
        load: dev.load.read(dev.simulated),
        hostname: heavy.hostname.clone(),
        can_rename: dev.host.is_some(),
        storage: heavy.storage,
        tf1_storage: heavy.tf1_storage,
        tf2: heavy.tf2.clone(),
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

#[cfg(test)]
fn start_workers(
    dev: Devices,
    storage_root: PathBuf,
    fast_rx: Receiver<FastCmd>,
    slow_rx: Receiver<Request>,
    fast_tx: Sender<FastCmd>,
    ev_tx: Sender<Event>,
) {
    start_workers_with_cancel(dev, storage_root, fast_rx, slow_rx, fast_tx, ev_tx, WorkerCancel::default());
}

#[cfg(test)]
fn start_workers_with_cancel(
    dev: Devices,
    storage_root: PathBuf,
    fast_rx: Receiver<FastCmd>,
    slow_rx: Receiver<Request>,
    fast_tx: Sender<FastCmd>,
    ev_tx: Sender<Event>,
    cancel: WorkerCancel,
) {
    let (env_tx, env_rx) = mpsc::channel::<SlowEnvelope>();
    let (wev_tx, wev_rx) = mpsc::channel::<WorkerEvent>();
    let req_bridge = std::thread::spawn(move || {
        while let Ok(request) = slow_rx.recv() {
            let flag = match &request {
                Request::BtPair(_) => Arc::clone(&cancel.bt_pair),
                Request::BtGuidedScanStart => Arc::clone(&cancel.guided_scan),
                _ => Arc::new(AtomicBool::new(false)),
            };
            if env_tx
                .send(SlowEnvelope { op_id: 1, cancel: flag, request })
                .is_err()
            {
                break;
            }
        }
    });
    let ev_bridge = std::thread::spawn(move || {
        while let Ok(we) = wev_rx.recv() {
            if ev_tx.send(we.event).is_err() {
                break;
            }
        }
    });
    start_workers_tagged(
        dev,
        storage_root,
        None,
        None,
        fast_rx,
        env_rx,
        fast_tx,
        wev_tx,
        FreqTracker::default(),
        None,
        None,
    );
    let _ = req_bridge.join();
    let _ = ev_bridge.join();
}

#[allow(clippy::too_many_arguments)]
fn start_workers_tagged(
    mut dev: Devices,
    storage_root: PathBuf,
    bg_writer: Option<Arc<BgWriter>>,
    persister_override: Option<LevelPersister>,
    fast_rx: Receiver<FastCmd>,
    slow_rx: Receiver<SlowEnvelope>,
    fast_tx: Sender<FastCmd>,
    ev_tx: Sender<WorkerEvent>,
    freq_pending: FreqTracker,
    child_tracker: Option<Arc<ChildTracker>>,
    workers_done: Option<WorkerDone>,
) {
    let initial_brightness = level(&mut dev.backlight);
    let initial_volume = level(&mut dev.volume);
    let power_actions = dev.power.as_ref().map(|p| p.actions()).unwrap_or_default();
    let persister = persister_override.or_else(|| {
        if cfg!(all(target_os = "linux", feature = "gizlet-os")) && !dev.simulated {
            bg_writer
                .as_ref()
                .map(|w| LevelPersister::new(storage_root.clone(), Arc::clone(w)))
        } else {
            None
        }
    });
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
        usb_ports: dev.usb_ports,
        clock: dev.clock,
        host: dev.host,
        freq: dev.freq,
        power_actions,
        simulated: dev.simulated,
        load: dev.load,
    };
    let fast_levels = Arc::clone(&levels);
    let fast_ev = ev_tx.clone();
    let fast_tracker = child_tracker.clone();
    let fast_done = workers_done.clone();
    if let Some(ref done) = fast_done {
        done.inc();
    }
    let spawn_fast = std::thread::Builder::new()
        .name("system-fast".into())
        .spawn(move || {
            let _done_guard = fast_done.map(WorkerGuard);
            let _tracker_scope = fast_tracker.map(process::enter_tracker);
            fast_worker(fast_dev, bg_writer, persister, fast_rx, fast_levels, fast_ev);
        });
    if spawn_fast.is_err() {
        if let Some(ref done) = workers_done {
            done.finish();
        }
    }
    slow_worker(slow_dev, storage_root, slow_rx, fast_tx, levels, ev_tx, freq_pending, child_tracker);
}

fn persist_active_volume(persister: &LevelPersister, value: f32) {
    let vol = SavedVolume::from_fraction(value, false);
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    {
        if let Ok(graph) = gizlet_device::pipewire::query_graph() {
            if let Some(sink) = graph.default_sink() {
                match &sink.kind {
                    gizlet_device::pipewire::SinkKind::Bluetooth { .. } => {
                        // WirePlumber persists per-device Bluetooth sink volumes in /var/lib/wireplumber.
                        return;
                    }
                    gizlet_device::pipewire::SinkKind::Usb { vid_pid: Some(usbid), .. } => {
                        persister.save_usb_volume(usbid.as_str(), vol);
                        return;
                    }
                    gizlet_device::pipewire::SinkKind::Usb { card: Some(card), .. } => {
                        persister.save_usb_volume(&format!("card{card}"), vol);
                        return;
                    }
                    _ => {}
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    let headphones = gizlet_device::audio_volume::JackSwitch::default().headphones_inserted();
    #[cfg(not(target_os = "linux"))]
    let headphones = false;
    persister.save_onboard_volume_for(headphones, vol);
}

fn fast_worker(
    mut dev: FastDevices,
    bg_writer: Option<Arc<BgWriter>>,
    persister: Option<LevelPersister>,
    rx: Receiver<FastCmd>,
    levels: Arc<Mutex<SharedLevels>>,
    tx: Sender<WorkerEvent>,
) {
    // Volume/level polls run helpers like `pw-dump` and `amixer`; avoid forking
    // the drawing Launcher's page tables on this thread too.
    process::spawn_without_fork_on_this_thread();
    let send_plain = |ev: Event| tx.send(WorkerEvent::plain(ev)).is_ok();
    loop {
        let Ok(first) = rx.recv() else { return };
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        let last_brightness = batch.iter().rposition(|r| {
            matches!(r, FastCmd::SetBrightness(_) | FastCmd::StepBrightness { .. })
        });
        let last_abs_brightness = batch.iter().rposition(|r| matches!(r, FastCmd::SetBrightness(_)));
        let last_volume = batch.iter().rposition(|r| matches!(r, FastCmd::SetVolume(_) | FastCmd::ExternalVolume(_)));
        let b_inc = batch
            .iter()
            .filter(|r| matches!(r, FastCmd::SetBrightness(_) | FastCmd::StepBrightness { .. }))
            .count() as u64;
        let v_inc = batch.iter().filter(|r| matches!(r, FastCmd::SetVolume(_) | FastCmd::ExternalVolume(_))).count() as u64;
        let (b_sets, v_sets) = {
            let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
            g.brightness_sets += b_inc;
            g.volume_sets += v_inc;
            (g.brightness_sets, g.volume_sets)
        };
        let mut brightness_ok = false;
        let mut brightness_err: Option<String> = None;
        let mut brightness_fallback: Option<f32> = None;
        for (i, cmd) in batch.into_iter().enumerate() {
            match cmd {
                FastCmd::SetBrightness(v) if Some(i) == last_abs_brightness => {
                    let v = v.clamp(0.0, 1.0);
                    let set_res = match dev.backlight.as_mut() {
                        Ok(l) => Some(l.set(v)),
                        Err(_) => None,
                    };
                    match set_res {
                        Some(Ok(())) => {
                            brightness_ok = true;
                            brightness_err = None;
                            brightness_fallback = Some(v);
                        }
                        Some(Err(msg)) => {
                            brightness_ok = false;
                            brightness_err = Some(msg);
                            brightness_fallback = None;
                        }
                        None => {}
                    }
                    if Some(i) == last_brightness {
                        let actual = level(&mut dev.backlight);
                        let report = match (&brightness_err, brightness_fallback) {
                            (None, Some(fb)) => actual.clone().or(Ok(fb)),
                            _ => actual,
                        };
                        if brightness_ok {
                            if let (Some(p), Ok(val)) = (&persister, &report) {
                                p.save_brightness(*val);
                            }
                        }
                        {
                            let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                            g.brightness = report.clone();
                        }
                        if let Some(msg) = brightness_err.take() {
                            if !send_plain(Event::Failed(msg)) {
                                return;
                            }
                        }
                        if !send_plain(Event::Brightness { value: report, sets: b_sets }) {
                            return;
                        }
                    }
                }
                FastCmd::StepBrightness { delta, min }
                    if last_abs_brightness.is_none_or(|abs_i| i > abs_i) =>
                {
                    let set_res = match dev.backlight.as_mut() {
                        Ok(l) => Some(l.step(delta, min)),
                        Err(_) => None,
                    };
                    match set_res {
                        Some(Ok(())) => {
                            brightness_ok = true;
                            brightness_err = None;
                            brightness_fallback = None;
                        }
                        Some(Err(msg)) => {
                            brightness_ok = false;
                            brightness_err = Some(msg);
                            brightness_fallback = None;
                        }
                        None => {}
                    }
                    if Some(i) == last_brightness {
                        let report = level(&mut dev.backlight);
                        if brightness_ok {
                            if let (Some(p), Ok(val)) = (&persister, &report) {
                                p.save_brightness(*val);
                            }
                        }
                        {
                            let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                            g.brightness = report.clone();
                        }
                        if let Some(msg) = brightness_err.take() {
                            if !send_plain(Event::Failed(msg)) {
                                return;
                            }
                        }
                        if !send_plain(Event::Brightness { value: report, sets: b_sets }) {
                            return;
                        }
                    }
                }
                FastCmd::SetVolume(v) if Some(i) == last_volume => {
                    let v = v.clamp(0.0, 1.0);
                    let set_res = match dev.volume.as_mut() {
                        Ok(l) => Some(l.set(v)),
                        Err(_) => None,
                    };
                    if matches!(set_res, Some(Ok(()))) {
                        if let Some(p) = &persister {
                            persist_active_volume(p, v);
                        }
                    }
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
                        if !send_plain(ev) {
                            return;
                        }
                    }
                    if !send_plain(Event::VolumeLevel { value: report, sets: v_sets }) {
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
                    if !send_plain(Event::VolumeLevel { value: report, sets: v_sets }) {
                        return;
                    }
                }
                FastCmd::ApplyAudioTuning { tuning, write_hardware, logical_volume } => {
                    if let Ok(l) = dev.volume.as_mut() {
                        if let Err(msg) = l.apply_audio_tuning(tuning, write_hardware, logical_volume) {
                            if !send_plain(Event::Failed(msg)) {
                                return;
                            }
                        } else if write_hardware && !send_plain(Event::Volume) {
                            return;
                        }
                    }
                }
                FastCmd::SetBrightness(_)
                | FastCmd::StepBrightness { .. }
                | FastCmd::SetVolume(_)
                | FastCmd::ExternalVolume(_) => {}
                FastCmd::SyncVolume => {
                    let actual = level(&mut dev.volume);
                    let sets = {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        g.volume = actual.clone();
                        g.volume_sets
                    };
                    if !send_plain(Event::VolumeLevel { value: actual, sets }) {
                        return;
                    }
                }
                FastCmd::RefreshLevels => {
                    let blanked = dev.backlight.as_ref().is_ok_and(|l| l.is_blanked());
                    let b_actual = if blanked { None } else { Some(level(&mut dev.backlight)) };
                    let v_actual = level(&mut dev.volume);
                    let (b_changed, v_changed, cur_b_sets, cur_v_sets) = {
                        let mut g = levels.lock().unwrap_or_else(|e| e.into_inner());
                        let b_changed = match &b_actual {
                            Some(actual) => {
                                let changed = g.brightness != *actual;
                                g.brightness = actual.clone();
                                changed
                            }
                            None => false,
                        };
                        let v_changed = g.volume != v_actual;
                        g.volume = v_actual.clone();
                        (b_changed, v_changed, g.brightness_sets, g.volume_sets)
                    };
                    if let Some(b_actual) = b_actual {
                        if b_changed && !send_plain(Event::Brightness { value: b_actual, sets: cur_b_sets }) {
                            return;
                        }
                    }
                    if v_changed && !send_plain(Event::VolumeLevel { value: v_actual, sets: cur_v_sets }) {
                        return;
                    }
                }
                FastCmd::Flush(done) => {
                    if let Some(w) = &bg_writer {
                        w.flush();
                    }
                    let _ = done.send(());
                }
                FastCmd::Power(action) => {
                    if matches!(action, PowerAction::Reboot | PowerAction::PowerOff) {
                        if let Some(w) = &bg_writer {
                            w.flush();
                        }
                    }
                    let failed = match dev.power.as_mut() {
                        Some(p) => p.run(action).err(),
                        None => Some("power control is unavailable".into()),
                    };
                    if let Some(msg) = failed {
                        if !send_plain(Event::Failed(msg)) {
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
    rx: Receiver<SlowEnvelope>,
    fast_tx: Sender<FastCmd>,
    levels: Arc<Mutex<SharedLevels>>,
    tx: Sender<WorkerEvent>,
    freq_pending: FreqTracker,
    child_tracker: Option<Arc<ChildTracker>>,
) {
    let shutting_down = || child_tracker.as_deref().is_some_and(ChildTracker::is_shutting_down);
    let _close_freq = CloseFreqOnDrop(freq_pending.clone());
    if shutting_down() {
        return;
    }
    // Forking the drawing Launcher for each helper stalled its frames 10–20 ms.
    process::spawn_without_fork_on_this_thread();
    let info = Info::detect();
    let mut heavy = CachedHeavy::default();
    let initial = slow_snapshot(&mut dev, &info, &storage_root, &levels, &mut heavy, true);
    if shutting_down() {
        return;
    }
    let mut last_bt_sink = initial.bluetooth.as_ref().ok().and_then(|b| b.active_sink.as_ref().map(|s| s.sink_name.clone()));
    let mut last_usb_audio = initial.usb_audio.clone();
    let mut last_wifi_ready = wifi_ready_key(dev.simulated, &initial);
    if !dev.simulated {
        let ps = gizlet_device::wifi_power_save::reconcile(&storage_root);
        let _ = tx.send(WorkerEvent::plain(Event::WifiPowerSaveState(ps)));
    }
    if tx.send(WorkerEvent::plain(Event::Snapshot(Box::new(initial)))).is_err() {
        return;
    }
    let mut tier = PollTier::Idle;
    let mut tick: u32 = 0;
    let mut wait = REFRESH;
    let mut deferred = Duration::ZERO;
    let mut last_suspend_epoch = gizlet_base::network::suspend_epoch();
    loop {
        if shutting_down() {
            return;
        }
        let first = match rx.recv_timeout(wait) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                if shutting_down() {
                    return;
                }
                let cur_suspend = gizlet_base::network::suspend_epoch();
                let resumed = cur_suspend != last_suspend_epoch;
                if resumed {
                    last_suspend_epoch = cur_suspend;
                }
                if !resumed && deferred < MAX_DEFER && ui_busy() {
                    wait = BUSY_RECHECK;
                    deferred += BUSY_RECHECK;
                    continue;
                }
                wait = REFRESH;
                deferred = Duration::ZERO;
                tick = tick.wrapping_add(1);
                let full_heavy = resumed || tier == PollTier::Settings || tick % IDLE_HEAVY_TICKS == 0;
                if full_heavy {
                    let _ = fast_tx.send(FastCmd::RefreshLevels);
                }
                let s = slow_snapshot(&mut dev, &info, &storage_root, &levels, &mut heavy, full_heavy);
                if shutting_down() {
                    return;
                }
                let sink = s.bluetooth.as_ref().ok().and_then(|b| b.active_sink.as_ref().map(|a| a.sink_name.clone()));
                if sink != last_bt_sink || s.usb_audio != last_usb_audio {
                    last_bt_sink = sink;
                    last_usb_audio = s.usb_audio.clone();
                    let _ = fast_tx.send(FastCmd::SyncVolume);
                }
                let next_wifi_ready = wifi_ready_key(dev.simulated, &s);
                if (!dev.simulated && resumed)
                    || wifi_needs_reconcile(last_wifi_ready.as_ref(), next_wifi_ready.as_ref())
                {
                    let ps = gizlet_device::wifi_power_save::reconcile(&storage_root);
                    let _ = tx.send(WorkerEvent::plain(Event::WifiPowerSaveState(ps)));
                }
                last_wifi_ready = next_wifi_ready;
                if tx.send(WorkerEvent::plain(Event::Snapshot(Box::new(s)))).is_err() {
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let cur_suspend = gizlet_base::network::suspend_epoch();
        let resumed = cur_suspend != last_suspend_epoch;
        if resumed {
            last_suspend_epoch = cur_suspend;
        }
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        let mut refresh = resumed;
        let mut full_heavy = resumed;
        if resumed {
            let _ = fast_tx.send(FastCmd::RefreshLevels);
        }
        let mut usb_port_settled = false;
        let mut freq_settled = Vec::new();
        let mut time_events = Vec::new();
        for env in batch {
            if shutting_down() {
                return;
            }
            let SlowEnvelope { op_id, cancel, request } = env;
            let failed = |r: Result<(), String>| r.err().map(|m| WorkerEvent::plain(Event::Failed(m)));
            let event = match request {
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
                        let ps = gizlet_device::wifi_power_save::refresh_state(&storage_root);
                        let _ = tx.send(WorkerEvent::plain(Event::WifiPowerSaveState(ps)));
                    }
                    None
                }
                Request::SetBrightness(_)
                | Request::StepBrightness { .. }
                | Request::SetVolume(_)
                | Request::Power(_) => None,
                Request::WifiPower(on) => {
                    refresh = true;
                    match &mut dev.wifi {
                        Ok(w) => failed(w.power(on)),
                        Err(m) => Some(WorkerEvent::plain(Event::Failed(unavailable(m)))),
                    }
                }
                Request::WifiScan => Some(WorkerEvent::plain(Event::WifiNetworks(match &mut dev.wifi {
                    Ok(w) => w.scan(),
                    Err(m) => Err(unavailable(m)),
                }))),
                Request::WifiConnect { ssid, passphrase } => {
                    refresh = true;
                    let result = match &mut dev.wifi {
                        Ok(w) => w.connect(&ssid, passphrase.as_deref()),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(WorkerEvent::plain(Event::WifiConnect { ssid, result }))
                }
                Request::WifiReadIp(ssid) => {
                    let ip = dev.wifi.as_ref().ok().and_then(|w| w.read_ip(&ssid));
                    Some(WorkerEvent::plain(Event::WifiIpRead { ssid, ip }))
                }
                Request::WifiSaveIp { ssid, ip, connect } => {
                    refresh = true;
                    let outcome = dev.wifi.as_mut().map_or(IpOutcome::SaveFailed, |w| w.apply_ip(&ssid, &ip, connect));
                    Some(WorkerEvent::plain(Event::WifiIpSaved { ssid, outcome }))
                }
                Request::WifiDisconnect => {
                    refresh = true;
                    dev.wifi.as_mut().ok().and_then(|w| failed(w.disconnect()))
                }
                Request::WifiForget(ssid) => {
                    refresh = true;
                    dev.wifi.as_mut().ok().and_then(|w| failed(w.forget(&ssid)))
                }
                Request::BtScan => Some(WorkerEvent::plain(Event::BtNearby(match &mut dev.bluetooth {
                    Ok(b) => b.scan(),
                    Err(m) => Err(unavailable(m)),
                }))),
                Request::BtGuidedScanStart => {
                    let mut emit_update = |devs: Vec<BtDevice>| {
                        let _ = tx.send(WorkerEvent {
                            tag: EventTag::Guided(op_id),
                            event: Event::BtGuidedNearby { result: Ok(devs), finished: false },
                        });
                    };
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.scan_guided(&cancel, &mut emit_update),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(WorkerEvent {
                        tag: EventTag::Guided(op_id),
                        event: Event::BtGuidedNearby { result, finished: true },
                    })
                }
                Request::BtGuidedScanStop | Request::BtCancelPair => None,
                Request::BtPair(address) => {
                    refresh = true;
                    let mut emit_pk = |pk: Option<BtPasskey>| {
                        let _ = tx.send(WorkerEvent {
                            tag: EventTag::Pair(op_id),
                            event: Event::BtPasskey(pk),
                        });
                    };
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.pair_and_connect(&address, &cancel, &mut emit_pk),
                        Err(m) => Err(unavailable(m)),
                    };
                    let _ = tx.send(WorkerEvent {
                        tag: EventTag::Pair(op_id),
                        event: Event::BtPasskey(None),
                    });
                    Some(WorkerEvent {
                        tag: EventTag::Pair(op_id),
                        event: Event::BtAction { address, result },
                    })
                }
                Request::BtConnect(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.connect(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(WorkerEvent::plain(Event::BtAction { address, result }))
                }
                Request::BtDisconnect(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.disconnect(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(WorkerEvent::plain(Event::BtAction { address, result }))
                }
                Request::BtForget(address) => {
                    refresh = true;
                    let result = match &mut dev.bluetooth {
                        Ok(b) => b.forget(&address),
                        Err(m) => Err(unavailable(m)),
                    };
                    Some(WorkerEvent::plain(Event::BtAction { address, result }))
                }
                Request::Ssh(on) => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.ssh {
                        Ok(s) => failed(s.set(on)),
                        Err(m) => Some(WorkerEvent::plain(Event::Failed(unavailable(m)))),
                    }
                }
                Request::SshPassword(password) => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.ssh {
                        Ok(s) => failed(s.set_password(&password)),
                        Err(m) => Some(WorkerEvent::plain(Event::Failed(unavailable(m)))),
                    }
                }
                Request::Tf2(target) => {
                    let result = if dev.simulated {
                        Err(tf2::Error::Changed)
                    } else {
                        let outcome = tf2::change(&storage_root, &target);
                        heavy.tf2 = tf2::probe(&storage_root, None);
                        outcome.and_then(|()| target.verify(heavy.tf2.as_ref()))
                    };
                    Some(WorkerEvent::plain(Event::Tf2Settled { state: heavy.tf2.clone(), result }))
                }
                Request::SetUsbPortMode { port_id, mode } => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.usb_ports {
                        Ok(p) => match p.set_mode(&port_id, mode) {
                            Ok(()) => {
                                usb_port_settled = true;
                                None
                            }
                            Err(error) => {
                                Some(WorkerEvent::plain(Event::UsbPortError { port_id, error }))
                            }
                        },
                        Err(m) => Some(WorkerEvent::plain(Event::Failed(unavailable(m)))),
                    }
                }
                Request::TimeZone(zone) => {
                    refresh = true;
                    full_heavy = true;
                    match &mut dev.clock {
                        Ok(c) => failed(c.set_zone(&zone)),
                        Err(m) => Some(WorkerEvent::plain(Event::Failed(unavailable(m)))),
                    }
                }
                Request::SetTime { epoch_secs } => {
                    refresh = true;
                    full_heavy = true;
                    let (result, auto_sync_turned_off) = match &mut dev.clock {
                        Ok(c) => match c.set_time(epoch_secs) {
                            Ok(turned_off) => (Ok(()), turned_off),
                            Err(err) => (Err(err), false),
                        },
                        Err(m) => (Err(unavailable(m)), false),
                    };
                    time_events.push(Event::TimeSettled { result, auto_sync_turned_off });
                    None
                }
                Request::SetTimeAutoSync(on) => {
                    refresh = true;
                    full_heavy = true;
                    let result = match &mut dev.clock {
                        Ok(c) => c.set_auto_sync(on),
                        Err(m) => Err(unavailable(m)),
                    };
                    time_events.push(Event::TimeAutoSyncSettled { auto_sync: on, result });
                    None
                }
                Request::Hostname(name) => {
                    refresh = true;
                    full_heavy = true;
                    match dev.host.as_mut() {
                        Some(h) => failed(h.set_name(&name)),
                        None => Some(WorkerEvent::plain(Event::Failed("the system names this device itself".into()))),
                    }
                }
                Request::SaveFreq(ranges) => {
                    refresh = true;
                    let result = match dev.freq.as_mut() {
                        Some(f) => f.save(ranges),
                        None => Err("clock scaling is unavailable".into()),
                    };
                    freq_pending.finish();
                    freq_settled.push(result);
                    None
                }
                Request::RefreshFreq => {
                    refresh = true;
                    if let Some(f) = dev.freq.as_mut() {
                        f.refresh();
                    }
                    None
                }
                Request::SetWifiPowerSave(enabled) => {
                    let result = gizlet_device::wifi_power_save::set_user_preference(&storage_root, enabled)
                        .map_err(|e| e.to_string());
                    Some(WorkerEvent::plain(Event::WifiPowerSaveSettled { requested: enabled, result }))
                }
                Request::RefreshWifiPowerSave => {
                    let ps = gizlet_device::wifi_power_save::refresh_state(&storage_root);
                    Some(WorkerEvent::plain(Event::WifiPowerSaveState(ps)))
                }
                Request::SetAudioTuning(tuning)
                | Request::SetAudioTuningAt { tuning, .. }
                | Request::SyncAudioTuning(tuning) => {
                    if let Some(st) = heavy.audio_tuning.as_mut() {
                        st.tuning = st.normalized(tuning);
                    }
                    refresh = true;
                    None
                }
                Request::RefreshAudioTuning => {
                    heavy.audio_tuning = current_audio_tuning(dev.simulated, &storage_root);
                    refresh = true;
                    None
                }
            };
            if let Some(event) = event {
                if tx.send(event).is_err() {
                    return;
                }
            }
        }
        if refresh {
            if shutting_down() {
                return;
            }
            let s = slow_snapshot(&mut dev, &info, &storage_root, &levels, &mut heavy, full_heavy);
            let sink = s.bluetooth.as_ref().ok().and_then(|b| b.active_sink.as_ref().map(|a| a.sink_name.clone()));
            if sink != last_bt_sink || s.usb_audio != last_usb_audio {
                last_bt_sink = sink;
                last_usb_audio = s.usb_audio.clone();
                let _ = fast_tx.send(FastCmd::SyncVolume);
            }
            let next_wifi_ready = wifi_ready_key(dev.simulated, &s);
            if (!dev.simulated && resumed)
                || wifi_needs_reconcile(last_wifi_ready.as_ref(), next_wifi_ready.as_ref())
            {
                let ps = gizlet_device::wifi_power_save::reconcile(&storage_root);
                let _ = tx.send(WorkerEvent::plain(Event::WifiPowerSaveState(ps)));
            }
            last_wifi_ready = next_wifi_ready;
            if tx.send(WorkerEvent::plain(Event::Snapshot(Box::new(s)))).is_err() {
                return;
            }
        }
        if usb_port_settled && tx.send(WorkerEvent::plain(Event::UsbPortSettled)).is_err() {
            return;
        }
        for result in freq_settled {
            if tx.send(WorkerEvent::plain(Event::FreqSettled { result })).is_err() {
                return;
            }
        }
        for ev in time_events {
            if tx.send(WorkerEvent::plain(ev)).is_err() {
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
            fn scan_guided(&mut self, _: &AtomicBool, _: &mut dyn FnMut(Vec<BtDevice>)) -> Result<Vec<BtDevice>, String> {
                Ok(Vec::new())
            }
            fn pair_and_connect(&mut self, _: &str, _: &AtomicBool, _: &mut dyn FnMut(Option<BtPasskey>)) -> Result<(), String> { Ok(()) }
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
    fn fast_worker_steps_coarse_12_level_backlight_without_deadlock_and_persists_actual() {
        struct TestBacklight(gizlet_device::backlight::Backlight);
        impl Level for TestBacklight {
            fn get(&mut self) -> Option<f32> {
                self.0.get()
            }
            fn set(&mut self, value: f32) -> Result<(), String> {
                self.0.set(value)
            }
            fn step(&mut self, delta: f32, min: f32) -> Result<(), String> {
                self.0.step(delta, min)
            }
        }

        let dir = std::env::temp_dir().join(format!("gizlet-coarse-bl-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bl_dir = dir.join("sys/backlight");
        std::fs::create_dir_all(&bl_dir).unwrap();
        std::fs::write(bl_dir.join("max_brightness"), "11\n").unwrap();
        std::fs::write(bl_dir.join("brightness"), "8\n").unwrap(); // 73% (old A133 Brick Pro default)

        let bl = gizlet_device::backlight::Backlight::detect_in(&dir.join("sys")).unwrap();
        let mut dev = fake::devices();
        dev.backlight = Ok(Box::new(TestBacklight(bl)));
        let writer = Arc::new(BgWriter::start());
        let persister = LevelPersister::with_stamps(
            dir.clone(),
            Arc::clone(&writer),
            dir.join("b.restored"),
            dir.join("v.restored"),
        );
        let sys = System::start_with_devices_and_persister(
            dev,
            dir.clone(),
            Arc::clone(&writer),
            persister,
        );

        // Wait for initial snapshot at 8/11 (~73%).
        let mut initial = None;
        for _ in 0..500 {
            for ev in sys.poll() {
                if let Event::Snapshot(s) = ev {
                    initial = s.brightness.ok();
                }
            }
            if initial.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!((initial.unwrap() - 8.0 / 11.0).abs() < 1e-4);

        let wait_brightness = |sys: &System, want_sets: u64| -> f32 {
            for _ in 0..500 {
                for ev in sys.poll() {
                    if let Event::Brightness { value: Ok(v), sets } = ev {
                        if sets >= want_sets {
                            return v;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out waiting for brightness sets={want_sets}");
        };

        // Step down from 8/11 -> must reach 7/11 (not deadlock at 8/11).
        sys.send(Request::StepBrightness { delta: -0.05, min: 0.05 });
        let down = wait_brightness(&sys, 1);
        assert!((down - 7.0 / 11.0).abs() < 1e-4, "expected 7/11, got {down}");

        // Step up 4 times from 7/11 -> 8, 9, 10, 11 (100%), never stalling at 9/11 (82%).
        for (i, expected) in [(2, 8.0 / 11.0), (3, 9.0 / 11.0), (4, 10.0 / 11.0), (5, 1.0)] {
            sys.send(Request::StepBrightness { delta: 0.05, min: 0.05 });
            let v = wait_brightness(&sys, i);
            assert!((v - expected).abs() < 1e-4, "step {i}: expected {expected}, got {v}");
        }

        // Verify persisted brightness reflects actual hardware level (100%), not raw snapped target.
        writer.flush();
        assert_eq!(gizlet_device::device_levels::load_brightness(&dir), Some(100));

        // Step down to 10/11 (91%) and verify persisted value is 91 (not 95).
        sys.send(Request::StepBrightness { delta: -0.05, min: 0.05 });
        let v = wait_brightness(&sys, 6);
        assert!((v - 10.0 / 11.0).abs() < 1e-4);
        writer.flush();
        assert_eq!(gizlet_device::device_levels::load_brightness(&dir), Some(91));

        drop(sys);
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn fake_bluetooth_streams_guided_scan_and_keyboard_passkey() {
        let (fast_tx, fast_rx) = mpsc::channel();
        let (slow_tx, slow_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let bt_cancel = Arc::new(AtomicBool::new(false));
        let guided_cancel = Arc::new(AtomicBool::new(false));
        let cancel = WorkerCancel {
            bt_pair: Arc::clone(&bt_cancel),
            guided_scan: Arc::clone(&guided_cancel),
        };
        let fast_tx_for_slow = fast_tx.clone();
        let worker = std::thread::spawn(move || {
            start_workers_with_cancel(
                fake::devices(),
                std::env::temp_dir(),
                fast_rx,
                slow_rx,
                fast_tx_for_slow,
                ev_tx,
                cancel,
            )
        });
        assert!(matches!(ev_rx.recv_timeout(Duration::from_secs(5)), Ok(Event::Snapshot(_))));

        slow_tx.send(Request::BtGuidedScanStart).unwrap();
        let mut saw_remote = false;
        loop {
            match ev_rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Event::BtGuidedNearby { result: Ok(devs), finished } => {
                    if devs.iter().any(|d| d.kind == DeviceKind::Remote && d.has_voice_mic) {
                        saw_remote = true;
                        guided_cancel.store(true, Ordering::Release);
                    }
                    if finished {
                        break;
                    }
                }
                _ => {}
            }
        }
        assert!(saw_remote, "guided scan must discover fake BLE remote with voice mic");

        // Pairing Keyboard K380 emits DisplayPasskey 482910 and progresses digits
        slow_tx.send(Request::BtPair("33:44:55:66:77:88".into())).unwrap();
        let mut seen_passkeys = Vec::new();
        loop {
            match ev_rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Event::BtPasskey(Some(pk)) => seen_passkeys.push(pk.entered),
                Event::BtAction { address, result } => {
                    assert_eq!(address, "33:44:55:66:77:88");
                    assert_eq!(result, Ok(()));
                    break;
                }
                _ => {}
            }
        }
        assert!(seen_passkeys.contains(&0) && seen_passkeys.contains(&6));

        drop(fast_tx);
        drop(slow_tx);
        worker.join().unwrap();
    }

    #[test]
    fn cancelling_bluetooth_ops_isolates_tokens_and_filters_stale_events() {
        use std::sync::Barrier;

        struct StagedBt {
            scan1_entered: Arc<Barrier>,
            scan1_release: Arc<Barrier>,
            pair1_entered: Arc<Barrier>,
            pair1_release: Arc<Barrier>,
            call_count: std::sync::atomic::AtomicUsize,
            pair_count: std::sync::atomic::AtomicUsize,
            scan1_saw_cancel: Arc<AtomicBool>,
            scan2_saw_cancel: Arc<AtomicBool>,
            pair1_saw_cancel: Arc<AtomicBool>,
            pair2_saw_cancel: Arc<AtomicBool>,
        }

        impl Bluetooth for StagedBt {
            fn state(&mut self) -> Result<BtState, String> {
                Ok(BtState::default())
            }
            fn scan(&mut self) -> Result<Vec<BtDevice>, String> {
                Ok(Vec::new())
            }
            fn scan_guided(
                &mut self,
                cancel: &AtomicBool,
                on_update: &mut dyn FnMut(Vec<BtDevice>),
            ) -> Result<Vec<BtDevice>, String> {
                let idx = self.call_count.fetch_add(1, Ordering::AcqRel);
                if idx == 0 {
                    self.scan1_entered.wait();
                    self.scan1_release.wait();
                    self.scan1_saw_cancel.store(cancel.load(Ordering::Acquire), Ordering::Release);
                    let stale_dev = BtDevice {
                        address: "11:11:11:11:11:11".into(),
                        name: "Stale Remote".into(),
                        kind: DeviceKind::Remote,
                        has_name: true,
                        ..BtDevice::default()
                    };
                    on_update(vec![stale_dev.clone()]);
                    Ok(vec![stale_dev])
                } else {
                    self.scan2_saw_cancel.store(cancel.load(Ordering::Acquire), Ordering::Release);
                    let fresh_dev = BtDevice {
                        address: "22:22:22:22:22:22".into(),
                        name: "Fresh Remote".into(),
                        kind: DeviceKind::Remote,
                        has_name: true,
                        ..BtDevice::default()
                    };
                    on_update(vec![fresh_dev.clone()]);
                    Ok(vec![fresh_dev])
                }
            }
            fn pair_and_connect(
                &mut self,
                address: &str,
                cancel: &AtomicBool,
                on_passkey: &mut dyn FnMut(Option<BtPasskey>),
            ) -> Result<(), String> {
                let idx = self.pair_count.fetch_add(1, Ordering::AcqRel);
                if idx == 0 {
                    self.pair1_entered.wait();
                    self.pair1_release.wait();
                    self.pair1_saw_cancel.store(cancel.load(Ordering::Acquire), Ordering::Release);
                    on_passkey(Some(BtPasskey {
                        address: address.into(),
                        name: "Stale Kbd".into(),
                        passkey: "111111".into(),
                        entered: 1,
                    }));
                    Err("cancelled".into())
                } else {
                    self.pair2_saw_cancel.store(cancel.load(Ordering::Acquire), Ordering::Release);
                    on_passkey(Some(BtPasskey {
                        address: address.into(),
                        name: "Fresh Kbd".into(),
                        passkey: "654321".into(),
                        entered: 0,
                    }));
                    Ok(())
                }
            }
            fn connect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn disconnect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn forget(&mut self, _: &str) -> Result<(), String> { Ok(()) }
        }

        let scan1_entered = Arc::new(Barrier::new(2));
        let scan1_release = Arc::new(Barrier::new(2));
        let pair1_entered = Arc::new(Barrier::new(2));
        let pair1_release = Arc::new(Barrier::new(2));
        let scan1_saw_cancel = Arc::new(AtomicBool::new(false));
        let scan2_saw_cancel = Arc::new(AtomicBool::new(true));
        let pair1_saw_cancel = Arc::new(AtomicBool::new(false));
        let pair2_saw_cancel = Arc::new(AtomicBool::new(true));

        let mut dev = fake::devices();
        dev.bluetooth = Ok(Box::new(StagedBt {
            scan1_entered: Arc::clone(&scan1_entered),
            scan1_release: Arc::clone(&scan1_release),
            pair1_entered: Arc::clone(&pair1_entered),
            pair1_release: Arc::clone(&pair1_release),
            call_count: Default::default(),
            pair_count: Default::default(),
            scan1_saw_cancel: Arc::clone(&scan1_saw_cancel),
            scan2_saw_cancel: Arc::clone(&scan2_saw_cancel),
            pair1_saw_cancel: Arc::clone(&pair1_saw_cancel),
            pair2_saw_cancel: Arc::clone(&pair2_saw_cancel),
        }));

        let sys = System::start_with_devices(dev, std::env::temp_dir());

        // Start guided scan 1, stop it and immediately start guided scan 2 BEFORE scan 1 checks cancel.
        sys.send(Request::BtGuidedScanStart);
        scan1_entered.wait();
        sys.send(Request::BtGuidedScanStop);
        sys.send(Request::BtGuidedScanStart);
        scan1_release.wait();

        let mut guided_events = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            guided_events.extend(sys.poll());
            if guided_events
                .iter()
                .any(|e| matches!(e, Event::BtGuidedNearby { finished: true, .. }))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(scan1_saw_cancel.load(Ordering::Acquire), "scan 1 must keep cancel=true");
        assert!(!scan2_saw_cancel.load(Ordering::Acquire), "scan 2 must start with cancel=false");
        assert!(!guided_events.iter().any(|e| matches!(
            e,
            Event::BtGuidedNearby { result: Ok(devs), .. }
            if devs.iter().any(|d| d.address == "11:11:11:11:11:11")
        )));
        assert!(guided_events.iter().any(|e| matches!(
            e,
            Event::BtGuidedNearby { result: Ok(devs), finished: true }
            if devs.iter().any(|d| d.address == "22:22:22:22:22:22")
        )));

        // Start pair 1, cancel and immediately start pair 2 BEFORE pair 1 checks cancel.
        sys.send(Request::BtPair("AA:00:00:00:00:01".into()));
        pair1_entered.wait();
        sys.send(Request::BtCancelPair);
        sys.send(Request::BtPair("AA:00:00:00:00:02".into()));
        pair1_release.wait();

        let mut pair_events = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            pair_events.extend(sys.poll());
            if pair_events
                .iter()
                .any(|e| matches!(e, Event::BtAction { address, .. } if address == "AA:00:00:00:00:02"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(pair1_saw_cancel.load(Ordering::Acquire), "pair 1 must keep cancel=true");
        assert!(!pair2_saw_cancel.load(Ordering::Acquire), "pair 2 must start with cancel=false");
        assert!(!pair_events.iter().any(|e| matches!(
            e,
            Event::BtAction { address, .. } | Event::BtPasskey(Some(BtPasskey { address, .. }))
            if address == "AA:00:00:00:00:01"
        )));
        assert!(pair_events.iter().any(|e| matches!(
            e,
            Event::BtPasskey(Some(BtPasskey { address, passkey, .. }))
            if address == "AA:00:00:00:00:02" && passkey == "654321"
        )));
    }

    #[test]
    fn start_runs_device_detection_on_worker_without_blocking_caller() {
        let started = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let started_worker = Arc::clone(&started);
        let release_worker = Arc::clone(&release);
        let sys = System::start_with_detector(
            move || {
                started_worker.wait();
                release_worker.wait();
                fake::devices()
            },
            std::env::temp_dir(),
            None,
            None,
        );
        // Caller reaches here BEFORE `detect()` finishes, proving UI startup is unblocked.
        started.wait();
        release.wait();
        drop(sys);
    }

    #[test]
    fn fast_worker_persists_levels_and_flushes_before_reboot() {
        struct RecordingPower {
            prefix: PathBuf,
            saw_persisted_on_reboot: Arc<AtomicBool>,
            done: Arc<std::sync::Barrier>,
        }
        impl Power for RecordingPower {
            fn actions(&self) -> Vec<PowerAction> {
                vec![PowerAction::Reboot, PowerAction::PowerOff]
            }
            fn run(&mut self, action: PowerAction) -> Result<(), String> {
                if action == PowerAction::Reboot {
                    let b = gizlet_device::device_levels::load_brightness(&self.prefix);
                    let v = gizlet_device::device_levels::AudioVolumeStore::load(&self.prefix).speaker;
                    let ok = b == Some(35) && v == Some(SavedVolume::new(40, false));
                    self.saw_persisted_on_reboot.store(ok, Ordering::Release);
                    self.done.wait();
                }
                Ok(())
            }
        }

        let dir = std::env::temp_dir().join(format!("gizlet-sys-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saw = Arc::new(AtomicBool::new(false));
        let done = Arc::new(std::sync::Barrier::new(2));

        let mut dev = fake::devices();
        dev.power = Some(Box::new(RecordingPower {
            prefix: dir.clone(),
            saw_persisted_on_reboot: Arc::clone(&saw),
            done: Arc::clone(&done),
        }));

        let writer = Arc::new(BgWriter::start());
        let persister = LevelPersister::with_stamps(
            dir.clone(),
            Arc::clone(&writer),
            dir.join("b.restored"),
            dir.join("v.restored"),
        );
        let sys = System::start_with_devices_and_persister(dev, dir.clone(), writer, persister);
        sys.send(Request::SetBrightness(0.35));
        sys.send(Request::SetVolume(0.40));
        sys.send(Request::Power(PowerAction::Reboot));
        done.wait();

        assert!(saw.load(Ordering::Acquire), "brightness and volume must be flushed to disk before reboot");
        drop(sys);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_freq_range_emits_updated_snapshot_before_settled_event() {
        let dev = fake::devices();
        let (fast_tx, fast_rx) = mpsc::channel();
        let (slow_tx, slow_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let fast_tx_for_slow = fast_tx.clone();
        let sys_thread = std::thread::spawn(move || {
            start_workers(dev, std::env::temp_dir(), fast_rx, slow_rx, fast_tx_for_slow, ev_tx);
        });

        let initial = match ev_rx.recv_timeout(Duration::from_secs(5)).expect("initial snapshot") {
            Event::Snapshot(s) => s,
            other => panic!("expected initial Snapshot, got {other:?}"),
        };
        let initial_freq = initial.freq.expect("fake freq state");
        assert_eq!(initial_freq.cpu.as_ref().unwrap().configured, FreqRange { min_mhz: 1008, max_mhz: 1008 });
        assert!(!initial_freq.needs_reboot());

        let cpu_target = FreqRange { min_mhz: 816, max_mhz: 1296 };
        let gpu_target = FreqRange { min_mhz: 480, max_mhz: 600 };
        slow_tx
            .send(Request::SaveFreq(FreqRanges {
                cpu: Some(cpu_target),
                gpu: Some(gpu_target),
                ram: None,
            }))
            .unwrap();

        let mut saw_updated_snapshot = false;
        let mut saw_settled = false;
        while !saw_settled {
            match ev_rx.recv_timeout(Duration::from_secs(5)).expect("freq event") {
                Event::Snapshot(s) => {
                    if s.freq.as_ref().is_some_and(|f| {
                        f.cpu.as_ref().is_some_and(|c| c.configured == cpu_target && c.needs_reboot())
                            && f.gpu.as_ref().is_some_and(|g| g.configured == gpu_target && g.needs_reboot())
                    }) {
                        saw_updated_snapshot = true;
                    }
                }
                Event::FreqSettled { result } => {
                    assert!(
                        saw_updated_snapshot,
                        "updated Snapshot must precede FreqSettled so UI sees needs_reboot immediately"
                    );
                    assert_eq!(result, Ok(()));
                    saw_settled = true;
                }
                _ => {}
            }
        }

        drop(fast_tx);
        drop(slow_tx);
        sys_thread.join().unwrap();
    }

    #[test]
    fn flush_freq_waits_for_blocked_bootfs_write() {
        struct BlockedFreq {
            state: FreqState,
            entered: Sender<()>,
            release: Receiver<()>,
            completed: Arc<AtomicBool>,
        }

        impl FreqScaling for BlockedFreq {
            fn state(&mut self) -> FreqState {
                self.state.clone()
            }
            fn save(&mut self, ranges: FreqRanges) -> Result<(), String> {
                let _ = self.entered.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(5));
                self.state.apply_configured(ranges);
                self.completed.store(true, Ordering::Release);
                Ok(())
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let completed = Arc::new(AtomicBool::new(false));
        let mut dev = fake::devices();
        dev.freq = Some(Box::new(BlockedFreq {
            state: FreqState {
                cpu: Some(FreqDomainState {
                    opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                    default_range: FreqRange { min_mhz: 1008, max_mhz: 1008 },
                    stock_max_mhz: 1296,
                    configured: FreqRange { min_mhz: 1008, max_mhz: 1008 },
                    active: Some(FreqRange { min_mhz: 1008, max_mhz: 1008 }),
                }),
                gpu: None,
                ram: None,
            },
            entered: entered_tx,
            release: release_rx,
            completed: Arc::clone(&completed),
        }));

        let sys = System::start_with_devices(dev, std::env::temp_dir());
        sys.send(Request::SaveFreq(FreqRanges {
            cpu: Some(FreqRange { min_mhz: 1008, max_mhz: 1416 }),
            gpu: None,
            ram: None,
        }));
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("worker entered FreqScaling::save");
        assert!(!completed.load(Ordering::Acquire));

        let unblocker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            let _ = release_tx.send(());
        });
        sys.flush_freq(Duration::from_secs(5));
        assert!(completed.load(Ordering::Acquire), "flush_freq must wait for in-flight write");
        unblocker.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dropping_system_kills_in_flight_probe_without_leaving_orphan() {
        struct HangingBt {
            pid_file: PathBuf,
            started: Sender<()>,
        }
        impl Bluetooth for HangingBt {
            fn state(&mut self) -> Result<BtState, String> {
                let script = format!("echo $$ > \"{}\"; exec sleep 30", self.pid_file.display());
                let _ = self.started.send(());
                let _ = util::run_for(Duration::from_secs(30), "sh", &["-c", &script]);
                Ok(BtState::default())
            }
            fn scan(&mut self) -> Result<Vec<BtDevice>, String> { Ok(Vec::new()) }
            fn scan_guided(&mut self, _: &AtomicBool, _: &mut dyn FnMut(Vec<BtDevice>)) -> Result<Vec<BtDevice>, String> {
                Ok(Vec::new())
            }
            fn pair_and_connect(&mut self, _: &str, _: &AtomicBool, _: &mut dyn FnMut(Option<BtPasskey>)) -> Result<(), String> {
                Ok(())
            }
            fn connect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn disconnect(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn forget(&mut self, _: &str) -> Result<(), String> { Ok(()) }
        }

        let dir = std::env::temp_dir().join(format!("gizlet-sys-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("probe.pid");
        let (started_tx, started_rx) = mpsc::channel();
        let mut dev = fake::devices();
        dev.bluetooth = Ok(Box::new(HangingBt {
            pid_file: pid_file.clone(),
            started: started_tx,
        }));
        let sys = System::start_with_devices(dev, dir.clone());
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let pid: libc::pid_t = loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file) {
                if let Ok(p) = raw.trim().parse() {
                    break p;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let drop_started = std::time::Instant::now();
        drop(sys);
        assert!(
            drop_started.elapsed() < Duration::from_secs(2),
            "dropping System stalled: {:?}",
            drop_started.elapsed()
        );
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "in-flight probe must not survive System::drop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_has_network_ignores_link_local_only_usb0() {
        use std::net::{IpAddr, Ipv4Addr};

        let mut snap = probe(std::env::temp_dir());
        snap.network.clear();
        snap.usb_ports = Ok(vec![UsbPortState {
            mode: UsbPortMode::Device,
            iface: Some("usb0".into()),
            cable_connected: true,
            ipv4: Some("169.254.42.1".into()),
            relay_sharing: false,
            ..UsbPortState::default()
        }]);
        assert!(!snap.has_network());

        // Direct-cable usb0 with only an IPv4 link-local address and no relay is not internet.
        snap.network.push(Link {
            name: "usb0".into(),
            kind: LinkKind::Ethernet,
            addresses: vec![IpAddr::V4(Ipv4Addr::new(169, 254, 42, 1))],
            connection: 1,
        });
        assert!(!snap.usb_internet());
        assert!(!snap.has_network());

        // Enabling Gizlet Desktop reverse internet sharing brings the snapshot online.
        snap.usb_ports.as_mut().unwrap()[0].relay_sharing = true;
        assert!(snap.usb_internet());
        assert!(snap.has_network());

        // Or a host-assigned routable DHCP address on usb0 counts even without relay_sharing.
        snap.usb_ports.as_mut().unwrap()[0].relay_sharing = false;
        snap.network[0].addresses.push(IpAddr::V4(Ipv4Addr::new(192, 168, 2, 5)));
        assert!(snap.usb_internet());
        assert!(snap.has_network());

        // A non-gadget link such as wlan0 always counts as connected.
        snap.network.clear();
        snap.network.push(Link {
            name: "wlan0".into(),
            kind: LinkKind::Wifi,
            addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
            connection: 2,
        });
        assert!(snap.has_network());
    }
}
