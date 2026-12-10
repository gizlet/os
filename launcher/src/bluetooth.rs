//! Bluetooth controller metadata, BlueZ/BlueALSA output parsers and default ALSA
//! output routing (`/run/gizlet-asound.conf`).
//!
//! Shared between the GUI launcher and the `gizlet` CLI so every app launch
//! refreshes `/run/gizlet-asound.conf` before `gizlet-run` starts the program.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const ASOUND_CONF: &str = "/run/gizlet-asound.conf";
pub const BLUEALSA_BIN: &str = "/usr/bin/bluealsa";
pub const BLUEALSA_CLI: &str = "/usr/bin/bluealsa-cli";
pub const BLUEALSA_PLUGIN_REL: &str = "lib/alsa-lib/libasound_module_pcm_bluealsa.so";
/// R36MAX2 onboard AIC8800DC USB ID (LE-only controller wired through r36max2-usb-route).
pub const MAX2_ONBOARD_USB: (&str, &str) = ("a69c", "88dc");
/// ESP32-S31 ESP-Hosted USB Wi-Fi + dual-mode Bluetooth adapter USB ID.
pub const ESP_HOSTED_USB: (&str, &str) = ("303a", "4002");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Speaker,
    Gamepad,
    Keyboard,
    Unknown,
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
    let addr = address.to_ascii_uppercase();
    let mut name: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut paired = false;
    let mut trusted = false;
    let mut connected = false;
    let mut has_audio_sink_uuid = false;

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
        } else if let Some(v) = trimmed.strip_prefix("UUID:") {
            let lower = v.to_ascii_lowercase();
            if lower.contains("audio sink") || lower.contains("0000110b") {
                has_audio_sink_uuid = true;
            }
        }
    }

    let kind = classify_device(icon.as_deref(), has_audio_sink_uuid);
    let display = name.or(alias).unwrap_or_else(|| addr.clone());
    BtDevice {
        address: addr,
        name: display,
        kind,
        paired,
        connected,
        trusted,
        audio_output: false,
    }
}

/// Builds a [`BtDevice`] from BlueZ `org.bluez.Device1` D-Bus properties with
/// the same naming and device-kind classification as [`parse_bluetoothctl_info`].
pub fn from_dbus_properties(
    address: &str,
    name: Option<&str>,
    alias: Option<&str>,
    icon: Option<&str>,
    paired: bool,
    trusted: bool,
    connected: bool,
    uuids: &[String],
) -> BtDevice {
    let addr = address.to_ascii_uppercase();
    let clean = |s: Option<&str>| {
        s.map(str::trim)
            .filter(|v| !v.is_empty() && !is_dashed_mac(v, &addr))
            .map(str::to_string)
    };
    let has_audio_sink_uuid = uuids.iter().any(|u| {
        let lower = u.to_ascii_lowercase();
        lower.contains("audio sink") || lower.contains("0000110b")
    });
    let icon_lower = icon.map(|s| s.trim().to_ascii_lowercase());
    let kind = classify_device(icon_lower.as_deref(), has_audio_sink_uuid);
    let display = clean(name).or_else(|| clean(alias)).unwrap_or_else(|| addr.clone());
    BtDevice {
        address: addr,
        name: display,
        kind,
        paired,
        connected,
        trusted,
        audio_output: false,
    }
}

fn classify_device(icon: Option<&str>, has_audio_sink_uuid: bool) -> DeviceKind {
    if has_audio_sink_uuid {
        return DeviceKind::Speaker;
    }
    match icon {
        Some(i) if i.starts_with("audio-") => DeviceKind::Speaker,
        Some(i) if i.contains("input-gaming") => DeviceKind::Gamepad,
        Some(i) if i.contains("input-keyboard") => DeviceKind::Keyboard,
        _ => DeviceKind::Unknown,
    }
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
    let mac = mac.to_ascii_uppercase();
    format!(
        "# Written by the Gizlet Launcher: sound goes to a Bluetooth speaker.\n\
         pcm.!default \"bluealsa:DEV={mac},PROFILE=a2dp\"\n\
         ctl.!default \"bluealsa\"\n"
    )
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

/// Atomically writes `/run/gizlet-asound.conf` when `active_mac` is `Some`,
/// or removes it when `None`.
pub fn sync_asound_conf_at(path: &Path, active_mac: Option<&str>) -> io::Result<()> {
    match active_mac {
        Some(mac) => {
            let content = asound_conf_content(mac);
            if fs::read_to_string(path).ok().as_deref() == Some(content.as_str()) {
                return Ok(());
            }
            crate::write_atomic(path, content.as_bytes())
        }
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// Queries `bluealsa-cli list-pcms` for connected A2DP playback sinks.
pub fn list_a2dp_pcms() -> Vec<BluealsaPcm> {
    if !Path::new(BLUEALSA_CLI).is_file() {
        return Vec::new();
    }
    // Skip spawning bluealsa-cli when Linux reports zero Bluetooth controllers.
    if let Ok(entries) = fs::read_dir("/sys/class/bluetooth") {
        let has_hci = entries
            .flatten()
            .any(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("hci")));
        if !has_hci {
            return Vec::new();
        }
    }
    let Ok(out) = Command::new(BLUEALSA_CLI).arg("list-pcms").output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_bluealsa_pcms(&String::from_utf8_lossy(&out.stdout))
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
fn has_active_acl_link() -> bool {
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
/// when `/run/gizlet-asound.conf` does not exist and no Bluetooth device is
/// currently connected.
pub fn sync_audio_output_if_needed(device_dir: &Path) -> Option<BluealsaPcm> {
    if !Path::new(ASOUND_CONF).exists() && !has_active_acl_link() {
        return None;
    }
    sync_audio_output_prefer(device_dir, None)
}

/// Refreshes `/run/gizlet-asound.conf` to match a connected BlueALSA A2DP
/// speaker (preferring `preferred_mac`, then the already-routed speaker, then
/// the first connected sink) or deletes it when no speaker is connected or the
/// card lacks BlueALSA audio support. Preserves the file while screen casting
/// actively owns system audio routing.
pub fn sync_audio_output_prefer(device_dir: &Path, preferred_mac: Option<&str>) -> Option<BluealsaPcm> {
    if crate::cast::audio_owns_asound_conf(device_dir) {
        return None;
    }
    sync_audio_output_force(device_dir, preferred_mac)
}

/// Unconditionally refreshes `/run/gizlet-asound.conf` to match Bluetooth or
/// onboard audio (called by `gizlet-castd` when tearing down cast audio).
pub fn sync_audio_output_force(device_dir: &Path, preferred_mac: Option<&str>) -> Option<BluealsaPcm> {
    if !current_audio_ready(device_dir) {
        let _ = sync_asound_conf_at(Path::new(ASOUND_CONF), None);
        return None;
    }
    let pcms = list_a2dp_pcms();
    let existing = fs::read_to_string(ASOUND_CONF).ok().and_then(|t| parse_asound_conf_mac(&t));
    let active = choose_a2dp_pcm(&pcms, preferred_mac, existing.as_deref());
    let _ = sync_asound_conf_at(Path::new(ASOUND_CONF), active.as_ref().map(|p| p.mac.as_str()));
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
        assert!(!conf.exists());
        // Removing again when absent is a no-op.
        sync_asound_conf_at(&conf, None).unwrap();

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

        let _ = fs::remove_dir_all(&dir);
    }
}
