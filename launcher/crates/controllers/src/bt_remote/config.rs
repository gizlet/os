//! Per-device Bluetooth remote configuration persisted under `/data/device/settings/bluetooth-remotes.json`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const REMOTES_CONFIG_REL: &str = "settings/bluetooth-remotes.json";
pub const DEFAULT_DEVICE_DIR: &str = "/var/lib/gizlet/device";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemotePreset {
    #[default]
    Standard,
    Live,
    Custom,
}

impl RemotePreset {
    pub fn next(self) -> Self {
        match self {
            Self::Standard => Self::Live,
            Self::Live => Self::Custom,
            Self::Custom => Self::Standard,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerKeyAction {
    #[default]
    ScreenToggle,
    Ignore,
    Sleep,
}

impl PowerKeyAction {
    pub fn next(self) -> Self {
        match self {
            Self::ScreenToggle => Self::Ignore,
            Self::Ignore => Self::Sleep,
            Self::Sleep => Self::ScreenToggle,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    #[default]
    AtvvDictate,
    AtvvMic,
    Key,
}

impl VoiceMode {
    pub fn next(self) -> Self {
        match self {
            Self::AtvvDictate => Self::AtvvMic,
            Self::AtvvMic => Self::Key,
            Self::Key => Self::AtvvDictate,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamepadButton {
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    A,
    B,
    X,
    Y,
    L1,
    R1,
    L2,
    R2,
    Select,
    Start,
    Home,
    L3,
    R3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteTarget {
    Gamepad(GamepadButton),
    ActionVolumeUp,
    ActionVolumeDown,
    ActionVolumeMute,
    ActionPower,
    ActionVoice,
    None,
}

impl RemoteTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gamepad(GamepadButton::DpadUp) => "dpad:up",
            Self::Gamepad(GamepadButton::DpadDown) => "dpad:down",
            Self::Gamepad(GamepadButton::DpadLeft) => "dpad:left",
            Self::Gamepad(GamepadButton::DpadRight) => "dpad:right",
            Self::Gamepad(GamepadButton::A) => "button:a",
            Self::Gamepad(GamepadButton::B) => "button:b",
            Self::Gamepad(GamepadButton::X) => "button:x",
            Self::Gamepad(GamepadButton::Y) => "button:y",
            Self::Gamepad(GamepadButton::L1) => "button:l1",
            Self::Gamepad(GamepadButton::R1) => "button:r1",
            Self::Gamepad(GamepadButton::L2) => "button:l2",
            Self::Gamepad(GamepadButton::R2) => "button:r2",
            Self::Gamepad(GamepadButton::Select) => "button:select",
            Self::Gamepad(GamepadButton::Start) => "button:start",
            Self::Gamepad(GamepadButton::Home) => "button:home",
            Self::Gamepad(GamepadButton::L3) => "button:l3",
            Self::Gamepad(GamepadButton::R3) => "button:r3",
            Self::ActionVolumeUp => "action:volume_up",
            Self::ActionVolumeDown => "action:volume_down",
            Self::ActionVolumeMute => "action:volume_mute",
            Self::ActionPower => "action:power",
            Self::ActionVoice => "action:voice",
            Self::None => "none",
        }
    }
}

impl fmt::Display for RemoteTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RemoteTarget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "dpad:up" | "dpad_up" => Self::Gamepad(GamepadButton::DpadUp),
            "dpad:down" | "dpad_down" => Self::Gamepad(GamepadButton::DpadDown),
            "dpad:left" | "dpad_left" => Self::Gamepad(GamepadButton::DpadLeft),
            "dpad:right" | "dpad_right" => Self::Gamepad(GamepadButton::DpadRight),
            "button:a" | "a" => Self::Gamepad(GamepadButton::A),
            "button:b" | "b" => Self::Gamepad(GamepadButton::B),
            "button:x" | "x" => Self::Gamepad(GamepadButton::X),
            "button:y" | "y" => Self::Gamepad(GamepadButton::Y),
            "button:l1" | "l1" => Self::Gamepad(GamepadButton::L1),
            "button:r1" | "r1" => Self::Gamepad(GamepadButton::R1),
            "button:l2" | "l2" => Self::Gamepad(GamepadButton::L2),
            "button:r2" | "r2" => Self::Gamepad(GamepadButton::R2),
            "button:select" | "select" => Self::Gamepad(GamepadButton::Select),
            "button:start" | "start" => Self::Gamepad(GamepadButton::Start),
            "button:home" | "home" | "guide" => Self::Gamepad(GamepadButton::Home),
            "button:l3" | "l3" => Self::Gamepad(GamepadButton::L3),
            "button:r3" | "r3" => Self::Gamepad(GamepadButton::R3),
            "action:volume_up" | "volume_up" => Self::ActionVolumeUp,
            "action:volume_down" | "volume_down" => Self::ActionVolumeDown,
            "action:volume_mute" | "volume_mute" => Self::ActionVolumeMute,
            "action:power" | "power" => Self::ActionPower,
            "action:voice" | "voice" => Self::ActionVoice,
            "none" | "" => Self::None,
            other => return Err(format!("unknown remote target: {other}")),
        })
    }
}

impl Serialize for RemoteTarget {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RemoteTarget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteDeviceConfig {
    pub name: String,
    pub enabled: bool,
    pub preset: RemotePreset,
    pub power_action: PowerKeyAction,
    pub voice_mode: VoiceMode,
    pub overrides: BTreeMap<String, RemoteTarget>,
}

impl Default for RemoteDeviceConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            preset: RemotePreset::Standard,
            power_action: PowerKeyAction::ScreenToggle,
            voice_mode: VoiceMode::AtvvDictate,
            overrides: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    pub version: u32,
    pub devices: BTreeMap<String, RemoteDeviceConfig>,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            version: 1,
            devices: BTreeMap::new(),
        }
    }
}

impl RemoteConfig {
    pub fn config_path(device_dir: &Path) -> PathBuf {
        device_dir.join(REMOTES_CONFIG_REL)
    }

    pub fn default_path() -> PathBuf {
        let dir = std::env::var_os("GIZLET_DEVICE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(gizlet_base::paths::system_data_root()).join("device"));
        Self::config_path(&dir)
    }

    pub fn load_at(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn load(device_dir: &Path) -> Self {
        Self::load_at(&Self::config_path(device_dir))
    }

    pub fn save_at(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        gizlet_base::write_atomic(path, &bytes)
    }

    pub fn save(&self, device_dir: &Path) -> io::Result<()> {
        self.save_at(&Self::config_path(device_dir))
    }

    pub fn get(&self, mac: &str) -> Option<&RemoteDeviceConfig> {
        let key = canonical_mac(mac);
        self.devices.get(&key)
    }

    pub fn get_or_insert_mut(&mut self, mac: &str, name: &str) -> &mut RemoteDeviceConfig {
        let key = canonical_mac(mac);
        let entry = self.devices.entry(key).or_default();
        if !name.is_empty() && entry.name.is_empty() {
            entry.name = name.to_string();
        }
        entry
    }

    pub fn remove(&mut self, mac: &str) -> bool {
        self.devices.remove(&canonical_mac(mac)).is_some()
    }
}

pub fn canonical_mac(mac: &str) -> String {
    mac.trim().to_ascii_uppercase()
}

pub fn scan_override_key(scan: u32) -> String {
    format!("scan:{scan:x}")
}

pub fn key_override_key(code: u16) -> String {
    format!("key:{code}")
}

/// Normalizes an override key (`"scan:0c0221"` -> `"scan:c0221"`, `"key:139"` -> `"key:139"`).
pub fn normalize_override_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if let Some(hex) = trimmed.strip_prefix("scan:") {
        let hex = hex.strip_prefix("0x").unwrap_or(hex);
        let v = u32::from_str_radix(hex, 16).ok()?;
        return Some(scan_override_key(v));
    }
    if let Some(dec) = trimmed.strip_prefix("key:") {
        let v = dec.parse::<u16>().ok()?;
        return Some(key_override_key(v));
    }
    None
}

/// Returns whether user configuration marks an HID device as an enabled TV remote.
pub fn is_forced_remote(cfg: &RemoteConfig, mac: &str) -> bool {
    cfg.get(mac).is_some_and(|d| d.enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_and_loads_schema() {
        let dir = std::env::temp_dir().join(format!("gizlet-remote-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = RemoteConfig::config_path(&dir);

        let mut cfg = RemoteConfig::default();
        let dev = cfg.get_or_insert_mut("aa:bb:cc:11:22:33", "小米蓝牙遥控器 2 Pro");
        dev.preset = RemotePreset::Live;
        dev.power_action = PowerKeyAction::ScreenToggle;
        dev.voice_mode = VoiceMode::AtvvDictate;
        dev.overrides
            .insert(key_override_key(139), RemoteTarget::Gamepad(GamepadButton::Start));
        dev.overrides
            .insert(scan_override_key(0x0c_0221), RemoteTarget::Gamepad(GamepadButton::Y));

        cfg.save_at(&path).unwrap();
        let loaded = RemoteConfig::load_at(&path);
        assert_eq!(loaded, cfg);

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"AA:BB:CC:11:22:33\""));
        assert!(raw.contains("\"button:start\""));
        assert!(raw.contains("\"scan:c0221\""));
        assert!(raw.contains("\"atvv_dictate\""));

        assert_eq!(normalize_override_key("scan:0c0221").as_deref(), Some("scan:c0221"));
        assert_eq!(normalize_override_key("scan:0x0c0040").as_deref(), Some("scan:c0040"));
        assert_eq!(normalize_override_key("key:139").as_deref(), Some("key:139"));

        let _ = fs::remove_dir_all(&dir);
    }
}
