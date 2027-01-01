//! Per-profile player input remapping (`<profile>/launcher/app-input.json`) and
//! pure-Rust foreground / suspend lease tracking for `gizlet-inputd`.
//!
//! Architectural layering:
//! - Layer 1 (`/data/device/settings/input-devices.json`): hardware normalization
//!   per physical controller (`DeviceProfile` fixes inverted hardware buttons,
//!   deadzones, and player slot routing into a standard canonical virtual pad).
//! - Layer 2 (`<profile>/launcher/app-input.json`): player habit layer stacked on
//!   top of Layer 1's merged canonical output, with two tiers:
//!   1. `default` (Profile default): applies system-wide to Home/Launcher, FN menu,
//!      confirm bar, and every app under this profile.
//!   2. `apps[app_id]` (Per-app override): applies only while `app_id` holds a
//!      foreground lease, falling back to `default` on exit or system overlays.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const APP_INPUT_VERSION: u32 = 1;

/// All 16 user-remappable canonical gamepad buttons.
///
/// `FN` (`BTN_MODE`) is permanently reserved by the OS and intentionally absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GameButton {
    A,
    B,
    X,
    Y,
    L1,
    R1,
    L2,
    R2,
    L3,
    R3,
    Select,
    Start,
    Up,
    Down,
    Left,
    Right,
}

impl GameButton {
    pub const ALL: [GameButton; 16] = [
        GameButton::A,
        GameButton::B,
        GameButton::X,
        GameButton::Y,
        GameButton::L1,
        GameButton::R1,
        GameButton::L2,
        GameButton::R2,
        GameButton::L3,
        GameButton::R3,
        GameButton::Select,
        GameButton::Start,
        GameButton::Up,
        GameButton::Down,
        GameButton::Left,
        GameButton::Right,
    ];

    /// Navigation-critical buttons that must always remain bound to 6 distinct
    /// physical buttons (never `Unbound`, never colliding) in a Profile's
    /// system-wide `default` mapping so Home, Settings, FN menu, and confirm
    /// dialogs can never soft-lock on stickless handhelds.
    pub const PROFILE_NAV_LOCKED: [GameButton; 6] = [
        GameButton::A,
        GameButton::B,
        GameButton::Up,
        GameButton::Down,
        GameButton::Left,
        GameButton::Right,
    ];

    pub const fn is_profile_nav_locked(self) -> bool {
        matches!(
            self,
            GameButton::A
                | GameButton::B
                | GameButton::Up
                | GameButton::Down
                | GameButton::Left
                | GameButton::Right
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            GameButton::A => "a",
            GameButton::B => "b",
            GameButton::X => "x",
            GameButton::Y => "y",
            GameButton::L1 => "l1",
            GameButton::R1 => "r1",
            GameButton::L2 => "l2",
            GameButton::R2 => "r2",
            GameButton::L3 => "l3",
            GameButton::R3 => "r3",
            GameButton::Select => "select",
            GameButton::Start => "start",
            GameButton::Up => "up",
            GameButton::Down => "down",
            GameButton::Left => "left",
            GameButton::Right => "right",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "a" => Some(GameButton::A),
            "b" => Some(GameButton::B),
            "x" => Some(GameButton::X),
            "y" => Some(GameButton::Y),
            "l1" => Some(GameButton::L1),
            "r1" => Some(GameButton::R1),
            "l2" => Some(GameButton::L2),
            "r2" => Some(GameButton::R2),
            "l3" => Some(GameButton::L3),
            "r3" => Some(GameButton::R3),
            "select" => Some(GameButton::Select),
            "start" => Some(GameButton::Start),
            "up" => Some(GameButton::Up),
            "down" => Some(GameButton::Down),
            "left" => Some(GameButton::Left),
            "right" => Some(GameButton::Right),
            _ => None,
        }
    }

    /// Compact ASCII/symbol label suitable for handheld button diagrams.
    pub const fn short_label(self) -> &'static str {
        match self {
            GameButton::A => "A",
            GameButton::B => "B",
            GameButton::X => "X",
            GameButton::Y => "Y",
            GameButton::L1 => "L1",
            GameButton::R1 => "R1",
            GameButton::L2 => "L2",
            GameButton::R2 => "R2",
            GameButton::L3 => "L3",
            GameButton::R3 => "R3",
            GameButton::Select => "SEL",
            GameButton::Start => "STA",
            GameButton::Up => "UP",
            GameButton::Down => "DN",
            GameButton::Left => "LT",
            GameButton::Right => "RT",
        }
    }
}

impl Serialize for GameButton {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for GameButton {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        GameButton::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("unknown game button: {s}")))
    }
}

/// Physical source bound to one virtual target button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ButtonBinding {
    Source(GameButton),
    Unbound,
}

impl Serialize for ButtonBinding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            ButtonBinding::Source(btn) => serializer.serialize_str(btn.as_str()),
            ButtonBinding::Unbound => serializer.serialize_str("unbound"),
        }
    }
}

impl<'de> Deserialize<'de> for ButtonBinding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        if s == "unbound" {
            return Ok(ButtonBinding::Unbound);
        }
        GameButton::parse(&s)
            .map(ButtonBinding::Source)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown button binding: {s}")))
    }
}

/// Single-source-of-truth remapping profile shared by both Profile default and
/// per-app overrides.
///
/// Missing entries in `buttons` imply identity (`target -> Source(target)`).
/// Quick A/B and X/Y toggles are pure projections over `buttons`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppInputProfile {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub buttons: BTreeMap<GameButton, ButtonBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpad_as_left_stick: Option<bool>,
}

impl AppInputProfile {
    pub fn binding_of(&self, target: GameButton) -> ButtonBinding {
        self.buttons
            .get(&target)
            .copied()
            .unwrap_or(ButtonBinding::Source(target))
    }

    pub fn set_binding(&mut self, target: GameButton, binding: ButtonBinding) {
        if binding == ButtonBinding::Source(target) {
            self.buttons.remove(&target);
        } else {
            self.buttons.insert(target, binding);
        }
    }

    pub fn reset_binding(&mut self, target: GameButton) {
        self.buttons.remove(&target);
    }

    /// Applies `binding` to `target` in the Profile-wide `default` profile while
    /// maintaining strict 1-to-1 physical exclusivity and navigation safety:
    /// - Navigation-critical keys (`PROFILE_NAV_LOCKED`) can never be `Unbound`.
    /// - Every physical button drives at most ONE logical target across all 16
    ///   `GameButton::ALL` (preventing both opposing D-pad cancellation AND
    ///   shortcut collisions such as `A -> R1` firing Launcher's `R` tab switch
    ///   or `A -> Select` triggering the global `Select` shortcut).
    /// - Binding `target` onto a physical source already owned by another target
    ///   `displaced` atomically swaps `displaced` to `target`'s previous binding
    ///   (or to a free physical key if `target` was `Unbound` and `displaced` is
    ///   navigation-critical).
    ///
    /// Returns `true` if the profile changed, `false` if rejected or unchanged.
    pub fn set_profile_default_binding(
        &mut self,
        target: GameButton,
        binding: ButtonBinding,
    ) -> bool {
        if target.is_profile_nav_locked() && binding == ButtonBinding::Unbound {
            return false;
        }
        let old_binding = self.binding_of(target);
        if old_binding == binding {
            return false;
        }
        if let ButtonBinding::Source(new_phys) = binding {
            if let Some(&displaced) = GameButton::ALL.iter().find(|&&other| {
                other != target && self.binding_of(other) == ButtonBinding::Source(new_phys)
            }) {
                let replacement = match old_binding {
                    ButtonBinding::Source(old_phys) => ButtonBinding::Source(old_phys),
                    ButtonBinding::Unbound if !displaced.is_profile_nav_locked() => {
                        ButtonBinding::Unbound
                    }
                    ButtonBinding::Unbound => {
                        // `displaced` is nav-locked and cannot become `Unbound`.
                        // Because `target` was `Unbound`, at least one physical
                        // key is guaranteed free; prefer `target`'s own key.
                        let is_free = |cand: GameButton| {
                            cand != new_phys
                                && GameButton::ALL.iter().all(|&b| {
                                    b == target
                                        || b == displaced
                                        || self.binding_of(b) != ButtonBinding::Source(cand)
                                })
                        };
                        let free = if is_free(target) {
                            target
                        } else {
                            GameButton::ALL
                                .iter()
                                .copied()
                                .find(|&c| is_free(c))
                                .unwrap_or(displaced)
                        };
                        ButtonBinding::Source(free)
                    }
                };
                self.set_binding(displaced, replacement);
            }
        }
        self.set_binding(target, binding);
        true
    }

    /// Resets `target` back to its identity binding in the Profile-wide `default`
    /// profile, swapping any displaced target cleanly if needed.
    pub fn reset_profile_default_binding(&mut self, target: GameButton) -> bool {
        self.set_profile_default_binding(target, ButtonBinding::Source(target))
    }

    pub fn is_ab_swapped(&self) -> bool {
        self.binding_of(GameButton::A) == ButtonBinding::Source(GameButton::B)
            && self.binding_of(GameButton::B) == ButtonBinding::Source(GameButton::A)
    }

    pub fn toggle_swap_ab(&mut self) {
        let a = self.binding_of(GameButton::A);
        let b = self.binding_of(GameButton::B);
        self.set_binding(GameButton::A, b);
        self.set_binding(GameButton::B, a);
    }

    pub fn is_xy_swapped(&self) -> bool {
        self.binding_of(GameButton::X) == ButtonBinding::Source(GameButton::Y)
            && self.binding_of(GameButton::Y) == ButtonBinding::Source(GameButton::X)
    }

    pub fn toggle_swap_xy(&mut self) {
        let x = self.binding_of(GameButton::X);
        let y = self.binding_of(GameButton::Y);
        self.set_binding(GameButton::X, y);
        self.set_binding(GameButton::Y, x);
    }

    pub fn is_identity(&self) -> bool {
        self.buttons.is_empty() && self.dpad_as_left_stick.is_none()
    }

    pub fn custom_button_count(&self) -> usize {
        self.buttons.len()
    }

    pub fn effective_dpad_stick(&self) -> bool {
        self.dpad_as_left_stick.unwrap_or(false)
    }

    /// Removes redundant identity bindings (`target -> Source(target)`).
    pub fn sanitized(mut self) -> Self {
        self.buttons
            .retain(|&target, &mut binding| binding != ButtonBinding::Source(target));
        self
    }

    /// Sanitizes a profile for use as the Profile-wide `default`, ensuring:
    /// 1. All 6 navigation-critical keys (`A/B/Up/Down/Left/Right`) are bound
    ///    to 6 distinct physical buttons (never `Unbound`, never colliding).
    /// 2. Every physical button drives at most one logical target across all 16
    ///    buttons (any non-nav target whose physical source collides with a
    ///    nav target or earlier target is cleared to `Unbound` so Launcher
    ///    shortcuts like `R1` or `Select` cannot hijack remapped nav keys).
    pub fn sanitized_for_profile_default(mut self) -> Self {
        self = self.sanitized();
        self.buttons.retain(|&target, &mut binding| {
            !(target.is_profile_nav_locked() && binding == ButtonBinding::Unbound)
        });
        // Resolve any duplicate physical source among `PROFILE_NAV_LOCKED`
        // (e.g. from hand-edited or corrupted JSON) by resetting colliding nav
        // keys to identity until all 6 are pairwise distinct. Guaranteed to
        // terminate in <= 6 passes because identity is injective and every
        // collision removes at least one non-identity nav entry.
        for _ in 0..GameButton::PROFILE_NAV_LOCKED.len() {
            let mut collided = Vec::new();
            for (i, &a) in GameButton::PROFILE_NAV_LOCKED.iter().enumerate() {
                let sa = self.binding_of(a);
                for &b in &GameButton::PROFILE_NAV_LOCKED[i + 1..] {
                    if sa == self.binding_of(b) {
                        collided.push(a);
                        collided.push(b);
                    }
                }
            }
            if collided.is_empty() {
                break;
            }
            for btn in collided {
                self.buttons.remove(&btn);
            }
        }
        // Guarantee no non-nav target shares a physical source with a nav key
        // or another non-nav target (prevents e.g. hand-edited `A -> R1` from
        // leaving `R1 -> R1` active and hijacking Launcher shortcuts).
        let mut claimed: Vec<GameButton> = GameButton::PROFILE_NAV_LOCKED
            .iter()
            .filter_map(|&b| match self.binding_of(b) {
                ButtonBinding::Source(src) => Some(src),
                ButtonBinding::Unbound => None,
            })
            .collect();
        for &btn in &GameButton::ALL {
            if btn.is_profile_nav_locked() {
                continue;
            }
            if let ButtonBinding::Source(src) = self.binding_of(btn) {
                if claimed.contains(&src) {
                    self.set_binding(btn, ButtonBinding::Unbound);
                } else {
                    claimed.push(src);
                }
            }
        }
        if self.dpad_as_left_stick == Some(false) {
            self.dpad_as_left_stick = None;
        }
        self
    }

    /// Semantic equivalence check treating `dpad_as_left_stick: None` and `Some(false)`
    /// equivalently when comparing against a baseline profile.
    pub fn semantically_eq(&self, other: &Self) -> bool {
        self.effective_dpad_stick() == other.effective_dpad_stick()
            && GameButton::ALL
                .iter()
                .all(|&b| self.binding_of(b) == other.binding_of(b))
    }
}

fn default_version() -> u32 {
    APP_INPUT_VERSION
}

/// Persisted per-profile remapping file (`/data/profiles/<id>/launcher/app-input.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppInputConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "AppInputProfile::is_identity")]
    pub default: AppInputProfile,
    #[serde(default)]
    pub apps: BTreeMap<String, AppInputProfile>,
}

impl Default for AppInputConfig {
    fn default() -> Self {
        Self {
            version: APP_INPUT_VERSION,
            default: AppInputProfile::default(),
            apps: BTreeMap::new(),
        }
    }
}

impl AppInputConfig {
    pub fn config_path(profile_dir: &Path) -> PathBuf {
        profile_dir.join("launcher/app-input.json")
    }

    pub fn lock_path(profile_dir: &Path) -> PathBuf {
        profile_dir.join("launcher/app-input.lock")
    }

    /// Resolves the active profile folder for `prefix` (mounted `/run/gizlet/profile`
    /// on Gizlet OS, or `<prefix>/profiles/<id>` on desktop/tests).
    pub fn profile_dir_for_prefix(prefix: &Path) -> Option<PathBuf> {
        gizlet_base::profiles::Profiles::new(prefix.to_path_buf())
            .current_dir()
            .ok()
    }

    pub fn load(profile_dir: &Path) -> Self {
        let Ok(text) = fs::read_to_string(Self::config_path(profile_dir)) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    /// Loads `app-input.json`, or on first upgrade before `app-input.json` exists,
    /// migrates legacy `launcher/settings.ini` (`swap_ab`) and legacy device-wide
    /// `dpad_as_left_stick` into `default` in memory.
    pub fn load_or_migrate(profile_dir: &Path, legacy_device_dpad_stick: bool) -> Self {
        let path = Self::config_path(profile_dir);
        if path.is_file() {
            return Self::load(profile_dir);
        }
        let mut cfg = Self::default();
        let settings = gizlet_base::settings::Settings::load(
            &gizlet_base::settings::settings_path(profile_dir),
        );
        if settings.swap_ab {
            cfg.default.toggle_swap_ab();
        }
        if legacy_device_dpad_stick {
            cfg.default.dpad_as_left_stick = Some(true);
        }
        cfg
    }

    pub fn parse(text: &str) -> Self {
        match serde_json::from_str::<Self>(text) {
            Ok(mut cfg) => {
                cfg.version = APP_INPUT_VERSION;
                cfg.default = cfg.default.sanitized_for_profile_default();
                let mut clean = BTreeMap::new();
                for (id, prof) in cfg.apps {
                    if !gizlet_base::names::is_valid_id(&id) {
                        continue;
                    }
                    let prof = prof.sanitized();
                    if !prof.semantically_eq(&cfg.default) {
                        clean.insert(id, prof);
                    }
                }
                cfg.apps = clean;
                cfg
            }
            Err(_) => Self::default(),
        }
    }

    /// Atomically writes `<profile>/launcher/app-input.json` (`0600`) under an
    /// exclusive sibling `app-input.lock`.
    pub fn save(&self, profile_dir: &Path) -> io::Result<()> {
        let path = Self::config_path(profile_dir);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _lock = gizlet_base::FileLock::lock(&Self::lock_path(profile_dir))?;
        let mut normalized = self.clone();
        normalized.version = APP_INPUT_VERSION;
        normalized.default = normalized.default.sanitized_for_profile_default();
        normalized.apps.retain(|id, prof| {
            gizlet_base::names::is_valid_id(id) && !prof.semantically_eq(&normalized.default)
        });
        let body = serde_json::to_string_pretty(&normalized)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        gizlet_base::write_atomic(&path, format!("{body}\n").as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Returns the effective profile for `app_id` (per-app override if present,
    /// otherwise the Profile-wide `default`).
    pub fn effective(&self, app_id: Option<&str>) -> AppInputProfile {
        if let Some(id) = app_id {
            if let Some(app_prof) = self.apps.get(id) {
                let mut out = app_prof.clone();
                if out.dpad_as_left_stick.is_none() {
                    out.dpad_as_left_stick = self.default.dpad_as_left_stick;
                }
                return out;
            }
        }
        self.default.clone()
    }

    pub fn is_app_overridden(&self, app_id: &str) -> bool {
        self.apps.contains_key(app_id)
    }

    pub fn set_default_profile(&mut self, profile: AppInputProfile) {
        self.default = profile.sanitized_for_profile_default();
        self.apps.retain(|_, prof| !prof.semantically_eq(&self.default));
    }

    pub fn set_app_profile(&mut self, app_id: &str, profile: AppInputProfile) {
        if !gizlet_base::names::is_valid_id(app_id) {
            return;
        }
        let mut clean = profile.sanitized();
        // Preserve explicit `Some(false)` override when `default.dpad_as_left_stick` is `Some(true)`.
        if clean.dpad_as_left_stick == Some(false) && !self.default.effective_dpad_stick() {
            clean.dpad_as_left_stick = None;
        }
        if clean.semantically_eq(&self.default) {
            self.apps.remove(app_id);
        } else {
            self.apps.insert(app_id.to_string(), clean);
        }
    }

    pub fn reset_app_profile(&mut self, app_id: &str) {
        self.apps.remove(app_id);
    }
}

/// How much of Layer 2 (`AppInputConfig`) is suspended by an active system overlay
/// or recording screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverrideSuspendMode {
    /// Normal operation: apply `apps[foreground_app] ?? default`.
    #[default]
    None,
    /// Suspend only per-app override and fall back to Profile `default`
    /// (used by FN quick menu, launch splash, and OSD install confirm bar).
    AppOnly,
    /// Suspend all Layer 2 remapping and emit pure Layer 1 normalized physical
    /// buttons (used only while recording a key on `Page::AppButtonMap`).
    All,
}

/// Pure-Rust connection-scoped lease tracker for foreground apps and suspend modes.
#[derive(Clone, Debug, Default)]
pub struct ForegroundOverrideTracker {
    next_seq: u64,
    foreground: HashMap<u64, (u64, String)>,
    suspends: HashMap<u64, OverrideSuspendMode>,
}

impl ForegroundOverrideTracker {
    pub fn set_foreground(&mut self, client_id: u64, app_id: Option<String>) -> bool {
        let prev = self.active_foreground().map(str::to_string);
        match app_id {
            Some(id) if gizlet_base::names::is_valid_id(&id) => {
                self.next_seq = self.next_seq.wrapping_add(1).max(1);
                self.foreground.insert(client_id, (self.next_seq, id));
            }
            _ => {
                self.foreground.remove(&client_id);
            }
        }
        self.active_foreground().map(str::to_string) != prev
    }

    pub fn set_suspend(&mut self, client_id: u64, mode: OverrideSuspendMode) -> bool {
        let prev = self.suspend_mode();
        match mode {
            OverrideSuspendMode::None => {
                self.suspends.remove(&client_id);
            }
            other => {
                self.suspends.insert(client_id, other);
            }
        }
        self.suspend_mode() != prev
    }

    /// Cleans up all leases owned by `client_id` on socket EOF.
    /// Returns `true` if effective foreground or suspend state changed.
    pub fn on_client_disconnected(&mut self, client_id: u64) -> bool {
        let prev_fg = self.active_foreground().map(str::to_string);
        let prev_sus = self.suspend_mode();
        self.foreground.remove(&client_id);
        self.suspends.remove(&client_id);
        self.active_foreground().map(str::to_string) != prev_fg || self.suspend_mode() != prev_sus
    }

    pub fn active_foreground(&self) -> Option<&str> {
        self.foreground
            .values()
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, id)| id.as_str())
    }

    pub fn suspend_mode(&self) -> OverrideSuspendMode {
        let mut mode = OverrideSuspendMode::None;
        for &m in self.suspends.values() {
            match m {
                OverrideSuspendMode::All => return OverrideSuspendMode::All,
                OverrideSuspendMode::AppOnly => mode = OverrideSuspendMode::AppOnly,
                OverrideSuspendMode::None => {}
            }
        }
        mode
    }

    /// Computes the active Layer 2 profile to stack onto Layer 1 canonical slots.
    /// Returns `None` during `OverrideSuspendMode::All` (recording raw standard keys).
    pub fn effective_profile(&self, cfg: &AppInputConfig) -> Option<AppInputProfile> {
        match self.suspend_mode() {
            OverrideSuspendMode::All => None,
            OverrideSuspendMode::AppOnly => Some(cfg.default.clone()),
            OverrideSuspendMode::None => Some(cfg.effective(self.active_foreground())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_swap_projections_share_single_buttons_map() {
        let mut p = AppInputProfile::default();
        assert!(!p.is_ab_swapped() && !p.is_xy_swapped() && p.is_identity());

        p.toggle_swap_ab();
        assert!(p.is_ab_swapped());
        assert_eq!(p.binding_of(GameButton::A), ButtonBinding::Source(GameButton::B));
        assert_eq!(p.binding_of(GameButton::B), ButtonBinding::Source(GameButton::A));
        assert_eq!(p.custom_button_count(), 2);

        p.toggle_swap_ab();
        assert!(!p.is_ab_swapped());
        assert!(p.is_identity(), "toggling back prunes identity entries");

        p.toggle_swap_xy();
        assert!(p.is_xy_swapped());
        p.set_binding(GameButton::X, ButtonBinding::Unbound);
        assert!(!p.is_xy_swapped());
        p.reset_binding(GameButton::X);
        p.reset_binding(GameButton::Y);
        assert!(p.is_identity());
    }

    #[test]
    fn profile_default_protects_nav_keys_from_unbound_while_allowing_remaps() {
        let mut p = AppInputProfile::default();
        p.set_binding(GameButton::A, ButtonBinding::Unbound);
        p.set_binding(GameButton::Up, ButtonBinding::Unbound);
        p.set_binding(GameButton::B, ButtonBinding::Source(GameButton::R1));
        p.set_binding(GameButton::L3, ButtonBinding::Unbound);

        let safe = p.sanitized_for_profile_default();
        assert_eq!(safe.binding_of(GameButton::A), ButtonBinding::Source(GameButton::A));
        assert_eq!(safe.binding_of(GameButton::Up), ButtonBinding::Source(GameButton::Up));
        assert_eq!(safe.binding_of(GameButton::B), ButtonBinding::Source(GameButton::R1));
        assert_eq!(safe.binding_of(GameButton::R1), ButtonBinding::Unbound);
        assert_eq!(safe.binding_of(GameButton::L3), ButtonBinding::Unbound);
    }

    #[test]
    fn profile_default_keeps_all_16_buttons_exclusive_and_displaces_shortcuts() {
        // 1. Live edit: A -> R1 atomically displaces R1 -> A so physical R1 emits ONLY A.
        let mut p = AppInputProfile::default();
        assert!(p.set_profile_default_binding(GameButton::A, ButtonBinding::Source(GameButton::R1)));
        assert_eq!(p.binding_of(GameButton::A), ButtonBinding::Source(GameButton::R1));
        assert_eq!(p.binding_of(GameButton::R1), ButtonBinding::Source(GameButton::A));

        // Resetting A swaps R1 back to identity.
        assert!(p.reset_profile_default_binding(GameButton::A));
        assert!(p.is_identity());

        // A -> Select displaces Select -> A so physical Select never hijacks global Select.
        assert!(p.set_profile_default_binding(GameButton::A, ButtonBinding::Source(GameButton::Select)));
        assert_eq!(p.binding_of(GameButton::A), ButtonBinding::Source(GameButton::Select));
        assert_eq!(p.binding_of(GameButton::Select), ButtonBinding::Source(GameButton::A));
        assert!(p.reset_profile_default_binding(GameButton::A));

        // Unbound non-nav key taking over a nav key's physical button relocates the nav key safely.
        assert!(p.set_profile_default_binding(GameButton::L3, ButtonBinding::Unbound));
        assert!(p.set_profile_default_binding(GameButton::L3, ButtonBinding::Source(GameButton::A)));
        assert_eq!(p.binding_of(GameButton::L3), ButtonBinding::Source(GameButton::A));
        assert_eq!(p.binding_of(GameButton::A), ButtonBinding::Source(GameButton::L3));

        // 2. Live edit: binding Up -> Down swaps Down -> Up so vertical D-pad never cancels to hat_y = 0.
        let mut p = AppInputProfile::default();
        assert!(p.set_profile_default_binding(GameButton::Up, ButtonBinding::Source(GameButton::Down)));
        assert_eq!(p.binding_of(GameButton::Up), ButtonBinding::Source(GameButton::Down));
        assert_eq!(p.binding_of(GameButton::Down), ButtonBinding::Source(GameButton::Up));

        // Resetting Up swaps Down back to Down cleanly.
        assert!(p.reset_profile_default_binding(GameButton::Up));
        assert!(p.is_identity());

        // Binding Up -> L1 then Down -> L1 displaces Up -> Down instead of colliding on L1.
        assert!(p.set_profile_default_binding(GameButton::Up, ButtonBinding::Source(GameButton::L1)));
        assert_eq!(p.binding_of(GameButton::L1), ButtonBinding::Source(GameButton::Up));
        assert!(p.set_profile_default_binding(GameButton::Down, ButtonBinding::Source(GameButton::L1)));
        assert_eq!(p.binding_of(GameButton::Down), ButtonBinding::Source(GameButton::L1));
        assert_eq!(p.binding_of(GameButton::Up), ButtonBinding::Source(GameButton::Down));

        // Unbinding a nav key via set_profile_default_binding is rejected.
        assert!(!p.set_profile_default_binding(GameButton::Left, ButtonBinding::Unbound));
        assert_eq!(p.binding_of(GameButton::Left), ButtonBinding::Source(GameButton::Left));

        // 3. Sanitize on load: corrupted/hand-edited JSON with Up -> Down (leaving Down -> Down)
        // resets colliding Up/Down while preserving unrelated valid A <-> B swap.
        let mut corrupt = AppInputProfile::default();
        corrupt.toggle_swap_ab();
        corrupt.set_binding(GameButton::Up, ButtonBinding::Source(GameButton::Down));
        let safe = corrupt.sanitized_for_profile_default();
        assert!(safe.is_ab_swapped(), "unrelated valid swap must be preserved");
        assert_eq!(safe.binding_of(GameButton::Up), ButtonBinding::Source(GameButton::Up));
        assert_eq!(safe.binding_of(GameButton::Down), ButtonBinding::Source(GameButton::Down));

        // Hand-edited JSON with `A -> R1` (leaving `R1 -> R1` implicit) clears `R1` to `Unbound`
        // so physical R1 does not emit both A and R1.
        let mut shortcut_collision = AppInputProfile::default();
        shortcut_collision.set_binding(GameButton::A, ButtonBinding::Source(GameButton::R1));
        let safe_sc = shortcut_collision.sanitized_for_profile_default();
        assert_eq!(safe_sc.binding_of(GameButton::A), ButtonBinding::Source(GameButton::R1));
        assert_eq!(safe_sc.binding_of(GameButton::R1), ButtonBinding::Unbound);

        // Chained collision: Up -> Down, Down -> Down, Left -> Up -> resolves all colliding nav keys cleanly.
        let mut chain = AppInputProfile::default();
        chain.set_binding(GameButton::Up, ButtonBinding::Source(GameButton::Down));
        chain.set_binding(GameButton::Left, ButtonBinding::Source(GameButton::Up));
        let safe_chain = chain.sanitized_for_profile_default();
        let nav_sources: std::collections::HashSet<_> = GameButton::PROFILE_NAV_LOCKED
            .iter()
            .map(|&b| safe_chain.binding_of(b))
            .collect();
        assert_eq!(nav_sources.len(), GameButton::PROFILE_NAV_LOCKED.len());
    }

    #[test]
    fn app_override_can_restore_standard_layout_under_swapped_profile_default() {
        let mut cfg = AppInputConfig::default();
        let mut def = AppInputProfile::default();
        def.toggle_swap_ab();
        cfg.set_default_profile(def);

        // Unconfigured app inherits Profile default.
        assert!(cfg.effective(Some("io.gizlet.other")).is_ab_swapped());
        assert!(!cfg.is_app_overridden("io.gizlet.other"));

        // Explicitly setting an app to identity overrides the swapped Profile default.
        cfg.set_app_profile("io.gizlet.easyj2me", AppInputProfile::default());
        assert!(cfg.is_app_overridden("io.gizlet.easyj2me"));
        assert!(!cfg.effective(Some("io.gizlet.easyj2me")).is_ab_swapped());

        // Setting it back to match Profile default prunes the redundant entry.
        let mut matching = AppInputProfile::default();
        matching.toggle_swap_ab();
        cfg.set_app_profile("io.gizlet.easyj2me", matching);
        assert!(!cfg.is_app_overridden("io.gizlet.easyj2me"));
    }

    #[test]
    fn config_roundtrip_filters_bad_ids_and_migrates_legacy_settings() {
        let dir = std::env::temp_dir().join(format!("gizlet-app-input-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("launcher")).unwrap();

        // Legacy settings.ini migration when app-input.json does not exist yet.
        let legacy = gizlet_base::settings::Settings {
            swap_ab: true,
            ..gizlet_base::settings::Settings::default()
        };
        legacy.save(&gizlet_base::settings::settings_path(&dir)).unwrap();
        let migrated = AppInputConfig::load_or_migrate(&dir, true);
        assert!(migrated.default.is_ab_swapped());
        assert_eq!(migrated.default.dpad_as_left_stick, Some(true));

        // Save, reload, and verify invalid IDs are rejected.
        let mut cfg = migrated;
        let mut app_prof = AppInputProfile::default();
        app_prof.set_binding(GameButton::Select, ButtonBinding::Source(GameButton::L2));
        app_prof.set_binding(GameButton::R3, ButtonBinding::Unbound);
        app_prof.dpad_as_left_stick = Some(false);
        cfg.set_app_profile("io.gizlet.easyj2me", app_prof);
        cfg.set_app_profile("../evil", AppInputProfile::default());
        cfg.save(&dir).unwrap();

        let reloaded = AppInputConfig::load_or_migrate(&dir, false);
        assert_eq!(reloaded, cfg);
        assert!(!reloaded.apps.contains_key("../evil"));
        assert!(!reloaded.effective(Some("io.gizlet.easyj2me")).effective_dpad_stick());
        assert_eq!(
            reloaded.effective(Some("io.gizlet.easyj2me")).binding_of(GameButton::Select),
            ButtonBinding::Source(GameButton::L2)
        );
        assert_eq!(
            reloaded.effective(Some("io.gizlet.easyj2me")).binding_of(GameButton::R3),
            ButtonBinding::Unbound
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tracker_handles_nested_foreground_leases_and_two_level_suspends() {
        let mut cfg = AppInputConfig::default();
        let mut def = AppInputProfile::default();
        def.toggle_swap_ab();
        cfg.set_default_profile(def);
        let mut app_b = AppInputProfile::default();
        app_b.toggle_swap_xy();
        cfg.set_app_profile("io.gizlet.app-b", app_b);

        let mut t = ForegroundOverrideTracker::default();
        // Desktop -> Profile default
        assert!(t.effective_profile(&cfg).unwrap().is_ab_swapped());

        // App A (inherits default) -> App B (nested override)
        assert!(t.set_foreground(1, Some("io.gizlet.app-a".into())));
        assert!(t.set_foreground(2, Some("io.gizlet.app-b".into())));
        assert_eq!(t.active_foreground(), Some("io.gizlet.app-b"));
        assert!(t.effective_profile(&cfg).unwrap().is_xy_swapped());

        // FN menu opens (AppOnly) -> falls back to Profile default (swap_ab)
        assert!(t.set_suspend(3, OverrideSuspendMode::AppOnly));
        let eff = t.effective_profile(&cfg).unwrap();
        assert!(eff.is_ab_swapped() && !eff.is_xy_swapped());

        // Recording mode (All) preempts AppOnly -> None (pure Layer 1)
        assert!(t.set_suspend(4, OverrideSuspendMode::All));
        assert!(t.effective_profile(&cfg).is_none());

        // Recording client disconnects -> back to AppOnly (Profile default)
        assert!(t.on_client_disconnected(4));
        assert_eq!(t.suspend_mode(), OverrideSuspendMode::AppOnly);
        assert!(t.effective_profile(&cfg).unwrap().is_ab_swapped());

        // FN menu closes -> back to App B
        assert!(t.on_client_disconnected(3));
        assert!(t.effective_profile(&cfg).unwrap().is_xy_swapped());

        // App B exits -> pops back to App A (Profile default)
        assert!(t.on_client_disconnected(2));
        assert_eq!(t.active_foreground(), Some("io.gizlet.app-a"));
        assert!(t.effective_profile(&cfg).unwrap().is_ab_swapped());

        // App A exits -> desktop (Profile default)
        assert!(t.on_client_disconnected(1));
        assert_eq!(t.active_foreground(), None);
        assert!(t.effective_profile(&cfg).unwrap().is_ab_swapped());
    }
}
