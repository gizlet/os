//! Bluetooth controller metadata, BlueZ/BlueALSA output parsers and default ALSA
//! output routing (`/run/gizlet-asound.conf`).
//!
//! Shared between the GUI launcher and the `gizlet` CLI so every app launch
//! refreshes `/run/gizlet-asound.conf` before `gizlet-run` starts the program.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const ASOUND_CONF: &str = "/run/gizlet-asound.conf";
pub const BT_MIC_ROUTE_PATH: &str = "/run/gizlet/bt-mic.json";
pub const BLUEALSA_BIN: &str = "/usr/bin/bluealsa";
pub const BLUEALSA_CLI: &str = "/usr/bin/bluealsa-cli";
pub const BLUEALSA_PLUGIN_REL: &str = "lib/alsa-lib/libasound_module_pcm_bluealsa.so";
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

/// Active ATVV wireless microphone loopback route advertised by `gizlet-bt-remote`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtvvMicRoute {
    pub mac: String,
    pub name: String,
    pub substream: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BtState {
    pub adapter: Option<AdapterInfo>,
    /// True only when both `/usr/bin/bluealsa` and the active Runtime 1's
    /// `lib/alsa-lib/libasound_module_pcm_bluealsa.so` are present.
    pub audio_ready: bool,
    /// Active BlueALSA A2DP playback PCM path, when a speaker is the output.
    pub active_pcm: Option<String>,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluealsaPcm {
    pub path: String,
    pub mac: String,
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

/// Parses `bluealsa-cli list-pcms` output and keeps A2DP playback sinks
/// (`/org/bluealsa/hciX/dev_AA_BB_CC_DD_EE_FF/a2dpsrc/sink`).
pub fn parse_bluealsa_pcms(out: &str) -> Vec<BluealsaPcm> {
    let mut pcms = Vec::new();
    for line in out.lines() {
        let path = line.trim();
        if !path.ends_with("/a2dpsrc/sink") {
            continue;
        }
        let Some(dev_seg) = path.split('/').find(|seg| seg.starts_with("dev_")) else {
            continue;
        };
        let mac = dev_seg.trim_start_matches("dev_").replace('_', ":").to_ascii_uppercase();
        if !is_mac(&mac) {
            continue;
        }
        pcms.push(BluealsaPcm { path: path.to_string(), mac });
    }
    pcms
}

/// Parses `bluealsa-cli volume <PCM_PATH>` output (`Volume: L: 76 R: 76` or `Volume: 76`)
/// into a 0.0–1.0 level (BlueALSA A2DP volume spans 0–127).
pub fn parse_bluealsa_volume(out: &str) -> Option<f32> {
    for line in out.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Volume:") else {
            continue;
        };
        let nums: Vec<u32> = rest
            .split_whitespace()
            .filter_map(|tok| tok.parse::<u32>().ok())
            .collect();
        if nums.is_empty() {
            continue;
        }
        let avg = nums.iter().sum::<u32>() as f32 / nums.len() as f32;
        return Some((avg / 127.0).clamp(0.0, 1.0));
    }
    None
}

/// Converts a 0.0–1.0 level to a BlueALSA A2DP volume value (0–127).
pub fn format_bluealsa_volume(level: f32) -> u8 {
    (level.clamp(0.0, 1.0) * 127.0).round() as u8
}

/// Renders `/run/gizlet-asound.conf` pointing ALSA's default PCM and CTL at `mac`.
pub fn asound_conf_content(mac: &str) -> String {
    asound_conf_content_with_mic(Some(mac), None).unwrap_or_default()
}

/// Renders `/run/gizlet-asound.conf` combining an optional BlueALSA A2DP playback
/// speaker with an optional ATVV loopback capture microphone via `type asym`.
pub fn asound_conf_content_with_mic(
    speaker_mac: Option<&str>,
    mic: Option<&AtvvMicRoute>,
) -> Option<String> {
    match (speaker_mac, mic) {
        (None, None) => None,
        (Some(mac), None) => {
            let mac = mac.to_ascii_uppercase();
            Some(format!(
                "# Written by the Gizlet Launcher: sound goes to a Bluetooth speaker.\n\
                 pcm.!default \"bluealsa:DEV={mac},PROFILE=a2dp\"\n\
                 ctl.!default \"bluealsa\"\n"
            ))
        }
        (None, Some(mic)) => {
            let sub = mic.substream;
            Some(format!(
                "# Written by the Gizlet Launcher: sound captures from ATVV microphone.\n\
                 {local}\
                 pcm.gizlet_local_play {{\n\
                     type plug\n\
                     slave.pcm \"gizlet_local_dmix\"\n\
                 }}\n\
                 pcm.!default {{\n\
                     type asym\n\
                     playback.pcm \"gizlet_local_play\"\n\
                     capture.pcm \"plughw:Loopback,1,{sub}\"\n\
                 }}\n",
                local = crate::audio_route::onboard_dmix("gizlet_local_dmix")
            ))
        }
        (Some(mac), Some(mic)) => {
            let mac = mac.to_ascii_uppercase();
            let sub = mic.substream;
            Some(format!(
                "# Written by the Gizlet Launcher: sound goes to a Bluetooth speaker and ATVV microphone.\n\
                 pcm.!default {{\n\
                     type asym\n\
                     playback.pcm \"bluealsa:DEV={mac},PROFILE=a2dp\"\n\
                     capture.pcm \"plughw:Loopback,1,{sub}\"\n\
                 }}\n\
                 ctl.!default \"bluealsa\"\n"
            ))
        }
    }
}

pub fn read_atvv_mic_route_at(path: &Path) -> Option<AtvvMicRoute> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn active_atvv_mic_route() -> Option<AtvvMicRoute> {
    read_atvv_mic_route_at(Path::new(BT_MIC_ROUTE_PATH))
}

pub fn write_atvv_mic_route_at(path: &Path, route: Option<&AtvvMicRoute>) -> io::Result<()> {
    match route {
        Some(r) => {
            let json = serde_json::to_vec(r).map_err(io::Error::other)?;
            crate::write_atomic(path, &json)
        }
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// Reads the Bluetooth MAC from `/run/gizlet-asound.conf`, if present.
pub fn parse_asound_conf_mac(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(after) = line.split("DEV=").nth(1) else {
            continue;
        };
        let mac = after.split([',', '"', ' ']).next().unwrap_or("");
        if is_mac(mac) {
            return Some(mac.to_ascii_uppercase());
        }
    }
    None
}

/// Both conditions must hold before routing audio through BlueALSA: the base
/// system carries `/usr/bin/bluealsa` and the active Runtime 1 carries the
/// ALSA BlueALSA PCM plugin.
pub fn audio_supported(bluealsa_bin: &Path, runtime_root: Option<&Path>) -> bool {
    bluealsa_bin.is_file() && runtime_root.is_some_and(|root| root.join(BLUEALSA_PLUGIN_REL).is_file())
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

/// Atomically writes `/run/gizlet-asound.conf` for the speaker `active_mac`,
/// or for onboard sound (mixed, see [`crate::audio_route`]) when `None`.
pub fn sync_asound_conf_at(path: &Path, active_mac: Option<&str>) -> io::Result<()> {
    sync_asound_conf_with_mic_at(path, active_mac, None)
}

/// Atomically writes `/run/gizlet-asound.conf` considering a BlueALSA A2DP
/// speaker, an attached USB Audio playback card, and an ATVV wireless
/// microphone; with none of them, routes onboard sound (mixed). A route the
/// system UI service bridged to the same speaker (no microphone) is left as it
/// is.
pub fn sync_asound_conf_full_at(
    path: &Path,
    active_mac: Option<&str>,
    mic: Option<&AtvvMicRoute>,
    usb: Option<&crate::usb_audio::UsbAudioCard>,
    softvol: bool,
    onboard_card: u32,
) -> io::Result<()> {
    let existing = fs::read_to_string(path).ok();
    let existing_route = crate::audio_route::read(existing.as_deref());
    if let (Some(mac), None) = (active_mac, mic) {
        let bridged = crate::audio_route::Route::Bridged(mac.to_ascii_uppercase());
        if existing_route == bridged {
            // Read by every app's ALSA, whatever user it runs as.
            return crate::accounts::set_mode(path, 0o644);
        }
    }
    let content = if active_mac.is_some() {
        asound_conf_content_with_mic(active_mac, mic)
            .unwrap_or_else(|| crate::audio_route::onboard_for(onboard_card))
    } else if let Some(card) = usb {
        crate::audio_route::usb(card, softvol, mic)
    } else {
        crate::audio_route::onboard_with_mic(onboard_card, mic)
    };
    // Read by every app's ALSA, whatever user it runs as.
    crate::write_readable(path, content.as_bytes())
}

/// Atomically writes `/run/gizlet-asound.conf` considering both a BlueALSA
/// A2DP speaker and an ATVV wireless microphone; with neither, onboard sound,
/// mixed. A route the system UI service bridged to the same speaker (no
/// microphone) is left as it is.
pub fn sync_asound_conf_with_mic_at(
    path: &Path,
    active_mac: Option<&str>,
    mic: Option<&AtvvMicRoute>,
) -> io::Result<()> {
    let existing = fs::read_to_string(path).ok();
    if let (Some(mac), None) = (active_mac, mic) {
        let bridged = crate::audio_route::Route::Bridged(mac.to_ascii_uppercase());
        if crate::audio_route::read(existing.as_deref()) == bridged {
            // Read by every app's ALSA, whatever user it runs as.
            return crate::accounts::set_mode(path, 0o644);
        }
    }
    let content = asound_conf_content_with_mic(active_mac, mic).unwrap_or_else(crate::audio_route::onboard);
    // Read by every app's ALSA, whatever user it runs as.
    crate::write_readable(path, content.as_bytes())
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

/// Queries `bluealsa-cli list-pcms` for connected A2DP playback sinks.
pub fn list_a2dp_pcms() -> Vec<BluealsaPcm> {
    if !Path::new(BLUEALSA_CLI).is_file() {
        return Vec::new();
    }
    // Skip spawning bluealsa-cli when Linux reports zero Bluetooth controllers.
    if Path::new("/sys/class/bluetooth").exists() && !has_adapter() {
        return Vec::new();
    }
    let Ok(out) = crate::process::run_for_with(
        Duration::from_secs(3),
        BLUEALSA_CLI,
        &["list-pcms"],
        crate::process::StdinMode::Null,
        crate::process::current_tracker().as_deref(),
    ) else {
        return Vec::new();
    };
    parse_bluealsa_pcms(&out)
}

/// Checks whether the active card + Runtime 1 support BlueALSA audio output.
pub fn current_audio_ready(device_dir: &Path) -> bool {
    let runtime = active_runtime_root(device_dir);
    audio_supported(Path::new(BLUEALSA_BIN), runtime.as_deref())
}

/// Chooses which connected A2DP PCM should be the default output: an explicit
/// `preferred_mac` (when the user just connected a speaker) wins first, then the
/// speaker already routed in `existing_mac`, then the first connected sink.
pub fn choose_a2dp_pcm(pcms: &[BluealsaPcm], preferred_mac: Option<&str>, existing_mac: Option<&str>) -> Option<BluealsaPcm> {
    if let Some(mac) = preferred_mac {
        if let Some(found) = pcms.iter().find(|p| p.mac.eq_ignore_ascii_case(mac)) {
            return Some(found.clone());
        }
    }
    if let Some(mac) = existing_mac {
        if let Some(found) = pcms.iter().find(|p| p.mac.eq_ignore_ascii_case(mac)) {
            return Some(found.clone());
        }
    }
    pcms.first().cloned()
}

/// Returns true when Linux sysfs shows at least one active Bluetooth ACL link
/// (`/sys/class/bluetooth/hciN:HANDLE`), avoiding `bluealsa-cli` forks when an
/// onboard adapter is present but idle with zero connected Bluetooth devices.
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

/// Fast-path audio output sync for app launches: skips spawning `bluealsa-cli`
/// when `/run/gizlet-asound.conf` does not exist and no Bluetooth device,
/// ATVV mic, or USB Audio playback card is currently attached.
pub fn sync_audio_output_if_needed(device_dir: &Path) -> Option<BluealsaPcm> {
    if !Path::new(ASOUND_CONF).exists()
        && !has_active_acl_link()
        && active_atvv_mic_route().is_none()
        && crate::usb_audio::active_playback_card().is_none()
    {
        return None;
    }
    sync_audio_output_prefer(device_dir, None)
}

/// Refreshes `/run/gizlet-asound.conf` to match a connected BlueALSA A2DP
/// speaker (preferring `preferred_mac`, then the already-routed speaker, then
/// the first connected sink), an attached USB Audio playback card, and any
/// active ATVV loopback mic, falling back to onboard mixed audio. Preserves
/// Cast playback routing when active (updating its `capture.pcm` in place if
/// needed).
pub fn sync_audio_output_prefer(device_dir: &Path, preferred_mac: Option<&str>) -> Option<BluealsaPcm> {
    if crate::cast::audio_owns_asound_conf(device_dir) {
        let mic_sub = active_atvv_mic_route().map(|m| m.substream);
        let _ = crate::cast::audio::refresh_cast_route_mic_at(Path::new(ASOUND_CONF), mic_sub);
        return None;
    }
    sync_audio_output_force(device_dir, preferred_mac)
}

/// Unconditionally refreshes `/run/gizlet-asound.conf` to match Bluetooth,
/// attached USB Audio, or onboard audio (called by `gizlet-castd` when tearing
/// down cast audio).
pub fn sync_audio_output_force(device_dir: &Path, preferred_mac: Option<&str>) -> Option<BluealsaPcm> {
    let mic = active_atvv_mic_route();
    let path = Path::new(ASOUND_CONF);
    let existing_text = fs::read_to_string(path).ok();
    let existing_route = crate::audio_route::read(existing_text.as_deref());
    let active = if current_audio_ready(device_dir) {
        let pcms = list_a2dp_pcms();
        let existing_mac = existing_text.as_deref().and_then(parse_asound_conf_mac);
        choose_a2dp_pcm(&pcms, preferred_mac, existing_mac.as_deref())
    } else {
        None
    };
    let existing_usb = match &existing_route {
        crate::audio_route::Route::Usb(u) => Some((u.card, u.usbid.as_str())),
        _ => None,
    };
    let usb = if active.is_none() {
        crate::usb_audio::active_playback_card_prefer(existing_usb)
    } else {
        None
    };
    let existing_same_usb = usb.as_ref().and_then(|c| match &existing_route {
        crate::audio_route::Route::Usb(u)
            if u.card == c.card && u.usbid.eq_ignore_ascii_case(&c.usbid) =>
        {
            Some(u)
        }
        _ => None,
    });
    let newly_attached_usb = usb.is_some() && existing_same_usb.is_none();
    let softvol = match (usb.as_ref(), existing_same_usb) {
        (_, Some(u)) => u.softvol,
        (Some(c), None) => !crate::audio_volume::card_has_hardware_playback_volume(c.card),
        (None, None) => false,
    };
    let saved_usb = if newly_attached_usb {
        usb.as_ref()
            .and_then(|c| crate::device_levels::saved_usb_volume_in_device_dir(device_dir, &c.usbid))
    } else {
        None
    };
    if newly_attached_usb && !softvol {
        if let Some(c) = &usb {
            crate::audio_volume::prepare_usb_card_mixer(c.card, saved_usb);
        }
    }
    let onboard_card = crate::usb_audio::onboard_card();
    let _ = sync_asound_conf_full_at(
        path,
        active.as_ref().map(|p| p.mac.as_str()),
        mic.as_ref(),
        usb.as_ref(),
        softvol,
        onboard_card,
    );
    if newly_attached_usb && softvol {
        if let Some(c) = &usb {
            crate::audio_volume::materialize_softvol_default(c.card, saved_usb);
        }
    }
    active
}

/// Refreshes `/run/gizlet-asound.conf` to match the currently connected BlueALSA
/// A2DP speaker (if the card supports BlueALSA audio) or deletes it otherwise.
/// Returns the active PCM when sound is routed to a Bluetooth speaker.
pub fn sync_audio_output(device_dir: &Path) -> Option<BluealsaPcm> {
    sync_audio_output_prefer(device_dir, None)
}

/// Returns the active BlueALSA PCM path if `/run/gizlet-asound.conf` currently
/// routes audio to a Bluetooth speaker and that PCM is still registered.
pub fn active_routed_pcm() -> Option<BluealsaPcm> {
    let text = fs::read_to_string(ASOUND_CONF).ok()?;
    let target = parse_asound_conf_mac(&text)?;
    list_a2dp_pcms().into_iter().find(|p| p.mac.eq_ignore_ascii_case(&target))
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
        // LE-only adapters (br_edr = false) drop speakers while keeping BLE peripherals.
        let le_only = filter_and_sort_nearby(sorted.clone(), false);
        assert!(!le_only.iter().any(|d| d.kind == DeviceKind::Speaker));
        assert_eq!(le_only.len(), 4);
    }

    #[test]
    fn parses_bluealsa_pcms_and_volume() {
        let out = "\
/org/bluealsa/hci0/dev_11_22_33_44_55_66/a2dpsrc/sink
/org/bluealsa/hci0/dev_AA_BB_CC_DD_EE_FF/hfpag/source
";
        let pcms = parse_bluealsa_pcms(out);
        assert_eq!(
            pcms,
            vec![BluealsaPcm {
                path: "/org/bluealsa/hci0/dev_11_22_33_44_55_66/a2dpsrc/sink".into(),
                mac: "11:22:33:44:55:66".into(),
            }]
        );
        assert_eq!(parse_bluealsa_volume("Volume: L: 127 R: 127\n"), Some(1.0));
        assert_eq!(parse_bluealsa_volume("Volume: L: 0 R: 0\n"), Some(0.0));
        let v = parse_bluealsa_volume("Volume: 64\n").unwrap();
        assert!((v - 64.0 / 127.0).abs() < 1e-4);
        assert_eq!(format_bluealsa_volume(0.0), 0);
        assert_eq!(format_bluealsa_volume(0.6), 76);
        assert_eq!(format_bluealsa_volume(1.0), 127);
    }

    #[test]
    fn writes_and_removes_asound_conf_and_requires_both_audio_halves() {
        let dir = std::env::temp_dir().join(format!("gizlet-bt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let conf = dir.join("gizlet-asound.conf");
        sync_asound_conf_at(&conf, Some("aa:bb:cc:dd:ee:ff")).unwrap();
        let text = fs::read_to_string(&conf).unwrap();
        assert!(text.contains("pcm.!default \"bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp\""));
        assert!(text.contains("ctl.!default \"bluealsa\""));
        assert_eq!(parse_asound_conf_mac(&text).as_deref(), Some("AA:BB:CC:DD:EE:FF"));

        sync_asound_conf_at(&conf, None).unwrap();
        assert_eq!(fs::read_to_string(&conf).unwrap(), crate::audio_route::onboard(), "onboard sound is mixed, not unrouted");
        // A route the system UI service bridged to the same speaker stays.
        fs::write(&conf, crate::audio_route::bluetooth_bridged("aa:bb:cc:dd:ee:ff")).unwrap();
        sync_asound_conf_at(&conf, Some("AA:BB:CC:DD:EE:FF")).unwrap();
        assert!(fs::read_to_string(&conf).unwrap().starts_with(crate::audio_route::BRIDGE_MARKER));
        sync_asound_conf_at(&conf, None).unwrap();
        assert_eq!(fs::read_to_string(&conf).unwrap(), crate::audio_route::onboard());

        let bluealsa = dir.join("bluealsa");
        let rt = dir.join("runtime1");
        let plugin = rt.join(BLUEALSA_PLUGIN_REL);
        // Neither present
        assert!(!audio_supported(&bluealsa, Some(&rt)));
        // Only daemon present
        fs::write(&bluealsa, b"").unwrap();
        assert!(!audio_supported(&bluealsa, Some(&rt)));
        // Only plugin present (old card receiving OTA runtime)
        fs::remove_file(&bluealsa).unwrap();
        fs::create_dir_all(plugin.parent().unwrap()).unwrap();
        fs::write(&plugin, b"").unwrap();
        assert!(!audio_supported(&bluealsa, Some(&rt)));
        // Both present
        fs::write(&bluealsa, b"").unwrap();
        assert!(audio_supported(&bluealsa, Some(&rt)));
        assert!(!audio_supported(&bluealsa, None));

        // Choosing among multiple A2DP sinks keeps the explicit/existing target.
        let pcms = vec![
            BluealsaPcm { path: "/org/bluealsa/hci0/dev_11_11_11_11_11_11/a2dpsrc/sink".into(), mac: "11:11:11:11:11:11".into() },
            BluealsaPcm { path: "/org/bluealsa/hci0/dev_22_22_22_22_22_22/a2dpsrc/sink".into(), mac: "22:22:22:22:22:22".into() },
        ];
        assert_eq!(choose_a2dp_pcm(&pcms, Some("22:22:22:22:22:22"), Some("11:11:11:11:11:11")).unwrap().mac, "22:22:22:22:22:22");
        assert_eq!(choose_a2dp_pcm(&pcms, None, Some("22:22:22:22:22:22")).unwrap().mac, "22:22:22:22:22:22");
        assert_eq!(choose_a2dp_pcm(&pcms, None, Some("33:33:33:33:33:33")).unwrap().mac, "11:11:11:11:11:11");
        assert_eq!(choose_a2dp_pcm(&[], None, None), None);

        // Cast audio ownership arbitration: while gizlet-castd owns gizlet-asound.conf,
        // bluetooth sync_audio_output_prefer must preserve it rather than clobbering it.
        let cast_conf = crate::cast::audio::asound_conf_content("客厅的小米电视 S85", crate::cast::CastAudioMode::TvOnly);
        fs::write(&conf, &cast_conf).unwrap();
        assert!(crate::cast::audio::is_cast_asound_conf(&cast_conf));
        assert_eq!(parse_asound_conf_mac(&cast_conf), None);

        // ATVV wireless mic asym ALSA synthesis (onboard playback + speaker playback + cast playback).
        let mic = AtvvMicRoute { mac: "66:77:88:99:AA:BB".into(), name: "Remote".into(), substream: 1 };
        sync_asound_conf_with_mic_at(&conf, None, Some(&mic)).unwrap();
        let mic_only = fs::read_to_string(&conf).unwrap();
        assert!(mic_only.contains("type asym"));
        assert!(mic_only.contains("playback.pcm \"gizlet_local_play\""));
        assert!(mic_only.contains("capture.pcm \"plughw:Loopback,1,1\""));

        sync_asound_conf_with_mic_at(&conf, Some("11:22:33:44:55:66"), Some(&mic)).unwrap();
        let spk_mic = fs::read_to_string(&conf).unwrap();
        assert!(spk_mic.contains("type asym"));
        assert!(spk_mic.contains("playback.pcm \"bluealsa:DEV=11:22:33:44:55:66,PROFILE=a2dp\""));
        assert!(spk_mic.contains("capture.pcm \"plughw:Loopback,1,1\""));
        assert_eq!(parse_asound_conf_mac(&spk_mic).as_deref(), Some("11:22:33:44:55:66"));

        let cast_mic = crate::cast::audio::asound_conf_content_with_mic(
            "客厅的小米电视 S85",
            crate::cast::CastAudioMode::Both,
            Some(1),
        );
        assert!(crate::cast::audio::is_cast_asound_conf(&cast_mic));
        assert!(cast_mic.contains("type asym"));
        assert!(cast_mic.contains("playback.pcm \"gizlet_cast_play\""));
        assert!(cast_mic.contains("capture.pcm \"plughw:Loopback,1,1\""));

        // USB Audio routing priority: Bluetooth speaker > USB Audio > Onboard.
        let usb_card = crate::usb_audio::UsbAudioCard {
            card: 1,
            id: "Audio".into(),
            usbid: "3302:29e3".into(),
            name: "Moondrop USB Audio".into(),
            playback_device: 0,
            capture_device: Some(0),
            dmix_format: Some(crate::usb_audio::PlaybackFormat {
                format: "S16_LE".into(),
                channels: 2,
                rate: 48_000,
            }),
        };
        // No Bluetooth speaker -> routes to USB Audio.
        sync_asound_conf_full_at(&conf, None, None, Some(&usb_card), false, 0).unwrap();
        let usb_only = fs::read_to_string(&conf).unwrap();
        assert!(matches!(
            crate::audio_route::read(Some(&usb_only)),
            crate::audio_route::Route::Usb(ref u) if u.card == 1 && u.usbid == "3302:29e3"
        ));
        // Bluetooth speaker connected -> Bluetooth takes precedence over USB Audio.
        sync_asound_conf_full_at(&conf, Some("11:22:33:44:55:66"), None, Some(&usb_card), false, 0).unwrap();
        let bt_wins = fs::read_to_string(&conf).unwrap();
        assert_eq!(parse_asound_conf_mac(&bt_wins).as_deref(), Some("11:22:33:44:55:66"));
        // Bluetooth speaker disconnected -> returns to USB Audio, with ATVV mic if active.
        sync_asound_conf_full_at(&conf, None, Some(&mic), Some(&usb_card), false, 0).unwrap();
        let usb_with_mic = fs::read_to_string(&conf).unwrap();
        assert!(matches!(
            crate::audio_route::read(Some(&usb_with_mic)),
            crate::audio_route::Route::Usb(_)
        ));
        assert!(usb_with_mic.contains("capture.pcm \"plughw:Loopback,1,1\""));
        // USB Audio unplugged while onboard is on card 1 -> falls back to onboard card 1.
        sync_asound_conf_full_at(&conf, None, None, None, false, 1).unwrap();
        let onboard1 = fs::read_to_string(&conf).unwrap();
        assert!(onboard1.contains("pcm \"hw:1,0\""));
        assert_eq!(crate::audio_route::read(Some(&onboard1)), crate::audio_route::Route::Onboard);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_hci_adapter_only_when_controller_exists() {
        let dir = std::env::temp_dir().join(format!("gizlet-bt-hci-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(!has_adapter_at(&dir));

        fs::create_dir_all(&dir).unwrap();
        assert!(!has_adapter_at(&dir));

        // ACL handle entries alone do not count as a controller directory.
        fs::create_dir_all(dir.join("hci0:12")).unwrap();
        assert!(!has_adapter_at(&dir));

        fs::create_dir_all(dir.join("hci0")).unwrap();
        assert!(has_adapter_at(&dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
