//! Simulated devices (`GIZLET_FAKE_DEVICES=1`).

use super::*;
use std::thread::sleep;
use std::time::Instant;

pub const STORAGE: Storage = Storage { total: 58 << 30, used: 21 << 30, available: 34 << 30 };

/// Simulated built-in local audio output under `GIZLET_FAKE_DEVICES=1`.
pub const LOCAL_AUDIO: LocalAudioOutput = LocalAudioOutput::Speaker;

pub fn audio_tuning(prefix: &std::path::Path) -> AudioTuningState {
    use gizlet_device::audio_tuning::{
        AudioTuning, AudioTuningCaps, DEFAULT_BOOST_DB, DEFAULT_DIRECT_SPK_HEADROOM_DB,
    };
    let caps = AudioTuningCaps {
        has_boost: true,
        max_boost_db: 12,
        stock_max_boost_db: DEFAULT_BOOST_DB,
        default_boost_db: DEFAULT_BOOST_DB,
        has_headroom: true,
        min_headroom_db: 0,
        stock_min_headroom_db: DEFAULT_DIRECT_SPK_HEADROOM_DB,
        default_headroom_db: DEFAULT_DIRECT_SPK_HEADROOM_DB,
        is_direct_speaker: true,
        line_out: None,
    };
    AudioTuningState::new(caps, AudioTuning::load(prefix))
}

/// Simulated R36MAX2 USB route and VBUS regulator state matching [`usb_devices`].
pub fn usb_route() -> UsbRouteReport {
    use gizlet_diagnostics::{
        BoardModel,
        usb_route::{AttachedUsbSummary, RegulatorStatus, UsbRouteTarget},
    };
    UsbRouteReport {
        board: BoardModel::R36Max2,
        has_usb_route_driver: true,
        has_wifi_power_driver: false,
        internal_wifi_forced: Some(false),
        route_target: UsbRouteTarget::ExternalOtg,
        select_gpio: None,
        vbus: RegulatorStatus {
            found: true,
            name: "vcc_host".into(),
            state: Some("enabled".into()),
            enabled: Some(true),
            microvolts: Some(5_000_000),
            num_users: Some(1),
        },
        internal_wifi_usb: None,
        external_otg_devices: vec![AttachedUsbSummary {
            bus_path: "1-1".into(),
            vid_pid: "303a:4002".into(),
            product: "ESP-Hosted Wi-Fi Transport".into(),
            driver: "esp_usb".into(),
        }],
        iwd_active: Some(true),
    }
}

/// A USB Ethernet adapter, and Wi-Fi while it is connected.
pub fn network(wifi: &Result<WifiState, Missing>) -> Vec<Link> {
    let mut links = vec![Link { name: "eth0".into(), kind: LinkKind::Ethernet, addresses: vec!["10.0.8.23".parse().unwrap()], connection: 1 }];
    if let Some(w) = wifi.as_ref().ok().filter(|w| w.on && w.link.ssid.is_some()) {
        let address = w.link.ip.as_ref().and_then(|ip| ip.manual).map_or([192, 168, 31, 42], |m| m.address.octets());
        links.push(Link { name: "wlan0".into(), kind: LinkKind::Wifi, addresses: vec![address.into()], connection: 1 });
    }
    links
}

/// A simulated ESP32-S31 ESP-Hosted Wi-Fi + dual-mode Bluetooth OTG adapter.
pub fn usb_devices() -> Vec<UsbDevice> {
    vec![UsbDevice {
        bus_path: "1-1".into(),
        vendor_id: "303a".into(),
        product_id: "4002".into(),
        manufacturer: Some("Espressif".into()),
        product: Some("ESP-Hosted Wi-Fi Transport".into()),
        speed_mbps: Some("480".into()),
        drivers: vec!["esp_usb".into()],
        interfaces: vec!["hci0".into(), "wlan0".into()],
        sysfs_path: Some("/sys/devices/platform/ff300000.usb/usb1/1-1".into()),
    }]
}

pub fn devices() -> Devices {
    Devices {
        battery: Box::new(FakeBattery { start: Instant::now() }),
        backlight: Ok(Box::new(FakeLevel(0.7))),
        volume: Ok(Box::new(FakeLevel(0.45))),
        wifi: Ok(Box::new(FakeWifi {
            on: true,
            connected: Some("Gizlet Lab".into()),
            known: [("Gizlet Lab".into(), WifiIp::default())].into(),
        })),
        bluetooth: Ok(Box::new(FakeBluetooth::new())),
        ssh: Ok(Box::new(FakeSsh { on: false, password: None })),
        usb_ports: Ok(Box::new(FakeUsbPorts::new())),
        clock: Ok(Box::new(FakeClock { zone: "Asia/Shanghai".into(), automatic: true, auto_sync: true })),
        host: Some(Box::new(FakeHost { name: None })),
        power: Some(Box::new(FakePower)),
        freq: Some(Box::new(FakeFreqScaling::new())),
        simulated: true,
        load: LoadMeter::default(),
    }
}

struct FakeBattery {
    start: Instant,
}

impl BatterySource for FakeBattery {
    fn read(&mut self) -> Result<Battery, Missing> {
        let drained = (self.start.elapsed().as_secs() / 60) as u8;
        let percent = 82u8.saturating_sub(drained).max(5);
        if std::env::var("GIZLET_FAKE_CHARGING").is_ok_and(|v| v == "1") {
            return Ok(Battery { percent, charge: Charge::Charging, power_mw: Some(3500), minutes_left: None });
        }
        // A 3000 mAh, 3.7 V battery at 1.6 W.
        let minutes_left = Some(percent as u32 * 30 * 37 * 60 / 16_000);
        Ok(Battery { percent, charge: Charge::Discharging, power_mw: Some(1600), minutes_left })
    }
}

struct FakeLevel(f32);

impl Level for FakeLevel {
    fn get(&mut self) -> Option<f32> {
        Some(self.0)
    }
    fn set(&mut self, value: f32) -> Result<(), String> {
        self.0 = value;
        Ok(())
    }
}

struct FakeWifi {
    on: bool,
    connected: Option<String>,
    known: std::collections::HashMap<String, WifiIp>,
}

const NETWORKS: [(&str, u8, bool); 6] = [
    ("Gizlet Lab", 92, true),
    ("Coffee House", 74, false),
    ("TP-LINK_5G_8A2C", 61, true),
    ("小米路由器", 48, true),
    ("Guest", 33, false),
    ("ChinaNet-xY7p", 18, true),
];

impl Wifi for FakeWifi {
    fn state(&mut self) -> Result<WifiState, String> {
        let signal = self.connected.as_ref().and_then(|c| NETWORKS.iter().find(|n| n.0 == c).map(|n| n.1));
        Ok(WifiState {
            on: self.on,
            adapter: true,
            link: if self.on {
                let ip = self.connected.as_deref().and_then(|ssid| self.read_ip(ssid));
                WifiLink { ssid: self.connected.clone(), connecting: None, signal, ip }
            } else {
                WifiLink::default()
            },
        })
    }

    fn power(&mut self, on: bool) -> Result<(), String> {
        sleep(Duration::from_millis(600));
        self.on = on;
        Ok(())
    }

    fn scan(&mut self) -> Result<Vec<WifiNetwork>, String> {
        if !self.on {
            return Err("Wi-Fi is off".into());
        }
        sleep(Duration::from_millis(1200));
        Ok(NETWORKS
            .iter()
            .map(|&(ssid, signal, secured)| WifiNetwork {
                ssid: ssid.into(),
                signal,
                secured,
                known: self.known.contains_key(ssid),
            })
            .collect())
    }

    fn connect(&mut self, ssid: &str, passphrase: Option<&str>) -> Result<(), String> {
        sleep(Duration::from_millis(1500));
        let secured = NETWORKS.iter().find(|n| n.0 == ssid).is_none_or(|n| n.2);
        let known = self.known.contains_key(ssid);
        if secured && !known && passphrase.is_none_or(|p| p.len() < 8) {
            return Err("invalid passphrase".into());
        }
        self.connected = Some(ssid.into());
        self.known.entry(ssid.into()).or_default();
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        self.connected = None;
        Ok(())
    }

    fn read_ip(&self, ssid: &str) -> Option<WifiIp> {
        self.known.get(ssid).cloned()
    }

    fn save_ip(&mut self, ssid: &str, ip: &WifiIp) -> std::io::Result<()> {
        *self.known.get_mut(ssid).ok_or(std::io::ErrorKind::NotFound)? = ip.clone();
        Ok(())
    }

    fn forget(&mut self, ssid: &str) -> Result<(), String> {
        self.known.remove(ssid);
        if self.connected.as_deref() == Some(ssid) {
            self.connected = None;
        }
        Ok(())
    }
}

struct FakeBluetooth {
    adapter: AdapterInfo,
    devices: Vec<BtDevice>,
    nearby: Vec<BtDevice>,
}

impl FakeBluetooth {
    fn new() -> FakeBluetooth {
        FakeBluetooth {
            adapter: AdapterInfo {
                name: "RTL8761B".into(),
                br_edr: true,
                onboard_max2: false,
                usb_id: Some(("0bda".into(), "8771".into())),
            },
            devices: vec![
                BtDevice {
                    address: "11:22:33:44:55:66".into(),
                    name: "Soundcore 2".into(),
                    kind: DeviceKind::Speaker,
                    paired: true,
                    connected: true,
                    trusted: true,
                    audio_output: true,
                    has_name: true,
                    battery_percent: Some(72),
                    ..BtDevice::default()
                },
                BtDevice {
                    address: "AA:BB:CC:DD:EE:FF".into(),
                    name: "8BitDo Lite 2".into(),
                    kind: DeviceKind::Gamepad,
                    paired: true,
                    connected: false,
                    trusted: true,
                    has_hog: true,
                    has_name: true,
                    battery_percent: Some(90),
                    ..BtDevice::default()
                },
            ],
            nearby: vec![
                BtDevice {
                    address: "66:77:88:99:AA:BB".into(),
                    name: "小米蓝牙遥控器 2 Pro".into(),
                    kind: DeviceKind::Remote,
                    has_voice_mic: true,
                    has_hog: true,
                    has_name: true,
                    appearance: Some(0x0180),
                    battery_percent: Some(85),
                    ..BtDevice::default()
                },
                BtDevice {
                    address: "33:44:55:66:77:88".into(),
                    name: "Keyboard K380".into(),
                    kind: DeviceKind::Keyboard,
                    has_hog: true,
                    has_name: true,
                    battery_percent: Some(64),
                    ..BtDevice::default()
                },
                BtDevice {
                    address: "44:55:66:77:88:99".into(),
                    name: "Xbox Wireless Controller".into(),
                    kind: DeviceKind::Gamepad,
                    has_hog: true,
                    has_name: true,
                    battery_percent: Some(55),
                    ..BtDevice::default()
                },
                BtDevice {
                    address: "55:66:77:88:99:00".into(),
                    name: "MX Anywhere 3S".into(),
                    kind: DeviceKind::Mouse,
                    has_hog: true,
                    has_name: true,
                    appearance: Some(0x03c2),
                    battery_percent: Some(80),
                    ..BtDevice::default()
                },
                BtDevice {
                    address: "22:33:44:55:66:77".into(),
                    name: "JBL Go 3".into(),
                    kind: DeviceKind::Speaker,
                    has_name: true,
                    ..BtDevice::default()
                },
                BtDevice {
                    address: "4C:87:5D:1A:02:9E".into(),
                    name: "4C:87:5D:1A:02:9E".into(),
                    kind: DeviceKind::Unknown,
                    ..BtDevice::default()
                },
            ],
        }
    }
}

impl Bluetooth for FakeBluetooth {
    fn state(&mut self) -> Result<BtState, String> {
        let active_sink = self
            .devices
            .iter()
            .find(|d| d.connected && d.audio_output)
            .map(|d| ActiveBtAudio {
                sink_name: format!("bluez_output.{}.1", d.address.replace(':', "_")),
                mac: d.address.clone(),
                codec: Some("aptx_ll".into()),
                sample_rate: Some(48_000),
            });
        Ok(BtState {
            adapter: Some(self.adapter.clone()),
            audio_ready: true,
            active_sink,
            devices: self.devices.clone(),
        })
    }

    fn scan(&mut self) -> Result<Vec<BtDevice>, String> {
        sleep(Duration::from_millis(800));
        let unpaired: Vec<BtDevice> = self
            .nearby
            .iter()
            .filter(|n| !self.devices.iter().any(|d| d.address == n.address))
            .cloned()
            .collect();
        Ok(gizlet_device::bluetooth::filter_and_sort_nearby(
            unpaired,
            self.adapter.br_edr,
        ))
    }

    fn scan_guided(
        &mut self,
        cancel: &AtomicBool,
        on_update: &mut dyn FnMut(Vec<BtDevice>),
    ) -> Result<Vec<BtDevice>, String> {
        let filter_remotes = || -> Vec<BtDevice> {
            let unpaired: Vec<BtDevice> = self
                .nearby
                .iter()
                .filter(|n| {
                    !self.devices.iter().any(|d| d.address == n.address)
                        && n.kind != DeviceKind::Speaker
                })
                .cloned()
                .collect();
            gizlet_device::bluetooth::filter_and_sort_nearby(unpaired, self.adapter.br_edr)
        };

        for _ in 0..10 {
            if cancel.load(Ordering::Acquire) {
                return Ok(Vec::new());
            }
            sleep(Duration::from_millis(50));
        }
        let initial = filter_remotes();
        on_update(initial.clone());

        for _ in 0..50 {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            sleep(Duration::from_millis(50));
        }
        Ok(initial)
    }

    fn pair_and_connect(
        &mut self,
        address: &str,
        cancel: &AtomicBool,
        on_passkey: &mut dyn FnMut(Option<BtPasskey>),
    ) -> Result<(), String> {
        let is_keyboard = self
            .nearby
            .iter()
            .chain(self.devices.iter())
            .find(|d| d.address == address)
            .is_some_and(|d| d.kind == DeviceKind::Keyboard);

        if is_keyboard {
            let name = self
                .nearby
                .iter()
                .find(|d| d.address == address)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| address.to_string());
            for entered in 0..=6u16 {
                if cancel.load(Ordering::Acquire) {
                    on_passkey(None);
                    return Err("cancelled".into());
                }
                on_passkey(Some(BtPasskey {
                    address: address.to_string(),
                    name: name.clone(),
                    passkey: "482910".into(),
                    entered,
                }));
                for _ in 0..6 {
                    if cancel.load(Ordering::Acquire) {
                        on_passkey(None);
                        return Err("cancelled".into());
                    }
                    sleep(Duration::from_millis(50));
                }
            }
            on_passkey(None);
        } else {
            for _ in 0..10 {
                if cancel.load(Ordering::Acquire) {
                    return Err("cancelled".into());
                }
                sleep(Duration::from_millis(50));
            }
        }

        if let Some(pos) = self.nearby.iter().position(|d| d.address == address) {
            let mut dev = self.nearby.remove(pos);
            dev.paired = true;
            dev.trusted = true;
            dev.connected = true;
            if dev.kind == DeviceKind::Speaker {
                for existing in &mut self.devices {
                    existing.audio_output = false;
                }
                dev.audio_output = true;
            }
            self.devices.insert(0, dev);
            return Ok(());
        }
        self.connect(address)
    }

    fn connect(&mut self, address: &str) -> Result<(), String> {
        sleep(Duration::from_millis(400));
        let is_speaker = self.devices.iter().find(|d| d.address == address).is_some_and(|d| d.kind == DeviceKind::Speaker);
        if is_speaker {
            for d in &mut self.devices {
                d.audio_output = false;
            }
        }
        if let Some(dev) = self.devices.iter_mut().find(|d| d.address == address) {
            dev.connected = true;
            dev.audio_output = is_speaker;
            return Ok(());
        }
        Err(format!("unknown device {address}"))
    }

    fn disconnect(&mut self, address: &str) -> Result<(), String> {
        if let Some(dev) = self.devices.iter_mut().find(|d| d.address == address) {
            dev.connected = false;
            dev.audio_output = false;
        }
        Ok(())
    }

    fn forget(&mut self, address: &str) -> Result<(), String> {
        self.devices.retain(|d| d.address != address);
        Ok(())
    }
}

struct FakeSsh {
    on: bool,
    password: Option<String>,
}

impl Ssh for FakeSsh {
    fn state(&mut self) -> Result<SshState, String> {
        Ok(SshState { on: self.on, running: self.on, keys: self.on.then_some(1), password: self.password.clone() })
    }
    fn set(&mut self, on: bool) -> Result<(), String> {
        sleep(Duration::from_millis(500));
        self.on = on;
        Ok(())
    }
    fn set_password(&mut self, password: &str) -> Result<(), String> {
        self.password = Some(password.into());
        Ok(())
    }
}

struct FakeUsbPorts {
    ports: Vec<UsbPortState>,
}

impl FakeUsbPorts {
    fn new() -> Self {
        Self {
            ports: vec![UsbPortState {
                id: "port-otg".into(),
                label: "otg".into(),
                supported_modes: vec![UsbPortMode::Disabled, UsbPortMode::Host, UsbPortMode::Device],
                default_mode: UsbPortMode::Host,
                mode: UsbPortMode::Host,
                configured_mode: UsbPortMode::Host,
                controllers: vec!["ff300000.usb".into()],
                ..UsbPortState::default()
            }],
        }
    }
}

impl UsbPorts for FakeUsbPorts {
    fn state(&mut self) -> Result<Vec<UsbPortState>, String> {
        Ok(self.ports.clone())
    }

    fn set_mode(&mut self, port_id: &str, mode: UsbPortMode) -> Result<(), UsbModeError> {
        let Some(port) = self.ports.iter_mut().find(|p| p.id == port_id) else {
            return Err(UsbModeError::Message(format!("unknown port {port_id}")));
        };
        if !port.supported_modes.contains(&mode) {
            return Err(UsbModeError::UnsupportedMode);
        }
        port.mode = mode;
        port.configured_mode = mode;
        port.gamepad_available = mode == UsbPortMode::Device;
        port.error = None;
        let active = mode == UsbPortMode::Device;
        port.iface = active.then(|| "usb0".into());
        port.udc_state = active.then(|| "configured".into());
        port.cable_connected = active;
        port.ipv4 = active.then(|| "169.254.42.10".into());
        port.ipv6_ll = active.then(|| "fe80::2".into());
        port.relay_host = active.then(|| "Simulated MacBook".into());
        port.relay_sharing = active;
        Ok(())
    }
}

/// Remembers the zone and simulates manual clock offsets without changing the host OS clock.
struct FakeClock {
    zone: String,
    automatic: bool,
    auto_sync: bool,
}

impl Clock for FakeClock {
    fn state(&mut self, _: &[Link]) -> Result<ClockState, String> {
        Ok(ClockState {
            zone: self.zone.clone(),
            automatic: self.automatic.then_some(AutoTimeZone::Applied),
            synced: self.auto_sync,
            auto_sync: self.auto_sync,
            can_set_time: cfg!(unix),
        })
    }
    fn set_zone(&mut self, zone: &str) -> Result<(), String> {
        self.automatic = zone == AUTO_TIME_ZONE;
        if !self.automatic {
            self.zone = zone.into();
        }
        Ok(())
    }
    fn set_time(&mut self, epoch_secs: i64) -> Result<bool, String> {
        let was_auto = self.auto_sync;
        let now = gizlet_base::manual_time::current_unix_epoch();
        gizlet_base::clock::set_simulated_offset(Some(epoch_secs.saturating_sub(now)));
        self.auto_sync = false;
        Ok(was_auto)
    }
    fn set_auto_sync(&mut self, on: bool) -> Result<(), String> {
        self.auto_sync = on;
        if on {
            gizlet_base::clock::set_simulated_offset(None);
        }
        Ok(())
    }
}

/// Remembers the name; the default is the one from a simulated MAC address.
struct FakeHost {
    name: Option<String>,
}

impl Host for FakeHost {
    fn name(&mut self) -> String {
        self.name.clone().unwrap_or_else(|| "gizlet-a1b2".into())
    }
    fn set_name(&mut self, name: &str) -> Result<(), String> {
        if !name.is_empty() && !valid_hostname(name) {
            return Err(format!("invalid name {name}"));
        }
        self.name = Some(name.to_string()).filter(|n| !n.is_empty());
        Ok(())
    }
}

struct FakePower;

impl Power for FakePower {
    fn actions(&self) -> Vec<PowerAction> {
        vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff]
    }
    fn run(&mut self, action: PowerAction) -> Result<(), String> {
        Err(format!("simulated {action:?}"))
    }
}

struct FakeFreqScaling {
    state: FreqState,
}

impl FakeFreqScaling {
    fn new() -> Self {
        Self {
            state: FreqState {
                cpu: Some(FreqDomainState {
                    opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                    default_range: FreqRange { min_mhz: 1008, max_mhz: 1008 },
                    stock_max_mhz: 1296,
                    configured: FreqRange { min_mhz: 1008, max_mhz: 1008 },
                    active: Some(FreqRange { min_mhz: 1008, max_mhz: 1008 }),
                }),
                gpu: Some(FreqDomainState {
                    opps_mhz: vec![200, 300, 400, 480, 560, 600],
                    default_range: FreqRange { min_mhz: 480, max_mhz: 480 },
                    stock_max_mhz: 480,
                    configured: FreqRange { min_mhz: 480, max_mhz: 480 },
                    active: Some(FreqRange { min_mhz: 480, max_mhz: 480 }),
                }),
                ram: Some(FreqDomainState {
                    opps_mhz: vec![328, 450, 528, 666, 768],
                    default_range: FreqRange { min_mhz: 328, max_mhz: 328 },
                    stock_max_mhz: 666,
                    configured: FreqRange { min_mhz: 328, max_mhz: 328 },
                    active: Some(FreqRange { min_mhz: 328, max_mhz: 328 }),
                }),
            },
        }
    }
}

impl FreqScaling for FakeFreqScaling {
    fn state(&mut self) -> FreqState {
        self.state.clone()
    }

    fn save(&mut self, ranges: FreqRanges) -> Result<(), String> {
        if !self.state.apply_configured(ranges) {
            return Err("invalid clock frequency range".into());
        }
        Ok(())
    }
}
