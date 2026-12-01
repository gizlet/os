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

impl Language {
    pub const ALL: [Language; 3] = [Language::Auto, Language::ZhCn, Language::En];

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

    fn key(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::ZhCn => "zh-cn",
            Language::En => "en",
        }
    }
}

#[cfg(target_os = "macos")]
fn system_prefers_chinese() -> bool {
    std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLanguages"])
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

/// How dense the Launcher is: every page but the button test draws in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Small type and many items to a row, for browsing and comparing quickly.
    Compact,
    /// Larger type and room, fewer items to a row, and Store lists as rows
    /// that lead with each gizlet's name, what matters about it and its main action.
    Comfort,
}

impl Layout {
    pub const ALL: [Layout; 2] = [Layout::Compact, Layout::Comfort];

    /// How much larger than the compact layout everything is drawn: the
    /// screen holds this much fewer logical units.
    pub fn zoom(self) -> f32 {
        match self {
            Layout::Compact => 1.0,
            Layout::Comfort => 1.2,
        }
    }

    /// The packages in a row of the Apps and Services grids.
    pub fn grid_columns(self) -> usize {
        match self {
            Layout::Compact => 5,
            Layout::Comfort => 4,
        }
    }

    /// The packages on one page of the Apps and Services grids.
    pub fn grid_page_size(self) -> usize {
        match self {
            Layout::Compact => self.grid_columns() * 3,
            Layout::Comfort => self.grid_columns() * 2,
        }
    }

    /// The gizlets in a row of a Store list or of search results.
    pub fn store_columns(self) -> usize {
        match self {
            Layout::Compact => 5,
            Layout::Comfort => 1,
        }
    }

    /// The search results on one page.
    pub fn store_page_size(self) -> usize {
        match self {
            Layout::Compact => self.store_columns() * 3,
            Layout::Comfort => 3,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Layout::Compact => "compact",
            Layout::Comfort => "comfort",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub language: Language,
    pub theme: Theme,
    pub layout: Layout,
    /// Confirm with the bottom face button and go back with the right one.
    pub swap_ab: bool,
    pub clock_24h: bool,
    pub battery_percent: bool,
    /// Short sounds as the focus moves, a page opens or closes and a setting changes.
    pub ui_sounds: bool,
    pub favorites: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: Language::Auto,
            theme: Theme::Dark,
            layout: Layout::Compact,
            swap_ab: false,
            clock_24h: true,
            battery_percent: true,
            ui_sounds: true,
            favorites: Vec::new(),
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
                "layout" => {
                    if let Some(layout) = Layout::ALL.into_iter().find(|l| l.key() == v) {
                        s.layout = layout;
                    }
                }
                "swap_ab" => s.swap_ab = parse_bool(v).unwrap_or(s.swap_ab),
                "clock_24h" => s.clock_24h = parse_bool(v).unwrap_or(s.clock_24h),
                "battery_percent" => s.battery_percent = parse_bool(v).unwrap_or(s.battery_percent),
                "ui_sounds" => s.ui_sounds = parse_bool(v).unwrap_or(s.ui_sounds),
                "favorite" if crate::apps::is_valid_id(v) && !s.favorites.iter().any(|id| id == v) => {
                    s.favorites.push(v.to_owned());
                }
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
            "language = {}\ntheme = {}\nlayout = {}\nswap_ab = {}\nclock_24h = {}\nbattery_percent = {}\nui_sounds = {}\n",
            self.language.key(),
            theme,
            self.layout.key(),
            self.swap_ab,
            self.clock_24h,
            self.battery_percent,
            self.ui_sounds
        );
        for id in &self.favorites {
            text.push_str(&format!("favorite = {id}\n"));
        }
        text
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    /// Writes the file through a temporary one, so a power cut keeps the old copy.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, self.render())?;
        std::fs::rename(&tmp, path)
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
        crate::apps::prefix().join("device/settings/power.ini")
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

    pub fn save(&self) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(
            &tmp,
            format!(
                "# Seconds without input before the device sleeps, on battery and on\n# external power; 0 is never.\nsleep_after = {}\nsleep_after_charging = {}\n",
                self.sleep_after, self.sleep_after_charging
            ),
        )?;
        std::fs::rename(&tmp, &self.path)
    }
}

/// The launcher's settings in a profile's folder.
pub fn settings_path(profile: &Path) -> PathBuf {
    profile.join("launcher/settings.ini")
}

/// The current profile's Launcher settings.
pub fn current() -> Settings {
    crate::profiles::Profiles::open().current_dir().map(|dir| Settings::load(&settings_path(&dir))).unwrap_or_default()
}

/// The data root without `GIZLET_PREFIX`: the data partition, `/data`, on
/// Gizlet OS, or the platform's per-user folder.
pub fn data_dir() -> PathBuf {
    if cfg!(feature = "gizlet-os") {
        return PathBuf::from(crate::profiles::DATA_ROOT);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Gizlet Launcher")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home).join("Gizlet Launcher")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("gizlet-launcher")
    }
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
        let s = Settings { theme: Theme::Light, swap_ab: true, language: Language::ZhCn, ui_sounds: false, layout: Layout::Comfort, ..Settings::default() };
        assert_eq!(Settings::parse(&s.render()), s);
        let partial = Settings::parse("theme = light\nswap_ab = maybe\nnoise\n");
        assert_eq!(partial.theme, Theme::Light);
        assert!(!partial.swap_ab);
        assert!(partial.clock_24h);
        assert!(partial.ui_sounds, "sounds are on by default");
        assert_eq!(partial.layout, Layout::Compact, "the Launcher is compact by default");
        assert_eq!(Settings::parse("layout = roomy\n").layout, Layout::Compact);
        assert_eq!(Settings::parse("layout = comfort\n").layout, Layout::Comfort);
    }

    #[test]
    fn favorites_round_trip_in_the_order_starred() {
        let settings = Settings::parse("favorite = io.gizlet.tailscale\nfavorite = ../bad\nfavorite = io.gizlet.overeaten\nfavorite = io.gizlet.tailscale\n");
        assert_eq!(settings.favorites, ["io.gizlet.tailscale", "io.gizlet.overeaten"]);
        assert_eq!(Settings::parse(&settings.render()), settings);
        assert!(Settings::parse("theme = light\n").favorites.is_empty());
    }
}
