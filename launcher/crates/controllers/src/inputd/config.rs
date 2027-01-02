//! Persistent configuration for `gizlet-inputd` (`/data/device/settings/input-devices.json`).
//!
//! Stores per-controller normalization overrides (A/B swap, X/Y swap, stick deadzones,
//! player slot routing), stickless D-Pad <-> Left Stick toggle, global rumble enable,
//! and extended function key / physical slide switch bindings (e.g. TRIMUI Brick Pro).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const CONFIG_VERSION: u32 = 1;
pub const DEFAULT_DEADZONE: f32 = 0.15;
pub const MAX_DEADZONE: f32 = 0.50;
pub const MAX_SLOTS: u8 = 4;

/// How a physical controller routes into virtual canonical gamepad slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "slot", rename_all = "snake_case")]
pub enum SlotMode {
    /// Merge into Player 1 (`slot0`) alongside the built-in handheld controls.
    #[default]
    MirrorP1,
    /// Dedicated player slot (`0` = 1P, `1` = 2P, `2` = 3P, `3` = 4P).
    Slot(u8),
    /// Ignore input from this controller.
    Disabled,
}

impl SlotMode {
    pub fn clamped(self) -> Self {
        match self {
            Self::Slot(s) => Self::Slot(s.min(MAX_SLOTS - 1)),
            other => other,
        }
    }

    pub fn target_slot(self) -> Option<u8> {
        match self {
            Self::MirrorP1 => Some(0),
            Self::Slot(s) => Some(s.min(MAX_SLOTS - 1)),
            Self::Disabled => None,
        }
    }

    /// Cycles through common user-facing modes for external controllers:
    /// `MirrorP1 -> Slot(1) (2P) -> Slot(2) (3P) -> Slot(3) (4P) -> Disabled -> MirrorP1`.
    pub fn cycle(self, step: i32) -> Self {
        const ORDER: [SlotMode; 5] = [
            SlotMode::MirrorP1,
            SlotMode::Slot(1),
            SlotMode::Slot(2),
            SlotMode::Slot(3),
            SlotMode::Disabled,
        ];
        let normalized = match self {
            Self::Slot(0) => Self::MirrorP1,
            other => other.clamped(),
        };
        let idx = ORDER.iter().position(|&m| m == normalized).unwrap_or(0) as i32;
        let next = (idx + step).rem_euclid(ORDER.len() as i32) as usize;
        ORDER[next]
    }
}

/// System action bound to an extended function button or physical slide switch
/// (such as TRIMUI Brick Pro F1 / F2 / side FN switch).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtAction {
    #[default]
    None,
    MuteToggle,
    DpadStickToggle,
    PerfCycle,
    BrightnessStep,
    QuickMenu,
    Screenshot,
}

impl ExtAction {
    pub const ALL: [ExtAction; 7] = [
        ExtAction::None,
        ExtAction::MuteToggle,
        ExtAction::DpadStickToggle,
        ExtAction::PerfCycle,
        ExtAction::BrightnessStep,
        ExtAction::QuickMenu,
        ExtAction::Screenshot,
    ];

    pub fn cycle(self, step: i32) -> Self {
        let idx = Self::ALL.iter().position(|&a| a == self).unwrap_or(0) as i32;
        let next = (idx + step).rem_euclid(Self::ALL.len() as i32) as usize;
        Self::ALL[next]
    }
}

/// Bindings for board-specific extended function keys and physical switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtraBindings {
    pub f1: ExtAction,
    pub f2: ExtAction,
    pub fn_switch_on: ExtAction,
    pub fn_switch_off: ExtAction,
}

impl Default for ExtraBindings {
    fn default() -> Self {
        Self {
            f1: ExtAction::MuteToggle,
            f2: ExtAction::PerfCycle,
            fn_switch_on: ExtAction::MuteToggle,
            fn_switch_off: ExtAction::MuteToggle,
        }
    }
}

/// Per-controller hardware normalization & routing profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceProfile {
    pub id: String,
    pub name: String,
    /// Swaps physical East <-> South for this controller before emitting to the virtual pad.
    pub swap_ab: bool,
    /// Swaps physical North <-> West for this controller before emitting to the virtual pad.
    pub swap_xy: bool,
    /// Radial deadzone for left stick (`0.0..=0.5`).
    pub deadzone_left: f32,
    /// Radial deadzone for right stick (`0.0..=0.5`).
    pub deadzone_right: f32,
    /// Virtual player slot assignment.
    pub slot_mode: SlotMode,
}

impl Default for DeviceProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            swap_ab: false,
            swap_xy: false,
            deadzone_left: DEFAULT_DEADZONE,
            deadzone_right: DEFAULT_DEADZONE,
            slot_mode: SlotMode::MirrorP1,
        }
    }
}

impl DeviceProfile {
    pub fn default_for(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into(), ..Self::default() }
    }

    pub fn sanitized(mut self) -> Self {
        self.deadzone_left = sanitize_deadzone(self.deadzone_left);
        self.deadzone_right = sanitize_deadzone(self.deadzone_right);
        self.slot_mode = self.slot_mode.clamped();
        // Built-in controls always stay on slot 0 (MirrorP1) unless explicitly disabled; never move built-in to 2P.
        if self.id == "builtin" && matches!(self.slot_mode, SlotMode::Slot(s) if s > 0) {
            self.slot_mode = SlotMode::MirrorP1;
        }
        self
    }

    pub fn is_default_settings(&self) -> bool {
        !self.swap_ab
            && !self.swap_xy
            && (self.deadzone_left - DEFAULT_DEADZONE).abs() < 0.005
            && (self.deadzone_right - DEFAULT_DEADZONE).abs() < 0.005
            && self.slot_mode == SlotMode::MirrorP1
    }
}

pub fn sanitize_deadzone(v: f32) -> f32 {
    if !v.is_finite() {
        DEFAULT_DEADZONE
    } else {
        v.clamp(0.0, MAX_DEADZONE)
    }
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

fn default_true() -> bool {
    true
}

/// Top-level persisted configuration for `gizlet-inputd`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputdConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    /// When enabled, physical D-Pad events drive virtual left analog stick (`ABS_X`/`ABS_Y`)
    /// instead of hat D-Pad — essential for stickless handhelds (RG35XX Plus/SP/28XX).
    pub dpad_as_left_stick: bool,
    /// Global master toggle for forwarding virtual `EV_FF` rumble to physical motors.
    #[serde(default = "default_true")]
    pub rumble_enabled: bool,
    pub extra_bindings: ExtraBindings,
    pub devices: BTreeMap<String, DeviceProfile>,
}

impl Default for InputdConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            dpad_as_left_stick: false,
            rumble_enabled: true,
            extra_bindings: ExtraBindings::default(),
            devices: BTreeMap::new(),
        }
    }
}

impl InputdConfig {
    pub fn config_path(device_dir: &Path) -> PathBuf {
        device_dir.join("settings/input-devices.json")
    }

    pub fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Self {
        match serde_json::from_str::<Self>(text) {
            Ok(mut cfg) => {
                cfg.version = CONFIG_VERSION;
                let mut clean = BTreeMap::new();
                for (id, mut prof) in cfg.devices {
                    if id.trim().is_empty() {
                        continue;
                    }
                    if prof.id.is_empty() {
                        prof.id = id.clone();
                    }
                    clean.insert(id, prof.sanitized());
                }
                cfg.devices = clean;
                cfg
            }
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&tmp, format!("{body}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Returns the stored profile for `id`, or a fresh sanitized default populated with `name`.
    pub fn effective_profile(&self, id: &str, name: &str) -> DeviceProfile {
        match self.devices.get(id) {
            Some(existing) => {
                let mut p = existing.clone();
                if p.id.is_empty() {
                    p.id = id.to_string();
                }
                if !name.is_empty() {
                    p.name = name.to_string();
                }
                p.sanitized()
            }
            None => DeviceProfile::default_for(id, name),
        }
    }

    pub fn upsert_profile(&mut self, profile: DeviceProfile) {
        let clean = profile.sanitized();
        if clean.id.trim().is_empty() {
            return;
        }
        self.devices.insert(clean.id.clone(), clean);
    }

    pub fn reset_profile(&mut self, id: &str) {
        self.devices.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_sanitization() {
        let dir = std::env::temp_dir().join(format!("gizlet-inputd-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = InputdConfig::config_path(&dir);

        let mut cfg = InputdConfig {
            dpad_as_left_stick: true,
            rumble_enabled: false,
            extra_bindings: ExtraBindings {
                f1: ExtAction::DpadStickToggle,
                f2: ExtAction::BrightnessStep,
                fn_switch_on: ExtAction::MuteToggle,
                fn_switch_off: ExtAction::None,
            },
            ..InputdConfig::default()
        };
        cfg.upsert_profile(DeviceProfile {
            id: "bt:AA:BB:CC:DD:EE:FF".into(),
            name: "ipega PG-SWP097A".into(),
            swap_ab: true,
            swap_xy: true,
            deadzone_left: 0.99,
            deadzone_right: -1.0,
            slot_mode: SlotMode::Slot(9),
        });
        cfg.upsert_profile(DeviceProfile {
            id: "builtin".into(),
            name: "H700 Gamepad".into(),
            slot_mode: SlotMode::Slot(2),
            ..DeviceProfile::default()
        });
        cfg.save(&path).unwrap();

        let loaded = InputdConfig::load(&path);
        assert!(loaded.dpad_as_left_stick);
        assert!(!loaded.rumble_enabled);
        assert_eq!(loaded.extra_bindings.f1, ExtAction::DpadStickToggle);
        let bt = loaded.effective_profile("bt:AA:BB:CC:DD:EE:FF", "ipega");
        assert!(bt.swap_ab);
        assert!(bt.swap_xy);
        assert!((bt.deadzone_left - MAX_DEADZONE).abs() < 1e-6);
        assert!((bt.deadzone_right - 0.0).abs() < 1e-6);
        assert_eq!(bt.slot_mode, SlotMode::Slot(3));
        // Built-in cannot be moved to 2P+.
        let bi = loaded.effective_profile("builtin", "H700 Gamepad");
        assert_eq!(bi.slot_mode, SlotMode::MirrorP1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_falls_back_to_defaults() {
        let cfg = InputdConfig::parse("{not json");
        assert_eq!(cfg, InputdConfig::default());
        assert!(cfg.rumble_enabled);
        assert!(!cfg.dpad_as_left_stick);
    }

    #[test]
    fn slot_mode_and_ext_action_cycle_wrap_cleanly() {
        assert_eq!(SlotMode::MirrorP1.cycle(1), SlotMode::Slot(1));
        assert_eq!(SlotMode::Slot(1).cycle(-1), SlotMode::MirrorP1);
        assert_eq!(SlotMode::Disabled.cycle(1), SlotMode::MirrorP1);
        assert_eq!(SlotMode::MirrorP1.cycle(-1), SlotMode::Disabled);

        let mut a = ExtAction::None;
        for _ in 0..ExtAction::ALL.len() {
            a = a.cycle(1);
        }
        assert_eq!(a, ExtAction::None);
    }
}
