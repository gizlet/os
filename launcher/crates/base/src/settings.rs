//! The launcher's own preferences, kept as `key = value` lines in the current
//! profile's `launcher/settings.ini`, and the device's power settings.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    /// Follows `LC_ALL`, `LC_MESSAGES` or `LANG`, or the macOS preference.
    Auto,
    ZhCn,
    En,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageMeta {
    pub lang: Language,
    pub code: &'static str,
    pub script_glyph: &'static str,
    pub native_name: &'static str,
    pub badge: &'static str,
    pub os_name: &'static str,
    pub choose_prompt: &'static str,
    pub welcome_line: &'static str,
    pub tagline: &'static str,
    pub confirm_hint: &'static str,
    pub switch_hint: &'static str,
    pub skip_hint: &'static str,
    pub aurora_tint: [u8; 3],
    pub card_top: u32,
    pub card_bottom: u32,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::Auto, Language::ZhCn, Language::En];
    /// All concrete selectable languages (excluding [`Language::Auto`]).
    /// First-boot 3D language picker, glyph pre-seeding, and wrap threshold read this list directly.
    pub const CONCRETE: &'static [Language] = &[Language::ZhCn, Language::En];

    /// Metadata for a concrete language; [`Language::Auto`] resolves first.
    pub fn meta(self) -> LanguageMeta {
        match self.resolve() {
            Language::ZhCn => LanguageMeta {
                lang: Language::ZhCn,
                code: "zh-cn",
                script_glyph: "中",
                native_name: "简体中文",
                badge: "ZH · CN",
                os_name: "质子 OS",
                choose_prompt: "选择系统语言",
                welcome_line: "你好，欢迎来到质子 OS",
                tagline: "你的掌上世界，此刻开启",
                confirm_hint: "确认",
                switch_hint: "切换语言",
                skip_hint: "跳过",
                aurora_tint: [255, 206, 76],
                card_top: 0x2e2a45,
                card_bottom: 0x171b2d,
            },
            Language::En | Language::Auto => LanguageMeta {
                lang: Language::En,
                code: "en",
                script_glyph: "Aa",
                native_name: "English",
                badge: "EN · INTL",
                os_name: "Gizlet OS",
                choose_prompt: "Select Language",
                welcome_line: "Hello, welcome to Gizlet OS",
                tagline: "Your pocket world awaits",
                confirm_hint: "Confirm",
                switch_hint: "Switch",
                skip_hint: "Skip",
                aurora_tint: [64, 198, 255],
                card_top: 0x1b3150,
                card_bottom: 0x121c30,
            },
        }
    }

    /// Parses a concrete language key (`zh-cn`, `en`, ...); ignores `auto` and unknown values.
    pub fn parse_concrete(key: &str) -> Option<Language> {
        let key = key.trim();
        Self::CONCRETE.iter().copied().find(|l| l.key() == key)
    }

    /// Resolves `self`, consulting an optional device-wide default language when set to [`Language::Auto`].
    pub fn resolve_with_default(self, device_default: Option<Language>) -> Language {
        match self {
            Language::Auto => device_default.filter(|l| *l != Language::Auto).unwrap_or_else(|| self.resolve()),
            other => other,
        }
    }

    /// The concrete language: `ZhCn` or `En`. `Auto` is resolved once per
    /// run, as it is read on every frame and macOS's preference needs a process.
    pub fn resolve(self) -> Language {
        static SYSTEM: std::sync::OnceLock<Language> = std::sync::OnceLock::new();
        match self {
            Language::Auto => *SYSTEM.get_or_init(|| {
                let env = ["LC_ALL", "LC_MESSAGES", "LANG"]
                    .iter()
                    .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
                    .unwrap_or_default();
                if env.to_ascii_lowercase().starts_with("zh") || system_prefers_chinese() {
                    Language::ZhCn
                } else {
                    Language::En
                }
            }),
            other => other,
        }
    }

    /// The code apps get in `GIZLET_LANG`: `en`, or `zh-CN` otherwise.
    pub fn app_code(self) -> &'static str {
        match self.resolve() {
            Language::En => "en",
            _ => "zh-CN",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::ZhCn => "zh-cn",
            Language::En => "en",
        }
    }
}

#[cfg(target_os = "macos")]
fn system_prefers_chinese() -> bool {
    let mut cmd = std::process::Command::new("defaults");
    cmd.args(["read", "-g", "AppleLanguages"]);
    crate::process::isolate_child(&mut cmd)
        .output()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.lines().find(|l| l.contains('"')).is_some_and(|l| l.contains("zh"))
        })
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn system_prefers_chinese() -> bool {
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
}

/// Cover artwork priority for `我的 ROM` and ROM detail pages (purely local, zero grid network fetches).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RomCoverSource {
    /// Prefer local TF card boxart (Tianma G / Pegasus / ES / sibling), falling back to Store `icon.png`.
    #[default]
    LocalFirst,
    /// Prefer Store `icon.png` (saved by existing shell or manual "Use Store art as icon"), falling back to local boxart.
    StoreFirst,
}

impl RomCoverSource {
    pub fn key(self) -> &'static str {
        match self {
            Self::LocalFirst => "local_first",
            Self::StoreFirst => "store_first",
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v.trim() {
            "local_first" => Some(Self::LocalFirst),
            "store_first" => Some(Self::StoreFirst),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::LocalFirst => Self::StoreFirst,
            Self::StoreFirst => Self::LocalFirst,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub language: Language,
    pub theme: Theme,
    /// Confirm with the bottom face button and go back with the right one.
    pub swap_ab: bool,
    pub clock_24h: bool,
    pub battery_percent: bool,
    /// Short sounds as the focus moves, a page opens or closes and a setting changes.
    pub ui_sounds: bool,
    /// Soft background music on the launcher home when no other audio is playing.
    pub bgm_on: bool,
    /// Artwork source priority in `我的 ROM` (`local_first` default, or `store_first`).
    pub rom_cover_source: RomCoverSource,
    /// Auto-play muted local preview videos on `我的 ROM` focus dwell and ROM detail header.
    pub rom_local_videos: bool,
    /// The app this profile starts as its launcher instead of the built-in home
    /// (`launcher = ID`); none, or an empty value, for the built-in one.
    pub launcher: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: Language::Auto,
            theme: Theme::Light,
            swap_ab: false,
            clock_24h: true,
            battery_percent: true,
            ui_sounds: true,
            bgm_on: true,
            rom_cover_source: RomCoverSource::LocalFirst,
            rom_local_videos: true,
            launcher: None,
        }
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

impl Settings {
    /// Reads settings; unknown keys and bad values keep their defaults.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "language" => {
                    if let Some(l) = Language::ALL.into_iter().find(|l| l.key() == v) {
                        s.language = l;
                    }
                }
                "theme" => match v {
                    "dark" => s.theme = Theme::Dark,
                    "light" => s.theme = Theme::Light,
                    _ => {}
                },
                "swap_ab" => s.swap_ab = parse_bool(v).unwrap_or(s.swap_ab),
                "clock_24h" => s.clock_24h = parse_bool(v).unwrap_or(s.clock_24h),
                "battery_percent" => s.battery_percent = parse_bool(v).unwrap_or(s.battery_percent),
                "ui_sounds" => s.ui_sounds = parse_bool(v).unwrap_or(s.ui_sounds),
                "bgm_on" => s.bgm_on = parse_bool(v).unwrap_or(s.bgm_on),
                "rom_cover_source" => {
                    if let Some(src) = RomCoverSource::parse(v) {
                        s.rom_cover_source = src;
                    }
                }
                "rom_local_videos" => {
                    s.rom_local_videos = parse_bool(v).unwrap_or(s.rom_local_videos);
                }
                // Anything but an app ID means the built-in launcher.
                "launcher" => s.launcher = Some(v).filter(|id| crate::names::is_valid_id(id)).map(str::to_string),
                _ => {}
            }
        }
        s
    }

    pub fn render(&self) -> String {
        let theme = match self.theme {
            Theme::Dark => "dark",
            Theme::Light => "light",
        };
        let mut text = format!(
            "language = {}\ntheme = {}\nswap_ab = {}\nclock_24h = {}\nbattery_percent = {}\nui_sounds = {}\nbgm_on = {}\nrom_cover_source = {}\nrom_local_videos = {}\n",
            self.language.key(),
            theme,
            self.swap_ab,
            self.clock_24h,
            self.battery_percent,
            self.ui_sounds,
            self.bgm_on,
            self.rom_cover_source.key(),
            self.rom_local_videos
        );
        if let Some(launcher) = &self.launcher {
            text.push_str(&format!("launcher = {launcher}\n"));
        }
        text
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    /// Writes the file atomically with file + parent-directory `fsync`, so a power cut keeps the old copy.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        crate::write_atomic(path, self.render().as_bytes())
    }
}

/// The system's power settings, which gizlet-power reads: the seconds without
/// input before the device sleeps, 0 for never, on battery (`sleep_after`) and
/// on external power (`sleep_after_charging`).
pub struct Power {
    path: PathBuf,
    pub sleep_after: u32,
    pub sleep_after_charging: u32,
}

impl Power {
    /// The choices offered, in order: 1, 3, 5, 10 and 30 minutes, then never.
    pub const SLEEP_AFTER: [u32; 6] = [60, 180, 300, 600, 1800, 0];
    /// gizlet-power's default when the file has no value.
    const DEFAULT: u32 = 300;

    /// A device setting, shared by every profile: `/data/device/settings/power.ini`
    /// on Gizlet OS, which gizlet-power reads.
    pub fn path() -> PathBuf {
        crate::paths::prefix().join("device/settings/power.ini")
    }

    /// Without `sleep_after_charging` the device never sleeps while charging,
    /// as in gizlet-power.
    pub fn load(path: PathBuf) -> Power {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let value = |key: &str| {
            text.lines().find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == key).then(|| v.trim().parse().ok()).flatten()
            })
        };
        let sleep_after = value("sleep_after").unwrap_or(Power::DEFAULT);
        let sleep_after_charging = value("sleep_after_charging").unwrap_or(0);
        Power { path, sleep_after, sleep_after_charging }
    }

    /// Moves the battery or the charging value `step` choices on (±1).
    pub fn cycle(&mut self, charging: bool, step: i32) {
        let value = if charging { &mut self.sleep_after_charging } else { &mut self.sleep_after };
        let n = Power::SLEEP_AFTER.len() as i32;
        let at = Power::SLEEP_AFTER.iter().position(|s| s == value).unwrap_or(2) as i32;
        *value = Power::SLEEP_AFTER[(at + step).rem_euclid(n) as usize];
    }

    pub fn file_path(&self) -> &Path {
        &self.path
    }

    pub fn render(&self) -> String {
        format!(
            "# Seconds without input before the device sleeps, on battery and on\n# external power; 0 is never.\nsleep_after = {}\nsleep_after_charging = {}\n",
            self.sleep_after, self.sleep_after_charging
        )
    }

    pub fn save(&self) -> std::io::Result<()> {
        crate::write_atomic(&self.path, self.render().as_bytes())
    }
}

/// The launcher's settings in a profile's folder.
pub fn settings_path(profile: &Path) -> PathBuf {
    profile.join("launcher/settings.ini")
}

/// First-boot welcome marker created once by `gizlet-mount-data` on a fresh card
/// and removed atomically once the user confirms a language.
pub fn welcome_pending_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/welcome-pending")
}

/// Device-wide default language written at first-boot completion so newly created
/// profiles inherit the chosen language rather than falling back to `LC_ALL=C`.
pub fn default_language_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/default-language")
}

/// Loads the stored device-wide default language, if valid.
pub fn load_default_language(prefix: &Path) -> Option<Language> {
    let text = std::fs::read_to_string(default_language_path(prefix)).ok()?;
    Language::parse_concrete(&text)
}

/// Atomically persists the device-wide default language (`zh-cn`, `en`, ...).
pub fn save_default_language(prefix: &Path, lang: Language) -> std::io::Result<()> {
    let concrete = lang.resolve();
    crate::write_atomic(&default_language_path(prefix), format!("{}\n", concrete.key()).as_bytes())
}

/// Whether the Launcher should enter the first-boot welcome flow on startup.
///
/// - `GIZLET_WELCOME=1` always forces the welcome flow (for testing/preview).
/// - `GIZLET_SCRIPT` without `GIZLET_WELCOME=1` skips it so scripted tests stay deterministic.
/// - Otherwise returns true iff `<prefix>/device/settings/welcome-pending` exists.
pub fn should_show_welcome(prefix: &Path) -> bool {
    if std::env::var_os("GIZLET_WELCOME").is_some_and(|v| v == "1") {
        return true;
    }
    if std::env::var_os("GIZLET_SCRIPT").is_some() {
        return false;
    }
    welcome_pending_path(prefix).is_file()
}

/// Removes the first-boot welcome marker and fsyncs its parent directory.
pub fn clear_welcome_pending(prefix: &Path) -> std::io::Result<()> {
    let path = welcome_pending_path(prefix);
    match std::fs::remove_file(&path) {
        Ok(()) => crate::sync_parent_dir(&path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// The current profile's Launcher settings.
pub fn current() -> Settings {
    let prefix = crate::paths::prefix();
    let mut s = crate::profiles::Profiles::new(prefix.clone())
        .current_dir()
        .map(|dir| Settings::load(&settings_path(&dir)))
        .unwrap_or_default();
    if s.language == Language::Auto {
        if let Some(dev) = load_default_language(&prefix) {
            s.language = dev;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_cycles_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("gizlet-power-{}", std::process::id()));
        let path = dir.join("power.ini");
        let mut p = Power::load(path.clone());
        assert_eq!(p.sleep_after, 300);
        assert_eq!(p.sleep_after_charging, 0, "never while charging by default");
        p.cycle(false, 1);
        assert_eq!(p.sleep_after, 600);
        p.cycle(false, 1);
        assert_eq!(p.sleep_after, 1800);
        p.cycle(false, 1);
        assert_eq!(p.sleep_after, 0);
        p.cycle(false, 1);
        assert_eq!(p.sleep_after, 60);
        p.cycle(false, -1);
        assert_eq!(p.sleep_after, 0);
        p.save().unwrap();
        assert_eq!(Power::load(path.clone()).sleep_after, 0);
        std::fs::write(&path, "screen_off = 0\n").unwrap();
        assert_eq!(Power::load(path.clone()).sleep_after, 300, "only sleep_after counts");
        std::fs::write(&path, "sleep_after = 600\n").unwrap();
        assert_eq!(Power::load(path.clone()).sleep_after, 600);
        assert_eq!(Power::load(path.clone()).sleep_after_charging, 0, "never while charging when unset");
        let mut p = Power::load(path.clone());
        p.cycle(true, 1);
        assert_eq!((p.sleep_after, p.sleep_after_charging), (600, 60), "each is set on its own");
        p.save().unwrap();
        let p = Power::load(path);
        assert_eq!((p.sleep_after, p.sleep_after_charging), (600, 60));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn round_trip_and_defaults() {
        let s = Settings {
            theme: Theme::Dark,
            swap_ab: true,
            language: Language::ZhCn,
            ui_sounds: false,
            bgm_on: false,
            rom_cover_source: RomCoverSource::StoreFirst,
            rom_local_videos: false,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&s.render()), s);
        let partial = Settings::parse("theme = dark\nswap_ab = maybe\nrom_cover_source = bogus\nnoise\n");
        assert_eq!(partial.theme, Theme::Dark);
        assert!(!partial.swap_ab);
        assert!(partial.clock_24h);
        assert!(partial.ui_sounds, "sounds are on by default");
        assert!(partial.bgm_on, "bgm is on by default");
        assert_eq!(partial.rom_cover_source, RomCoverSource::LocalFirst);
        assert!(partial.rom_local_videos, "local ROM preview videos are on by default");
        assert_eq!(Settings::default().theme, Theme::Light, "light theme is default");
    }

    #[test]
    fn a_profile_names_its_launcher_or_keeps_the_built_in_one() {
        let s = Settings { launcher: Some("io.gizlet.arcade-hall".into()), ..Settings::default() };
        assert!(s.render().ends_with("launcher = io.gizlet.arcade-hall\n"));
        assert_eq!(Settings::parse(&s.render()), s);
        assert!(!Settings::default().render().contains("launcher"), "the built-in one writes no line");
        for built_in in ["launcher =\n", "launcher = \n", "launcher = ../etc\n", "launcher = Not An Id\n"] {
            assert_eq!(Settings::parse(built_in).launcher, None, "{built_in:?}");
        }
    }

    #[test]
    fn a_layout_line_from_an_older_launcher_is_skipped_and_dropped() {
        // Profiles saved when the Launcher had a Compact layout keep the line
        // until their settings are next saved.
        assert_eq!(Settings::parse("layout = compact\n"), Settings::default());
        let old = Settings::parse("theme = light\nlayout = comfort\nui_sounds = false\n");
        assert_eq!(old, Settings { theme: Theme::Light, ui_sounds: false, ..Settings::default() });
        assert!(!old.render().contains("layout"));
    }

    #[test]
    fn legacy_favorite_lines_are_silently_skipped_and_dropped() {
        let settings = Settings::parse("theme = light\nfavorite = io.gizlet.tailscale\nfavorite = ../bad\nfavorite = io.gizlet.overeaten\n");
        assert_eq!(settings, Settings { theme: Theme::Light, ..Settings::default() });
        assert!(!settings.render().contains("favorite"));
    }

    #[test]
    fn concrete_languages_and_device_default_language_round_trip() {
        assert!(Language::CONCRETE.len() >= 2);
        for &lang in Language::CONCRETE {
            assert_ne!(lang, Language::Auto);
            assert_eq!(Language::parse_concrete(lang.key()), Some(lang));
            let meta = lang.meta();
            assert_eq!(meta.lang, lang);
            assert!(!meta.native_name.is_empty());
            assert!(!meta.choose_prompt.is_empty());
            assert!(!meta.welcome_line.is_empty());
            assert!(!meta.tagline.is_empty());
        }
        assert_eq!(Language::parse_concrete("auto"), None);
        assert_eq!(Language::parse_concrete("unknown"), None);

        assert_eq!(Language::Auto.resolve_with_default(Some(Language::ZhCn)), Language::ZhCn);
        assert_eq!(Language::Auto.resolve_with_default(Some(Language::En)), Language::En);
        assert_eq!(Language::En.resolve_with_default(Some(Language::ZhCn)), Language::En);

        let dir = std::env::temp_dir().join(format!("gizlet-welcome-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_default_language(&dir), None);
        save_default_language(&dir, Language::ZhCn).unwrap();
        assert_eq!(load_default_language(&dir), Some(Language::ZhCn));

        let marker = welcome_pending_path(&dir);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, b"").unwrap();
        assert!(marker.is_file());
        clear_welcome_pending(&dir).unwrap();
        assert!(!marker.exists());
        // Clearing an already absent marker succeeds idempotently.
        clear_welcome_pending(&dir).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
