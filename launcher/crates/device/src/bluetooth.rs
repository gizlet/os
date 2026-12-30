//! Bluetooth controller metadata, BlueZ device discovery parsers, and active
//! PipeWire Bluetooth audio status.

use std::fs;
use std::path::{Path, PathBuf};

/// R36MAX2 onboard AIC8800DC USB ID (LE-only controller wired through r36max2-usb-route).
pub const MAX2_ONBOARD_USB: (&str, &str) = ("a69c", "88dc");
/// ESP32-S31 ESP-Hosted USB Wi-Fi + dual-mode Bluetooth adapter USB ID.
pub const ESP_HOSTED_USB: (&str, &str) = ("303a", "4002");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Remote,
    Gamepad,
    Keyboard,
    Mouse,
    Speaker,
    Unknown,
}

impl DeviceKind {
    /// UI priority order: Remote -> Gamepad -> Keyboard -> Mouse -> Speaker -> Unknown.
    pub fn sort_rank(self) -> u8 {
        match self {
            Self::Remote => 0,
            Self::Gamepad => 1,
            Self::Keyboard => 2,
            Self::Mouse => 3,
            Self::Speaker => 4,
            Self::Unknown => 5,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterInfo {
    pub name: String,
    pub br_edr: bool,
    pub onboard_max2: bool,
    pub usb_id: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtDevice {
    pub address: String,
    pub name: String,
    pub kind: DeviceKind,
    pub paired: bool,
    pub connected: bool,
    pub trusted: bool,
    pub audio_output: bool,
    pub has_voice_mic: bool,
    pub has_hog: bool,
    pub has_name: bool,
    pub battery_percent: Option<u8>,
    pub appearance: Option<u16>,
    pub modalias: Option<String>,
}

impl Default for BtDevice {
    fn default() -> Self {
        Self {
            address: String::new(),
            name: String::new(),
            kind: DeviceKind::Unknown,
            paired: false,
            connected: false,
            trusted: false,
            audio_output: false,
            has_voice_mic: false,
            has_hog: false,
            has_name: false,
            battery_percent: None,
            appearance: None,
            modalias: None,
        }
    }
}

/// Active PipeWire Bluetooth A2DP sink metadata shown in Settings → Sound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveBtAudio {
    pub sink_name: String,
    pub mac: String,
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
}

impl ActiveBtAudio {
    /// Formats `"<name> · <codec> · <rate>"` when codec/rate metadata are known.
    pub fn display_label(&self, device_name: &str) -> String {
        let mut parts = vec![device_name.to_string()];
        if let Some(ref c) = self.codec {
            parts.push(crate::pipewire::format_bluetooth_codec(c));
        }
        if let Some(hz) = self.sample_rate {
            parts.push(crate::pipewire::format_sample_rate(hz));
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BtState {
    pub adapter: Option<AdapterInfo>,
    /// True only when both `/usr/bin/pipewire` in rootfs and Runtime 1's
    /// `lib/alsa-lib/libasound_module_pcm_pipewire.so` are present.
    pub audio_ready: bool,
    /// Active PipeWire Bluetooth A2DP output sink when a Bluetooth audio device is default.
    pub active_sink: Option<ActiveBtAudio>,
    /// Paired devices, connected ones first.
    pub devices: Vec<BtDevice>,
}

impl BtState {
    pub fn audio_speaker(&self) -> Option<&BtDevice> {
        self.devices.iter().find(|d| d.connected && d.audio_output)
    }

    pub fn voice_mic(&self) -> Option<&BtDevice> {
        self.devices.iter().find(|d| d.connected && d.has_voice_mic)
    }

    pub fn summary_name(&self) -> Option<&str> {
        self.audio_speaker()
            .or_else(|| self.devices.iter().find(|d| d.connected))
            .map(|d| d.name.as_str())
    }

    /// Formats the active Bluetooth output label for Settings → Sound
    /// (e.g. `"Soundcore 2 · aptX LL · 48 kHz"`).
    pub fn active_audio_label(&self) -> Option<String> {
        let speaker = self.audio_speaker()?;
        match &self.active_sink {
            Some(sink) => Some(sink.display_label(&speaker.name)),
            None => Some(speaker.name.clone()),
        }
    }
}

/// Returns whether `btmgmt info` reports `br/edr` in `supported settings:`.
pub fn parse_btmgmt_br_edr(out: &str) -> bool {
    out.lines().any(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("supported settings:") else {
            return false;
        };
        rest.split_whitespace().any(|tok| tok == "br/edr")
    })
}

/// Parses `bluetoothctl devices [Paired]` output into `(address, display_name)` pairs.
pub fn parse_bluetoothctl_devices(out: &str) -> Vec<(String, String)> {
    let mut devices = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Device ") else {
            continue;
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let Some(addr) = parts.next().filter(|a| is_mac(a)) else {
            continue;
        };
        let raw_name = parts.next().map(str::trim).unwrap_or("");
        let name = if raw_name.is_empty() || is_dashed_mac(raw_name, addr) {
            addr.to_string()
        } else {
            raw_name.to_string()
        };
        if !devices.iter().any(|(existing, _): &(String, String)| existing.eq_ignore_ascii_case(addr)) {
            devices.push((addr.to_ascii_uppercase(), name));
        }
    }
    devices
}

/// Parses `bluetoothctl info <MAC>` output for one device.
pub fn parse_bluetoothctl_info(out: &str, address: &str) -> BtDevice {
    parse_bluetoothctl_info_with_override(out, address, false)
}

/// Parses `bluetoothctl info <MAC>` output for one device, allowing `force_remote`
/// when user configuration explicitly designates an HID device as a TV remote.
pub fn parse_bluetoothctl_info_with_override(
    out: &str,
    address: &str,
    force_remote: bool,
) -> BtDevice {
    let addr = address.to_ascii_uppercase();
    let mut name: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut paired = false;
    let mut trusted = false;
    let mut connected = false;
    let mut has_audio_sink_uuid = false;
    let mut has_hog = false;
    let mut has_voice_mic = false;
    let mut appearance: Option<u16> = None;
    let mut battery_percent: Option<u8> = None;
    let mut modalias: Option<String> = None;

    for line in out.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("Name:") {
            let v = v.trim();
            if !v.is_empty() && !is_dashed_mac(v, &addr) {
                name = Some(v.to_string());
            }
        } else if let Some(v) = trimmed.strip_prefix("Alias:") {
            let v = v.trim();
            if !v.is_empty() && !is_dashed_mac(v, &addr) {
                alias = Some(v.to_string());
            }
        } else if let Some(v) = trimmed.strip_prefix("Icon:") {
            icon = Some(v.trim().to_ascii_lowercase());
        } else if let Some(v) = trimmed.strip_prefix("Paired:") {
            paired = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = trimmed.strip_prefix("Trusted:") {
            trusted = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = trimmed.strip_prefix("Connected:") {
            connected = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = trimmed.strip_prefix("Appearance:") {
            appearance = parse_appearance_u16(v.trim());
        } else if let Some(v) = trimmed.strip_prefix("Modalias:") {
            let v = v.trim();
            if !v.is_empty() {
                modalias = Some(v.to_string());
            }
        } else if let Some(v) = trimmed.strip_prefix("Battery Percentage:") {
            battery_percent = parse_battery_percent(v.trim());
        } else if let Some(v) = trimmed.strip_prefix("UUID:") {
            let lower = v.to_ascii_lowercase();
            if lower.contains("audio sink") || lower.contains("0000110b") {
                has_audio_sink_uuid = true;
            }
            if lower.contains("human interface device") || lower.contains("00001812") {
                has_hog = true;
            }
            if lower.contains("ab5e0001") {
                has_voice_mic = true;
            }
        }
    }

    let kind = classify_device(
        icon.as_deref(),
        has_audio_sink_uuid,
        has_voice_mic,
        appearance,
        force_remote,
    );
    let has_name = name.is_some() || alias.is_some();
    let display = name.or(alias).unwrap_or_else(|| addr.clone());
    BtDevice {
        address: addr,
        name: display,
        kind,
        paired,
        connected,
        trusted,
        audio_output: false,
        has_voice_mic,
        has_hog,
        has_name,
        battery_percent,
        appearance,
        modalias,
    }
}

/// BlueZ D-Bus properties used to build and classify a [`BtDevice`].
pub struct DbusDeviceProps<'a> {
    pub address: &'a str,
    pub name: Option<&'a str>,
    pub alias: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub uuids: &'a [String],
    pub appearance: Option<u16>,
    pub modalias: Option<&'a str>,
    pub battery_percent: Option<u8>,
    pub force_remote: bool,
}

/// Builds a [`BtDevice`] from BlueZ `org.bluez.Device1` + `Battery1` D-Bus
/// properties with the same classification as [`parse_bluetoothctl_info_with_override`].
pub fn from_dbus_properties(p: DbusDeviceProps<'_>) -> BtDevice {
    let addr = p.address.to_ascii_uppercase();
    let clean = |s: Option<&str>| {
        s.map(str::trim)
            .filter(|v| !v.is_empty() && !is_dashed_mac(v, &addr))
            .map(str::to_string)
    };
    let mut has_audio_sink_uuid = false;
    let mut has_hog = false;
    let mut has_voice_mic = false;
    for u in p.uuids {
        let lower = u.to_ascii_lowercase();
        if lower.contains("audio sink") || lower.contains("0000110b") {
            has_audio_sink_uuid = true;
        }
        if lower.contains("human interface device") || lower.contains("00001812") {
            has_hog = true;
        }
        if lower.contains("ab5e0001") {
            has_voice_mic = true;
        }
    }
    let icon_lower = p.icon.map(|s| s.trim().to_ascii_lowercase());
    let kind = classify_device(
        icon_lower.as_deref(),
        has_audio_sink_uuid,
        has_voice_mic,
        p.appearance,
        p.force_remote,
    );
    let n = clean(p.name);
    let a = clean(p.alias);
    let has_name = n.is_some() || a.is_some();
    let display = n.or(a).unwrap_or_else(|| addr.clone());
    BtDevice {
        address: addr,
        name: display,
        kind,
        paired: p.paired,
        connected: p.connected,
        trusted: p.trusted,
        audio_output: false,
        has_voice_mic,
        has_hog,
        has_name,
        battery_percent: p.battery_percent.map(|v| v.min(100)),
        appearance: p.appearance,
        modalias: p.modalias.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
    }
}

fn parse_appearance_u16(raw: &str) -> Option<u16> {
    let tok = raw.split_whitespace().next()?;
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()
    } else {
        tok.parse::<u16>().ok()
    }
}

fn parse_battery_percent(raw: &str) -> Option<u8> {
    if let (Some(l), Some(r)) = (raw.rfind('('), raw.rfind(')')) {
        if l < r {
            if let Ok(v) = raw[l + 1..r].trim().parse::<u8>() {
                return Some(v.min(100));
            }
        }
    }
    let tok = raw.split_whitespace().next()?;
    let val = if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16).ok()?
    } else {
        tok.parse::<u8>().ok()?
    };
    Some(val.min(100))
}

pub fn classify_device(
    icon: Option<&str>,
    has_audio_sink_uuid: bool,
    has_voice_mic: bool,
    appearance: Option<u16>,
    force_remote: bool,
) -> DeviceKind {
    if has_audio_sink_uuid || icon.is_some_and(|i| i.starts_with("audio-")) {
        return DeviceKind::Speaker;
    }
    if force_remote || has_voice_mic || matches!(appearance, Some(0x0180..=0x01bf)) {
        return DeviceKind::Remote;
    }
    if icon.is_some_and(|i| i.contains("input-mouse")) || appearance == Some(0x03c2) {
        return DeviceKind::Mouse;
    }
    if icon.is_some_and(|i| i.contains("input-gaming")) || matches!(appearance, Some(0x03c3 | 0x03c4)) {
        return DeviceKind::Gamepad;
    }
    if icon.is_some_and(|i| i.contains("input-keyboard")) || appearance == Some(0x03c1) {
        return DeviceKind::Keyboard;
    }
    DeviceKind::Unknown
}

/// Returns whether a scanned device is useful to show (dropping unnamed BLE beacon noise).
pub fn is_beacon_noise(dev: &BtDevice) -> bool {
    !dev.has_name
        && dev.kind == DeviceKind::Unknown
        && !dev.has_hog
        && !dev.has_voice_mic
        && dev.appearance.is_none()
}

/// Filters out paired/uninteresting BLE beacon noise and sorts nearby devices by
/// `Remote -> Gamepad -> Keyboard -> Mouse -> Speaker -> Unknown`, truncated to 24.
pub fn filter_and_sort_nearby(devices: Vec<BtDevice>, br_edr: bool) -> Vec<BtDevice> {
    let mut nearby: Vec<BtDevice> = devices
        .into_iter()
        .filter(|dev| !dev.paired && (br_edr || dev.kind != DeviceKind::Speaker) && !is_beacon_noise(dev))
        .collect();
    nearby.sort_by(|a, b| {
        (a.kind.sort_rank(), !a.has_name, a.name.to_ascii_lowercase(), &a.address).cmp(&(
            b.kind.sort_rank(),
            !b.has_name,
            b.name.to_ascii_lowercase(),
            &b.address,
        ))
    });
    nearby.truncate(24);
    nearby
}

fn is_mac(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 17
        && bytes.iter().enumerate().all(|(i, &b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn is_dashed_mac(name: &str, mac: &str) -> bool {
    name.len() == mac.len()
        && name
            .bytes()
            .zip(mac.bytes())
            .all(|(a, b)| (b == b':' && (a == b'-' || a == b':')) || a.eq_ignore_ascii_case(&b))
}

/// Checks whether the active card + Runtime 1 support PipeWire audio output.
pub fn current_audio_ready(device_dir: &Path) -> bool {
    crate::pipewire::current_audio_ready(device_dir)
}

/// Locates the active Gizlet Runtime 1 root directory using the same precedence
/// as `apps::entry_command`.
pub fn active_runtime_root(device_dir: &Path) -> Option<PathBuf> {
    let runtime = device_dir.join("runtime");
    let mut candidates = Vec::new();
    if cfg!(feature = "gizlet-os") {
        candidates.push(PathBuf::from("/run/gizlet-ota-runtime"));
        candidates.push(runtime.join("1-current"));
    }
    candidates.push(runtime.join("1"));
    for candidate in candidates {
        let resolved = fs::canonicalize(&candidate).unwrap_or(candidate);
        if resolved.join("bin/gizlet-run").is_file() {
            return Some(resolved);
        }
    }
    None
}

/// Returns true when sysfs reports at least one Bluetooth controller (`hci0`, ...).
pub fn has_adapter_at(sysfs_bt: &Path) -> bool {
    let Ok(entries) = fs::read_dir(sysfs_bt) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("hci") && !n.contains(':'))
    })
}

/// Returns true when Linux sysfs shows at least one Bluetooth controller (`/sys/class/bluetooth/hci*`).
pub fn has_adapter() -> bool {
    has_adapter_at(Path::new("/sys/class/bluetooth"))
}

/// Returns true when Linux sysfs shows at least one active Bluetooth ACL link
/// (`/sys/class/bluetooth/hciN:HANDLE`).
pub fn has_active_acl_link() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/bluetooth") else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("hci") && n.contains(':'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_btmgmt_br_edr_capability() {
        let max2 = "\
hci0:\tPrimary controller
\taddr B4:65:DC:DF:D0:D3 version 11 manufacturer 2875 class 0x000000
\tsupported settings: powered connectable discoverable bondable le advertising secure-conn debug-keys privacy static-addr phy-configuration 
\tcurrent settings: powered le secure-conn 
";
        assert!(!parse_btmgmt_br_edr(max2));

        let dual = "\
hci0:\tPrimary controller
\taddr 00:1A:7D:DA:71:13 version 10 manufacturer 93 class 0x000000
\tsupported settings: powered connectable fast-connectable discoverable bondable link-security ssp br/edr le advertising secure-conn debug-keys privacy static-addr
\tcurrent settings: powered br/edr le secure-conn
";
        assert!(parse_btmgmt_br_edr(dual));
    }

    #[test]
    fn parses_bluetoothctl_devices_and_info() {
        let list = "\
Device 11:22:33:44:55:66 Soundcore 2
Device AA:BB:CC:DD:EE:FF 8BitDo Lite 2
Device 4C:87:5D:1A:02:9E 4C-87-5D-1A-02-9E
";
        let devs = parse_bluetoothctl_devices(list);
        assert_eq!(
            devs,
            vec![
                ("11:22:33:44:55:66".into(), "Soundcore 2".into()),
                ("AA:BB:CC:DD:EE:FF".into(), "8BitDo Lite 2".into()),
                ("4C:87:5D:1A:02:9E".into(), "4C:87:5D:1A:02:9E".into()),
            ]
        );

        let speaker_info = "\
Device 11:22:33:44:55:66 (public)
\tName: Soundcore 2
\tAlias: Soundcore 2
\tClass: 0x00240414 (2360340)
\tIcon: audio-card
\tPaired: yes
\tBonded: yes
\tTrusted: yes
\tBlocked: no
\tConnected: yes
\tUUID: Audio Sink                (0000110b-0000-1000-8000-00805f9b34fb)
";
        let dev = parse_bluetoothctl_info(speaker_info, "11:22:33:44:55:66");
        assert_eq!(dev.name, "Soundcore 2");
        assert_eq!(dev.kind, DeviceKind::Speaker);
        assert!(dev.paired && dev.trusted && dev.connected);

        let pad_info = "\
Device AA:BB:CC:DD:EE:FF (random)
\tName: 8BitDo Lite 2
\tIcon: input-gaming
\tPaired: yes
\tTrusted: yes
\tConnected: no
";
        let pad = parse_bluetoothctl_info(pad_info, "aa:bb:cc:dd:ee:ff");
        assert_eq!(pad.address, "AA:BB:CC:DD:EE:FF");
        assert_eq!(pad.kind, DeviceKind::Gamepad);
        assert!(pad.paired && !pad.connected);

        let kb_info = "\
Device 22:33:44:55:66:77 (public)
\tAlias: Keyboard K380
\tIcon: input-keyboard
\tPaired: no
\tConnected: no
";
        let kb = parse_bluetoothctl_info(kb_info, "22:33:44:55:66:77");
        assert_eq!(kb.kind, DeviceKind::Keyboard);
        assert_eq!(kb.name, "Keyboard K380");

        let atvv_remote = "\
Device 66:77:88:99:AA:BB (public)
\tName: 小米蓝牙遥控器 2 Pro
\tAppearance: 0x0180
\tPaired: no
\tTrusted: no
\tConnected: no
\tBattery Percentage: 0x55 (85)
\tModalias: usb:v2717p32B9d0115
\tUUID: Human Interface Device    (00001812-0000-1000-8000-00805f9b34fb)
\tUUID: Unknown                   (ab5e0001-5a21-4f05-bc7d-af01f617b664)
";
        let remote = parse_bluetoothctl_info(atvv_remote, "66:77:88:99:aa:bb");
        assert_eq!(remote.kind, DeviceKind::Remote);
        assert!(remote.has_voice_mic);
        assert!(remote.has_hog);
        assert!(remote.has_name);
        assert_eq!(remote.battery_percent, Some(85));
        assert_eq!(remote.appearance, Some(0x0180));
        assert_eq!(remote.modalias.as_deref(), Some("usb:v2717p32B9d0115"));

        let mouse_info = "\
Device 55:66:77:88:99:00 (random)
\tName: MX Anywhere 3S
\tAppearance: 0x03c2
\tIcon: input-mouse
\tBattery Percentage: 0x3c (60)
\tUUID: Human Interface Device    (00001812-0000-1000-8000-00805f9b34fb)
";
        let mouse = parse_bluetoothctl_info(mouse_info, "55:66:77:88:99:00");
        assert_eq!(mouse.kind, DeviceKind::Mouse);
        assert_eq!(mouse.battery_percent, Some(60));

        // Force-remote override turns an HID/keyboard device into DeviceKind::Remote.
        let forced = parse_bluetoothctl_info_with_override(kb_info, "22:33:44:55:66:77", true);
        assert_eq!(forced.kind, DeviceKind::Remote);

        // zbus D-Bus property construction preserves ATVV, HoG, battery, and Appearance classification.
        let dbus_remote = from_dbus_properties(DbusDeviceProps {
            address: "66:77:88:99:aa:bb",
            name: Some("小米蓝牙遥控器 2"),
            alias: None,
            icon: None,
            paired: true,
            trusted: true,
            connected: true,
            uuids: &[
                "00001812-0000-1000-8000-00805f9b34fb".into(),
                "ab5e0001-5a21-4f05-bc7d-af01f617b664".into(),
            ],
            appearance: Some(0x0180),
            modalias: Some("usb:v2717p32B9d0115"),
            battery_percent: Some(85),
            force_remote: false,
        });
        assert_eq!(dbus_remote.kind, DeviceKind::Remote);
        assert!(dbus_remote.has_voice_mic && dbus_remote.has_hog && dbus_remote.has_name);
        assert_eq!(dbus_remote.battery_percent, Some(85));
        assert_eq!(dbus_remote.appearance, Some(0x0180));
    }

    #[test]
    fn filters_beacon_noise_and_sorts_nearby_by_kind() {
        let beacon = parse_bluetoothctl_info("Device 01:02:03:04:05:06\n\tAlias: 01-02-03-04-05-06\n", "01:02:03:04:05:06");
        assert!(is_beacon_noise(&beacon));

        let unnamed_hid = parse_bluetoothctl_info(
            "Device 02:02:03:04:05:06\n\tUUID: Human Interface Device (00001812-0000-1000-8000-00805f9b34fb)\n",
            "02:02:03:04:05:06",
        );
        assert!(!is_beacon_noise(&unnamed_hid));

        let speaker = parse_bluetoothctl_info(
            "Device 11:22:33:44:55:66\n\tName: Soundcore\n\tUUID: Audio Sink (0000110b-0000-1000-8000-00805f9b34fb)\n",
            "11:22:33:44:55:66",
        );
        let mouse = parse_bluetoothctl_info("Device 55:66:77:88:99:00\n\tName: Mouse\n\tIcon: input-mouse\n", "55:66:77:88:99:00");
        let kb = parse_bluetoothctl_info("Device 22:33:44:55:66:77\n\tName: K380s\n\tIcon: input-keyboard\n", "22:33:44:55:66:77");
        let pad = parse_bluetoothctl_info("Device AA:BB:CC:DD:EE:FF\n\tName: Xbox Wireless\n\tIcon: input-gaming\n", "AA:BB:CC:DD:EE:FF");
        let remote = parse_bluetoothctl_info(
            "Device 66:77:88:99:AA:BB\n\tName: Xiaomi Remote\n\tAppearance: 0x0180\n",
            "66:77:88:99:AA:BB",
        );

        let sorted = filter_and_sort_nearby(
            vec![beacon, speaker, mouse, kb, pad, remote],
            true,
        );
        let kinds: Vec<DeviceKind> = sorted.iter().map(|d| d.kind).collect();
        assert_eq!(
            kinds,
            vec![
                DeviceKind::Remote,
                DeviceKind::Gamepad,
                DeviceKind::Keyboard,
                DeviceKind::Mouse,
                DeviceKind::Speaker,
            ]
        );
        let le_only = filter_and_sort_nearby(sorted.clone(), false);
        assert!(!le_only.iter().any(|d| d.kind == DeviceKind::Speaker));
        assert_eq!(le_only.len(), 4);
    }

    #[test]
    fn formats_active_bluetooth_audio_codec_and_rate() {
        let bt = BtState {
            adapter: None,
            audio_ready: true,
            active_sink: Some(ActiveBtAudio {
                sink_name: "bluez_output.11_22_33_44_55_66.1".into(),
                mac: "11:22:33:44:55:66".into(),
                codec: Some("aptx_ll".into()),
                sample_rate: Some(48_000),
            }),
            devices: vec![BtDevice {
                address: "11:22:33:44:55:66".into(),
                name: "AirPods Pro".into(),
                kind: DeviceKind::Speaker,
                paired: true,
                connected: true,
                audio_output: true,
                has_name: true,
                ..BtDevice::default()
            }],
        };
        assert_eq!(
            bt.active_audio_label().as_deref(),
            Some("AirPods Pro · aptX LL · 48 kHz")
        );
    }

    #[test]
    fn detects_hci_adapter_only_when_controller_exists() {
        let dir = std::env::temp_dir().join(format!("gizlet-bt-hci-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(!has_adapter_at(&dir));

        fs::create_dir_all(&dir).unwrap();
        assert!(!has_adapter_at(&dir));

        fs::create_dir_all(dir.join("hci0:12")).unwrap();
        assert!(!has_adapter_at(&dir));

        fs::create_dir_all(dir.join("hci0")).unwrap();
        assert!(has_adapter_at(&dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
