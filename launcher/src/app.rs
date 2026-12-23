//! The launcher's state and what each control does. Pages in `ui` only draw it.

use crate::ai_ui::{AiUi, Provider};
use crate::apps::{self, Library};
use crate::cast_ui::{CastToast, CastUi};
use crate::clock;
use crate::fs_watch::{AppsRefresh, FsEvent, FsWatcher, InboxPoll};
use crate::i18n::{human_size, T};
use crate::input::{Action, Input, TextInput};
use crate::keyboard::{self, Keyboard};
use crate::lan_ui::{LanToast, LanUi};
use crate::printers::PrintersUi;
use crate::remote_ui::RemoteUi;
use crate::settings::{Language, Power, Settings, Theme};
use crate::welcome::{SetupNetworkMode, SetupNetworkRow, SetupStep, WelcomeStage, WelcomeState};
use crate::welcome_audio::WelcomeCue;
use crate::storefront::{self, DetailFocus, Note, Offer, Storefront};
use crate::system::{
    valid_hostname, BtDevice, BtState, DeviceKind, Event, LocalAudioOutput, Missing, PollTier, PowerAction, Request, Snapshot, Storage, System, WifiNetwork,
    AUTO_TIME_ZONE,
};
use crate::zones::{Zone, ZONES};
use gizlet_launcher::bt_remote::{
    config::{
        canonical_mac, GamepadButton, PowerKeyAction, RemoteConfig, RemotePreset, RemoteTarget,
        VoiceMode,
    },
    BtRemoteClient, DaemonCommand, DaemonEvent,
};
use gizlet_launcher::cast::{CastAudioMode, CastDevice, CastMode, CastPhase, CastQuality};
use gizlet_launcher::confirm;
use gizlet_launcher::inbox;
use gizlet_launcher::network::{self, Kind as LinkKind};
use gizlet_launcher::ota::{self, jobs};
use gizlet_launcher::parental::{self, Parental};
use gizlet_launcher::print;
use gizlet_launcher::profiles::{self, Profile, Profiles};
use gizlet_launcher::rgb_leds::{self, RgbLedColor, RgbLedConfig, RgbLedMode};
use gizlet_launcher::services::{self, Service};
use gizlet_launcher::sites;
use gizlet_launcher::BgWriter;
use rayui::platform::sound::Sfx;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

pub mod audio_test;
pub mod button_test;
pub mod diagnostics;
pub mod launcher;
#[cfg(unix)]
pub mod now_playing;
#[cfg(not(unix))]
#[path = "app/no_now_playing.rs"]
pub mod now_playing;
mod printer_settings;
mod wifi_ip;
pub mod redesign;
pub mod roms;
pub mod search;
mod usb_storage;
#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
static USB_STORAGE_INSTALLED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    Path::new("/usr/lib/gizlet/gizlet-usb-eject").is_file()
});
pub use redesign::{
    Drawer, HomeItem, HomeNavItem, HomeView, NavModule, QuickShortcut, QuickTile, QuickToggle, RedesignState, ShelfMotion,
    SystemServiceKind, ViewMode, HOME_COLUMNS, KIDS_QUICK_TILES, POWER_TILES, QUICK_BRIGHTNESS, QUICK_COLS,
    QUICK_MUSIC_VOLUME, QUICK_TILES, QUICK_TILE_ROWS, QUICK_VOLUME, SHELF_HOME,
    SHELF_HOME_PLAT, SHELF_KIDS, SHELF_STORE,
};
pub use search::{
    DenseListSearchState, SearchInputMode, SearchKey, SearchPrefixMode, StoreListRow, SEARCH_KB_ROWS,
};

pub use audio_test::{AudioTestRow, AudioTestState, Gpio3Pa7Override};
pub use button_test::{ButtonTestState, FeedbackCommand, LedTestPattern, RumbleMode};
#[cfg(test)]
pub use button_test::{LedCommand, RumbleCommand};
pub use diagnostics::{DiagQuickJump, DiagnosticsState};
pub use diagnostics::DiagnosticsRow;

pub const TOAST_SECONDS: f32 = 2.8;
/// How long Back is held to leave the button test.
pub const TEST_EXIT_SECONDS: f32 = 1.2;
/// How long SELECT + START are held together to leave PC Gamepad mode.
pub const USB_GAMEPAD_EXIT_SECONDS: f32 = 1.5;
/// How long A is held to confirm enabling 5 V USB Host power.
pub const USB_HOST_HOLD_SECONDS: f32 = 2.0;
/// Entrance easing duration for modal dialogs and PIN prompts before idle sleep.
const OVERLAY_ENTRANCE_SECONDS: f64 = 0.22;
/// Brief visual launch zoom-dim ceremony before handing the DRM screen to an app.
pub const LAUNCH_CEREMONY_SECONDS: f64 = 0.18;

/// Maximum number of recent apps shown directly on Home's 3D carousel before appending
/// the 9th-slot "View All" card (total 9 slots).
pub const HOME_RECENT_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    /// First-boot 3D language carousel and localized welcome animation.
    Welcome,
    #[serde(alias = "FavoriteOrder")]
    Home,
    /// Installed apps (games and apps) / library.
    #[serde(alias = "Games", alias = "Apps", alias = "Learning")]
    Library,
    /// Multi-card ROM & Port manager (`我的 ROM`).
    Roms,
    Services,
    ServiceDetails,
    /// An installed app's details: what it is, where it came from, opening and uninstalling it.
    AppDetails,
    /// The Store's home: featured lists and updates.
    Store,
    /// One gizlet's page in the Store.
    StoreDetail,
    StoreSearch,
    Settings,
    /// Inline right-pane drill-down for a shared runtime inside Settings → Runtimes.
    RuntimeDetails,
    /// Top-level power page: Sleep, Restart, Power Off.
    Power,
    ProfileDetails,
    BtRemoteConfig,
    ButtonTest,
    UsbGamepad,
    DisplayTest,
    AudioTest,
    Diagnostics,
    Kids,
    /// What plays in the background: controls and the app's list, opened from the dock.
    NowPlaying,
}

impl Page {
    /// Short stable name for frame logs and telemetry.
    pub fn name(self) -> &'static str {
        match self {
            Page::Welcome => "Welcome",
            Page::Home => "Home",
            Page::Library => "Library",
            Page::Roms => "Roms",
            Page::Services => "Services",
            Page::ServiceDetails => "ServiceDetails",
            Page::AppDetails => "AppDetails",
            Page::Store => "Store",
            Page::StoreDetail => "StoreDetail",
            Page::StoreSearch => "StoreSearch",
            Page::Settings => "Settings",
            Page::RuntimeDetails => "RuntimeDetails",
            Page::Power => "Power",
            Page::ProfileDetails => "ProfileDetails",
            Page::BtRemoteConfig => "BtRemoteConfig",
            Page::ButtonTest => "ButtonTest",
            Page::UsbGamepad => "UsbGamepad",
            Page::DisplayTest => "DisplayTest",
            Page::AudioTest => "AudioTest",
            Page::Diagnostics => "Diagnostics",
            Page::Kids => "Kids",
            Page::NowPlaying => "NowPlaying",
        }
    }
}

/// One canonical genre/category tag matching `gizlet/gizlet/src/categories.ts`.
#[derive(Clone, Copy, Debug)]
pub struct TagDef {
    pub id: &'static str,
    pub service: bool,
    pub aliases: &'static [&'static str],
    pub label: T,
}

impl TagDef {
    fn matches(&self, tag: &str) -> bool {
        let tag = tag.trim();
        self.id.eq_ignore_ascii_case(tag) || self.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(tag))
    }
}

const LAUNCHER_TAG: TagDef = TagDef {
    id: crate::assets::LAUNCHER_CARD,
    service: false,
    aliases: &["launchers", "home-screen"],
    label: T::TagLauncher,
};

const INSTALLER_TAG: TagDef = TagDef {
    id: crate::assets::INSTALLER_CARD,
    service: false,
    aliases: &["installers"],
    label: T::TagInstaller,
};

/// Canonical 23 tags (20 app/game + 3 service) in Explore display order.
pub const CANONICAL_TAGS: &[TagDef] = &[
    TagDef { id: "action", service: false, aliases: &["fighting", "beat-em-up", "hack-and-slash"], label: T::TagAction },
    TagDef { id: "adventure", service: false, aliases: &["story", "exploration", "narrative"], label: T::TagAdventure },
    TagDef { id: "arcade", service: false, aliases: &["retro", "classic", "highscore"], label: T::TagArcade },
    TagDef { id: "puzzle", service: false, aliases: &["logic", "match-3", "word"], label: T::TagPuzzle },
    TagDef { id: "platformer", service: false, aliases: &["platform", "jump"], label: T::TagPlatformer },
    TagDef { id: "rpg", service: false, aliases: &["role-playing", "roguelike", "roguelite", "dungeon"], label: T::TagRpg },
    TagDef { id: "racing", service: false, aliases: &["driving", "cars", "kart"], label: T::TagRacing },
    TagDef { id: "shooter", service: false, aliases: &["shmup", "shoot-em-up", "fps", "bullet-hell"], label: T::TagShooter },
    TagDef { id: "strategy", service: false, aliases: &["tactics", "tower-defense", "card", "board"], label: T::TagStrategy },
    TagDef { id: "sports", service: false, aliases: &["football", "soccer", "golf", "tennis"], label: T::TagSports },
    TagDef { id: "simulation", service: false, aliases: &["sim", "management", "farming", "sandbox"], label: T::TagSimulation },
    TagDef { id: "casual", service: false, aliases: &["party", "relaxing", "idle", "kids"], label: T::TagCasual },
    TagDef { id: "emulator", service: false, aliases: &["emulators", "emulation", "retroarch", "libretro"], label: T::TagEmulator },
    TagDef { id: "media", service: false, aliases: &["music", "video", "audio", "player", "podcast", "photo"], label: T::TagMedia },
    TagDef { id: "reading", service: false, aliases: &["books", "ebook", "comics", "manga", "news", "rss"], label: T::TagReading },
    TagDef { id: "productivity", service: false, aliases: &["notes", "calendar", "todo", "office"], label: T::TagProductivity },
    TagDef { id: "learning", service: false, aliases: &["education", "language", "math", "science"], label: T::TagLearning },
    TagDef { id: "utility", service: false, aliases: &["utilities", "tool", "tools", "files", "system", "settings"], label: T::TagUtility },
    TagDef { id: "developer", service: false, aliases: &["development", "programming", "terminal", "code", "shell"], label: T::TagDeveloper },
    LAUNCHER_TAG,
    TagDef { id: "network", service: true, aliases: &["vpn", "networking", "proxy", "dns", "remote"], label: T::TagNetwork },
    TagDef { id: "sync", service: true, aliases: &["backup", "cloud", "saves", "syncing"], label: T::TagSync },
    TagDef { id: "server", service: true, aliases: &["web", "http", "media-server", "streaming"], label: T::TagServer },
];

/// Normalizes a raw tag string to its index in [`CANONICAL_TAGS`] for the given package kind.
pub fn tag_index(raw: &str, kind: apps::Kind) -> Option<usize> {
    if kind == apps::Kind::Runtime {
        return None;
    }
    let want_service = kind == apps::Kind::Service;
    CANONICAL_TAGS.iter().position(|def| def.service == want_service && def.matches(raw))
}

/// Normalizes a raw tag string to its canonical ID for the given package kind.
pub fn canonical_tag(raw: &str, kind: apps::Kind) -> Option<&'static str> {
    tag_index(raw, kind).map(|idx| CANONICAL_TAGS[idx].id)
}

/// Localized display label for a canonical tag ID.
pub fn tag_label(id: &str) -> Option<T> {
    if id == INSTALLER_TAG.id {
        return Some(INSTALLER_TAG.label);
    }
    CANONICAL_TAGS.iter().find(|def| def.id == id).map(|def| def.label)
}

/// Whether an app's Store tags (or legacy aliases) put it on the Launchers card.
pub fn launcher_tagged(tags: &[String]) -> bool {
    tags.iter().any(|tag| LAUNCHER_TAG.matches(tag))
}

/// Whether an app's Store tags mark it as a Store Installer (`subcategories = ["installer"]`).
/// Installers are excluded from Home (My Pocket) and Store shelves.
pub fn installer_tagged(tags: &[String]) -> bool {
    tags.iter().any(|tag| INSTALLER_TAG.matches(tag))
}

/// Whether `platform` belongs to a retro emulator ROM system managed exclusively in
/// `我的 ROM` (`Page::Roms`) and hidden from Store browsing/search/updates.
///
/// `platform = "port"` is intentionally NOT hidden from the Store because self-contained
/// ports without local asset detection rules are only discoverable and installable there.
pub fn is_store_hidden_emulator_platform(platform: Option<&str>) -> bool {
    matches!(
        PlatformFilter::from_platform(platform),
        Some(
            PlatformFilter::PortMaster
                | PlatformFilter::Nes
                | PlatformFilter::Snes
                | PlatformFilter::Gb
                | PlatformFilter::Gba
                | PlatformFilter::Pce
                | PlatformFilter::WSwan
                | PlatformFilter::Psp
                | PlatformFilter::Dc
                | PlatformFilter::Naomi
                | PlatformFilter::Atomiswave
        )
    )
}

/// Whether `platform` belongs to a retro emulator or PC-port game whose installed packages
/// live in `我的 ROM` (`Page::Roms`) instead of Home (My Pocket).
pub fn is_emulator_platform(platform: Option<&str>) -> bool {
    is_store_hidden_emulator_platform(platform)
        || matches!(PlatformFilter::from_platform(platform), Some(PlatformFilter::Port))
}

/// Platform filter tabs in the Games / Apps carousels (`L` / `R`) and the
/// Store's Games / Apps secondary platform bar (`L2` / `R2` or D-pad).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlatformFilter {
    #[default]
    All,
    Native,
    Port,
    PortMaster,
    Nes,
    Snes,
    Gb,
    Gba,
    Pce,
    WSwan,
    Psp,
    Dc,
    Naomi,
    Atomiswave,
}

impl PlatformFilter {
    /// Visible platform filter tabs (excludes PortMaster; `PlatformFilter::PortMaster`
    /// remains parseable so existing packages still resolve and run under `All`).
    pub const ALL: [PlatformFilter; 13] = [
        Self::All,
        Self::Native,
        Self::Port,
        Self::Nes,
        Self::Snes,
        Self::Gb,
        Self::Gba,
        Self::Pce,
        Self::WSwan,
        Self::Psp,
        Self::Dc,
        Self::Naomi,
        Self::Atomiswave,
    ];

    pub fn label(self) -> T {
        match self {
            Self::All => T::PlatformAll,
            Self::Native => T::PlatformNative,
            Self::Port => T::PlatformPort,
            Self::PortMaster => T::PlatformPortMaster,
            Self::Nes => T::PlatformNes,
            Self::Snes => T::PlatformSnes,
            Self::Gb => T::PlatformGb,
            Self::Gba => T::PlatformGba,
            Self::Pce => T::PlatformPce,
            Self::WSwan => T::PlatformWSwan,
            Self::Psp => T::PlatformPsp,
            Self::Dc => T::PlatformDc,
            Self::Naomi => T::PlatformNaomi,
            Self::Atomiswave => T::PlatformAtomiswave,
        }
    }

    /// Query parameter value for `GET /api/v1/gizlets?platform=...`; `None` for `All`.
    pub fn api_slug(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Native => Some("native"),
            Self::Port => Some("port"),
            Self::PortMaster => Some("portmaster"),
            Self::Nes => Some("nes"),
            Self::Snes => Some("snes"),
            Self::Gb => Some("gb"),
            Self::Gba => Some("gba"),
            Self::Pce => Some("pce"),
            Self::WSwan => Some("wswan"),
            Self::Psp => Some("psp"),
            Self::Dc => Some("dc"),
            Self::Naomi => Some("naomi"),
            Self::Atomiswave => Some("atomiswave"),
        }
    }

    /// Parses a manifest / Store API platform string into a concrete platform filter.
    pub fn from_platform(platform: Option<&str>) -> Option<Self> {
        let norm = platform.map(str::trim).filter(|s| !s.is_empty())?.to_ascii_lowercase();
        match norm.as_str() {
            "native" => Some(Self::Native),
            "port" => Some(Self::Port),
            "portmaster" | "port_master" => Some(Self::PortMaster),
            "nes" => Some(Self::Nes),
            "snes" => Some(Self::Snes),
            "gb" => Some(Self::Gb),
            "gba" => Some(Self::Gba),
            "pce" | "pcengine" | "pc-engine" => Some(Self::Pce),
            "wswan" | "wonderswan" => Some(Self::WSwan),
            "psp" => Some(Self::Psp),
            "dc" | "dreamcast" => Some(Self::Dc),
            "naomi" | "naomi2" => Some(Self::Naomi),
            "atomiswave" => Some(Self::Atomiswave),
            _ => None,
        }
    }

    /// Concrete non-native runtime platform, used for badges in Store detail and Featured cards.
    pub fn non_native(platform: Option<&str>) -> Option<Self> {
        Self::from_platform(platform).filter(|&p| !matches!(p, Self::Native | Self::PortMaster))
    }

    /// Steps left (`-1`) or right (`+1`) through [`Self::ALL`], clamping at the ends.
    pub fn step(self, delta: isize) -> Self {
        let idx = Self::ALL.iter().position(|&p| p == self).unwrap_or(0) as isize;
        let next = (idx + delta).clamp(0, (Self::ALL.len() - 1) as isize) as usize;
        Self::ALL[next]
    }

    pub fn matches(self, platform: Option<&str>) -> bool {
        let parsed = Self::from_platform(platform);
        match self {
            Self::All => true,
            Self::Native => platform.map(str::trim).is_none_or(str::is_empty) || parsed == Some(Self::Native),
            other => parsed == Some(other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HomeRow {
    /// The banner of the gizlets that need an update, above the favorites, while it shows.
    Banner,
    Tiles,
    Buttons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HomeButton {
    #[serde(alias = "Games", alias = "Apps", alias = "Launcher")]
    Library,
    Services,
    Store,
    #[serde(alias = "ButtonTest")]
    Settings,
    Power,
    /// What plays in the background, between Store and Settings while
    /// something plays or is paused; see [`App::dock`].
    NowPlaying,
}

impl HomeButton {
    /// The dock without Now Playing, left to right.
    pub const ALL: [HomeButton; 5] =
        [Self::Library, Self::Services, Self::Store, Self::Settings, Self::Power];
    /// How many kinds of dock buttons there are, Now Playing included.
    pub const COUNT: usize = 6;

    pub fn title(self) -> T {
        match self {
            HomeButton::Library => T::Library,
            HomeButton::Services => T::Services,
            HomeButton::Store => T::Store,
            HomeButton::Settings => T::Settings,
            HomeButton::Power => T::Power,
            HomeButton::NowPlaying => T::NowPlaying,
        }
    }
}

/// How many cards L and R jump in the Home / Kids 3D Carousel.
pub const CAROUSEL_JUMP: usize = 4;
/// Library and Services grids show four tiles across and page two rows at a time.
pub const GRID_COLUMNS: usize = 4;
pub const GRID_PAGE_SIZE: usize = GRID_COLUMNS * 2;
/// The gizlets in a row of a Store list or of search results.
pub const STORE_COLUMNS: usize = 4;
/// The search results on one page, and how far L and R move through them.
pub const STORE_PAGE_SIZE: usize = STORE_COLUMNS * 2;

/// One navigation turn or non-wrapping edge bump on a library 3D Carousel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarouselMove {
    Moved { next: usize, by: i32 },
    Edge(i32),
}

/// Minimum card count for a 3D coverflow shelf to wrap circularly.
/// `Places::shelf()` draws cards with `|d| < 3.0` (`±2` visible beside center),
/// so only at `count >= 6` does the wrap seam `±count/2` stay off-screen.
pub const SHELF_WRAP_MIN: usize = 6;

/// 1D Carousel navigation for Games / Apps / Services:
/// Left/Right step ±1, L/R jump ±4; wraps when `count >= SHELF_WRAP_MIN` (`6`),
/// clamps with an edge nudge when `count < SHELF_WRAP_MIN`; Up/Down are ignored.
pub fn carousel_step(index: usize, count: usize, action: Action) -> Option<CarouselMove> {
    if count == 0 {
        return None;
    }
    let by = match action {
        Action::Left => -1i32,
        Action::Right => 1,
        Action::L => -(CAROUSEL_JUMP as i32),
        Action::R => CAROUSEL_JUMP as i32,
        _ => return None,
    };
    let cur = index.min(count - 1) as i32;
    let n = count as i32;
    let to = if count >= SHELF_WRAP_MIN {
        cur + by
    } else {
        (cur + by).clamp(0, n - 1)
    };
    if to == cur {
        Some(CarouselMove::Edge(by.signum()))
    } else {
        Some(CarouselMove::Moved { next: to.rem_euclid(n) as usize, by: to - cur })
    }
}

/// The buttons under the apps in kids mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KidsButton {
    Brightness,
    Volume,
    Power,
    Profiles,
}

impl KidsButton {
    pub const ALL: [KidsButton; 4] = [Self::Brightness, Self::Volume, Self::Power, Self::Profiles];

    pub fn title(self) -> T {
        match self {
            KidsButton::Brightness => T::Brightness,
            KidsButton::Volume => T::Volume,
            KidsButton::Power => T::Power,
            KidsButton::Profiles => T::CatProfiles,
        }
    }
}
/// Moves through a grid of `columns` across whose L and R go a `page` at a time.
pub fn grid_step_by(index: usize, count: usize, action: Action, columns: usize, page: usize) -> usize {
    let last = count - 1;
    match action {
        Action::Left if !index.is_multiple_of(columns) => index - 1,
        Action::Right if index % columns + 1 < columns => (index + 1).min(last),
        Action::Up if index >= columns => index - columns,
        Action::Down if index / columns < last / columns => (index + columns).min(last),
        Action::L => index.saturating_sub(page),
        Action::R if index / page < last / page => (index + page).min(last),
        _ => index,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Network,
    Nets,
    Wifi,
    Bluetooth,
    Ssh,
    Display,
    Sound,
    Battery,
    Performance,
    Controls,
    Usb,
    Language,
    Time,
    Storage,
    Downloads,
    Runtimes,
    Services,
    AssetsScan,
    System,
    Account,
    Store,
    Profiles,
    Printers,
}

impl Category {
    /// Its key in `settings/<key>` (`gizlet_launcher::handoff::SETTINGS_CATEGORIES`).
    pub fn key(self) -> &'static str {
        match self {
            Category::Network => "network",
            Category::Nets => "nets",
            Category::Wifi => "wifi",
            Category::Bluetooth => "bluetooth",
            Category::Ssh => "ssh",
            Category::Display => "display",
            Category::Sound => "sound",
            Category::Battery => "battery",
            Category::Performance => "performance",
            Category::Controls => "controls",
            Category::Usb => "usb",
            Category::Language => "language",
            Category::Time => "time",
            Category::Storage => "storage",
            Category::Downloads => "downloads",
            Category::Runtimes => "runtimes",
            Category::Services => "services",
            Category::AssetsScan => "assets",
            Category::System => "system",
            Category::Account => "account",
            Category::Store => "store",
            Category::Profiles => "profiles",
            Category::Printers => "printers",
        }
    }

    pub const ALL: [Category; 22] = [
        // 账号与家庭 (2)
        Category::Account,
        Category::Profiles,
        // 连接 (5)
        Category::Wifi,
        Category::Bluetooth,
        Category::Network,
        Category::Ssh,
        Category::Nets,
        // 设备 (7)
        Category::Display,
        Category::Sound,
        Category::Battery,
        Category::Performance,
        Category::Controls,
        Category::Usb,
        Category::Printers,
        // 存储与内容 (4)
        Category::Storage,
        Category::Downloads,
        Category::Runtimes,
        Category::Store,
        // 系统 (4)
        Category::Services,
        Category::Language,
        Category::Time,
        Category::System,
    ];

    pub fn title(self) -> T {
        match self {
            Category::Network => T::CatNetwork,
            Category::Nets => T::CatNets,
            Category::Wifi => T::Wifi,
            Category::Bluetooth => T::CatBluetooth,
            Category::Ssh => T::CatSsh,
            Category::Display => T::CatDisplay,
            Category::Sound => T::CatSound,
            Category::Battery => T::CatBattery,
            Category::Performance => T::Performance,
            Category::Controls => T::CatControls,
            Category::Usb => T::CatUsb,
            Category::Language => T::CatLanguage,
            Category::Time => T::CatTime,
            Category::Storage => T::Storage,
            Category::Downloads => T::CatDownloads,
            Category::Runtimes => T::CatRuntimes,
            Category::Services => T::Services,
            Category::AssetsScan => T::CatAssetsScan,
            Category::System => T::CatSystem,
            Category::Account => T::StoreAccount,
            Category::Store => T::Store,
            Category::Profiles => T::CatProfiles,
            Category::Printers => T::CatPrinters,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemId {
    None,
    WifiPower,
    WifiNetwork(String),
    WifiIp(String),
    WifiIpMode,
    WifiIpDns,
    WifiIpField(crate::system::IpField),
    WifiIpSave,
    WifiScan,
    WifiDisconnect,
    BtDevice(String),
    BtNearby(String),
    BtScan,
    BtPairRemote,
    BtRemoteEnable,
    BtRemotePreset,
    BtRemotePowerAction,
    BtRemoteVoiceMode,
    BtRemoteSlot(GamepadButton),
    BtRemoteResetOverrides,
    UsbRefresh,
    UsbPortMode(String, crate::system::UsbPortMode),
    OpenUsbSettings,
    StartUsbGamepad,
    Ssh,
    SshPassword,
    /// Remote Connection's Wi-Fi Access, on or off.
    RemoteWeb,
    /// Shows the web page's address as a QR code over the whole screen.
    RemoteQr,
    /// A computer or browser connected over Wi-Fi, by the service's id: asks to disconnect it.
    RemoteClient(String),
    /// Goes to Settings → Wi-Fi, while Wi-Fi Access waits for a network.
    RemoteWifi,
    /// Browser Access: whether browsers may sign in too, over plain HTTP.
    RemoteBrowsers,
    Brightness,
    Theme,
    HardwareDiagnostics,
    SystemPower(PowerAction),
    SleepAfter,
    SleepAfterCharging,
    Volume,
    Mute,
    UiSounds,
    BgmOn,
    AudioBoostMax,
    AudioHeadroom,
    AudioLineOut,
    AudioTuningReset,
    BatteryPercent,
    FreqCpuMin,
    FreqCpuMax,
    FreqGpuMin,
    FreqGpuMax,
    FreqRamMin,
    FreqRamMax,
    FreqReset,
    Zram,
    RestartPerf,
    SwapAb,
    RgbLedMode,
    RgbLedColor,
    RgbLedBrightness,
    Language(Language),
    Clock24,
    TimeZone(String),
    Hostname,
    RefreshPublicIp,
    SiteRegion,
    SiteMirror,
    CheckUpdate,
    /// Switches the system update channel: the Launcher and runtime, for the whole device.
    SystemChannel,
    InstallUpdate,
    CancelUpdate,
    RestartUpdate,
    StoreCancel(String),
    /// Signs the device in to gizlet.io, so its downloads count toward the account's Fame.
    StoreSignIn,
    /// Shows the device sign-in's verification URL as a QR code over the whole screen.
    StoreSignInQr,
    StoreSignInCancel,
    StoreSignOut,
    AiEnabled,
    AiTest,
    /// Whether the service runs now.
    ServiceRunning(String),
    /// Whether the service starts at boot.
    ServiceBoot(String),
    /// Opens the service's own settings program, which takes the screen.
    ServiceSettings(String),
    /// Opens an installed service's detail page from Settings -> Services.
    OpenService(String),
    /// Opens a built-in system service's settings category from Settings -> Services.
    OpenSystemService(SystemServiceKind),
    /// Opens the installed app with this ID.
    PackageOpen(String),
    /// Opens the Store's page of the repository an installed gizlet came from.
    PackageStorePage(String),
    /// Asks before uninstalling the app or service with this ID.
    PackageUninstall(String),
    ClearShared(String),
    /// Opens the 3→4 TF1 partition upgrade confirmation dialog in Settings -> Storage.
    StorageMigrateV2,
    Tf2(crate::system::tf2::Target),
    /// Manual trigger in Settings -> Asset Scan to build/update file index and match games (fast).
    AssetsScan,
    /// Rematches games purely from cached per-volume file indices without walking disk.
    AssetsRematch,
    /// Deep scan inspecting every `.zip` archive (for unnamed/numeric `.zip` collections).
    AssetsDeepScan,
    /// Starts fast indexing for one specific mounted volume root (from Storage or Asset Scan).
    AssetScanRoot(PathBuf),
    UsbEject(gizlet_launcher::local_assets::UsbMount),
    /// Shortcut from Settings -> Storage directly into Settings -> Asset Scan.
    OpenAssetsScan,
    /// Cancels an active background TF2/storage scan.
    AssetsScanCancel,
    /// Opens details & cleanup actions for one indexed volume (`volume_key`).
    AssetVolume(String),
    /// Restores first-insert prompts for a previously ignored card (`volume_key`).
    AssetUnignoreVolume(String),
    /// Opens Store details for an uninstalled game discovered on a mounted card (`repo`).
    AssetDiscovered(String),
    /// One Schema 4/5 asset/DLC slot on an installed app or service `(app_id, slot_name)`.
    AppAsset(String, String),
    /// Rescans local storage / re-matches ROM & asset files for one installed app (`app_id`).
    AppRescanAssets(String),
    /// Makes the Store follow this channel for the installed gizlet with this ID.
    PackageChannel(String, gizlet_launcher::store::Channel),
    /// Installs the update the Store offers for the gizlet with this ID.
    PackageUpdate(String),
    /// A profile, by ID: opens what can be done with it.
    Profile(String),
    ProfileCreate,
    ProfileSwitch,
    ProfileRename,
    ProfileDelete,
    ProfileDone,
    ParentalEnabled,
    ParentalPin,
    ParentalUnlock,
    ParentalApp(String),
    /// A printer added, by name: opens what can be done with it.
    Printer(String),
    /// The profile's default paper.
    PrintPaper,
    /// A job in the queue, by ID.
    PrintJob(u32),
    /// Adds the printer found nearby with this instance name.
    PrinterAdd(String),
    PrinterSearch,
    PrinterAddress,
    CastDevice(String),
    CastScan,
    CastDisconnect,
    CastQuality,
    CastAudioMode,
    AirPlayAudioDevice(String),
    AirPlayAudioScan,
    AirPlayAudioDisconnect,
    LanOpenCategory,
    LanOpenAccount,
    LanConnect(String, String),
    LanAcceptInvite(String, String),
    LanDisconnect,
    LanTogglePeers,
    LanApplyCode,
    LanRefresh,
    /// Grants or takes back a permission the app with this ID declares, for the current profile.
    Permission(String, &'static str),
    /// Makes the app with this ID the current profile's launcher, or the built-in home again.
    LauncherSet(String),
    /// Tries the app with this ID out as a launcher, reading only.
    LauncherTry(String),
    /// The edited profile's launcher, chosen in turn.
    LauncherChoice,
    /// Opens the details of the current profile's launcher, with its permissions.
    LauncherPermissions(String),
    /// Jumps from Settings → Storage or Downloads to Settings → Runtimes.
    OpenRuntimes,
    /// Jumps from Settings → Downloads to Store → Updates.
    OpenStoreUpdates,
    /// Opens inline right-pane details for shared runtime `id`.
    RuntimeOpen(String),
    /// Returns from inline runtime details to the runtimes list.
    RuntimeBack,
    RuntimeUpdateAll,
    RuntimeCleanUnused,
    RuntimeCatalogChannel,
    RuntimeInstall { repo: String, id: String, name: String },
    RuntimeUpgrade(String),
    RuntimeRemove { repo: String, id: String, name: String },
    RuntimeChannel { repo: String, id: String, name: String, channel: gizlet_launcher::store::Channel },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemValue {
    /// A heading; not focusable.
    Section,
    /// A message with an optional second line; not focusable.
    Notice { body: String },
    /// A label with a value on the right.
    Info(String),
    WideInfo(String),
    Button,
    Toggle(bool),
    Slider(f32),
    Radio(bool),
    Choice(String),
    Network { signal: u8, secured: bool, status: Option<String> },
    /// A Bluetooth device row with its device-kind icon and connection status.
    Bluetooth { kind: DeviceKind, status: String, highlight: bool, busy: bool },
    /// An AirPlay screen or audio receiver row with an icon and status text.
    CastDevice { status: String, highlight: bool, busy: bool, audio_only: bool },
    /// A level bar with its value written above it; not focusable.
    Bar { value: String, fraction: f32, warn: bool },
    /// A stepped `[min, max]` frequency range bar across board OPPs; not focusable.
    FreqRange {
        summary: String,
        opps_mhz: Vec<u32>,
        min_idx: usize,
        max_idx: usize,
        stock_max_idx: usize,
        warn: bool,
    },
    /// A stepped audio gain/level bar with an optional high-gain warning zone; not focusable.
    AudioGainBar {
        summary: String,
        labels: Vec<String>,
        fraction: f32,
        warn_from: Option<f32>,
        warn: bool,
        bypassed: bool,
    },
    /// A line with a spinner; not focusable.
    Busy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: ItemId,
    pub label: String,
    pub value: ItemValue,
}

impl Item {
    fn new(id: ItemId, label: impl Into<String>, value: ItemValue) -> Item {
        Item { id, label: label.into(), value }
    }

    fn info(label: impl Into<String>, value: impl Into<String>) -> Item {
        Item::new(ItemId::None, label, ItemValue::Info(value.into()))
    }

    fn section(label: impl Into<String>) -> Item {
        Item::new(ItemId::None, label, ItemValue::Section)
    }

    fn notice(label: impl Into<String>, body: impl Into<String>) -> Item {
        Item::new(ItemId::None, label, ItemValue::Notice { body: body.into() })
    }

    pub fn focusable(&self) -> bool {
        // Keep the selection on the card while its button shows progress.
        if matches!(self.id, ItemId::Tf2(_)) {
            return true;
        }
        !matches!(
            self.value,
            ItemValue::Section
                | ItemValue::Notice { .. }
                | ItemValue::Busy
                | ItemValue::Bar { .. }
                | ItemValue::FreqRange { .. }
                | ItemValue::AudioGainBar { .. }
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SettingsFocus {
    pub category: usize,
    pub item: usize,
    pub in_content: bool,
}

#[derive(Serialize, Deserialize)]
pub struct ReturnPage {
    profile: Option<String>,
    pages: Vec<Page>,
    home_row: HomeRow,
    home_button: usize,
    #[serde(default)]
    home_shortcut: Option<HomeButton>,
    home_tile: usize,
    home_id: Option<String>,
    grid_tile: usize,
    grid_id: Option<String>,
    service_id: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
    focus: SettingsFocus,
    store: Option<storefront::ReturnStore>,
    /// The app the Launcher quit to start: when it is in the background at
    /// the next start, the player chose "回主页，继续播放".
    #[serde(default)]
    pub launched: Option<String>,
    /// Cached service snapshot so returning from an app restores Service pages
    /// instantaneously without synchronous `systemctl show`.
    #[serde(default)]
    services: Option<Vec<Service>>,
    #[serde(default)]
    library_platform: PlatformFilter,
    #[serde(default)]
    library_tag: Option<String>,
    #[serde(default)]
    services_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redesign: Option<redesign::ReturnRedesign>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DialogAction {
    Power(PowerAction),
    WifiDisconnect,
    WifiForget(String),
    WifiIp(String),
    BtConnect(String),
    BtConfigureRemote(String),
    BtDisconnect(String),
    BtForget(String),
    InstallUpdate,
    SiteRegion(Option<String>),
    SiteMirror(Option<String>),
    StoreLink(keyboard::StoreLink),
    /// Install a service from the Store, after saying what a service may do.
    StoreInstall { repo: String, id: String, name: String, channel: gizlet_launcher::store::Channel },
    StoreRemove { repo: String, id: String, name: String },
    /// Uninstalls an app AND removes its device-wide `shared/<id>/` folder.
    StoreRemoveWithShared { repo: String, id: String, name: String },
    /// Confirms writing `gizlet-migrate-v2.req` to `p1` and rebooting into offline 3→4 migration.
    ConfirmStorageMigrateV2,
    ProfileSwitch(String),
    ProfileDelete(String),
    ClearShared(String),
    /// Confirms explicit `Library::gc_runtimes()` from Settings → Runtimes.
    RuntimeCleanUnused,
    AssetScanNow,
    UsbEject(gizlet_launcher::local_assets::UsbMount),
    AssetScanRoot { root: PathBuf, mode: gizlet_launcher::local_assets::ScanMode },
    AssetOpenDetails(String),
    AssetOpenStore(String),
    AssetRemoveVolume(String),
    AssetIgnoreVolume(String),
    AssetDownload { repo: String, id: String, app_name: String, slot: String },
    AssetUninstall { repo: String, id: String, app_name: String, slot: String },
    AssetBrowse { id: String, slot: String, dir: PathBuf, kind: apps::AssetKind },
    AssetBindPath { id: String, slot: String, path: PathBuf },
    AssetEnterPath { id: String, slot: String },
    AssetImportPrompt { id: String, slot: String },
    AssetUnbind { id: String, slot: String, unpacked: bool },
    PrinterTestPage(String),
    PrinterDefault(String),
    /// Asks to remove the printer, then to [`DialogAction::PrinterRemove`].
    PrinterRemoveAsk(String),
    PrinterRemove(String),
    PrintCancel(u32),
    /// Ends the session of the computer or browser with this id.
    RemoteDisconnect(String),
    /// Confirmed explicit USB Host mode transition after holding A for 2 seconds.
    SetUsbHost { port_id: String },
    /// Install what an app asked for, in this request file.
    ConfirmInstall(PathBuf),
    /// Do not; the request goes.
    ConfirmDecline(PathBuf),
    Close,
}

/// Installs apps asked for, waiting for an answer in [`confirm::queue_dir`].
pub struct ConfirmUi {
    dir: PathBuf,
    /// When the queue was last read.
    read: f64,
    /// The requests asked about already, or installing once accepted: not asked again.
    asked: std::collections::HashSet<PathBuf>,
    /// The request the dialog shows, with the sequence it asks for (see [`confirm::Sequence`]).
    challenge: Option<Challenge>,
}

/// The sequence the open request dialog asks for.
struct Challenge {
    path: PathBuf,
    requester_id: String,
    requester_name: String,
    sequence: confirm::Sequence,
    /// What was held at the last frame: a direction counts when it goes down, not as it repeats.
    held: Vec<Action>,
}

/// Home's banner of the installed gizlets below the lowest version that runs without root,
/// shown once a boot, and the update check that finds them.
#[derive(Default)]
pub struct NeedsUpdateUi {
    /// Where this boot records what it did; None on a computer, where every start is a boot.
    boot: Option<PathBuf>,
    /// An earlier Launcher of this boot showed the banner.
    shown_before: bool,
    /// This Launcher showed it and recorded so.
    shown: bool,
    /// Put away, with B or Update All.
    pub dismissed: bool,
    /// An update check succeeded this boot.
    checked: bool,
    /// An update check succeeded in this Launcher process (guards one-time metadata backfill
    /// across OTA restarts where `updates-checked` was written by an older Launcher).
    metadata_backfilled: bool,
    /// When this Launcher last started one.
    tried: Option<f64>,
    /// Update All waits for the update check to know the updates.
    queue_when_checked: bool,
}

const NEEDS_UPDATE_SHOWN: &str = "needs-update-shown";
const UPDATES_CHECKED: &str = "updates-checked";
/// The simulated service with `GIZLET_FAKE_DEVICES=1` that needs an update, and its minimum.
const SIMULATED_OLD_SERVICE: (&str, &str) = ("dev.example.clock-sync", "1.1.0");

impl NeedsUpdateUi {
    fn new(prefix: &std::path::Path) -> Self {
        let boot = (cfg!(feature = "gizlet-os") && profiles::is_system_data_root(prefix))
            .then(|| PathBuf::from("/run/gizlet/launcher"));
        let marked = |name: &str| boot.as_ref().is_some_and(|dir| dir.join(name).exists());
        NeedsUpdateUi { shown_before: marked(NEEDS_UPDATE_SHOWN), checked: marked(UPDATES_CHECKED), boot, ..Self::default() }
    }

    fn mark(&self, name: &str) {
        let Some(dir) = &self.boot else { return };
        if let Err(error) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(name), b"")) {
            eprintln!("Gizlet launcher: cannot record {name} for this boot: {error}");
        }
    }
}

pub struct Dialog {
    pub title: String,
    pub buttons: Vec<(String, DialogAction)>,
    pub focus: usize,
    pub opened: f64,
}

/// Progress state for hold-A secondary confirmation dialogs (e.g. 5 V USB Host).
#[derive(Clone, Copy, Debug, Default)]
pub struct DialogHold {
    pub elapsed: f32,
    pub armed: bool,
}

pub struct Toast {
    pub text: String,
    pub age: f32,
}

/// Persistent on-screen prompt shown during interactive `gizlet test manual`
/// steps so instructions and verdict keys remain visible after toasts fade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatManualHud {
    /// Step label and progress counter, e.g. `"按键与摇杆 · 7/18"`.
    pub header: String,
    /// Action prompt for the current manual check item.
    pub instruction: String,
    /// Active key bindings for pass, fail, skip, and cancel.
    pub controls: String,
    /// True once the expected input or hardware signal has been observed.
    pub signal_seen: bool,
}

#[derive(Default)]
pub struct WifiUi {
    editor: Option<wifi_ip::Editor>,
    saving_ip: Option<String>,
    pub scanning: bool,
    pub networks: Option<Vec<WifiNetwork>>,
    pub connecting: Option<String>,
    /// Turning Wi-Fi on or off, until the device reports it.
    pub switching: Option<bool>,
}

#[derive(Default)]
pub struct BtUi {
    pub scanning: bool,
    pub nearby: Option<Vec<BtDevice>>,
    /// Address of a device being paired, connected, disconnected or forgotten.
    pub busy: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum BtVoiceUi {
    #[default]
    Idle,
    Recording { level: f32 },
    Transcribing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BtPasskeyModal {
    pub address: String,
    pub device_name: String,
    pub passkey: String,
    pub entered: u16,
    pub opened: f64,
}

#[derive(Clone, Debug)]
pub struct BtGuidedModal {
    pub scanning: bool,
    pub devices: Vec<BtDevice>,
    pub focus: usize,
    pub busy: Option<String>,
    pub opened: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtCapturedKey {
    pub code: u16,
    pub name: String,
    pub scan: Option<String>,
}

#[derive(Clone, Debug)]
pub struct BtLearnModal {
    pub mac: String,
    pub device_name: String,
    pub slot: GamepadButton,
    pub slot_label: String,
    pub captured: Option<BtCapturedKey>,
    pub button: usize,
    pub opened: f64,
}

#[derive(Default)]
enum UpdateState {
    #[default]
    Idle,
    Checking,
    Current,
    Available(ota::Offer),
    NeedsReflash { tag: String },
    Failed(bool),
}

enum UpdateEvent {
    Checked(Result<ota::CheckOutcome, String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateAction {
    Starting,
    Cancelling,
    SwitchingChannel,
}

enum UpdateActionDone {
    Started(Result<jobs::Job, String>),
    Cancelled(Result<bool, String>),
    ChannelSwitched(Result<ota::Channel, String>),
}

struct UpdatePoll {
    changed: bool,
    toast: Option<String>,
    recheck: bool,
}

#[derive(Default)]
struct Updates {
    /// The system update channel, on a card whose boot follows it.
    channel: Option<ota::Channel>,
    installed: Option<ota::Installed>,
    work: Option<Receiver<UpdateEvent>>,
    action_busy: Option<UpdateAction>,
    action_work: Option<Receiver<UpdateActionDone>>,
    state: UpdateState,
    source: Option<String>,
    job: Option<jobs::Job>,
    job_work: Option<Receiver<Result<Option<jobs::Job>, String>>>,
    next_job_poll: f64,
}

impl Updates {
    fn new() -> Option<Self> {
        if !cfg!(feature = "gizlet-os") || !std::path::Path::new("/usr/lib/gizlet/gizlet-ota-boot").is_file() {
            return None;
        }
        // Fast metadata-only read (< 1 ms): skips hashing the 80-250 MiB Runtime SquashFS
        // on startup; `ota::check_with_host` computes & caches the hash lazily on check.
        let installed = ota::installed_fast();
        let channel = ota::channel_supported().then(ota::channel);
        Some(Self { installed: Some(installed), channel, ..Self::default() })
    }

    fn action_in_flight(&self) -> bool {
        self.action_work.is_some()
    }

    /// Follows the other system update channel asynchronously; commits & rechecks only once persisted.
    fn switch_channel(&mut self) -> bool {
        let Some(channel) = self.channel else { return false };
        if self.installing() || self.action_in_flight() {
            return false;
        }
        let to = storefront::other_channel(channel);
        let (tx, rx) = mpsc::channel();
        self.action_busy = Some(UpdateAction::SwitchingChannel);
        self.action_work = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(UpdateActionDone::ChannelSwitched(ota::set_channel(to).map(|()| to)));
        });
        true
    }

    fn check(&mut self, host: String) {
        if self.work.is_some() || self.installing() || self.action_in_flight() { return; }
        let Some(installed) = self.installed.clone() else { return };
        let (send, work) = mpsc::channel();
        self.state = UpdateState::Checking;
        self.source = Some(host.clone());
        self.work = Some(work);
        std::thread::spawn(move || {
            let _ = send.send(UpdateEvent::Checked(ota::check_with_host(&installed, &host)));
        });
    }

    fn reset_check(&mut self) {
        if self.source.take().is_some() {
            self.state = UpdateState::Idle;
            self.work = None;
        }
    }

    fn install(&mut self) {
        if self.work.is_some() || self.installing() || self.action_in_flight() { return; }
        let UpdateState::Available(offer) = &self.state else { return };
        let Some(host) = &self.source else { return };
        let offer = offer.clone();
        let host = host.clone();
        let (tx, rx) = mpsc::channel();
        self.action_busy = Some(UpdateAction::Starting);
        self.action_work = Some(rx);
        self.job_work = None;
        self.next_job_poll = 0.0;
        std::thread::spawn(move || {
            let _ = tx.send(UpdateActionDone::Started(jobs::start(&offer, &host)));
        });
    }

    fn phase(&self) -> Option<(ota::Progress, bool)> {
        match &self.job.as_ref()?.state {
            jobs::State::Working { phase, cancelling } => Some((*phase, *cancelling)),
            _ => None,
        }
    }

    fn installing(&self) -> bool {
        self.phase().is_some() || self.action_busy == Some(UpdateAction::Starting)
    }

    /// Whether the install is still downloading, so it can be cancelled.
    fn downloading(&self) -> bool {
        matches!(self.phase(), Some((ota::Progress::Runtime(_) | ota::Progress::Launcher(_), false)))
            && !self.action_in_flight()
    }

    fn download_percent(&self) -> Option<u64> {
        if self.action_in_flight() {
            return None;
        }
        match self.phase()? {
            (ota::Progress::Runtime(p) | ota::Progress::Launcher(p), false) => Some(u64::from(p)),
            _ => None,
        }
    }

    fn cancel(&mut self) -> bool {
        if !self.downloading() { return false; }
        self.job_work = None;
        self.next_job_poll = 0.0;
        let (tx, rx) = mpsc::channel();
        self.action_busy = Some(UpdateAction::Cancelling);
        self.action_work = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(UpdateActionDone::Cancelled(jobs::cancel()));
        });
        true
    }

    fn apply_job(&mut self, job: Option<jobs::Job>) -> bool {
        if self.job == job { return false; }
        match job.as_ref().map(|job| &job.state) {
            Some(jobs::State::Staged) => {
                if let (Some(installed), Some(job)) = (&mut self.installed, &job) {
                    installed.pending = Some(job.tag.clone());
                }
                self.state = UpdateState::Idle;
            }
            Some(jobs::State::Failed(_)) => self.state = UpdateState::Failed(true),
            None if self.installing() => self.state = UpdateState::Failed(true),
            _ => {}
        }
        self.job = job;
        true
    }

    fn poll_job(&mut self, now: f64) -> bool {
        if let Some(work) = &self.job_work {
            match work.try_recv() {
                Ok(result) => {
                    self.job_work = None;
                    if let Ok(job) = result {
                        let changed = self.apply_job(job);
                        if !self.installing() {
                            self.next_job_poll = f64::INFINITY;
                        }
                        return changed;
                    }
                    return false;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => self.job_work = None,
            }
        }
        if self.installed.is_some() && !self.action_in_flight() && now >= self.next_job_poll {
            let (send, work) = mpsc::channel();
            self.job_work = Some(work);
            self.next_job_poll = now + 0.5;
            std::thread::spawn(move || { let _ = send.send(jobs::snapshot()); });
        }
        false
    }

    fn has_spinner(&self) -> bool {
        self.action_busy.is_some()
            || (self.work.is_some() && (self.installed.is_none() || matches!(self.state, UpdateState::Checking)))
            || matches!(self.phase(), Some((ota::Progress::Verify, _) | (_, true)))
    }

    fn poll(&mut self) -> UpdatePoll {
        let mut out = UpdatePoll { changed: false, toast: None, recheck: false };
        if let Some(rx) = &self.action_work {
            match rx.try_recv() {
                Ok(done) => {
                    self.action_work = None;
                    self.action_busy = None;
                    out.changed = true;
                    match done {
                        UpdateActionDone::Started(Ok(job)) => {
                            self.apply_job(Some(job));
                            self.next_job_poll = 0.0;
                        }
                        UpdateActionDone::Started(Err(message)) => {
                            eprintln!("Gizlet OTA: {message}");
                            self.state = UpdateState::Failed(true);
                        }
                        UpdateActionDone::Cancelled(Ok(true)) => {
                            if let Some(jobs::Job { state: jobs::State::Working { cancelling, .. }, .. }) = &mut self.job {
                                *cancelling = true;
                            }
                            self.next_job_poll = 0.0;
                        }
                        UpdateActionDone::Cancelled(Ok(false)) => {
                            self.next_job_poll = 0.0;
                        }
                        UpdateActionDone::Cancelled(Err(message)) => {
                            eprintln!("Gizlet OTA: {message}");
                            self.next_job_poll = 0.0;
                        }
                        UpdateActionDone::ChannelSwitched(Ok(to)) => {
                            self.channel = Some(to);
                            self.state = UpdateState::Idle;
                            self.source = None;
                            if self.installed.is_some() {
                                self.work = None;
                            }
                            out.recheck = true;
                        }
                        UpdateActionDone::ChannelSwitched(Err(message)) => {
                            eprintln!("Gizlet OTA: {message}");
                            out.toast = Some(message);
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.action_work = None;
                    self.action_busy = None;
                    out.changed = true;
                }
            }
        }
        let Some(work) = &self.work else { return out };
        let event = match work.try_recv() {
            Ok(event) => event,
            Err(mpsc::TryRecvError::Empty) => return out,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.state = UpdateState::Failed(false);
                self.work = None;
                out.changed = true;
                return out;
            }
        };
        self.state = match event {
            UpdateEvent::Checked(Ok(ota::CheckOutcome::Available(offer))) => UpdateState::Available(offer),
            UpdateEvent::Checked(Ok(ota::CheckOutcome::Current)) => UpdateState::Current,
            UpdateEvent::Checked(Ok(ota::CheckOutcome::NeedsReflash { tag, .. })) => {
                UpdateState::NeedsReflash { tag }
            }
            UpdateEvent::Checked(Err(message)) => {
                eprintln!("Gizlet OTA: {message}");
                UpdateState::Failed(false)
            }
        };
        self.work = None;
        out.changed = true;
        out
    }
}

/// What the Services page changes.
#[derive(Clone, Debug)]
enum ServiceOp {
    Refresh,
    Run(String, bool),
    Boot(String, bool),
}

struct ServicesDone {
    failed: Option<String>,
    list: Result<Vec<Service>, String>,
}

/// The installed services, read and switched on a
/// worker thread, since systemd can take seconds to start or stop one.
pub struct ServicesUi {
    pub list: Option<Result<Vec<Service>, String>>,
    work: Option<Receiver<ServicesDone>>,
    /// The switch turned, and to what, until the list after it arrives.
    pub switching: Option<(ItemId, bool)>,
    /// When the list was last asked for.
    asked: f64,
    /// `GIZLET_FAKE_DEVICES=1`: services simulated in memory.
    simulated: bool,
    prefix: PathBuf,
}

/// How often the list is read again while Services is open.
const SERVICES_REFRESH: f64 = 4.0;

impl ServicesUi {
    fn new(prefix: PathBuf) -> ServicesUi {
        let simulated = std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1");
        ServicesUi { list: None, work: None, switching: None, asked: f64::NEG_INFINITY, simulated, prefix }
    }

    fn busy(&self) -> bool {
        self.work.is_some()
    }

    fn send(&mut self, op: ServiceOp, now: f64) {
        if self.busy() {
            return;
        }
        self.asked = now;
        let (send, work) = mpsc::channel();
        if self.simulated {
            let mut list = match &self.list {
                Some(Ok(list)) => list.clone(),
                _ => simulated_services(),
            };
            for service in list.iter_mut() {
                match &op {
                    ServiceOp::Run(id, on) if id == service.id() => {
                        service.state = if *on { services::State::Running } else { services::State::Stopped };
                    }
                    ServiceOp::Boot(id, on) if id == service.id() => service.boot = *on,
                    _ => {}
                }
            }
            let _ = send.send(ServicesDone { failed: None, list: Ok(list) });
        } else {
            let prefix = self.prefix.clone();
            std::thread::spawn(move || {
                let library = Library::new(prefix);
                let failed = match &op {
                    ServiceOp::Refresh => None,
                    ServiceOp::Run(id, true) => library.start_service(id).err(),
                    ServiceOp::Run(id, false) => library.stop_service(id).err(),
                    ServiceOp::Boot(id, on) => library.set_service_boot(id, *on).err(),
                };
                let _ = send.send(ServicesDone { failed, list: library.services() });
            });
        }
        self.work = Some(work);
    }

    /// The finished work, if any, along with whether the service list or switching state changed.
    fn poll(&mut self) -> Option<(ServicesDone, bool, bool)> {
        let done = match self.work.as_ref()?.try_recv() {
            Ok(done) => done,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => ServicesDone { failed: None, list: Err("the services worker stopped".into()) },
        };
        self.work = None;
        let was_switching = self.switching.take().is_some();
        let list_changed = !services_result_eq(self.list.as_ref(), &done.list);
        if list_changed {
            self.list = Some(done.list.clone());
        }
        Some((done, list_changed, was_switching))
    }
}

fn services_result_eq(prev: Option<&Result<Vec<Service>, String>>, next: &Result<Vec<Service>, String>) -> bool {
    match (prev, next) {
        (Some(Ok(a)), Ok(b)) => {
            a.len() == b.len()
                && a.iter().zip(b.iter()).all(|(x, y)| {
                    x.package.manifest == y.package.manifest
                        && x.package.dir == y.package.dir
                        && x.package.icon_path == y.package.icon_path
                        && x.package.icon_stamp == y.package.icon_stamp
                        && x.boot == y.boot
                        && x.state == y.state
                        && x.pid == y.pid
                })
        }
        (Some(Err(a)), Err(b)) => a == b,
        _ => false,
    }
}

/// The profiles as the Profiles page shows them, read again after each change.
/// The changes a computer left on the card ([`gizlet_launcher::inbox`]), as the Launcher shows
/// them: a banner on Home while `gizlet-inbox.service` makes them and a short summary after,
/// and each change in Settings → Store.
#[derive(Default)]
pub struct InboxUi {
    pub state: Option<inbox::State>,
    /// The plan whose summary Home has shown long enough, or Settings → Store has listed.
    seen: Option<String>,
    checked: f64,
    /// When Home first showed the summary in this Launcher.
    summary_since: Option<f64>,
    /// Present while an inbox check is in flight on the single resident `FsWatcher` thread.
    work: Option<()>,
}

/// How often the inbox is read again.
const INBOX_REFRESH: f64 = 1.0;
/// How often the Launcher looks for installs apps asked for.
const CONFIRM_REFRESH: f64 = 2.0;
/// How long Home shows the summary once the changes are made.
const INBOX_SUMMARY_SECONDS: f64 = 12.0;

/// What Home's banner says about the changes from a computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxBanner {
    Applying { done: usize, total: usize },
    /// Made this boot: done, rejected, and waiting for the next boot, and of those done the
    /// installs that could not be starred on Home.
    Finished { done: usize, failed: usize, waiting: usize, unstarred: usize },
}

struct ProfileOpDone {
    result: Result<Profile, String>,
    toast: T,
    deleted: bool,
    updated_parental: Option<Parental>,
    refreshed: ProfilesUi,
}

struct ProfileOpWork {
    label: String,
    rx: Receiver<ProfileOpDone>,
}

struct ParentalSaveDone {
    result: Result<Parental, String>,
    profile_id: Option<String>,
    toast_pin_saved: bool,
}

pub struct ProfilesUi {
    pub list: Vec<Profile>,
    pub current: Option<String>,
    pub next: Option<String>,
    /// The profile being switched to while the current one's services stop.
    switching: Option<ProfileSwitch>,
    /// An in-flight create/rename/delete operation running off the UI thread.
    op: Option<ProfileOpWork>,
    /// Last timestamp when desktop external profile switch was checked (rate-limited to 1 Hz).
    last_external_check: f64,
}

struct ProfileSwitch {
    id: String,
    work: Option<Receiver<Result<(), String>>>,
}

struct ProfileEditor {
    id: String,
    unlocked: bool,
}

impl ProfilesUi {
    fn read(prefix: &std::path::Path) -> ProfilesUi {
        let profiles = Profiles::new(prefix.to_path_buf());
        let current = profiles.current_id().map_err(|e| eprintln!("gizlet: {e}")).ok();
        ProfilesUi {
            list: profiles.list(),
            current,
            next: profiles.next_id(),
            switching: None,
            op: None,
            last_external_check: f64::NEG_INFINITY,
        }
    }

    pub fn busy(&self) -> bool {
        self.switching.is_some() || self.op.is_some()
    }

    fn find(&self, id: &str) -> Option<&Profile> {
        self.list.iter().find(|p| p.id == id)
    }

    pub fn switching_to(&self) -> Option<&Profile> {
        self.switching.as_ref().and_then(|switch| self.find(&switch.id))
    }
}

/// The most of a description that details show: the Store's limit, which
/// fits on one screen. A longer one, from a package installed from a file,
/// is cut there, so none of it is out of reach.
const DESCRIPTION_CHARS: usize = 500;

/// A description as one paragraph, as the Store means it ("one or two
/// sentences"), cut at [`DESCRIPTION_CHARS`]: line breaks would make it taller than the screen.
fn short_description(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(DESCRIPTION_CHARS - 1) {
        Some((end, _)) if text[end..].chars().nth(1).is_some() => format!("{}…", text[..end].trim_end()),
        _ => text,
    }
}

/// Two services for working on the page with `GIZLET_FAKE_DEVICES=1`, one without settings.
fn simulated_services() -> Vec<Service> {
    let service = |id: &str, name: &str, zh: &str, state, boot, settings: bool| {
        let manifest = serde_json::json!({
            "schema": 2, "kind": "service", "id": id, "name": name, "names": { "zh-CN": zh }, "version": "1.0.0",
            "target": apps::device_target(), "tier": "lite", "entry": "bin/service", "settings": settings.then_some("bin/settings"),
        });
        let manifest = apps::Manifest::parse(&manifest.to_string()).expect("a valid manifest");
        let package = apps::App {
            dir: PathBuf::from("/var/lib/gizlet/device/packages/services").join(id),
            manifest,
            installed: std::time::SystemTime::UNIX_EPOCH,
            icon_path: None,
            icon_stamp: None,
            volume_key: "system".into(),
            volume_label: "System".into(),
            pending_gzl: None,
            pending_gzl_stamp: None,
        };
        Service { package, boot, state, pid: None }
    };
    vec![
        service("io.gizlet.tailscale", "Tailscale", "Tailscale", services::State::Running, true, true),
        // Clock Sync is an old version made before services had to provide settings.
        service("dev.example.clock-sync", "Clock Sync", "时钟同步", services::State::Failed("exit-code".into()), false, false),
    ]
}

/// 4-digit D-pad PIN prompt shown when pairing with an AirPlay 2 receiver.
#[derive(Clone, Debug, PartialEq)]
pub struct CastPinModal {
    pub device_id: String,
    pub device_name: String,
    pub digits: [u8; 4],
    pub cursor: usize,
    pub opened: f64,
    pub submitting: bool,
    pub error: Option<String>,
}

impl CastPinModal {
    fn new(device: CastDevice, opened: f64) -> Self {
        CastPinModal {
            device_id: device.id,
            device_name: device.name,
            digits: [0; 4],
            cursor: 0,
            opened,
            submitting: false,
            error: None,
        }
    }

    pub fn code(&self) -> String {
        format!("{}{}{}{}", self.digits[0], self.digits[1], self.digits[2], self.digits[3])
    }
}

/// In-flight app launch ceremony on Gizlet OS (0.18s visual zoom-dim before handoff).
struct LaunchCeremony {
    id: String,
    started: f64,
}

/// Where the focus is, to hear it move.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    depth: usize,
    home: (HomeRow, usize, usize),
    grid: (usize, PlatformFilter, Option<&'static str>, Option<&'static str>),
    tag_drawer: Option<usize>,
    settings: (usize, usize, bool),
    dialog: Option<usize>,
    /// The keyboard's key and layout, and how much is typed.
    keyboard: Option<(usize, usize, bool, bool, usize)>,
    composition: Option<(crate::ime::Mode, usize, usize)>,
    cast_pin: Option<(usize, [u8; 4])>,
    store: (usize, usize, Option<DetailFocus>, Option<usize>, usize),
    /// The Now Playing page's row, button and list item.
    now_playing: Option<(usize, usize, usize)>,
}

/// Selectable full-screen pattern for `Page::DisplayTest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DisplayPattern {
    #[default]
    Red,
    Green,
    Blue,
    White,
    Black,
    DarkGray,
    MidGray,
    Grayscale16,
    ColorBars,
    PixelGrid,
}

impl DisplayPattern {
    pub const ALL: &'static [Self] = &[
        Self::Red,
        Self::Green,
        Self::Blue,
        Self::White,
        Self::Black,
        Self::DarkGray,
        Self::MidGray,
        Self::Grayscale16,
        Self::ColorBars,
        Self::PixelGrid,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&p| p == self).unwrap_or(0)
    }

    pub fn label(self) -> T {
        match self {
            Self::Red => T::DisplayTestPatRed,
            Self::Green => T::DisplayTestPatGreen,
            Self::Blue => T::DisplayTestPatBlue,
            Self::White => T::DisplayTestPatWhite,
            Self::Black => T::DisplayTestPatBlack,
            Self::DarkGray => T::DisplayTestPatDarkGray,
            Self::MidGray => T::DisplayTestPatMidGray,
            Self::Grayscale16 => T::DisplayTestPatGray16,
            Self::ColorBars => T::DisplayTestPatColorBars,
            Self::PixelGrid => T::DisplayTestPatGrid,
        }
    }

    pub fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let idx = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::ALL[idx]
    }
}

/// Interactive state for the full-screen LCD diagnostic test (`Page::DisplayTest`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayTestState {
    pub pattern: DisplayPattern,
    pub show_hud: bool,
}

impl Default for DisplayTestState {
    fn default() -> Self {
        Self {
            pattern: DisplayPattern::Red,
            show_hud: true,
        }
    }
}

impl DisplayTestState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn step(&mut self, delta: isize) {
        self.pattern = self.pattern.step(delta);
    }
}

enum AssetScanActionDone {
    UsbEjected { disk: String, unmounted: bool },
    Started(Result<gizlet_launcher::local_assets::jobs::ScanJob, String>),
    Cancelled(Result<bool, String>),
}

/// Pre-download local asset readiness status exposed to `ui::store::detail`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreDetailAssetProbe<'a> {
    Checking,
    Unavailable,
    Ready(&'a gizlet_launcher::local_assets::StoreAssetReadiness),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StoreAssetProbeKey {
    repo: String,
    app_id: String,
    channel: gizlet_launcher::store::Channel,
    version: Option<String>,
    package_key: Option<String>,
    asset_gen: u64,
    lang: &'static str,
}

enum StoreAssetProbeLoad {
    Checking(Receiver<Option<gizlet_launcher::local_assets::StoreAssetReadiness>>),
    Unavailable,
    Ready(gizlet_launcher::local_assets::StoreAssetReadiness),
}

struct StoreAssetProbeState {
    key: StoreAssetProbeKey,
    cancel: Arc<AtomicBool>,
    state: StoreAssetProbeLoad,
}

pub struct App {
    /// The data root, with `device/` and `profiles/`: `/data` on Gizlet OS.
    prefix: PathBuf,
    pub settings: Settings,
    settings_path: PathBuf,
    /// Device-wide default language written by first-boot welcome (`device/settings/default-language`).
    default_language: Option<Language>,
    /// Active first-boot 3D language carousel and welcome animation state.
    pub welcome: Option<WelcomeState>,
    welcome_cues: Vec<WelcomeCue>,
    welcome_rumble: bool,
    pub power: Power,
    pub rgb_leds_available: bool,
    pub rgb_leds: RgbLedConfig,
    rgb_leds_path: PathBuf,
    release: Option<String>,
    pages: Vec<Page>,
    pub home_row: HomeRow,
    pub home_button: usize,
    /// Installed apps (games and apps unified, ordered by recent play -> install time -> id).
    pub apps: Vec<apps::App>,
    /// Installed runtime packages and disk usage for Settings -> Storage.
    pub runtimes: Vec<apps::RuntimeUsage>,
    shared_usage: Vec<(String, u64)>,
    shared_scan: Option<Receiver<Result<Vec<(String, u64)>, String>>>,
    shared_open: bool,
    tf2_pending: Option<crate::system::tf2::Target>,
    storage_v2_status: Option<gizlet_launcher::storage_v2::StorageStatus>,
    storage_v2_scan: Option<Receiver<gizlet_launcher::storage_v2::StorageStatus>>,
    pending_clear_shared: std::collections::BTreeSet<String>,
    /// Snapshot of currently mounted storage volumes (updated on mount events; ZERO disk scanning).
    mounted_volumes: gizlet_launcher::local_assets::MountedVolumes,
    /// Latest snapshot of the background TF2/storage scan service (`gizlet-asset-scan`).
    asset_scan_job: Option<gizlet_launcher::local_assets::jobs::ScanJob>,
    /// In-flight start/cancel RPC to the background scan service.
    asset_scan_action: Option<Receiver<AssetScanActionDone>>,
    /// In-flight snapshot poll RPC to the background scan service.
    asset_scan_poll: Option<Receiver<Result<Option<gizlet_launcher::local_assets::jobs::ScanJob>, String>>>,
    /// Monotonic clock timestamp for the next background scan snapshot poll.
    asset_scan_next_poll: f64,
    /// Job ID for which completion/cancellation/failure toast was already shown.
    asset_scan_notified_id: u64,
    /// Whether the user currently has `Category::AssetsScan` open (triggers one-shot refresh on entry).
    asset_scan_page_open: bool,
    /// Cached `asset-index.json` snapshot (refreshed on scan complete / mount / volume cleanup).
    asset_index_cache: gizlet_launcher::local_assets::AssetIndex,
    /// Cached `asset-rules.json` snapshot (for displaying titles/repos of discovered uninstalled games).
    asset_rules_cache: gizlet_launcher::local_assets::AssetRulesFile,
    /// Per-app playability cache (`Ready` / `Offline` / `Missing`) for zero-I/O Home & Library badges.
    app_playability: HashMap<String, gizlet_launcher::local_assets::AppPlayability>,
    /// Monotonic counter incremented on every `refresh_asset_state()` so StoreDetail re-probes
    /// automatically after TF2 plug/unplug, asset scan completion, or manual bind/unbind.
    asset_state_gen: u64,
    /// Asynchronous pre-download local asset readiness probe for the currently open `Page::StoreDetail`.
    store_asset_probe: Option<StoreAssetProbeState>,
    /// Volume UUIDs whose first-insert prompt was already shown/dismissed during this mount session.
    asset_prompt_dismissed: std::collections::BTreeSet<String>,
    /// True once the one-time startup scan-service check has queued a new-card check.
    asset_startup_prompt_checked: bool,
    /// Deferred flag indicating a new-card prompt should be evaluated once temporary UI blockers
    /// (Welcome screen, active dialog, on-screen keyboard, active scan) clear.
    asset_new_card_prompt_pending: bool,
    /// In-flight background local archive import (`.zip`/`.gzla` -> `user-assets/`).
    asset_op: Option<Receiver<Result<String, String>>>,
    /// Selected installed platform filter in `Page::Library`.
    pub library_platform: PlatformFilter,
    /// Selected canonical tag filter in `Page::Library`.
    pub library_tag: Option<&'static str>,
    /// Selected canonical tag filter in `Page::Services`.
    pub services_tag: Option<&'static str>,
    /// Whether the right slide-out Tag filter drawer is open on `Library` / `Services`.
    pub tag_drawer_open: bool,
    /// Focused row inside the Tag drawer (`0` = All, `1..=tags.len()` = tag index).
    pub tag_drawer_focus: usize,
    pub home_tile: usize,
    pub grid_tile: usize,
    service_id: Option<String>,
    /// The app whose details are open.
    app_id: Option<String>,
    /// The package folder of the open details and its size, once a worker has measured it.
    package_size: Option<(PathBuf, Option<u64>)>,
    size_work: Option<Receiver<(PathBuf, u64)>>,
    library: Library,
    apps_stamp: Option<std::time::SystemTime>,
    runtimes_stamp: Option<std::time::SystemTime>,
    apps_work: bool,
    apps_refresh_queued: bool,
    apps_gen: u64,
    /// Focused downloading app ID waiting for its post-install `apply_apps_refresh()`
    /// so focus stays locked onto the newly installed app instead of sliding to its neighbor.
    pending_install_focus: Option<String>,
    /// Single resident filesystem watcher (`inotify` on Linux, condvar elsewhere) replacing 3 OS threads/s.
    fs_watch: FsWatcher,
    /// Current slow-lane system polling tier (`Idle` vs `Settings`).
    poll_tier: PollTier,
    /// Bumped whenever `apps` or `services.list` changes so `Ui` prunes local icons lazily.
    pub apps_revision: u64,
    /// Set when the launcher should quit, as when it hands the screen to an app.
    leave: bool,
    /// Where the screen goes as it quits, other than an app it asked for: the profile's launcher.
    handoff: Option<gizlet_launcher::handoff::Target>,
    /// A page opened for the profile's launcher (`--open`), which hands the screen back when left.
    opened_for: Option<launcher::OpenedFor>,
    /// A page asked for with `--open` that waits for what it shows.
    pending_open: Option<launcher::PendingOpen>,
    /// A launcher was just chosen for the current profile: it takes the screen once home.
    launcher_chosen: bool,
    /// The profile's launcher, which takes the screen once a computer's changes to it are made
    /// and the person is home (`App::await_launcher`).
    awaited_launcher: Option<String>,
    /// What the current profile grants apps.
    grants: gizlet_launcher::permissions::Grants,
    /// The launchers of other profiles changed here, until their files are read again.
    profile_launchers: std::collections::HashMap<String, Option<String>>,
    /// Active visual launch ceremony on Gizlet OS before committing `request_launch`.
    launching: Option<LaunchCeremony>,
    /// True when driven by `GIZLET_SCRIPT` so scripted tests stay deterministic.
    scripted: bool,
    pub focus: SettingsFocus,
    pub snapshot: Option<Snapshot>,
    system: System,
    updates: Option<Updates>,
    system_settings_visible: bool,
    site_preferences: sites::Preferences,
    site_mirrors: sites::MirrorTable,
    source_network: Option<u64>,
    source_usb_internet: bool,
    source_usb_retry: bool,
    source: Option<sites::Selection>,
    source_work: Option<Receiver<sites::Selection>>,
    /// The restart or power off chosen during an update's download, sent
    /// once the download stops.
    power_after_update: Option<PowerAction>,
    pub services: ServicesUi,
    pub printers: PrintersUi,
    pub cast: CastUi,
    pub cast_pin: Option<CastPinModal>,
    pub lan: LanUi,
    pub store: Storefront,
    store_last_error: Option<String>,
    pub roms: roms::RomsState,
    pub ai: AiUi,
    /// Remote Connection's web page.
    pub remote: RemoteUi,
    pub profiles: ProfilesUi,
    pub inbox: InboxUi,
    /// Dropped `.gzl` `(mtime, size)` stamps already submitted for background unpacking this session.
    dropped_gzl_attempted: HashMap<String, (std::time::SystemTime, u64)>,
    /// `online_epoch` active when each dropped `.gzl` unpack attempt was submitted, so a
    /// reconnection arriving while an offline attempt was still failing triggers an automatic retry.
    dropped_gzl_attempt_epoch: HashMap<String, u64>,
    /// Dropped `.gzl` apps paused because required runtimes were missing while offline.
    pub dropped_gzl_missing_runtime: std::collections::BTreeMap<String, Vec<String>>,
    /// Tracks online state transitions so offline dropped `.gzl` files auto-unpack once online.
    was_online: bool,
    /// Monotonically incremented each time connectivity transitions from offline to online.
    online_epoch: u64,
    /// Plan ID whose inbox completion toast has already been shown.
    inbox_summary_toasted: Option<String>,
    pub wifi: WifiUi,
    pub bt: BtUi,
    pub bt_remotes: RemoteConfig,
    pub bt_remote_mac: Option<String>,
    pub bt_remote_ipc: BtRemoteClient,
    bt_adapter_seen: bool,
    bt_text_session: Option<u64>,
    pub bt_voice: BtVoiceUi,
    pub bt_passkey: Option<BtPasskeyModal>,
    pub bt_guided: Option<BtGuidedModal>,
    pub bt_learn: Option<BtLearnModal>,
    pub ssh_switching: Option<bool>,
    pub usb_port_switching: Option<(String, crate::system::UsbPortMode)>,
    pub freq_cpu_switching: Option<crate::system::FreqRange>,
    pub freq_gpu_switching: Option<crate::system::FreqRange>,
    pub freq_ram_switching: Option<crate::system::FreqRange>,
    pub freq_resetting: bool,
    pub zram: gizlet_launcher::zram::ZramState,
    audio_tuning_pending: Option<gizlet_launcher::audio_tuning::AudioTuning>,
    /// The time zone being set, until the device reports it.
    pub zone_switching: Option<String>,
    pub dialog: Option<Dialog>,
    pub dialog_hold: DialogHold,
    pub keyboard: Option<Keyboard>,
    pub toasts: Vec<Toast>,
    /// Persistent on-screen prompt shown during interactive `gizlet test manual` steps.
    pub compat_hud: Option<CompatManualHud>,
    pub test_hold: f32,
    pub usb_gamepad_hold: f32,
    usb_gamepad_request_seq: u64,
    pub button_test: ButtonTestState,
    pub display_test: DisplayTestState,
    pub audio_test: AudioTestState,
    pub diagnostics: DiagnosticsState,
    audio_diag_player_paused: bool,
    pub time: f64,
    pub gamepads: Vec<String>,
    /// Whether the effective resolved gamepad mapping swaps A and B, used by
    /// button hints and synchronized to `gizlet-bt-remote` so `GIZLET_INPUT_CONFIG`
    /// overrides `settings.swap_ab`.
    pub swap_ab_hints: bool,
    /// When `GIZLET_INPUT_CONFIG` loads from file, caches its resolved A/B swap
    /// boolean so toggling `ItemId::SwapAb` keeps the file's precedence.
    bt_input_swap_override: Option<bool>,
    /// Counts the device reports received, so the screen is redrawn after one.
    pub revision: u64,
    /// Sounds to play `(sfx, stereo_pan)`, taken once a frame by [`App::take_sounds`].
    sounds: Vec<(Sfx, f32)>,
    /// Redesign drawer, 3-state home, runtime detail, and explicit GC state.
    pub redesign: RedesignState,
    /// Set when the active Bluetooth audio output changes, so the main loop
    /// reopens the UI sound player against the new ALSA default device.
    audio_reset: bool,
    /// The brightness and volume requests sent, to recognize a snapshot taken
    /// before the latest one reached the device.
    brightness_sent: u64,
    volume_sent: u64,
    /// The device's parental controls.
    pub parental: Parental,
    /// In-flight off-thread parental controls save (`fsync` confirmation).
    parental_work: Option<Receiver<ParentalSaveDone>>,
    /// Cached per-profile printing preferences (avoids 180 disk reads/s on Printers page).
    print_prefs: print::Preferences,
    /// Coalesced ordered background writer for lightweight preference files.
    bg_writer: Arc<BgWriter>,
    /// Whether the current profile runs in kids mode.
    pub kids: bool,
    profile_editor: Option<ProfileEditor>,
    /// The kids mode level that Left and Right change, while one is chosen.
    pub kids_adjust: Option<KidsButton>,
    /// What plays in the background, from the system UI service.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub now_playing: now_playing::NowPlayingUi,
    confirm: ConfirmUi,
    pub needs_update: NeedsUpdateUi,
    /// Debounce deadline after scrolling the Settings sidebar or stepping `L2`/`R2`.
    /// `None` means the active category is immediately settled (direct jumps and right-pane entry).
    settings_cat_settled_at: Option<f64>,
    /// In-flight off-thread mount + local asset rule/index sync when settling on `Category::AssetsScan`.
    asset_enter_work: Option<
        Receiver<(
            gizlet_launcher::local_assets::MountedVolumes,
            gizlet_launcher::local_assets::AssetBindings,
            gizlet_launcher::local_assets::AssetIndex,
            gizlet_launcher::local_assets::AssetRulesFile,
        )>,
    >,
    /// O(1) memoization of `focused_item()` keyed by `(revision, page, category, item_index)`.
    focused_item_cache: Option<(u64, Page, Category, usize, Option<Item>)>,
    /// Count of desktop (`!KMS`) child apps currently running alongside the Launcher,
    /// used to pause ambient BGM while a launched desktop app is active.
    desktop_children: Arc<std::sync::atomic::AtomicUsize>,
}

impl App {
    pub fn new(release: Option<String>) -> App {
        App::with_prefix(apps::prefix(), release)
    }

    pub fn return_page(&self) -> ReturnPage {
        let home_id = if self.kids {
            self.kids_apps().get(self.home_tile).map(|package| package.id().to_owned())
        } else {
            self.home_at_focus()
        };
        // Now Playing comes back only once the service reports a session, and a
        // Launcher from before it could not read the button: keep the
        // focus on Settings, which takes its place, and on Home.
        let home_shortcut = match self.dock_button() {
            HomeButton::NowPlaying => HomeButton::Settings,
            button => button,
        };
        ReturnPage {
            profile: self.profiles.current.clone(),
            pages: self.pages.iter().copied()
                .take_while(|page| {
                    !matches!(
                        page,
                        Page::Welcome
                            | Page::Power
                            | Page::ProfileDetails
                            | Page::BtRemoteConfig
                            | Page::NowPlaying
                            | Page::DisplayTest
                            | Page::AudioTest
                            | Page::Diagnostics
                    )
                })
                .collect(),
            home_row: self.home_row,
            home_button: self.home_button,
            home_shortcut: (!self.kids).then_some(home_shortcut),
            home_tile: self.home_tile,
            home_id,
            grid_tile: self.grid_tile,
            grid_id: self.pages.iter().rev()
                .find(|page| matches!(page, Page::Library | Page::Services))
                .and_then(|page| self.grid_packages_on(*page).nth(self.grid_tile))
                .map(|package| package.id().to_owned()),
            service_id: self.service_id.clone(),
            app_id: self.app_id.clone(),
            focus: self.focus.clone(),
            store: self.pages.iter().any(|page| matches!(page, Page::Store | Page::StoreSearch | Page::StoreDetail))
                .then(|| self.store.return_state()),
            launched: None,
            services: self.services.list.as_ref().and_then(|res| res.as_ref().ok()).cloned(),
            library_platform: self.library_platform,
            library_tag: self.library_tag.map(str::to_owned),
            services_tag: self.services_tag.map(str::to_owned),
            redesign: (!self.kids).then(|| self.return_redesign()),
        }
    }

    pub fn restore_page(&mut self, saved: ReturnPage) -> bool {
        self.expect_return(saved.launched.clone());
        let root = if self.kids { Page::Kids } else { Page::Home };
        if saved.profile != self.profiles.current || saved.pages.first() != Some(&root)
            || (self.kids && saved.pages.as_slice() != [Page::Kids])
        {
            return false;
        }
        self.pages = saved.pages;
        self.welcome = None;
        // Standalone Power page was retired into Fn quick settings and Settings -> System.
        self.pages.retain(|p| *p != Page::Power);
        if self.pages.is_empty() {
            self.pages.push(root);
        }
        // Legacy "FavoriteOrder" aliases to Page::Home; strip any duplicate trailing Home entries.
        while self.pages.len() > 1 && self.pages[1] == Page::Home {
            self.pages.remove(1);
        }
        self.home_row = saved.home_row;
        // Pre-home_shortcut Launchers had 8 buttons: Games, Apps, Learning, Services, Store, ButtonTest, Settings, Power.
        let legacy_button = match saved.home_button {
            0..=2 => HomeButton::Library,
            3 => HomeButton::Services,
            4 => HomeButton::Store,
            5 | 6 => HomeButton::Settings,
            _ => HomeButton::Power,
        };
        let target = saved.home_shortcut.unwrap_or(legacy_button);
        self.focus_dock(target);
        self.home_tile = saved.home_tile;
        self.grid_tile = saved.grid_tile;
        self.library_platform = saved.library_platform;
        self.library_tag = saved.library_tag.as_deref().and_then(|s| canonical_tag(s, apps::Kind::App));
        self.services_tag = saved.services_tag.as_deref().and_then(|s| canonical_tag(s, apps::Kind::Service));
        self.tag_drawer_open = false;
        self.tag_drawer_focus = 0;
        self.service_id = saved.service_id;
        self.app_id = saved.app_id;
        self.focus = saved.focus;
        if let Some(cached_services) = saved.services {
            // Instant flicker-free restore of Service pages without blocking on `systemctl show`.
            self.services.list = Some(Ok(cached_services));
            self.apps_revision += 1;
            self.services.send(ServiceOp::Refresh, self.time);
        } else if self.pages.contains(&Page::ServiceDetails) {
            // Legacy ReturnState without embedded services: load once so ServiceDetails stays valid.
            self.services.list = Some(self.library.services());
            self.apps_revision += 1;
        } else if self.pages.contains(&Page::Services) {
            self.services.send(ServiceOp::Refresh, self.time);
        }
        if self.pages.contains(&Page::ServiceDetails) && self.selected_service().is_none() {
            self.pages.truncate(self.pages.iter().position(|page| *page == Page::ServiceDetails).unwrap_or(1));
            self.service_id = None;
        }
        if self.pages.contains(&Page::AppDetails) && self.selected_app().is_none() {
            self.pages.truncate(self.pages.iter().position(|page| *page == Page::AppDetails).unwrap_or(1));
            self.app_id = None;
        }
        self.converge_library_filters();
        if self.kids {
            let packages = self.kids_apps();
            let home_tile = saved.home_id.as_deref().and_then(|id| packages.iter().position(|package| package.id() == id))
                .unwrap_or_else(|| self.home_tile.min(packages.len().saturating_sub(1)));
            self.home_button = saved.home_button.min(KidsButton::ALL.len() - 1);
            self.home_tile = home_tile;
            self.home_row = HomeRow::Tiles;
            self.kids_adjust = None;
        } else {
            self.refocus_home(saved.home_id.as_deref());
            if let Some(redesign) = saved.redesign {
                self.restore_redesign(redesign);
            }
        }
        if let Some(&page) = self.pages.iter().rev().find(|page| matches!(page, Page::Library | Page::Services)) {
            let index = saved.grid_id.as_deref()
                .and_then(|id| self.grid_packages_on(page).position(|package| package.id() == id));
            self.grid_tile = index.unwrap_or_else(|| self.grid_tile.min(self.grid_packages_on(page).count().saturating_sub(1)));
        }
        if let Some(store) = saved.store {
            self.store.restore_state(store);
            if self.pages.contains(&Page::Store) {
                self.store.ensure_browsing();
            }
        }
        if self.pages.contains(&Page::Roms) {
            self.enter_roms();
        }
        true
    }

    pub fn with_prefix(prefix: PathBuf, release: Option<String>) -> App {
        let input_config = gizlet_device_input::InputConfig::load();
        Self::with_prefix_and_input(prefix, release, &input_config, BtRemoteClient::connect_background())
    }

    pub(crate) fn with_prefix_and_input(
        prefix: PathBuf,
        release: Option<String>,
        input_config: &gizlet_device_input::InputConfig,
        bt_remote_ipc: BtRemoteClient,
    ) -> App {
        let library = Library::new(prefix.clone());
        let settings_path = crate::settings::settings_path(library.profile());
        let settings = Settings::load(&settings_path);
        let default_language = crate::settings::load_default_language(&prefix);
        let mut store = Storefront::new(&library, prefix.clone());
        // At start: whether the session is still good, and ending those a sign-out left offline.
        store.check_account(0.0);
        let site_mirrors = sites::MirrorTable::cached(&prefix);
        let apps_stamp = library.stamp();
        let runtimes_stamp = library.runtimes_stamp();
        let apps = library.scan();
        let _ = gizlet_launcher::local_assets::try_sync_local_rules(&library);
        let runtimes = library.scan_runtimes();
        let home_row = if apps.is_empty() {
            HomeRow::Buttons
        } else {
            HomeRow::Tiles
        };
        let bt_input_swap_override =
            input_config.from_file.then(|| gizlet_launcher::input_resolve::swap_ab_resolved(input_config));
        let swap_ab_hints = gizlet_launcher::input_resolve::effective_swap_ab(input_config, settings.swap_ab);
        let print_prefs = print::Preferences::load(&print::Preferences::path(library.profile()));
        let grants = gizlet_launcher::permissions::Grants::load(&gizlet_launcher::permissions::Grants::path(library.profile()));
        let bg_writer = Arc::new(BgWriter::start());
        let fs_watch = FsWatcher::start(prefix.clone(), library.profile().to_path_buf(), apps_stamp, runtimes_stamp);
        let bt_device_dir = library.device_dir();
        let bt_remotes = RemoteConfig::load(&bt_device_dir);
        let rgb_leds_path = prefix.join("device/settings/rgb-leds.ini");
        let rgb_leds = RgbLedConfig::load(&rgb_leds_path);
        let rgb_leds_available = rgb_leds::is_available();
        bt_remote_ipc.send(DaemonCommand::SetSwapAb { swap_ab: swap_ab_hints });
        let mut app = App {
            prefix: prefix.clone(),
            settings,
            settings_path,
            default_language,
            welcome: None,
            welcome_cues: Vec::new(),
            welcome_rumble: false,
            power: Power::load(Power::path()),
            rgb_leds_available,
            rgb_leds,
            rgb_leds_path,
            release,
            system: System::start(prefix.clone(), Arc::clone(&bg_writer)),
            updates: None,
            system_settings_visible: false,
            site_preferences: sites::Preferences::load(&prefix),
            site_mirrors,
            source_network: None,
            source_usb_internet: false,
            source_usb_retry: false,
            source: None,
            source_work: None,
            power_after_update: None,
            services: ServicesUi::new(prefix.clone()),
            printers: PrintersUi::new(prefix.clone()),
            cast: CastUi::with_writer(prefix.clone(), Some(Arc::clone(&bg_writer))),
            cast_pin: None,
            lan: LanUi::new(prefix.clone()),
            ai: AiUi::with_writer(prefix.clone(), Some(Arc::clone(&bg_writer))),
            remote: RemoteUi::new(prefix.clone()),
            profiles: ProfilesUi::read(&prefix),
            inbox: InboxUi::default(),
            dropped_gzl_attempted: HashMap::new(),
            dropped_gzl_attempt_epoch: HashMap::new(),
            dropped_gzl_missing_runtime: std::collections::BTreeMap::new(),
            was_online: false,
            online_epoch: 0,
            inbox_summary_toasted: None,
            store,
            store_last_error: None,
            roms: roms::RomsState::default(),
            pages: vec![Page::Home],
            home_row,
            home_button: HomeButton::ALL.iter().position(|button| *button == HomeButton::Settings).unwrap(),
            apps,
            runtimes,
            shared_usage: Vec::new(),
            shared_scan: None,
            shared_open: false,
            tf2_pending: None,
            storage_v2_status: None,
            storage_v2_scan: None,
            pending_clear_shared: std::collections::BTreeSet::new(),
            mounted_volumes: gizlet_launcher::local_assets::MountedVolumes::detect(),
            asset_scan_job: None,
            asset_scan_action: None,
            asset_scan_poll: None,
            asset_scan_next_poll: 0.0,
            asset_scan_notified_id: 0,
            asset_scan_page_open: false,
            asset_index_cache: gizlet_launcher::local_assets::AssetIndex::default(),
            asset_rules_cache: gizlet_launcher::local_assets::AssetRulesFile::default(),
            app_playability: HashMap::new(),
            asset_state_gen: 0,
            store_asset_probe: None,
            asset_prompt_dismissed: std::collections::BTreeSet::new(),
            asset_startup_prompt_checked: false,
            asset_new_card_prompt_pending: false,
            asset_op: None,
            library_platform: PlatformFilter::All,
            library_tag: None,
            services_tag: None,
            tag_drawer_open: false,
            tag_drawer_focus: 0,
            home_tile: 0,
            grid_tile: 0,
            service_id: None,
            app_id: None,
            package_size: None,
            size_work: None,
            library,
            apps_stamp,
            runtimes_stamp,
            apps_work: false,
            apps_refresh_queued: false,
            apps_gen: 1,
            pending_install_focus: None,
            fs_watch,
            poll_tier: PollTier::Idle,
            apps_revision: 0,
            leave: false,
            handoff: None,
            opened_for: None,
            pending_open: None,
            launcher_chosen: false,
            awaited_launcher: None,
            grants,
            profile_launchers: Default::default(),
            launching: None,
            scripted: false,
            focus: SettingsFocus::default(),
            snapshot: None,
            wifi: WifiUi::default(),
            bt: BtUi::default(),
            bt_remotes,
            bt_remote_mac: None,
            bt_remote_ipc,
            bt_adapter_seen: gizlet_launcher::bluetooth::has_adapter(),
            bt_text_session: None,
            bt_voice: BtVoiceUi::Idle,
            bt_passkey: None,
            bt_guided: None,
            bt_learn: None,
            ssh_switching: None,
            usb_port_switching: None,
            freq_cpu_switching: None,
            freq_gpu_switching: None,
            freq_ram_switching: None,
            freq_resetting: false,
            zram: gizlet_launcher::zram::ZramState {
                supported: gizlet_launcher::zram::detect_supported(),
                configured: gizlet_launcher::zram::load(&prefix),
                active: gizlet_launcher::zram::detect_active(),
            },
            audio_tuning_pending: None,
            zone_switching: None,
            dialog: None,
            dialog_hold: DialogHold::default(),
            keyboard: None,
            toasts: Vec::new(),
            compat_hud: None,
            test_hold: 0.0,
            usb_gamepad_hold: 0.0,
            usb_gamepad_request_seq: gizlet_launcher::usb_gamepad::read_request()
                .map(|r| r.seq)
                .unwrap_or(0),
            button_test: ButtonTestState::default(),
            display_test: DisplayTestState::default(),
            audio_test: AudioTestState::default(),
            diagnostics: DiagnosticsState::default(),
            audio_diag_player_paused: false,
            time: 0.0,
            gamepads: Vec::new(),
            swap_ab_hints,
            bt_input_swap_override,
            revision: 0,
            sounds: Vec::new(),
            redesign: RedesignState::default(),
            audio_reset: false,
            brightness_sent: 0,
            volume_sent: 0,
            parental: Parental::load(&Parental::path_in(&prefix)),
            parental_work: None,
            print_prefs,
            bg_writer,
            kids: false,
            profile_editor: None,
            kids_adjust: None,
            now_playing: now_playing::NowPlayingUi::start(),
            confirm: ConfirmUi { dir: confirm::queue_dir(&prefix), read: f64::NEG_INFINITY, asked: Default::default(), challenge: None },
            needs_update: NeedsUpdateUi::new(&prefix),
            settings_cat_settled_at: None,
            asset_enter_work: None,
            focused_item_cache: None,
            desktop_children: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        inbox::discard_legacy_stars(&app.prefix, Some(app.library.profile()));
        app.refresh_asset_state();
        let kids = app.profiles.current.as_deref().is_some_and(|id| app.parental.kids(id));
        if !kids && crate::settings::should_show_welcome(&app.prefix) {
            app.kids = false;
            app.pages = vec![Page::Welcome];
            app.welcome = Some(WelcomeState::new(app.time));
        } else {
            app.enter_mode();
        }
        app.sync_dropped_gzl_unpacks();
        if let Some(done) = gizlet_launcher::storage_v2::take_migrate_done_summary(&app.prefix) {
            let l = app.lang();
            app.toast(T::StorageUpgradeV2Done.fmt(l, &[&done.migrated_apps.to_string()]));
        }
        // Print jobs left unfinished go on in the background so startup never blocks on spool I/O.
        let spool_prefix = app.prefix.clone();
        let _ = std::thread::Builder::new().name("spool-resume".into()).spawn(move || {
            if let Err(error) = gizlet_launcher::print::spool::Spool::new(&spool_prefix).resume() {
                eprintln!("Gizlet launcher: cannot resume printing: {error}");
            }
        });
        app
    }

    /// Starts one-shot startup background warmups (Store cache/featured preload and
    /// initial Services list read) so opening Store or Services is instant on frame 1.
    /// When landing directly on `Page::Store` (empty pocket), enters the Store now so
    /// featured/browse lists load right away without triggering network traffic inside
    /// `App::with_prefix` before `restore_page` / `open_for_launcher` run.
    pub fn prewarm(&mut self) {
        self.store.preload();
        self.start_roms_disk_load(false);
        if self.page() == Page::Store {
            self.store.enter(self.time);
        }
        if self.services.list.is_none() {
            self.services.send(ServiceOp::Refresh, self.time);
        }
    }

    /// Whether "My Pocket" (`Page::Home`) has neither installed apps, active downloads,
    /// nor inbox-unpacking apps.
    pub fn home_pocket_empty(&self) -> bool {
        self.apps.is_empty()
            && self.home_downloading_jobs().is_empty()
            && self.home_inbox_unpacking_items().is_empty()
    }

    /// True when `StoreDetail` has a full-screen opaque viewer (`viewer` or `qr`) open.
    pub fn store_fullscreen_viewer_open(&self) -> bool {
        self.page() == Page::StoreDetail
            && self.store.detail.as_ref().is_some_and(|v| v.viewer.is_some() || v.qr.is_some())
    }

    /// Opens kids mode when the current profile is a child profile, Store when
    /// My Pocket is empty, and My Pocket otherwise; the device stays in kids
    /// mode until a parent switches profiles.
    fn enter_mode(&mut self) {
        self.kids = self.profiles.current.as_deref().is_some_and(|id| self.parental.kids(id));
        self.kids_adjust = None;
        self.dialog = None;
        self.keyboard = None;
        self.profile_editor = None;
        self.tag_drawer_open = false;
        self.tag_drawer_focus = 0;
        self.focus = SettingsFocus::default();
        if self.kids {
            self.pages = vec![Page::Kids];
            self.home_tile = 0;
            self.home_button = 0;
            self.home_row = HomeRow::Tiles;
        } else {
            self.pages = vec![Page::Home];
            self.focus_dock(HomeButton::Settings);
            self.home_tile = 0;
            self.home_row = if self.home_slot_count() == 0 { HomeRow::Buttons } else { HomeRow::Tiles };
            if self.home_pocket_empty() {
                self.pages.push(Page::Store);
                self.store.carousel_at = self.time;
            }
        }
    }

    /// Runtime mode transition (after Welcome, profile switch, or parental toggle):
    /// also kicks off Store loading immediately when landing on `Page::Store`.
    fn enter_mode_active(&mut self) {
        self.enter_mode();
        if self.page() == Page::Store {
            self.store.enter(self.time);
        }
    }

    /// The dock's buttons, left to right: the profile's launcher first while it has one, and Now
    /// Playing between Store and Settings while a session plays or is paused, outside kids mode.
    pub fn dock(&self) -> Vec<HomeButton> {
        let mut dock = HomeButton::ALL.to_vec();
        if self.now_playing_shown() {
            let at = dock.iter().position(|button| *button == HomeButton::Settings).unwrap_or(dock.len());
            dock.insert(at, HomeButton::NowPlaying);
        }
        dock
    }

    /// The focused dock button.
    pub fn dock_button(&self) -> HomeButton {
        self.dock().get(self.home_button).copied().unwrap_or(HomeButton::Settings)
    }

    /// Focuses BUTTON in the dock, or Settings when it is not there.
    fn focus_dock(&mut self, button: HomeButton) {
        let dock = self.dock();
        self.home_button = dock
            .iter()
            .position(|item| *item == button)
            .or_else(|| dock.iter().position(|item| *item == HomeButton::Settings))
            .unwrap_or(0);
    }

    pub fn categories(&self) -> &'static [Category] {
        if self.kids {
            &[Category::Profiles]
        } else {
            &Category::ALL
        }
    }

    /// The apps the current profile may open in kids mode, with unplayable apps sorted last.
    /// Kids mode has no `我的 ROM` page, so parent-allowed emulator and port games stay visible here.
    pub fn kids_apps(&self) -> Vec<&apps::App> {
        let Some(profile) = self.profiles.current.as_deref() else { return Vec::new() };
        let mut out: Vec<&apps::App> = self
            .apps
            .iter()
            .filter(|app| !self.is_installer_package(app) && self.parental.allowed(profile, app.id()))
            .collect();
        out.sort_by_key(|app| self.package_playability_tier(app.id()));
        out
    }

    /// The current profile's name as shown.
    pub fn current_profile_label(&self) -> String {
        self.profiles.current.as_deref().map(|id| self.profile_label_of(id)).unwrap_or_default()
    }

    pub fn lang(&self) -> Language {
        self.settings.language.resolve_with_default(self.default_language)
    }

    pub fn load_update_status(&mut self) {
        self.updates = Updates::new();
    }

    /// Refreshes installed OTA metadata after background trial confirmation completes,
    /// clearing stale `installed.pending` without discarding any in-flight check state.
    pub fn refresh_installed_ota(&mut self) {
        if let Some(updates) = &mut self.updates {
            updates.installed = Some(ota::installed_fast());
            updates.channel = ota::channel_supported().then(ota::channel);
            self.revision += 1;
        } else {
            self.updates = Updates::new();
            if self.updates.is_some() {
                self.revision += 1;
            }
        }
    }

    /// Adopts a staged OTA update found on disk (`<prefix>/device/ota/pending`) without touching
    /// focus or revision; callers that need UI updates bump `revision` and refocus.
    fn sync_pending_ota_state(&mut self) -> bool {
        let Some(updates) = &mut self.updates else { return false };
        let Some(tag) = ota::pending_in(&self.prefix) else { return false };
        let clear_state = !updates.installing()
            && (!matches!(updates.state, UpdateState::Idle) || updates.work.is_some());
        let Some(installed) = updates.installed.as_mut() else { return false };
        if installed.pending.as_deref() == Some(tag.as_str()) && !clear_state {
            return false;
        }
        installed.pending = Some(tag);
        if clear_state {
            updates.work = None;
            updates.state = UpdateState::Idle;
        }
        true
    }

    /// Adopts a staged OTA update found on disk and updates focus/revision when Settings → System is shown.
    fn sync_pending_ota(&mut self) -> bool {
        let focused = (self.page() == Page::Settings && self.focused_category() == Category::System)
            .then(|| self.focused_item())
            .flatten();
        if !self.sync_pending_ota_state() {
            return false;
        }
        self.revision += 1;
        self.refocus(focused);
        true
    }

    fn inbox_staging_system(&self) -> Option<&str> {
        self.inbox.state.as_ref().and_then(inbox::State::applying_system)
    }

    fn installing_update(&self) -> bool {
        self.updates.as_ref().is_some_and(Updates::installing)
    }

    fn freq_saving(&self) -> bool {
        self.freq_cpu_switching.is_some()
            || self.freq_gpu_switching.is_some()
            || self.freq_ram_switching.is_some()
            || self.freq_resetting
    }

    pub fn switching_profile(&self) -> bool {
        self.profiles.switching.is_some()
    }

    pub fn can_leave(&self) -> bool {
        !self.switching_profile()
            && !self.store.holds_launcher()
            && !self.diagnostics.busy()
            && !self.freq_saving()
    }

    pub fn t(&self, t: T) -> &'static str {
        t.get(self.lang())
    }

    pub fn page(&self) -> Page {
        *self.pages.last().unwrap_or(&Page::Home)
    }

    pub fn depth(&self) -> usize {
        self.pages.len()
    }

    pub fn set_scripted(&mut self, scripted: bool) {
        self.scripted = scripted;
    }

    /// Progress (`0.0..=1.0`) of the `0.18s` launch zoom-dim ceremony on Gizlet OS.
    pub fn launch_progress(&self) -> f32 {
        self.launching.as_ref().map_or(0.0, |launch| {
            ((self.time - launch.started) / LAUNCH_CEREMONY_SECONDS).clamp(0.0, 1.0) as f32
        })
    }

    /// Progress (`0.0..=1.0`) of an active hold-A dialog confirmation.
    pub fn dialog_hold_progress(&self) -> f32 {
        (self.dialog_hold.elapsed / USB_HOST_HOLD_SECONDS).clamp(0.0, 1.0)
    }

    /// Something moves on screen without input: an active launch ceremony, a
    /// dialog/PIN opening transition, a toast, a spinner while the device works,
    /// or the button test's live sticks. Static dialogs and the keyboard sleep
    /// at idle (the keyboard wakes at 2 Hz in `main.rs` for its blinking caret).
    pub fn animating(&self) -> bool {
        self.page() == Page::Welcome
            || self.launching.is_some()
            || self.dialog.as_ref().is_some_and(|d| self.time - d.opened < OVERLAY_ENTRANCE_SECONDS)
            || self.dialog_hold.elapsed > 0.0
            || self.cast_pin.as_ref().is_some_and(|p| p.submitting || self.time - p.opened < OVERLAY_ENTRANCE_SECONDS)
            || self.bt_passkey.as_ref().is_some_and(|_| true)
            || self.bt_guided.as_ref().is_some_and(|g| g.scanning || self.time - g.opened < OVERLAY_ENTRANCE_SECONDS)
            || self.bt_learn.as_ref().is_some_and(|l| self.time - l.opened < OVERLAY_ENTRANCE_SECONDS)
            || self.bt_voice != BtVoiceUi::Idle
            || !self.toasts.is_empty()
            || self.page() == Page::ButtonTest
            || self.page() == Page::UsbGamepad
            || (self.page() == Page::DisplayTest && self.display_test.show_hud)
            || (self.page() == Page::AudioTest && (self.audio_test.playing || self.audio_test.loading))
            || ((matches!(self.page(), Page::Services | Page::ServiceDetails)
                || (matches!(self.page(), Page::Home | Page::Library)
                    && self.redesign.home_view == HomeView::Services))
                && self.services.list.is_none())
            || (self.page() == Page::Roms
                && (self.roms.busy() || self.roms_celebrate_elapsed().is_some()))
            || self.roms.provisioning()
            || (matches!(self.page(), Page::Store | Page::StoreDetail | Page::StoreSearch) && self.store.loading())
            || (self.page() == Page::StoreDetail && self.store_asset_probe_checking())
            || (matches!(self.page(), Page::Home | Page::Library | Page::Services) && self.has_spinning_unpack())
            || (self.page() == Page::Settings && match self.focused_category() {
                Category::Network => self.source_work.is_some(),
                Category::Nets => self.lan.animating(),
                Category::Account => self.ai.busy() || self.store.signing_in.is_some(),
                Category::Ssh => self.remote.busy() && self.store.account.is_some(),
                Category::Display | Category::Sound => {
                    self.cast.scanning
                        || self.cast.busy
                        || self.cast.is_connecting()
                        || self.cast.status.phase == CastPhase::Reconnecting
                }
                Category::Printers => self.printers.busy() || self.printers.searching,
                Category::AssetsScan => self.asset_scan_running() || self.asset_scan_action.is_some(),
                Category::Downloads => self.store.busy() || self.store.checking,
                Category::Runtimes => matches!(self.store.runtime_catalog, storefront::Load::Loading)
                    || self.store.runtime_catalog_pending()
                    || self.store.busy()
                    || self.store.checking
                    || self.redesign.runtime_gc_work.is_some(),
                Category::Storage => self.tf2_pending.is_some(),
                Category::Services => self.services.list.is_none(),
                Category::System => self.updates.as_ref().is_some_and(|updates| updates.has_spinner() || self.waiting_for_site())
                    || self.inbox_staging_system().is_some(),
                _ => false,
            })
            || self.wifi.scanning
            || self.wifi.connecting.is_some()
            || self.wifi.saving_ip.is_some()
            || self.wifi.editor.as_ref().is_some_and(|e| e.loading())
            || self.wifi.switching.is_some()
            || self.bt.scanning
            || self.bt.busy.is_some()
            || self.ssh_switching.is_some()
            || self.usb_port_switching.is_some()
            || self.freq_saving()
            || self.remote.switching.is_some()
            || self.lan.busy
            || self.zone_switching.is_some()
            || self.profiles.busy()
            || self.parental_work.is_some()
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast { text: text.into(), age: 0.0 });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }

    /// Sets or clears the persistent manual compatibility test HUD banner.
    pub fn set_compat_hud(&mut self, hud: Option<CompatManualHud>) {
        if self.compat_hud != hud {
            self.compat_hud = hud;
            self.revision += 1;
        }
    }

    /// True when the manual compatibility test banner should be painted on screen.
    /// Hidden alongside `Page::DisplayTest`'s HUD when the user toggles `X`/`Y`.
    pub fn compat_hud_visible(&self) -> bool {
        self.compat_hud.is_some()
            && !(self.page() == Page::DisplayTest && !self.display_test.show_hud)
    }

    /// The sounds to play now as `(sfx, pan)` (`-1.0` left .. `1.0` right).
    pub fn take_sounds(&mut self) -> Vec<(Sfx, f32)> {
        std::mem::take(&mut self.sounds)
    }

    /// Procedural welcome cues queued since the last frame.
    pub fn take_welcome_cues(&mut self) -> Vec<WelcomeCue> {
        std::mem::take(&mut self.welcome_cues)
    }

    /// True once when language confirmation requests a brief haptic tap.
    pub fn take_welcome_rumble(&mut self) -> bool {
        std::mem::take(&mut self.welcome_rumble)
    }

    /// True once when the active Bluetooth audio speaker changes, so the main
    /// loop closes the sound player and lets the next tone open the new output.
    pub fn take_audio_reset(&mut self) -> bool {
        std::mem::take(&mut self.audio_reset)
    }

    /// How loud sounds play: the simulated volume, as nothing else applies
    /// it, or in full where the system's volume does.
    pub fn sound_gain(&self) -> f32 {
        match self.snapshot.as_ref() {
            Some(s) if s.simulated => *s.volume.as_ref().unwrap_or(&1.0),
            _ => 1.0,
        }
    }

    /// Queues an interface sound, when they are turned on.
    fn ui_sound(&mut self, sfx: Sfx) {
        self.ui_sound_at(sfx, 0.0);
    }

    pub(super) fn ui_sound_at(&mut self, sfx: Sfx, pan: f32) {
        if self.page() == Page::AudioTest {
            return;
        }
        if self.settings.ui_sounds && !self.sounds.iter().any(|&(s, _)| s != Sfx::Volume) {
            self.sounds.push((sfx, pan.clamp(-1.0, 1.0)));
        }
    }

    fn place(&self) -> Place {
        Place {
            depth: self.pages.len(),
            home: (self.home_row, self.home_button, self.home_tile),
            grid: (self.grid_tile, self.library_platform, self.library_tag, self.services_tag),
            tag_drawer: self.tag_drawer_open.then_some(self.tag_drawer_focus),
            settings: (self.focus.category, self.focus.item, self.focus.in_content),
            dialog: self.dialog.as_ref().map(|d| d.focus),
            keyboard: self.keyboard.as_ref().map(|k| (k.row, k.col, k.shift, k.symbols, k.text.chars().count())),
            composition: self.keyboard.as_ref().map(|k| (k.ime.mode(), k.ime.reading().len(), k.ime.selected())),
            cast_pin: self.cast_pin.as_ref().map(|p| (p.cursor, p.digits)),
            store: (
                self.store.tab,
                self.store.col(),
                self.store.detail.as_ref().map(|d| d.focus),
                self.store.detail.as_ref().and_then(|d| d.viewer.or(d.qr.map(|link| link + 1000))),
                self.store.search.as_ref().map_or(0, |s| s.focus),
            ),
            now_playing: self.now_playing_place(),
        }
    }

    /// The sound for the focus moving from `before` this frame: opening a
    /// page, menu or keyboard confirms; closing one goes back, or confirms
    /// when A chose something in it; any other move ticks.
    fn hear(&mut self, before: &Place, input: &Input) {
        let after = self.place();
        if after == *before {
            return;
        }
        let opened = after.depth > before.depth
            || (after.tag_drawer.is_some() && before.tag_drawer.is_none())
            || (after.dialog.is_some() && before.dialog.is_none())
            || (after.keyboard.is_some() && before.keyboard.is_none())
            || (after.cast_pin.is_some() && before.cast_pin.is_none());
        let closed = after.depth < before.depth
            || (after.tag_drawer.is_none() && before.tag_drawer.is_some())
            || (after.dialog.is_none() && before.dialog.is_some())
            || (after.keyboard.is_none() && before.keyboard.is_some())
            || (after.cast_pin.is_none() && before.cast_pin.is_some());
        let chose = input.pressed(Action::A)
            || input.pressed(Action::Start)
            || input.text.contains(&TextInput::Submit)
            || (before.tag_drawer.is_some() && input.pressed(Action::Y));
        let sfx = if opened || (closed && chose) {
            Sfx::Confirm
        } else if closed || input.pressed(Action::B) {
            Sfx::Back
        } else {
            Sfx::Move
        };
        self.ui_sound(sfx);
    }

    /// Reads the installed apps again synchronously when one was installed or removed,
    /// keeping focus on the same app. Used by tests; the runtime loop calls [`refresh_apps_async`].
    #[cfg(test)]
    pub fn refresh_apps(&mut self) {
        let stamp = self.library.stamp();
        let runtimes_stamp = self.library.runtimes_stamp();
        if stamp == self.apps_stamp && runtimes_stamp == self.runtimes_stamp {
            return;
        }
        self.apps_stamp = stamp;
        self.runtimes_stamp = runtimes_stamp;
        self.apps_gen += 1;
        let focused = self.home_at_focus();
        let grid_id = self.grid_package().map(|package| package.id().to_owned());
        self.store.refresh_origins();
        self.apps = self.library.scan();
        self.reload_grants();
        self.runtimes = self.library.scan_runtimes();
        self.refresh_asset_state();
        self.apps_revision += 1;
        self.revision += 1;
        self.converge_library_filters();
        self.refocus_home(focused.as_deref());
        if matches!(self.page(), Page::Library | Page::Services) {
            self.refocus_grid(grid_id.as_deref());
        }
    }

    /// Checks for installed/removed apps on the single resident watcher thread
    /// so `library.stamp()` and `library.scan()` never touch disk on the UI thread.
    pub fn refresh_apps_async(&mut self) {
        if self.apps_work {
            return;
        }
        self.apps_work = true;
        self.fs_watch.check_apps(self.apps_stamp, self.runtimes_stamp, self.apps_gen);
    }

    /// Forces an unconditional background rescan of installed apps, runtimes, and Store origins
    /// (bypassing directory mtime checks so coarse exFAT/FAT32 timestamp buckets never hide a
    /// freshly completed install, update, or removal, and superseding any older in-flight scan).
    pub fn force_apps_refresh(&mut self) {
        if self.apps_work {
            self.apps_refresh_queued = true;
            return;
        }
        self.apps_gen += 1;
        self.apps_stamp = None;
        self.runtimes_stamp = None;
        self.apps_work = true;
        self.fs_watch.force_check_apps(self.apps_gen);
    }

    fn apply_apps_refresh(&mut self, done: AppsRefresh) {
        if !done.forced {
            let apps_same = match (self.apps_stamp, done.stamp) {
                (Some(current), Some(incoming)) => incoming <= current,
                _ => false,
            };
            let rt_same = match (self.runtimes_stamp, done.runtimes_stamp) {
                (Some(current), Some(incoming)) => incoming <= current,
                _ => false,
            };
            if apps_same && rt_same {
                return;
            }
        }
        self.apps_stamp = done.stamp;
        self.runtimes_stamp = done.runtimes_stamp;
        let focused = self.home_at_focus();
        let home_grid_id = self.home_grid_focused_id();
        let settings_focused = (self.page() == Page::Settings).then(|| self.focused_item()).flatten();
        let home_list_id = self.in_home_list().then(|| self.home_list_focused_id()).flatten();
        let pending = match &self.pending_install_focus {
            Some(id) if done.apps.iter().any(|p| p.id() == id) || !self.apps_work => {
                self.pending_install_focus.take()
            }
            _ => None,
        };
        let grid_id = self.grid_package().map(|package| package.id().to_owned());
        self.store.origins = done.origins;
        self.apps = done.apps;
        self.reload_grants();
        self.runtimes = done.runtimes;
        self.refresh_asset_state();
        self.sync_dropped_gzl_unpacks();
        self.apps_revision += 1;
        self.revision += 1;
        self.converge_library_filters();
        self.refocus_home(pending.as_deref().or(focused.as_deref()));
        self.refocus_home_grid(pending.as_deref().or(home_grid_id.as_deref()));
        if self.in_home_list() {
            self.refocus_home_list(pending.as_deref().or(home_list_id.as_deref()));
        }
        if matches!(self.page(), Page::Library | Page::Services) {
            self.refocus_grid(grid_id.as_deref());
        }
        if self.page() == Page::Settings {
            self.refocus(settings_focused);
        }
    }

    fn apply_inbox_poll(&mut self, poll: InboxPoll) {
        self.inbox.work = None;
        // Never let a stale worker result revert a summary we already dismissed for the same plan.
        let plan_id = poll.state.results.as_ref().map(|r| r.plan.as_str());
        if plan_id != self.inbox.state.as_ref().and_then(|s| s.results.as_ref()).map(|r| r.plan.as_str()) {
            self.inbox.summary_since = None;
        }
        let seen = match (&self.inbox.seen, poll.seen) {
            (Some(existing), None) if plan_id == Some(existing.as_str()) => Some(existing.clone()),
            (_, fresh) => fresh,
        };
        if self.inbox.state.as_ref() != Some(&poll.state) || self.inbox.seen != seen {
            let focused = matches!(self.focused_category(), Category::Store | Category::System)
                .then(|| self.focused_item())
                .flatten();
            let home_focused = self.home_at_focus();
            let home_grid_id = self.home_grid_focused_id();
            let focused_unpacking = (self.page() == Page::Home).then(|| {
                if self.home_on_shelf() {
                    self.home_shelf_items().get(self.home_tile).and_then(|item| match item {
                        HomeItem::Unpacking(p, _) => Some(p.id.clone()),
                        _ => None,
                    })
                } else {
                    self.home_grid_focused_item().and_then(|item| match item {
                        HomeItem::Unpacking(p, _) => Some(p.id.clone()),
                        _ => None,
                    })
                }
            }).flatten();
            let structural_change = self.inbox.state.as_ref().is_none_or(|prev| {
                prev.pending != poll.state.pending
                    || prev.results != poll.state.results
                    || prev.applying != poll.state.applying
                    || prev.this_boot != poll.state.this_boot
                    || prev.names != poll.state.names
                    || prev.live.as_ref().map(|l| (l.done, l.pending.len()))
                        != poll.state.live.as_ref().map(|l| (l.done, l.pending.len()))
            });
            if let Some(id) = focused_unpacking {
                let still_pending = poll
                    .state
                    .applying
                    && poll
                        .state
                        .live
                        .as_ref()
                        .is_some_and(|l| l.pending.iter().any(|p| p.id == id));
                if !still_pending {
                    self.pending_install_focus = Some(id);
                }
            }
            self.inbox.state = Some(poll.state);
            self.inbox.seen = seen;
            if structural_change {
                self.adopt_inbox_changes();
            }
            self.refocus_home(home_focused.as_deref());
            self.refocus_home_grid(home_grid_id.as_deref());
            self.revision += 1;
            self.refocus(focused);
        }
    }

    fn update_tf2_mounts(&mut self, mounted: &gizlet_launcher::local_assets::MountedVolumes) {
        let inserted = mounted.volumes.iter().any(|v| {
            v.mount_root.starts_with("/media") && mounted.usb_mount(&v.mount_root).is_none()
                && !self.mounted_volumes.volumes.contains(v)
        });
        // A reinsert can precede the next capacity snapshot, even on Home.
        if inserted {
            if let Some(snap) = &mut self.snapshot {
                if snap.tf2.as_ref().is_some_and(|card| card.target.safe_to_remove()) {
                    snap.tf2 = None;
                }
            }
            self.clear_tf2_safe_toast();
        }
        if inserted || (self.shared_open && self.tf2_pending.is_none()) {
            self.system.send(Request::Refresh);
        }
    }

    fn clear_tf2_safe_toast(&mut self) {
        let safe = self.t(T::Tf2Safe);
        self.toasts.retain(|t| t.text != safe);
    }

    fn poll_fs_watch(&mut self) {
        for event in self.fs_watch.poll() {
            match event {
                FsEvent::AppsChecked { gen, refresh } => {
                    if gen != 0 {
                        if gen < self.apps_gen {
                            continue;
                        }
                        self.apps_work = false;
                    }
                    if let Some(refresh) = refresh {
                        self.apply_apps_refresh(refresh);
                    }
                    if !self.apps_work && std::mem::take(&mut self.apps_refresh_queued) {
                        self.force_apps_refresh();
                    }
                }
                FsEvent::InboxChecked(poll) => {
                    self.apply_inbox_poll(poll);
                }
                FsEvent::MountsChanged => {
                    // Refresh volume UUID/mount state from `/proc/self/mountinfo` ONLY — ZERO disk scan.
                    self.update_storage_mounts(gizlet_launcher::local_assets::MountedVolumes::detect());
                    self.maybe_prompt_new_card();
                }
                FsEvent::AssetsChanged => {
                    self.refresh_asset_state();
                    self.apps_revision += 1;
                    self.revision += 1;
                }
            }
        }
    }

    pub fn installed_services(&self) -> &[Service] {
        match &self.services.list {
            Some(Ok(list)) => list,
            _ => &[],
        }
    }

    pub fn installed_package(&self, id: &str) -> Option<&apps::App> {
        self.apps.iter().find(|package| package.id() == id).or_else(|| {
            self.installed_services().iter().map(|service| &service.package).find(|package| package.id() == id)
        })
    }

    /// All installed apps on Home (games & apps merged, excluding services & runtimes),
    /// ordered by most recent activity (`max(last_played, installed)` DESC -> `last_played` DESC -> `installed` DESC -> `id` ASC).
    pub fn home_packages(&self) -> &[apps::App] {
        &self.apps
    }

    /// True when Home appends the 9th-slot "View All" card (total installed apps > 8).
    pub fn home_has_view_all(&self) -> bool {
        self.apps.len() > HOME_RECENT_LIMIT
    }

    /// Number of slots on Home's 3D carousel (`0..=8` apps directly, or `8 + 1 = 9` when `> 8`).
    pub fn home_slot_count(&self) -> usize {
        if self.home_has_view_all() {
            HOME_RECENT_LIMIT + 1
        } else {
            self.apps.len()
        }
    }

    /// True when the currently focused Home carousel slot is the 9th-slot "View All" card.
    pub fn home_is_view_all(&self) -> bool {
        self.home_has_view_all() && self.home_tile == HOME_RECENT_LIMIT
    }

    /// The package in Home carousel `slot`, or `None` for the "View All" slot / out of range.
    pub fn home_package_at(&self, slot: usize) -> Option<&apps::App> {
        if self.home_has_view_all() && slot >= HOME_RECENT_LIMIT {
            None
        } else {
            self.apps.get(slot)
        }
    }

    /// Active top-bar download indicator `(percent, count)` when Store packages/runtimes or
    /// a system OTA update are actively downloading or installing.
    pub fn active_download_badge(&self) -> Option<(Option<u64>, usize)> {
        let store_count = if self.kids { 0 } else { self.store.active_download_count() };
        let ota_dl = self.updates.as_ref().is_some_and(Updates::downloading);
        let total = store_count + usize::from(ota_dl);
        if total == 0 {
            return None;
        }
        let pct = if store_count > 0 {
            self.store.active_download_percent()
        } else {
            self.updates.as_ref().and_then(Updates::download_percent)
        };
        Some((pct, total))
    }

    /// Active top-bar unpack indicator `(percent, count)` when dropped `.gzl` files or
    /// `gizlet-inbox.service` are actively unpacking or queued.
    pub fn active_unpack_badge(&self) -> Option<(Option<u64>, usize)> {
        if self.kids {
            return None;
        }
        let store_count = self.store.active_unpack_count();
        let inbox_state = self.inbox.state.as_ref().filter(|s| s.applying);
        let inbox_count = inbox_state.map_or(0, |s| {
            if let Some(live) = &s.live {
                live.total.saturating_sub(live.done).max(usize::from(!live.pending.is_empty())).max(1)
            } else if let Some((done, total)) = s.progress() {
                total.saturating_sub(done).max(1)
            } else {
                1
            }
        });
        let total = store_count + inbox_count;
        if total == 0 {
            return None;
        }
        let inbox_pct = inbox_state.and_then(|s| s.live.as_ref()).and_then(|live| {
            (live.bytes_total > 0).then(|| crate::storefront::JobStatus::percent(live.bytes_done, live.bytes_total))
        });
        let pct = self.store.active_unpack_percent().or(inbox_pct);
        Some((pct, total))
    }

    /// Enqueues background unpacking for any newly detected dropped `.gzl` files in `/media/tf1/apps/`.
    fn sync_dropped_gzl_unpacks(&mut self) {
        let pending_ids: std::collections::HashSet<&str> = self
            .apps
            .iter()
            .filter(|a| a.is_pending_gzl())
            .map(apps::App::id)
            .collect();
        self.dropped_gzl_attempted.retain(|id, _| pending_ids.contains(id.as_str()));
        self.dropped_gzl_attempt_epoch.retain(|id, _| pending_ids.contains(id.as_str()));
        self.dropped_gzl_missing_runtime.retain(|id, _| pending_ids.contains(id.as_str()));

        let lc = self.lang_code();
        let to_queue: Vec<(String, String, (std::time::SystemTime, u64))> = self
            .apps
            .iter()
            .filter_map(|pkg| {
                let gzl = pkg.pending_gzl.as_ref()?;
                if self.store.job_for_id(pkg.id()).is_some() {
                    return None;
                }
                let stamp = pkg.pending_gzl_stamp.or_else(|| {
                    let meta = std::fs::symlink_metadata(gzl).ok()?;
                    Some((meta.modified().ok()?, meta.len()))
                })?;
                if self.dropped_gzl_attempted.get(pkg.id()) == Some(&stamp) {
                    return None;
                }
                Some((pkg.id().to_owned(), pkg.manifest.name_for(lc).to_owned(), stamp))
            })
            .collect();
        for (id, name, stamp) in to_queue {
            self.dropped_gzl_attempted.insert(id.clone(), stamp);
            self.dropped_gzl_attempt_epoch.insert(id.clone(), self.online_epoch);
            let _ = self.store.unpack_dropped_gzl(&id, &name);
        }
    }

    fn handle_unpack_missing_runtime(&mut self, id: String, name: String, runtimes: Vec<String>) {
        let attempted_epoch = self.dropped_gzl_attempt_epoch.remove(&id);
        if self.was_online && attempted_epoch.is_some_and(|e| e < self.online_epoch) {
            // Connectivity came up while the offline unpack attempt was still failing:
            // re-enqueue once at the new `online_epoch` instead of stranding it paused.
            self.dropped_gzl_attempted.remove(&id);
            self.dropped_gzl_missing_runtime.remove(&id);
            self.sync_dropped_gzl_unpacks();
            return;
        }
        let l = self.lang();
        let rt_list = runtimes.join(", ");
        self.dropped_gzl_missing_runtime.insert(id, runtimes);
        self.toast(T::DroppedGzlMissingRuntimeBody.fmt(l, &[&name, &rt_list]));
    }

    fn home_at_focus(&self) -> Option<String> {
        self.home_shelf_items()
            .get(self.home_tile)
            .map(|item| item.id().to_owned())
    }

    pub(crate) fn refocus_home(&mut self, id: Option<&str>) {
        let slots = self.home_shelf_len();
        if slots == 0 {
            self.home_tile = 0;
            self.home_row = HomeRow::Buttons;
            return;
        }
        let items = self.home_shelf_items();
        self.home_tile = id
            .and_then(|id| items.iter().position(|item| item.id() == id))
            .unwrap_or_else(|| self.home_tile.min(slots - 1));
    }

    /// The Store updates the installed gizlet `id` from development releases.
    pub fn follows_dev(&self, id: &str) -> bool {
        self.store.channel_of(id) == Some(gizlet_launcher::store::Channel::Dev)
    }

    /// The lowest version that runs without root, when the installed `package` is below it and
    /// needs an update; none in kids mode, which has no Store.
    pub fn needs_update(&self, package: &apps::App) -> Option<&str> {
        if self.kids {
            return None;
        }
        if self.services.simulated && package.id() == SIMULATED_OLD_SERVICE.0 {
            return Some(SIMULATED_OLD_SERVICE.1);
        }
        self.store.below_minimum(package.id(), &package.manifest.version)
    }

    /// [`App::needs_update`] by ID, for a Store card: the installed app or service with that ID.
    pub fn needs_update_id(&self, id: &str) -> bool {
        let services = self.installed_services().iter().map(|service| &service.package);
        self.apps.iter().chain(services).find(|package| package.id() == id).is_some_and(|package| self.needs_update(package).is_some())
    }

    /// The installed apps, then services, that need an update to run without root.
    pub fn needing_update(&self) -> Vec<&apps::App> {
        let services = self.installed_services().iter().map(|service| &service.package);
        self.apps.iter().chain(services).filter(|package| self.needs_update(package).is_some()).collect()
    }

    /// Home's banner shows: gizlets need an update, and it was not shown earlier this boot or
    /// put away since. The banner of the changes from a computer, which shows for a short while,
    /// goes first.
    pub fn needs_update_banner(&self) -> bool {
        !self.kids
            && !self.needs_update.shown_before
            && !self.needs_update.dismissed
            && self.inbox_banner().is_none()
            && !self.needing_update().is_empty()
    }

    /// What Home's banner says: how many need an update, and which.
    pub fn needs_update_text(&self) -> String {
        let needing = self.needing_update();
        let lang = self.lang_code();
        let names: Vec<&str> = needing.iter().map(|package| package.manifest.name_for(lang)).collect();
        match names.as_slice() {
            [one] => T::NeedsUpdateOne.fmt(self.lang(), &[one]),
            _ => {
                let separator = if self.lang() == Language::ZhCn { "、" } else { ", " };
                T::NeedsUpdateMany.fmt(self.lang(), &[&names.len().to_string(), &names.join(separator)])
            }
        }
    }

    /// The row Home's focus goes to off the banner.
    fn home_row_below_banner(&self) -> HomeRow {
        if self.home_slot_count() == 0 { HomeRow::Buttons } else { HomeRow::Tiles }
    }

    /// Check for updates once per boot, as soon as the handheld is online.
    fn update_needs_update(&mut self) {
        if self.home_row == HomeRow::Banner
            && (!self.home_on_shelf() || (self.inbox_banner().is_none() && !self.needs_update_banner()))
        {
            self.home_row = self.home_row_below_banner();
        }
        if self.store.checked {
            if !self.needs_update.checked {
                self.needs_update.checked = true;
                self.needs_update.mark(UPDATES_CHECKED);
            }
            self.needs_update.metadata_backfilled = true;
        } else {
            self.needs_update.metadata_backfilled = false;
        }
        if self.needs_update.queue_when_checked && !self.store.checking {
            self.needs_update.queue_when_checked = false;
            if self.store.checked {
                self.queue_needing_update();
            } else {
                self.toast(self.t(T::StoreOffline));
            }
        }
        if cfg!(feature = "gizlet-os") && self.should_auto_check_updates(60.0) {
            self.needs_update.tried = Some(self.time);
            self.store.check_updates();
        }
    }

    /// True when any installed Store package in `origins.json` still lacks `tags` (apps & services)
    /// or `platform` (apps), e.g. right after upgrading from a Launcher before `v0.12.0`.
    fn needs_origin_metadata_backfill(&self) -> bool {
        self.apps.iter().any(|pkg| {
            pkg.manifest.kind() == apps::Kind::App
                && self.store.origins.get(pkg.id()).is_some_and(|o| o.tags.is_none() || o.platform.is_none())
        }) || self.installed_services().iter().any(|svc| {
            self.store.origins.get(svc.id()).is_some_and(|o| o.tags.is_none())
        })
    }

    fn should_auto_check_updates(&self, min_interval: f64) -> bool {
        let online = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.has_network() && !snapshot.simulated);
        let due = self.needs_update.tried.is_none_or(|tried| self.time - tried >= min_interval);
        let want_check = !self.needs_update.checked
            || (!self.needs_update.metadata_backfilled && self.needs_origin_metadata_backfill());
        !self.kids && want_check && !self.store.checking && online && due
    }

    /// Triggers a background `/v1/updates` backfill when installed Store origins still lack `tags`
    /// or `platform`, ignoring the per-boot `updates-checked` marker left by older Launchers.
    fn maybe_backfill_origin_metadata(&mut self, min_interval: f64) {
        let online = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.has_network() && !snapshot.simulated);
        let due = self.needs_update.tried.is_none_or(|tried| self.time - tried >= min_interval);
        if cfg!(feature = "gizlet-os")
            && !self.kids
            && !self.needs_update.metadata_backfilled
            && self.needs_origin_metadata_backfill()
            && !self.store.checking
            && online
            && due
        {
            self.needs_update.tried = Some(self.time);
            self.store.check_updates();
        }
    }

    /// Home's Update All: queues the updates of every gizlet that needs one, once the update
    /// check knows them, and puts the banner away.
    fn update_needing(&mut self) {
        self.needs_update.dismissed = true;
        self.home_row = self.home_row_below_banner();
        self.ui_sound(Sfx::Confirm);
        if self.store.checked {
            self.queue_needing_update();
        } else {
            self.needs_update.queue_when_checked = true;
            if !self.store.checking {
                self.store.check_updates();
            }
            self.toast(self.t(T::OtaChecking));
        }
    }

    fn queue_needing_update(&mut self) {
        let needing: Vec<(String, String)> = self.needing_update().iter()
            .map(|package| (package.id().to_owned(), package.manifest.name_for(self.lang_code()).to_owned()))
            .collect();
        let ids: Vec<&str> = needing.iter().map(|(id, _)| id.as_str()).collect();
        let (queued, without) = self.store.upgrade_ids(&ids, self.lang_code());
        match queued {
            Ok(1) => self.toast(self.t(T::StoreUpdateQueued)),
            Ok(queued) if queued > 1 => self.toast(T::StoreUpdatesQueued.fmt(self.lang(), &[&queued.to_string()])),
            Ok(_) => {}
            Err(error) => self.toast(store_error(self.lang(), &error)),
        }
        if !without.is_empty() {
            let separator = if self.lang() == Language::ZhCn { "、" } else { ", " };
            let names: Vec<&str> = needing.iter().filter(|(id, _)| without.contains(id)).map(|(_, name)| name.as_str()).collect();
            self.toast(T::NeedsUpdateNoneYet.fmt(self.lang(), &[&names.join(separator)]));
        }
    }

    /// Asks about the installs apps left for the Launcher where there was no overlay to ask on,
    /// one dialog at a time; in kids mode, which installs nothing, they are refused.
    fn update_confirm(&mut self) {
        if self.time - self.confirm.read < CONFIRM_REFRESH {
            return;
        }
        self.confirm.read = self.time;
        let pending = confirm::pending(&self.confirm.dir);
        self.confirm.asked.retain(|path| pending.iter().any(|p| &p.path == path));
        if self.kids {
            for request in &pending {
                let _ = confirm::forget(&request.path);
            }
            return;
        }
        if self.dialog.is_some() || self.keyboard.is_some() || self.launching.is_some() {
            return;
        }
        // An app that answered wrongly this boot is not asked for.
        for request in pending.iter().filter(|p| confirm::locked_out(&self.confirm.dir, &p.request.requester_id)) {
            let _ = confirm::forget(&request.path);
        }
        let Some(next) = pending
            .into_iter()
            .find(|p| !self.confirm.asked.contains(&p.path) && !confirm::locked_out(&self.confirm.dir, &p.request.requester_id))
        else {
            return;
        };
        // Drawn for this request alone: an app can inject presses but cannot see the screen.
        let sequence = match confirm::Sequence::draw() {
            Ok(sequence) => sequence,
            Err(error) => {
                eprintln!("Gizlet launcher: no random sequence to confirm an install: {error}");
                return;
            }
        };
        self.confirm.asked.insert(next.path.clone());
        let r = &next.request;
        let version = if r.version.starts_with('v') { r.version.clone() } else { format!("v{}", r.version) };
        let size = human_size(r.size_bytes);
        let title = format!(
            "{} {}",
            T::ConfirmInstallTitle.fmt(self.lang(), &[&r.requester_name, &r.target_name, &version, &size]),
            T::ConfirmInstallPrompt.fmt(self.lang(), &[&sequence.arrows()])
        );
        self.confirm.challenge = Some(Challenge {
            path: next.path.clone(),
            requester_id: r.requester_id.clone(),
            requester_name: r.requester_name.clone(),
            sequence,
            held: Vec::new(),
        });
        let buttons = vec![
            (self.t(T::StoreInstall).into(), DialogAction::ConfirmInstall(next.path.clone())),
            (self.t(T::Cancel).into(), DialogAction::ConfirmDecline(next.path)),
        ];
        // The sequence, then A, installs and B cancels, as on the bar above an app.
        self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
        self.ui_sound(Sfx::Confirm);
    }

    /// Reads the presses for an app's install request while its dialog shows; true when it does.
    /// Only its sequence, then A, installs; B or Home cancels; anything else declines and keeps
    /// the app from asking again until the next boot (see [`confirm::Sequence`]).
    fn confirm_input(&mut self, input: &Input) -> bool {
        let Some(challenge) = self.confirm.challenge.as_mut() else { return false };
        let showing = matches!(self.dialog.as_ref().and_then(|d| d.buttons.first()), Some((_, DialogAction::ConfirmInstall(path))) if *path == challenge.path);
        if !showing {
            self.confirm.challenge = None;
            return false;
        }
        let mut step = confirm::Step::Next;
        for &action in &input.pressed {
            let key = match action {
                // A held direction repeats; only going down counts.
                Action::Up | Action::Down | Action::Left | Action::Right if challenge.held.contains(&action) => continue,
                Action::Up => confirm::Key::Dir(confirm::Direction::Up),
                Action::Down => confirm::Key::Dir(confirm::Direction::Down),
                Action::Left => confirm::Key::Dir(confirm::Direction::Left),
                Action::Right => confirm::Key::Dir(confirm::Direction::Right),
                Action::A => confirm::Key::A,
                Action::B => confirm::Key::B,
                Action::Home => confirm::Key::Home,
                Action::VolumeUp | Action::VolumeDown => continue,
                _ => confirm::Key::Other,
            };
            step = challenge.sequence.press(key);
            if step != confirm::Step::Next {
                break;
            }
        }
        challenge.held = input.held.clone();
        if step == confirm::Step::Next {
            return true;
        }
        let challenge = self.confirm.challenge.take().expect("the challenge shown");
        self.dialog = None;
        match step {
            confirm::Step::Accepted => self.dialog_action(DialogAction::ConfirmInstall(challenge.path)),
            confirm::Step::Wrong => {
                if let Err(error) = confirm::lock_out(&self.confirm.dir, &challenge.requester_id) {
                    eprintln!("Gizlet launcher: cannot keep {} from asking again: {error}", challenge.requester_id);
                }
                self.forget_request(&challenge.path);
                self.toast(T::ConfirmInstallWrong.fmt(self.lang(), &[&challenge.requester_name]));
            }
            _ => self.dialog_action(DialogAction::ConfirmDecline(challenge.path)),
        }
        true
    }

    /// An answered request goes.
    fn forget_request(&mut self, path: &std::path::Path) {
        if let Err(error) = confirm::forget(path) {
            eprintln!("Gizlet launcher: cannot delete {}: {error}", path.display());
        }
        self.confirm.asked.remove(path);
    }

    /// Starts the selected app. On Gizlet OS the launcher quits and
    /// its start script runs the app, then the launcher again; on a computer
    /// the app opens beside it.
    fn launch(&mut self, id: &str) {
        let Some(app) = self.apps.iter().find(|app| app.id() == id).cloned() else { return };
        let name = app.manifest.name_for(self.lang_code()).to_string();
        if self.inbox_unpack_status(id).is_some() || self.store.unpack_job_for(id).is_some() {
            self.toast(T::HomeUnpackingWaitToast.fmt(self.lang(), &[&name]));
            return;
        }
        if self.store.job_for_id(id).is_some() {
            self.toast(self.t(T::StoreWait));
            return;
        }
        if app.is_pending_gzl() {
            let l = self.lang();
            if self.store.unpack_job_for(id).is_some() {
                self.toast(T::HomeUnpackingWaitToast.fmt(l, &[&name]));
                return;
            }
            let online = self.snapshot.as_ref().is_some_and(|s| s.has_network());
            if let Some(runtimes) = self.dropped_gzl_missing_runtime.get(id).cloned() {
                if !online {
                    let rt_list = runtimes.join(", ");
                    let msg = format!(
                        "{}\n{}",
                        T::DroppedGzlMissingRuntimeTitle.get(l),
                        T::DroppedGzlMissingRuntimeBody.fmt(l, &[&name, &rt_list])
                    );
                    self.dialog = Some(Dialog {
                        title: msg,
                        buttons: vec![(T::Ok.get(l).into(), DialogAction::Close)],
                        focus: 0,
                        opened: self.time,
                    });
                    return;
                }
            }
            self.dropped_gzl_attempted.remove(id);
            self.dropped_gzl_missing_runtime.remove(id);
            self.sync_dropped_gzl_unpacks();
            self.toast(T::HomeUnpackingWaitToast.fmt(l, &[&name]));
            return;
        }
        if let Err(err) = gizlet_launcher::local_assets::check_launch_readiness(
            &self.library,
            &app,
            &self.mounted_volumes,
        ) {
            let l = self.lang();
            let (title, buttons) = match err {
                gizlet_launcher::local_assets::LaunchAssetError::VolumeOffline { slot, volume_label, .. } => {
                    let slot_title = app
                        .manifest
                        .assets
                        .iter()
                        .find(|a| a.name == slot)
                        .map(|a| a.title_for(self.lang_code()))
                        .unwrap_or(&slot);
                    let msg = format!(
                        "{}\n{}",
                        T::LaunchAssetOfflineTitle.get(l),
                        T::LaunchAssetOfflineBody.fmt(l, &[slot_title, &volume_label])
                    );
                    (
                        msg,
                        vec![
                            (T::LaunchOpenDetails.get(l).into(), DialogAction::AssetOpenDetails(id.to_string())),
                            (T::LaunchScanNow.get(l).into(), DialogAction::AssetScanNow),
                            (T::Cancel.get(l).into(), DialogAction::Close),
                        ],
                    )
                }
                gizlet_launcher::local_assets::LaunchAssetError::MissingRequired { slot, .. } => {
                    let slot_title = app
                        .manifest
                        .assets
                        .iter()
                        .find(|a| a.name == slot)
                        .map(|a| a.title_for(self.lang_code()))
                        .unwrap_or(&slot);
                    let msg = format!(
                        "{}\n{}",
                        T::LaunchAssetMissingTitle.get(l),
                        T::LaunchAssetMissingBody.fmt(l, &[slot_title])
                    );
                    (
                        msg,
                        vec![
                            (T::LaunchOpenDetails.get(l).into(), DialogAction::AssetOpenDetails(id.to_string())),
                            (T::LaunchScanNow.get(l).into(), DialogAction::AssetScanNow),
                            (T::Cancel.get(l).into(), DialogAction::Close),
                        ],
                    )
                }
                gizlet_launcher::local_assets::LaunchAssetError::PrepareFailed(msg) => {
                    self.toast(T::Failed.fmt(l, &[&msg]));
                    return;
                }
            };
            self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
            return;
        }
        self.hand_screen(id, &name);
    }

    /// Hands the screen to a service's settings program, as to an app: `gizlet run ID` runs it.
    fn open_service_settings(&mut self, id: &str) {
        let Some(service) = self.installed_services().iter().find(|s| s.id() == id) else { return };
        let name = service.package.manifest.name_for(self.lang_code()).to_string();
        if self.services.simulated {
            self.toast(T::Failed.fmt(self.lang(), &["simulated services have no settings program"]));
            return;
        }
        self.hand_screen(id, &name);
    }

    /// Runs `id` with `gizlet run` in place of the launcher, or beside it on
    /// a computer, and says so with its `name`.
    fn hand_screen(&mut self, id: &str, name: &str) {
        if self.freq_saving() {
            self.toast(self.t(T::FreqWait));
            return;
        }
        if self.profiles.current.as_deref().is_some_and(|profile| !self.parental.allowed(profile, id)) {
            self.toast(T::KidsNotAllowed.fmt(self.lang(), &[name]));
            return;
        }
        let ceremony = cfg!(feature = "gizlet-os") && !self.scripted;
        if ceremony && self.launching.is_some() {
            return;
        }
        // `gizlet run` ends the app in the background before a heavy app starts.
        if self.apps.iter().any(|app| app.id() == id && app.manifest.heavy()) {
            self.heavy_launch(id);
        }
        if ceremony {
            self.launching = Some(LaunchCeremony { id: id.to_owned(), started: self.time });
            self.ui_sound(Sfx::Confirm);
            self.toast(T::Starting.fmt(self.lang(), &[name]));
            return;
        }
        #[cfg(test)]
        {
            self.launching = Some(LaunchCeremony { id: id.to_owned(), started: self.time });
            self.toast(T::Starting.fmt(self.lang(), &[name]));
            return;
        }
        #[cfg(not(test))]
        {
            let result = if cfg!(feature = "gizlet-os") {
                apps::request_launch(id).map(|()| self.leave = true)
            } else {
                // The desktop executable's run command supervises the app. A
                // thread waits for that process so it leaves no zombie and pauses
                // launcher BGM while the desktop app runs.
                let children = Arc::clone(&self.desktop_children);
                std::env::current_exe().and_then(|exe| {
                    let mut cmd = std::process::Command::new(exe);
                    cmd.args(["run", id]);
                    gizlet_launcher::process::isolate_fds(&mut cmd);
                    cmd.spawn()
                }).map(|mut child| {
                    children.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    std::thread::spawn(move || {
                        let _ = child.wait();
                        children.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    });
                })
            };
            match result {
                Ok(()) => self.toast(T::Starting.fmt(self.lang(), &[name])),
                Err(e) => self.toast(T::Failed.fmt(self.lang(), &[&e.to_string()])),
            }
        }
    }

    pub fn desktop_child_running(&self) -> bool {
        self.desktop_children.load(std::sync::atomic::Ordering::Relaxed) > 0
    }

    /// The language as apps get it in `GIZLET_LANG`.
    pub fn lang_code(&self) -> &'static str {
        self.lang().app_code()
    }

    /// Synchronizes the resolved A/B swap state for hints and `gizlet-bt-remote`.
    pub fn sync_resolved_swap_ab(&mut self, resolved: bool) {
        if self.swap_ab_hints != resolved {
            self.swap_ab_hints = resolved;
            self.bt_remote_ipc.send(DaemonCommand::SetSwapAb { swap_ab: resolved });
        }
    }

    fn save(&mut self) {
        self.bg_writer.write_atomic(self.settings_path.clone(), self.settings.render().into_bytes());
    }

    /// Drains any pending brightness/volume commands in `system-fast`, pending
    /// frequency mode writes on `system-slow`, and all queued `BgWriter` writes
    /// to disk. Required before exit, app handoff, or reboot/power-off.
    pub fn flush_writes(&self) {
        self.system.flush_fast(std::time::Duration::from_secs(2));
        self.system.flush_freq(std::time::Duration::from_secs(5));
        self.bg_writer.flush();
    }

    #[cfg(test)]
    pub fn flush_saves(&self) {
        self.flush_writes();
    }

    #[cfg(test)]
    pub fn saving_parental(&self) -> bool {
        self.parental_work.is_some()
    }

    pub fn focused_category(&self) -> Category {
        let categories = self.categories();
        categories[self.focus.category.min(categories.len() - 1)]
    }

    /// Whether Settings currently has focus in the selected category's right pane.
    pub fn settings_in_content(&self) -> bool {
        self.focus.in_content
    }

    /// The selected Settings row, exposed to the on-device compatibility runner.
    pub fn focused_item_id(&self) -> Option<ItemId> {
        if self.page() != Page::Settings || !self.focus.in_content {
            return None;
        }
        self.settings_items(self.focused_category())
            .get(self.focus.item)
            .map(|item| item.id.clone())
    }

    /// Whether a reversible Settings control exists on this hardware.
    pub fn settings_has_item(&self, category: Category, id: ItemId) -> bool {
        self.settings_items(category).iter().any(|item| item.id == id)
    }

    /// Returns `Action::Down` or `Action::Up` to move Settings content focus
    /// toward `target` (Settings content does not wrap at edges), or `None`
    /// when already focused on `target` or when `target` is absent.
    pub fn settings_item_step_direction(&self, target: ItemId) -> Option<Action> {
        if self.page() != Page::Settings || !self.focus.in_content {
            return None;
        }
        let items = self.settings_items(self.focused_category());
        let wanted = items.iter().position(|item| item.id == target)?;
        let current = self.focus.item.min(items.len().saturating_sub(1));
        match current.cmp(&wanted) {
            std::cmp::Ordering::Less => Some(Action::Down),
            std::cmp::Ordering::Greater => Some(Action::Up),
            std::cmp::Ordering::Equal => None,
        }
    }

    /// Title of any active modal dialog blocking Launcher page navigation.
    pub fn compatibility_blocking_dialog_title(&self) -> Option<&str> {
        self.dialog.as_ref().map(|d| d.title.as_str())
    }

    /// True when the device sign-in's full-screen QR code overlay is open in Settings.
    pub fn sign_in_qr_open(&self) -> bool {
        self.page() == Page::Settings
            && self.store.signing_in.as_ref().is_some_and(|s| s.qr && s.code.is_some())
    }

    /// True when any modal overlay (dialog, on-screen keyboard, QR, Bluetooth
    /// prompt, Cast PIN, or diagnostics report viewer) intercepts page navigation.
    pub fn compatibility_has_blocking_overlay(&self) -> bool {
        self.dialog.is_some()
            || self.keyboard.is_some()
            || self.remote.qr
            || self.sign_in_qr_open()
            || self.cast_pin.is_some()
            || self.bt_learn.is_some()
            || self.bt_passkey.is_some()
            || self.bt_guided.is_some()
            || self.diagnostics.report_viewer_open
    }

    /// Dismisses any active modal dialog during error recovery or timeout cleanup.
    pub fn dismiss_compatibility_dialog(&mut self) {
        if self.dialog.is_some() {
            self.dialog = None;
            self.dialog_hold = DialogHold::default();
            self.revision += 1;
        }
    }

    /// Restores the compatibility runner's reversible Settings values through
    /// the same system-backed setter as the Settings page.
    pub fn restore_compatibility_settings(&mut self, brightness: Option<f32>, volume: Option<f32>) {
        let Some(snapshot) = self.snapshot.as_mut() else { return };
        if let Some(value) = brightness {
            let value = value.clamp(0.0, 1.0);
            snapshot.brightness = Ok(value);
            self.brightness_sent += 1;
            self.system.send(Request::SetBrightness(value));
        }
        if let Some(value) = volume {
            let value = value.clamp(0.0, 1.0);
            snapshot.volume = Ok(value);
            self.volume_sent += 1;
            self.system.send(Request::SetVolume(value));
        }
    }

    /// Triggers a system sleep request during manual hardware testing if supported.
    pub fn request_compatibility_sleep(&mut self) -> bool {
        let supported = self
            .snapshot
            .as_ref()
            .is_some_and(|s| s.power.contains(&PowerAction::Sleep));
        if !supported {
            return false;
        }
        self.system.send(Request::Power(PowerAction::Sleep));
        true
    }

    /// Takes the most recent Store job error observed by the Launcher, if any.
    pub fn take_store_last_error(&mut self) -> Option<String> {
        self.store_last_error.take()
    }

    /// Clears any stale Store job error before submitting a new install.
    pub fn clear_store_last_error(&mut self) {
        self.store_last_error = None;
    }

    #[cfg(test)]
    pub(crate) fn use_test_system(&mut self) -> mpsc::Receiver<Request> {
        let (system, rx) = System::for_test();
        self.system = system;
        rx
    }

    /// The selected diagnostic row, exposed to the compatibility runner.
    pub fn diagnostics_focus_row(&self) -> Option<DiagnosticsRow> {
        self.diagnostics.rows().get(self.diagnostics.focus).cloned()
    }

    /// The selected Settings row's current value.
    pub fn focused_item_value(&self) -> Option<ItemValue> {
        if self.page() != Page::Settings || !self.focus.in_content {
            return None;
        }
        self.settings_items(self.focused_category())
            .get(self.focus.item)
            .map(|item| item.value.clone())
    }

    /// Advances by `dt` seconds with this frame's input. Returns false to quit.
    pub fn update(&mut self, input: &Input, dt: f32) -> bool {
        self.time += dt as f64;
        if let Some(launch) = &self.launching {
            if self.time - launch.started >= LAUNCH_CEREMONY_SECONDS {
                let launch = self.launching.take().unwrap();
                match apps::request_launch(&launch.id) {
                    Ok(()) => {
                        self.leave = true;
                        return false;
                    }
                    Err(e) => self.toast(T::Failed.fmt(self.lang(), &[&e.to_string()])),
                }
            }
        }
        for t in &mut self.toasts {
            t.age += dt;
        }
        self.toasts.retain(|t| t.age < TOAST_SECONDS);
        for err in self.bg_writer.poll_errors() {
            self.toast(T::Failed.fmt(self.lang(), &[&err]));
        }
        let events = self.system.poll();
        if self.updates.is_some() {
            let system_visible = self.page() == Page::Settings && self.focused_category() == Category::System;
            let system_settled = self.settings_category_settled(Category::System);
            let focused = if self.focused_category() == Category::System { self.focused_item() } else { None };
            let now = self.time;
            let mut pending_changed = if system_settled && !self.system_settings_visible {
                self.sync_pending_ota_state()
            } else {
                false
            };
            self.system_settings_visible = system_visible && (self.system_settings_visible || system_settled);
            let was_staged = self
                .updates
                .as_ref()
                .and_then(|u| u.job.as_ref())
                .is_some_and(|j| j.state == jobs::State::Staged);
            let (poll, job_changed) = {
                let updates = self.updates.as_mut().unwrap();
                (updates.poll(), updates.poll_job(now))
            };
            if poll.changed || job_changed {
                pending_changed |= self.sync_pending_ota_state();
            }
            let now_staged = self
                .updates
                .as_ref()
                .and_then(|u| u.job.as_ref())
                .is_some_and(|j| j.state == jobs::State::Staged);
            if !was_staged && now_staged && self.snapshot.as_ref().and_then(|s| s.freq.as_ref()).is_some() {
                self.system.send(Request::RefreshFreq);
            }
            if let Some(message) = poll.toast {
                self.toast(message);
            }
            if poll.recheck && !self.waiting_for_site() {
                let pending = self
                    .updates
                    .as_ref()
                    .and_then(|u| u.installed.as_ref())
                    .is_some_and(|i| i.pending.is_some());
                if !pending {
                    let target = self.site_target();
                    if let Some(updates) = &mut self.updates {
                        updates.check(target);
                    }
                }
            }
            if poll.changed || job_changed || pending_changed {
                self.revision += 1;
                self.refocus(focused);
            }
        } else {
            self.system_settings_visible = false;
        }
        self.poll_fs_watch();
        self.poll_parental();
        self.update_services();
        self.update_printers();
        self.update_cast();
        self.update_lan();
        self.update_store();
        self.update_needs_update();
        self.update_confirm();
        self.update_inbox();
        self.update_details();
        self.update_ai();
        self.update_remote();
        self.update_bt_remote();
        self.update_audio_test();
        self.sync_diagnostics();
        if let (Some(action), false) = (self.power_after_update, self.installing_update()) {
            self.power_after_update = None;
            if self.updates.as_ref().and_then(|updates| updates.job.as_ref()).is_some_and(|job| job.state == jobs::State::Cancelled) {
                // The Store may have started work while the download stopped.
                if self.store.busy() {
                    self.toast(self.t(T::StoreWait));
                } else if self.freq_saving() {
                    self.toast(self.t(T::FreqWait));
                } else {
                    if matches!(action, PowerAction::Reboot | PowerAction::PowerOff) {
                        self.flush_writes();
                    }
                    self.system.send(Request::Power(action));
                }
            }
        }
        self.update_profiles();
        if !events.is_empty() {
            let focused = self.focused_item();
            for event in events {
                self.on_event(event);
                self.revision += 1;
            }
            self.refocus(focused);
        }
        self.auto_scan();

        self.update_source();
        self.sync_update_site();
        // Before the focus is taken for sounds: the dock may move under it.
        self.update_now_playing(input);
        let was_welcome = self.page() == Page::Welcome;
        let before = self.place();
        let keep = self.handle_input(input, dt);
        if !was_welcome && self.page() != Page::Welcome {
            self.hear(&before, input);
        }
        // A page the profile's launcher asked for opens once what it shows has come; leaving it
        // hands the screen back.
        self.open_pending();
        self.check_launcher_return();
        let keep = keep && !self.leave;
        #[cfg(unix)]
        self.poll_shared_storage();
        self.poll_asset_tasks();
        self.poll_roms();
        self.poll_redesign();
        let welcome_needs_net = self.page() == Page::Welcome
            && self.welcome.as_ref().is_some_and(|w| {
                matches!(
                    w.stage,
                    WelcomeStage::Welcome { .. }
                        | WelcomeStage::Setup { step: SetupStep::Network, .. }
                )
            });
        let next_tier = if self.page() == Page::Settings || welcome_needs_net {
            PollTier::Settings
        } else {
            PollTier::Idle
        };
        if next_tier != self.poll_tier {
            self.poll_tier = next_tier;
            self.system.send(Request::SetTier(next_tier));
        }
        keep
    }

    fn update_source(&mut self) {
        let Some(snapshot) = &self.snapshot else { return };
        let network = network::key(&snapshot.network);
        let usb_internet = snapshot.usb_internet();
        let online = snapshot.has_network() || !network::SUPPORTED;
        let automatic = !snapshot.simulated && self.zone_switching.as_deref().map_or_else(
            || snapshot.clock.as_ref().is_ok_and(|clock| clock.automatic.is_some()),
            |zone| zone == AUTO_TIME_ZONE,
        );
        if usb_internet && !self.source_usb_internet {
            self.source_usb_retry = true;
        } else if !usb_internet {
            self.source_usb_retry = false;
        }
        self.source_usb_internet = usb_internet;
        if self.source_network != Some(network) {
            self.source_network = Some(network);
            let source = online.then(|| sites::cached_on(&self.prefix, network)).flatten();
            self.apply_source(source);
        }
        if let Some(work) = &self.source_work {
            match work.try_recv() {
                Ok(source) if source.is_on(network) => {
                    if source.ip.is_some() {
                        self.source_usb_retry = false;
                    }
                    self.apply_source(Some(source));
                    if automatic {
                        self.system.send(Request::Refresh);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                _ => {}
            }
            self.source_work = None;
            self.revision += 1;
        }
        let shown = self.settings_category_settled(Category::Network)
            || (self.updates.is_some() && self.settings_category_settled(Category::System));
        let retry_usb = self.source_usb_retry && self.source.as_ref().is_none_or(|source| source.ip.is_none());
        if self.source.as_ref().is_some_and(|source| source.ip.is_some()) {
            self.source_usb_retry = false;
        }
        if sites::env_override().is_none()
            && (cfg!(feature = "gizlet-os") || shown || automatic)
            && online
            && (retry_usb || !self.source.as_ref().is_some_and(|source| source.holds_on(network)))
        {
            self.source_usb_retry = false;
            self.lookup_source(network, if retry_usb { sites::Refresh::Mirrors } else { sites::Refresh::Cached });
        }
    }

    fn apply_source(&mut self, source: Option<sites::Selection>) {
        let old_target = self.site_target();
        self.site_mirrors = source.as_ref().map(|source| source.mirrors().clone())
            .unwrap_or_else(|| sites::MirrorTable::cached(&self.prefix));
        self.site_preferences = sites::Preferences::load(&self.prefix);
        self.source = source;
        if old_target != self.site_target() {
            self.refresh_store_site();
        }
        self.revision += 1;
    }

    fn refresh_store_site(&mut self) {
        let browsing = self.pages.iter().any(|page| matches!(page, Page::Store | Page::StoreDetail | Page::StoreSearch));
        self.store.site_changed(browsing.then_some(self.time));
        self.redesign.runtimes_page_open = false;
        self.redesign.downloads_page_open = false;
    }

    fn lookup_source(&mut self, network: u64, refresh: sites::Refresh) {
        let (send, work) = mpsc::channel();
        self.source_work = Some(work);
        self.revision += 1;
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            let _ = send.send(sites::selection_on(&prefix, network, refresh));
        });
    }

    fn refresh_public_ip(&mut self) {
        let Some(snapshot) = &self.snapshot else { return };
        if self.source_work.is_none() && (snapshot.has_network() || !network::SUPPORTED) {
            self.lookup_source(network::key(&snapshot.network), sites::Refresh::Mirrors);
        }
    }

    /// Reads the services while their page is open, and takes in
    /// what the worker finished.
    fn update_services(&mut self) {
        let page = self.page();
        let needed = matches!(page, Page::Services | Page::ServiceDetails | Page::Store | Page::StoreDetail | Page::StoreSearch)
            || (page == Page::Settings && self.focused_category() == Category::Services)
            || (matches!(page, Page::Home | Page::Library) && !self.kids && self.redesign.home_view == HomeView::Services)
            // Home's banner lists services that need an update too.
            || (page == Page::Home
                && !self.kids
                && (self.services.simulated || self.store.minimums.keys().any(|id| !self.apps.iter().any(|app| app.id() == id))));
        if needed && !self.services.busy() && self.time - self.services.asked >= SERVICES_REFRESH {
            self.services.send(ServiceOp::Refresh, self.time);
        }
        if !self.services.busy() {
            return;
        }
        let grid_id = if page == Page::Services { self.grid_package().map(|package| package.id().to_owned()) } else { None };
        let Some((done, list_changed, was_switching)) = self.services.poll() else { return };
        if let Some(error) = done.failed {
            self.toast(T::Failed.fmt(self.lang(), &[&error]));
            self.revision += 1;
        }
        if list_changed {
            self.apps_revision += 1;
            self.revision += 1;
            self.converge_library_filters();
            if page == Page::Services {
                self.refocus_grid(grid_id.as_deref());
            }
        } else if was_switching {
            self.revision += 1;
        }
    }

    /// Keeps Settings → Display (Screen Cast) and Settings → Sound (AirPlay Audio)
    /// state current and handles daemon replies.
    fn update_cast(&mut self) {
        let display_open = self.page() == Page::Settings && self.focus.in_content && self.focused_category() == Category::Display;
        let sound_open = self.page() == Page::Settings && self.focus.in_content && self.focused_category() == Category::Sound;
        let cast_ui_open = display_open || sound_open;
        if cast_ui_open && !self.cast.is_connecting() && self.cast.devices.is_none() && !self.cast.scanning {
            let needs_scan = (display_open && !self.cast.is_screen_casting())
                || (sound_open && !self.cast.is_audio_casting());
            if needs_scan {
                self.cast.scan();
            }
        }
        let focused = if cast_ui_open { self.focused_item() } else { None };
        let poll = self.cast.poll(self.time, cast_ui_open);
        if poll.audio_changed {
            self.audio_reset = true;
        }
        if let Some(dev) = poll.open_pin {
            self.cast_pin = Some(CastPinModal::new(dev, self.time));
        }
        if poll.close_pin {
            self.cast_pin = None;
        }
        if poll.pin_error.is_some() {
            let err_text = self.t(T::CastPinWrong).to_string();
            if let Some(pin) = &mut self.cast_pin {
                pin.submitting = false;
                pin.error = Some(err_text);
            }
        }
        if let Some(toast) = poll.toast {
            let l = self.lang();
            let text = match toast {
                CastToast::Connected(CastMode::Screen, name) => T::CastConnected.fmt(l, &[&name]),
                CastToast::Connected(CastMode::Audio, name) => T::AirPlayAudioConnected.fmt(l, &[&name]),
                CastToast::Disconnected(CastMode::Screen) => self.t(T::CastDisconnected).into(),
                CastToast::Disconnected(CastMode::Audio) => self.t(T::AirPlayAudioDisconnected).into(),
                CastToast::Failed(error) => T::Failed.fmt(l, &[&error]),
            };
            self.toast(text);
        }
        if poll.changed {
            self.revision += 1;
            self.refocus(focused);
        }
    }

    /// Keeps Settings → Virtual LAN (`Category::Nets`) state current and handles boot auto-reconnect.
    fn update_lan(&mut self) {
        let nets_open = self.page() == Page::Settings && self.focus.in_content && self.focused_category() == Category::Nets;
        let signed_in = self.store.account.is_some();
        let online = self.snapshot.as_ref().is_some_and(Snapshot::has_network);
        let hostname = self.snapshot.as_ref().map(|s| s.hostname.clone());
        self.lan.maybe_auto_connect(online, signed_in, hostname);

        let focused = if nets_open { self.focused_item() } else { None };
        let poll = self.lan.poll(self.time, nets_open, signed_in);
        if let Some(toast) = poll.toast {
            let l = self.lang();
            let text = match toast {
                LanToast::Connected(name) => T::LanConnected.fmt(l, &[&name]),
                LanToast::Disconnected => self.t(T::LanDisconnected).into(),
                LanToast::CodeApplied => self.t(T::LanCodeApplied).into(),
                LanToast::InviteAccepted(name) => T::LanInviteAccepted.fmt(l, &[&name]),
                LanToast::Failed(error) => T::Failed.fmt(l, &[&error]),
            };
            self.toast(text);
        }
        if poll.changed {
            self.revision += 1;
            self.refocus(focused);
        }
    }

    fn cast_pin_input(&mut self, input: &Input) {
        let mut submit_code = None;
        let mut cancel = false;
        if let Some(pin) = &mut self.cast_pin {
            if pin.submitting {
                if input.pressed(Action::B) {
                    cancel = true;
                }
            } else {
                for &a in &input.pressed {
                    match a {
                        Action::Up => {
                            pin.digits[pin.cursor] = (pin.digits[pin.cursor] + 1) % 10;
                            pin.error = None;
                        }
                        Action::Down => {
                            pin.digits[pin.cursor] = (pin.digits[pin.cursor] + 9) % 10;
                            pin.error = None;
                        }
                        Action::Left => {
                            pin.cursor = pin.cursor.saturating_sub(1);
                        }
                        Action::Right => {
                            pin.cursor = (pin.cursor + 1).min(3);
                        }
                        Action::A | Action::Start => {
                            pin.submitting = true;
                            pin.error = None;
                            submit_code = Some((pin.device_id.clone(), pin.code()));
                        }
                        Action::B => {
                            cancel = true;
                        }
                        _ => {}
                    }
                }
                for text in &input.text {
                    match text {
                        TextInput::Char(ch) if ch.is_ascii_digit() => {
                            pin.digits[pin.cursor] = (*ch as u8) - b'0';
                            pin.cursor = (pin.cursor + 1).min(3);
                            pin.error = None;
                        }
                        TextInput::Backspace => {
                            pin.digits[pin.cursor] = 0;
                            pin.cursor = pin.cursor.saturating_sub(1);
                            pin.error = None;
                        }
                        TextInput::Submit => {
                            pin.submitting = true;
                            pin.error = None;
                            submit_code = Some((pin.device_id.clone(), pin.code()));
                        }
                        _ => {}
                    }
                }
            }
        }
        if cancel {
            self.cast_pin = None;
            self.cast.cancel_pin();
            self.revision += 1;
        } else if let Some((device_id, code)) = submit_code {
            self.cast.submit_pin(device_id, code);
            self.revision += 1;
        }
    }

    /// Takes in a finished switch or profile mutation: on Gizlet OS a switch
    /// restarts the device; elsewhere the launcher reads the new profile's settings and data.
    fn update_profiles(&mut self) {
        if let Some(op) = &self.profiles.op {
            match op.rx.try_recv() {
                Ok(done) => {
                    self.profiles.op = None;
                    let deleted = done.deleted && done.result.is_ok();
                    if let Some(parental) = done.updated_parental {
                        self.parental = parental;
                    }
                    self.profiles = done.refreshed;
                    if deleted {
                        self.close_profile();
                    }
                    match done.result {
                        Ok(profile) => {
                            let name = self.profile_label(&profile);
                            self.toast(done.toast.fmt(self.lang(), &[&name]));
                        }
                        Err(e) => self.toast(T::Failed.fmt(self.lang(), &[&e])),
                    }
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.profiles.op = None;
                    self.profiles = ProfilesUi::read(&self.prefix);
                    self.revision += 1;
                }
            }
        }
        let Some(switch) = &mut self.profiles.switching else {
            if !profiles::switch_restarts() && self.profiles.op.is_none() && self.time - self.profiles.last_external_check >= 1.0 {
                self.profiles.last_external_check = self.time;
                let next = Profiles::new(self.prefix.clone()).next_id();
                if next.is_some() && next != self.profiles.current {
                    self.reload_profile();
                    self.revision += 1;
                }
            }
            return;
        };
        let Some(work) = &switch.work else { return };
        let result = match work.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("the switch stopped".into()),
        };
        let id = switch.id.clone();
        self.revision += 1;
        match result {
            Ok(()) if profiles::switch_restarts() => switch.work = None,
            Ok(()) => {
                self.profiles.switching = None;
                self.reload_profile();
                let name = self.profile_label_of(&id);
                self.toast(T::ProfileSwitched.fmt(self.lang(), &[&name]));
            }
            Err(e) => {
                self.profiles.switching = None;
                self.profiles = ProfilesUi::read(&self.prefix);
                self.toast(T::Failed.fmt(self.lang(), &[&e]));
            }
        }
    }

    /// Reads everything kept in the profile again, after a switch where the device does not restart.
    fn reload_profile(&mut self) {
        self.library = Library::new(self.prefix.clone());
        self.settings_path = crate::settings::settings_path(self.library.profile());
        self.settings = Settings::load(&self.settings_path);
        self.print_prefs = print::Preferences::load(&print::Preferences::path(self.library.profile()));
        inbox::discard_legacy_stars(&self.prefix, Some(self.library.profile()));
        self.apps_stamp = self.library.stamp();
        self.apps = self.library.scan();
        self.reload_grants();
        self.refresh_asset_state();
        self.apps_work = false;
        self.apps_gen += 1;
        self.fs_watch.set_profile(self.library.profile().to_path_buf());
        self.apps_revision += 1;
        self.services = ServicesUi::new(self.prefix.clone());
        self.services.send(ServiceOp::Refresh, self.time);
        self.profiles = ProfilesUi::read(&self.prefix);
        self.home_tile = 0;
        self.library_platform = PlatformFilter::All;
        self.library_tag = None;
        self.services_tag = None;
        self.tag_drawer_open = false;
        self.tag_drawer_focus = 0;
        self.parental = Parental::load(&Parental::path_in(&self.prefix));
        self.parental_work = None;
        self.enter_mode_active();
    }

    /// A profile's name as shown, the default one's in the current language.
    pub fn profile_label(&self, profile: &Profile) -> String {
        if profile.name.is_empty() {
            self.t(T::ProfileDefault).into()
        } else {
            profile.name.clone()
        }
    }

    fn profile_label_of(&self, id: &str) -> String {
        self.profiles.find(id).map(|p| self.profile_label(p)).unwrap_or_else(|| id.into())
    }

    fn open_profile(&mut self, id: &str) {
        if self.profiles.find(id).is_none() {
            return;
        }
        if self.kids && self.profiles.current.as_deref() != Some(id) {
            self.ask_switch(id.into());
            return;
        }
        self.profile_editor = Some(ProfileEditor { id: id.into(), unlocked: false });
        self.push(Page::ProfileDetails);
        self.focus.item = 0;
    }

    fn close_profile(&mut self) {
        let Some(editor) = self.profile_editor.take() else { return };
        self.pages.pop();
        self.keyboard = None;
        self.dialog = None;
        if self.page() == Page::Settings {
            self.focus.in_content = true;
            self.settings_cat_settled_at = None;
            self.focus.item = self.profiles.list.iter().position(|profile| profile.id == editor.id).unwrap_or(0);
        }
    }

    pub fn edited_profile_label(&self) -> String {
        self.profile_editor.as_ref().map(|editor| self.profile_label_of(&editor.id)).unwrap_or_default()
    }

    fn edit_profile(&mut self, item: &ItemId) {
        if self.profiles.busy() || self.parental_work.is_some() {
            return;
        }
        let Some(editor) = &self.profile_editor else { return };
        let id = &editor.id;
        match item {
            ItemId::ProfileSwitch => self.ask_switch(id.clone()),
            ItemId::ProfileDone => self.close_profile(),
            ItemId::ProfileRename if !self.kids => {
                let name = self.profiles.find(id).map(|profile| profile.name.as_str()).unwrap_or("");
                self.keyboard = Some(Keyboard::profile_name(self.t(T::ProfileNameTitle).into(), Some(id.clone()), name));
            }
            ItemId::ProfileDelete if !self.kids => {
                let title = T::ProfileDeleteConfirm.fmt(self.lang(), &[&self.profile_label_of(id)]);
                let buttons = vec![(self.t(T::Close).into(), DialogAction::Close), (self.t(T::Delete).into(), DialogAction::ProfileDelete(id.clone()))];
                self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
            }
            ItemId::ParentalEnabled if !self.parental.has_pin() => self.parent_pin(keyboard::Pin::New),
            ItemId::ParentalEnabled if editor.unlocked => self.toggle_profile_controls(),
            ItemId::ParentalEnabled => self.parent_pin(keyboard::Pin::Toggle),
            ItemId::ParentalUnlock => self.parent_pin(keyboard::Pin::Unlock),
            ItemId::ParentalPin if editor.unlocked => self.parent_pin(keyboard::Pin::New),
            ItemId::ParentalApp(app) if editor.unlocked && self.parental.kids(id) => {
                let mut next = self.parental.clone();
                next.set_allowed(id, app, !self.parental.allowed(id, app));
                self.start_parental_save(next, None, false);
            }
            _ => {}
        }
    }

    /// Stops the current profile's services on a worker thread, names the
    /// new profile for the next boot and, on Gizlet OS, restarts the device.
    fn switch_profile(&mut self, id: String, pin: Option<String>) {
        if self.profiles.busy() || self.parental_work.is_some() {
            return;
        }
        if self.store.busy() {
            self.toast(self.t(T::StoreWait));
            return;
        }
        if self.freq_saving() {
            self.toast(self.t(T::FreqWait));
            return;
        }
        if self.installing_update() {
            self.toast(self.t(T::OtaWait));
            return;
        }
        if self.kids && pin.is_none() {
            self.parent_pin(keyboard::Pin::Switch(id));
            return;
        }
        // The app in the background belongs to this profile, as its services do.
        self.stop_background();
        let (send, work) = mpsc::channel();
        let target = id.clone();
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            let result = profiles::prepare_switch(&Library::new(prefix.clone()), &Profiles::new(prefix), &target, pin.as_deref()).map(drop);
            let result = result.and_then(|()| if profiles::switch_restarts() { profiles::restart() } else { Ok(()) });
            let _ = send.send(result);
        });
        self.profiles.switching = Some(ProfileSwitch { id, work: Some(work) });
    }

    fn start_profile_op(
        &mut self,
        label: String,
        toast: T,
        deleted: bool,
        work: impl FnOnce(PathBuf) -> (Result<Profile, String>, Option<Parental>) + Send + 'static,
    ) {
        if self.profiles.busy() {
            return;
        }
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.profiles.op = Some(ProfileOpWork { label, rx });
        self.revision += 1;
        std::thread::spawn(move || {
            let (result, updated_parental) = work(prefix.clone());
            let refreshed = ProfilesUi::read(&prefix);
            let _ = tx.send(ProfileOpDone { result, toast, deleted, updated_parental, refreshed });
        });
    }

    fn profile_items(&self, items: &mut Vec<Item>) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        if let Some(target) = self.profiles.switching_to() {
            let name = self.profile_label(target);
            items.push(Item::new(ItemId::None, T::ProfileSwitching.fmt(l, &[&name]), ItemValue::Busy));
        } else if let Some(op) = &self.profiles.op {
            items.push(Item::new(ItemId::None, op.label.clone(), ItemValue::Busy));
        }
        for profile in &self.profiles.list {
            let state = if self.profiles.current.as_deref() == Some(profile.id.as_str()) {
                t(T::ProfileCurrent)
            } else if self.profiles.next.as_deref() == Some(profile.id.as_str()) {
                t(T::ProfileNextBoot)
            } else if self.parental.kids(&profile.id) {
                t(T::ProfileChild)
            } else {
                String::new()
            };
            items.push(Item::new(ItemId::Profile(profile.id.clone()), self.profile_label(profile), ItemValue::Info(state)));
        }
        if !self.kids {
            items.push(Item::new(ItemId::ProfileCreate, t(T::ProfileCreate), ItemValue::Button));
            items.push(Item::notice(t(T::ProfileAbout), t(T::ProfileAboutBody)));
        }
    }

    /// Kids mode's page: the allowed apps above brightness, volume, power and the parent's button.
    fn kids_input(&mut self, input: &Input) {
        let tiles = self.kids_apps().len();
        self.home_tile = self.home_tile.min(tiles.saturating_sub(1));
        // Kids mode renders only the game shelf; brightness/volume/sleep/profiles live in the `Fn` drawer.
        self.home_row = HomeRow::Tiles;
        self.kids_adjust = None;
        for &a in &input.pressed {
            match a {
                Action::Left | Action::Right | Action::L | Action::R if tiles > 1 => {
                    let by = match a {
                        Action::Left => -1,
                        Action::Right => 1,
                        Action::L => -(CAROUSEL_JUMP as i32),
                        Action::R => CAROUSEL_JUMP as i32,
                        _ => 0,
                    };
                    self.home_tile = self.step_shelf(SHELF_KIDS, self.home_tile, tiles, by);
                }
                Action::A if tiles > 0 => {
                    if let Some(id) = self.kids_apps().get(self.home_tile).map(|app| app.id().to_owned()) {
                        self.launch(&id);
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    /// Opens the keyboard for the parent PIN.
    fn parent_pin(&mut self, pin: keyboard::Pin) {
        let wait = parental::pin_wait_left(&self.prefix);
        if wait > 0 && matches!(pin, keyboard::Pin::Unlock | keyboard::Pin::Toggle | keyboard::Pin::Switch(_)) {
            self.toast(T::PinWait.fmt(self.lang(), &[&wait.to_string()]));
            return;
        }
        let title = match &pin {
            keyboard::Pin::Unlock | keyboard::Pin::Toggle => self.t(T::PinUnlock).into(),
            keyboard::Pin::Switch(id) => T::PinSwitch.fmt(self.lang(), &[&self.profile_label_of(id)]),
            keyboard::Pin::New => self.t(T::PinNew).into(),
            keyboard::Pin::Confirm(_) => self.t(T::PinConfirm).into(),
        };
        self.keyboard = Some(Keyboard::pin(title, pin));
    }

    fn pin_entered(&mut self, pin: keyboard::Pin, text: String) {
        match pin {
            keyboard::Pin::New => self.parent_pin(keyboard::Pin::Confirm(text)),
            keyboard::Pin::Confirm(first) if first != text => {
                self.toast(self.t(T::PinMismatch));
                self.parent_pin(keyboard::Pin::New);
            }
            keyboard::Pin::Confirm(first) => {
                let Some(editor) = &self.profile_editor else { return };
                if self.parental.has_pin() && !editor.unlocked {
                    return;
                }
                let id = editor.id.clone();
                let enabling = !self.parental.has_pin();
                let mut next = self.parental.clone();
                if next.set_pin(&first).is_err() {
                    self.toast(self.t(T::PinInvalid));
                    return;
                }
                if enabling {
                    next.set_child(&id, true);
                }
                self.start_parental_save(next, Some(id), true);
            }
            keyboard::Pin::Unlock | keyboard::Pin::Toggle | keyboard::Pin::Switch(_) => {
                if let Err(error) = self.parental.verify_pin(&self.prefix, &text) {
                    self.toast(match error {
                        parental::PinError::Wrong => self.t(T::PinWrong).into(),
                        parental::PinError::Wait(seconds) => T::PinWait.fmt(self.lang(), &[&seconds.to_string()]),
                        parental::PinError::Io(error) => T::Failed.fmt(self.lang(), &[&error.to_string()]),
                    });
                    return;
                }
                match pin {
                    keyboard::Pin::Switch(id) => self.switch_profile(id, Some(text)),
                    keyboard::Pin::Toggle => self.toggle_profile_controls(),
                    _ => {
                        if let Some(editor) = &mut self.profile_editor {
                            editor.unlocked = true;
                        }
                    }
                }
            }
        }
    }

    fn toggle_profile_controls(&mut self) {
        let Some(editor) = &self.profile_editor else { return };
        let id = editor.id.clone();
        let mut next = self.parental.clone();
        next.set_child(&id, !next.is_child(&id));
        self.start_parental_save(next, Some(id), false);
    }

    /// Persists parental controls off the UI thread with file + dir `fsync`,
    /// committing the new state and toast ONLY once durability succeeds.
    fn start_parental_save(&mut self, next: Parental, profile_id: Option<String>, toast_pin_saved: bool) {
        if self.parental_work.is_some() {
            return;
        }
        let path = Parental::path_in(&self.prefix);
        let (tx, rx) = mpsc::channel();
        self.parental_work = Some(rx);
        self.revision += 1;
        std::thread::spawn(move || {
            let result = next.save(&path).map(|()| next).map_err(|e| e.to_string());
            let _ = tx.send(ParentalSaveDone { result, profile_id, toast_pin_saved });
        });
    }

    fn poll_parental(&mut self) {
        let Some(rx) = &self.parental_work else { return };
        let done = match rx.try_recv() {
            Ok(done) => done,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.parental_work = None;
                self.revision += 1;
                return;
            }
        };
        self.parental_work = None;
        match done.result {
            Ok(next) => {
                self.parental = next;
                if let Some(id) = done.profile_id.as_deref() {
                    if self.profiles.current.as_deref() == Some(id) && self.kids != self.parental.kids(id) {
                        self.enter_mode_active();
                        if self.kids {
                            self.open_profile(id);
                        }
                    }
                    if let Some(editor) = &mut self.profile_editor {
                        editor.unlocked = true;
                    }
                }
                if done.toast_pin_saved {
                    self.toast(self.t(T::PinSaved));
                }
            }
            Err(e) => self.toast(T::Failed.fmt(self.lang(), &[&e])),
        }
        self.revision += 1;
    }

    pub fn profile_details(&self) -> Vec<Item> {
        let Some(editor) = &self.profile_editor else { return Vec::new() };
        let id = editor.id.as_str();
        let current = self.profiles.current.as_deref() == Some(id);
        let enabled = self.parental.kids(id);
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let mut items = Vec::new();
        if let Some(op) = &self.profiles.op {
            items.push(Item::new(ItemId::None, op.label.clone(), ItemValue::Busy));
        } else if self.parental_work.is_some() {
            items.push(Item::new(ItemId::None, t(T::ParentalControls), ItemValue::Busy));
        }
        if !current {
            items.push(Item::new(ItemId::ProfileSwitch, t(T::ProfileSwitch), ItemValue::Button));
        }
        items.push(Item::new(ItemId::ParentalEnabled, t(T::ParentalControls), ItemValue::Toggle(enabled)));
        if enabled && editor.unlocked {
            items.push(Item::section(t(T::ParentalAllowedApps)));
            if self.apps.is_empty() {
                items.push(Item::notice(t(T::ParentalNoApps), ""));
            }
            for app in &self.apps {
                items.push(Item::new(ItemId::ParentalApp(app.id().into()), app.manifest.name_for(self.lang_code()), ItemValue::Toggle(self.parental.allowed(id, app.id()))));
            }
            items.push(Item::notice(t(T::ParentalNewApps), ""));
            items.push(Item::new(ItemId::ParentalPin, t(T::ParentalChangePin), ItemValue::Button));
        } else if enabled {
            items.push(Item::new(ItemId::ParentalUnlock, t(T::ParentalEditApps), ItemValue::Button));
        }
        self.profile_launcher_items(&mut items, id, editor.unlocked);
        if !self.kids {
            items.push(Item::new(ItemId::ProfileRename, t(T::ProfileRename), ItemValue::Button));
            if !current && self.profiles.next.as_deref() != Some(id) {
                items.push(Item::new(ItemId::ProfileDelete, t(T::Delete), ItemValue::Button));
            }
        }
        items.push(Item::new(ItemId::ProfileDone, t(T::KidsDone), ItemValue::Button));
        items
    }

    /// Asks before switching to the profile, which restarts the device on Gizlet OS.
    fn ask_switch(&mut self, id: String) {
        let name = self.profile_label_of(&id);
        let (title, go) = if profiles::switch_restarts() {
            (T::ProfileSwitchConfirm.fmt(self.lang(), &[&name]), self.t(T::ProfileSwitchRestart))
        } else {
            (name, self.t(T::ProfileSwitch))
        };
        let buttons = vec![(self.t(T::Close).into(), DialogAction::Close), (go.into(), DialogAction::ProfileSwitch(id))];
        self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
    }

    /// This frame's input on the open page, menu or keyboard. False to quit.
    fn handle_input(&mut self, input: &Input, dt: f32) -> bool {
        if self.switching_profile() || self.launching.is_some() {
            return true;
        }
        if self.bt_learn.is_some() {
            self.bt_learn_input(input);
            return true;
        }
        if self.bt_passkey.is_some() {
            self.bt_passkey_input(input);
            return true;
        }
        if self.bt_guided.is_some() {
            self.bt_guided_input(input);
            return true;
        }
        if self.keyboard.is_some() {
            self.keyboard_input(input);
            return true;
        }
        if self.cast_pin.is_some() {
            self.cast_pin_input(input);
            return true;
        }
        if let Some(d) = &self.dialog {
            // An app's install request that opened this frame takes no press made before it showed.
            let request = d.buttons.iter().any(|(_, action)| matches!(action, DialogAction::ConfirmDecline(_)));
            if !(request && d.opened >= self.time) {
                self.dialog_input(input);
                self.step_dialog_hold(input, dt);
                if self.dialog.is_none()
                    && self.launching.is_none()
                    && matches!(self.page(), Page::Home | Page::Library | Page::Roms | Page::Store)
                    && self.redesign.quick_list
                    && self.redesign.drawer == Drawer::None
                {
                    self.redesign.drawer = Drawer::Search;
                    self.redesign.search.focus_list = true;
                }
            }
            return true;
        }
        self.redesign.up_repeated = input.repeated.contains(&Action::Up);
        if !matches!(self.page(), Page::ButtonTest | Page::AudioTest | Page::UsbGamepad) {
            for (a, step) in [(Action::VolumeUp, 0.05), (Action::VolumeDown, -0.05)] {
                if input.pressed(a) {
                    self.nudge_volume(step);
                }
            }
        }
        let allow_drawers = !matches!(
            self.page(),
            Page::Welcome
                | Page::ButtonTest
                | Page::UsbGamepad
                | Page::DisplayTest
                | Page::AudioTest
                | Page::Diagnostics
        );
        if allow_drawers && !self.remote.qr && !self.sign_in_qr_open() && !self.store_fullscreen_viewer_open() {
            let mut actions: Vec<Action> = input.pressed.clone();
            if actions.contains(&Action::Home) {
                self.open_drawer(Drawer::Quick);
                return !self.leave;
            }
            if !self.kids && actions.contains(&Action::Select) {
                if matches!(self.page(), Page::Home | Page::Library | Page::Roms | Page::Store) {
                    if self.redesign.quick_list {
                        self.exit_quick_list(true);
                    } else {
                        self.enter_quick_list();
                    }
                }
                return !self.leave;
            }
            actions.retain(|a| !matches!(a, Action::VolumeUp | Action::VolumeDown));
            let map_start_to_a = |acts: &[Action]| -> Vec<Action> {
                acts.iter().copied().map(|a| if a == Action::Start { Action::A } else { a }).collect()
            };
            if self.redesign.drawer != Drawer::None {
                if self.redesign.drawer == Drawer::Search {
                    self.drawer_input_text(&actions, &input.repeated, &input.text);
                } else {
                    let mapped = map_start_to_a(&actions);
                    self.drawer_input_text(&mapped, &input.repeated, &input.text);
                }
                return !self.leave;
            }
            if self.redesign.top_nav_focused {
                if self.can_focus_top_nav() {
                    self.top_nav_input(&actions);
                    return !self.leave;
                }
                self.redesign.top_nav_focused = false;
            }
            if self.redesign.sub_nav_focused {
                if self.has_sub_nav() {
                    self.sub_nav_input(&actions);
                    return !self.leave;
                }
                self.redesign.sub_nav_focused = false;
            }
            if self.in_dense_list()
                && input
                    .text
                    .iter()
                    .any(|t| matches!(t, TextInput::Char(c) if !c.is_control()))
            {
                self.open_drawer(Drawer::Search);
                self.search_drawer_input(&[], &[], &input.text);
                return !self.leave;
            }
            // Start launches in My Pocket and the Store. Other screens keep their confirm shortcut.
            match self.page() {
                Page::Home => {
                    self.redesigned_home_input(&actions);
                    return !self.leave;
                }
                Page::Library => {
                    if self.redesign.home_view == HomeView::Shelf {
                        self.redesign.home_view = HomeView::All;
                    }
                    self.redesigned_home_input(&actions);
                    return !self.leave;
                }
                Page::Services => {
                    let mapped = map_start_to_a(&actions);
                    self.redesigned_services_input(&mapped);
                    return !self.leave;
                }
                Page::Roms => {
                    if self.in_roms_list() {
                        self.roms_list_input(&actions);
                    } else {
                        self.roms_page_input(&actions);
                    }
                    return !self.leave;
                }
                Page::Store => {
                    self.redesigned_store_input(&actions);
                    return !self.leave;
                }
                Page::Power => {
                    let mapped = map_start_to_a(&actions);
                    self.power_page_input(&mapped);
                    return !self.leave;
                }
                Page::NowPlaying => {
                    if actions.contains(&Action::L) {
                        self.switch_module(-1);
                        return !self.leave;
                    }
                    if actions.contains(&Action::R) {
                        self.switch_module(1);
                        return !self.leave;
                    }
                    let mut norm = Input::default();
                    norm.pressed = map_start_to_a(&actions);
                    norm.held = input.held.clone();
                    self.now_playing_input(&norm);
                    return !self.leave;
                }
                Page::Settings | Page::RuntimeDetails => {
                    if !self.kids && actions.contains(&Action::L) {
                        self.switch_module(-1);
                        return !self.leave;
                    }
                    if !self.kids && actions.contains(&Action::R) {
                        self.switch_module(1);
                        return !self.leave;
                    }
                    if !self.kids && actions.contains(&Action::L2) {
                        self.switch_subview(-1);
                        return !self.leave;
                    }
                    if !self.kids && actions.contains(&Action::R2) {
                        self.switch_subview(1);
                        return !self.leave;
                    }
                    let mut norm = Input::default();
                    norm.pressed = map_start_to_a(&actions);
                    norm.held = input.held.clone();
                    self.settings_input(&norm);
                    return !self.leave;
                }
                Page::Kids => {
                    let mut norm = Input::default();
                    norm.pressed = map_start_to_a(&actions);
                    norm.held = input.held.clone();
                    self.kids_input(&norm);
                    return !self.leave;
                }
                Page::AppDetails => {
                    let mut norm = Input::default();
                    norm.pressed = actions;
                    norm.held = input.held.clone();
                    self.details_input(&norm);
                    if matches!(self.page(), Page::Home | Page::Library | Page::Roms)
                        && self.redesign.quick_list
                        && self.redesign.drawer == Drawer::None
                    {
                        self.redesign.drawer = Drawer::Search;
                        self.redesign.search.focus_list = true;
                    }
                    return !self.leave;
                }
                _ => {
                    let mut norm = Input::default();
                    norm.pressed = match self.page() {
                        Page::StoreSearch | Page::StoreDetail => actions,
                        _ => map_start_to_a(&actions),
                    };
                    norm.held = input.held.clone();
                    match self.page() {
                        Page::ServiceDetails | Page::ProfileDetails | Page::BtRemoteConfig => {
                            self.details_input(&norm)
                        }
                        Page::StoreDetail => {
                            self.store_detail_input(&norm);
                            if matches!(self.page(), Page::Store | Page::Roms)
                                && self.redesign.quick_list
                                && self.redesign.drawer == Drawer::None
                            {
                                self.redesign.drawer = Drawer::Search;
                                self.redesign.search.focus_list = true;
                            }
                        }
                        Page::StoreSearch => self.store_search_input(&norm),
                        _ => {}
                    }
                    return !self.leave;
                }
            }
        }
        match self.page() {
            Page::Welcome => self.welcome_input(input),
            Page::Home => self.home_input(input),
            Page::Roms => self.roms_page_input(&input.pressed),
            Page::Library | Page::Services => self.grid_input(input),
            Page::Settings | Page::RuntimeDetails => self.settings_input(input),
            Page::Power => self.power_page_input(&input.pressed),
            Page::ServiceDetails | Page::AppDetails | Page::ProfileDetails | Page::BtRemoteConfig => {
                self.details_input(input)
            }
            Page::Store => self.store_input(input),
            Page::StoreDetail => self.store_detail_input(input),
            Page::StoreSearch => self.store_search_input(input),
            Page::Kids => self.kids_input(input),
            Page::NowPlaying => self.now_playing_input(input),
            Page::ButtonTest => self.button_test_input(input, dt),
            Page::UsbGamepad => self.usb_gamepad_input(input, dt),
            Page::DisplayTest => self.display_test_input(input),
            Page::AudioTest => self.audio_test_input(input),
            Page::Diagnostics => self.diagnostics_input(input),
        }
        !self.leave
    }

    pub fn welcome_in_setup(&self) -> bool {
        self.page() == Page::Welcome
            && self
                .welcome
                .as_ref()
                .is_some_and(|w| matches!(w.stage, WelcomeStage::Setup { .. }))
    }

    pub fn welcome_network_mode(&self) -> SetupNetworkMode {
        let Some(snap) = self.snapshot.as_ref() else {
            return SetupNetworkMode::Detecting;
        };
        match &snap.wifi {
            Ok(w) if w.adapter && w.on => SetupNetworkMode::WifiReady,
            Ok(w) if w.adapter => SetupNetworkMode::WifiOff,
            _ => SetupNetworkMode::NoHardware,
        }
    }

    pub fn welcome_connected_ssid(&self) -> Option<&str> {
        self.snapshot
            .as_ref()
            .and_then(|s| s.wifi.as_ref().ok())
            .and_then(|w| w.link.ssid.as_deref())
    }

    pub fn welcome_network_online(&self) -> bool {
        self.welcome_connected_ssid().is_some() || self.has_network()
    }

    pub fn welcome_network_rows(&self) -> Vec<SetupNetworkRow> {
        let mode = self.welcome_network_mode();
        let online = self.welcome_network_online();
        match mode {
            SetupNetworkMode::Detecting => {
                if online {
                    vec![SetupNetworkRow::Continue, SetupNetworkRow::Skip]
                } else {
                    vec![SetupNetworkRow::Skip]
                }
            }
            SetupNetworkMode::NoHardware => vec![SetupNetworkRow::Continue],
            SetupNetworkMode::WifiOff => {
                let mut rows = Vec::with_capacity(3);
                if online {
                    rows.push(SetupNetworkRow::Continue);
                }
                rows.push(SetupNetworkRow::TurnOnWifi);
                if !online {
                    rows.push(SetupNetworkRow::Skip);
                }
                rows
            }
            SetupNetworkMode::WifiReady => {
                let connected_ssid = self.welcome_connected_ssid();
                let mut rows = Vec::new();
                if online {
                    rows.push(SetupNetworkRow::Continue);
                }
                if let Some(nets) = &self.wifi.networks {
                    for n in nets {
                        rows.push(SetupNetworkRow::Wifi {
                            ssid: n.ssid.clone(),
                            signal: n.signal,
                            secured: n.secured,
                            known: n.known,
                            connected: connected_ssid == Some(n.ssid.as_str()),
                            connecting: self.wifi.connecting.as_deref() == Some(n.ssid.as_str()),
                        });
                    }
                    rows.push(SetupNetworkRow::Rescan);
                }
                if !online {
                    rows.push(SetupNetworkRow::Skip);
                }
                rows
            }
        }
    }

    fn welcome_input(&mut self, input: &Input) {
        let now = self.time;
        let was_setup = self
            .welcome
            .as_ref()
            .is_some_and(|w| matches!(w.stage, WelcomeStage::Setup { .. }));
        if was_setup {
            self.welcome_setup_input(input);
        } else {
            let chosen = self.welcome.as_mut().and_then(|w| w.handle_input(input, now));
            if let Some(lang) = chosen {
                self.persist_welcome_language(lang);
            }
            if let Some(w) = self.welcome.as_mut() {
                w.tick(now);
                self.welcome_cues.extend(w.take_cues());
                if w.take_rumble() {
                    self.welcome_rumble = true;
                }
            }
        }
        if self.welcome.as_ref().is_some_and(|w| w.finished) {
            self.finish_welcome();
        }
    }

    fn welcome_setup_input(&mut self, input: &Input) {
        let now = self.time;
        let Some(WelcomeStage::Setup { step, chosen, .. }) =
            self.welcome.as_ref().map(|w| w.stage)
        else {
            return;
        };

        // `X` skips the entire remaining setup wizard from any setup step.
        if input.pressed(Action::X) {
            self.ui_sound(Sfx::Confirm);
            if let Some(w) = self.welcome.as_mut() {
                w.finished = true;
            }
            return;
        }

        match step {
            SetupStep::Network => {
                let rows = self.welcome_network_rows();
                let online = self.welcome_network_online();
                let mut cur_sel = 0usize;
                if let Some(WelcomeStage::Setup {
                    selected,
                    connected_autofocused,
                    moved_at,
                    ..
                }) = self.welcome.as_mut().map(|w| &mut w.stage)
                {
                    if online
                        && !*connected_autofocused
                        && matches!(rows.first(), Some(SetupNetworkRow::Continue))
                    {
                        *selected = 0;
                        *connected_autofocused = true;
                        *moved_at = now;
                    } else if !online {
                        *connected_autofocused = false;
                    }
                    if !rows.is_empty() {
                        *selected = (*selected).min(rows.len() - 1);
                    } else {
                        *selected = 0;
                    }
                    cur_sel = *selected;
                }

                if input.pressed(Action::B) && self.wifi.connecting.is_none() {
                    self.ui_sound(Sfx::Back);
                    if let Some(w) = self.welcome.as_mut() {
                        w.return_to_picker(now);
                    }
                    self.revision += 1;
                    return;
                }

                if input.pressed(Action::Y)
                    && self.welcome_network_mode() == SetupNetworkMode::WifiReady
                {
                    if !self.wifi.scanning {
                        self.ui_sound(Sfx::Confirm);
                        self.scan();
                        self.revision += 1;
                    }
                    return;
                }

                let len = rows.len();
                if len > 1 && (input.pressed(Action::Up) || input.pressed(Action::L)) {
                    let step_n = if input.pressed(Action::L) { 4 } else { 1 };
                    let next = cur_sel.saturating_sub(step_n);
                    if next != cur_sel {
                        if let Some(WelcomeStage::Setup { selected, moved_at, .. }) =
                            self.welcome.as_mut().map(|w| &mut w.stage)
                        {
                            *selected = next;
                            *moved_at = now;
                        }
                        self.ui_sound(Sfx::Move);
                        self.revision += 1;
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }
                if len > 1 && (input.pressed(Action::Down) || input.pressed(Action::R)) {
                    let step_n = if input.pressed(Action::R) { 4 } else { 1 };
                    let next = (cur_sel + step_n).min(len - 1);
                    if next != cur_sel {
                        if let Some(WelcomeStage::Setup { selected, moved_at, .. }) =
                            self.welcome.as_mut().map(|w| &mut w.stage)
                        {
                            *selected = next;
                            *moved_at = now;
                        }
                        self.ui_sound(Sfx::Move);
                        self.revision += 1;
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }

                if input.pressed(Action::A) || input.pressed(Action::Start) {
                    let Some(row) = rows.get(cur_sel).cloned() else { return };
                    match row {
                        SetupNetworkRow::Continue | SetupNetworkRow::Skip => {
                            self.ui_sound(Sfx::Confirm);
                            if let Some(w) = self.welcome.as_mut() {
                                w.enter_setup(SetupStep::Ready, chosen, now);
                            }
                            self.revision += 1;
                        }
                        SetupNetworkRow::TurnOnWifi => {
                            if self.wifi.switching != Some(true) {
                                self.ui_sound(Sfx::Confirm);
                                self.wifi.switching = Some(true);
                                self.system.send(Request::WifiPower(true));
                                self.revision += 1;
                            }
                        }
                        SetupNetworkRow::Rescan => {
                            if !self.wifi.scanning {
                                self.ui_sound(Sfx::Confirm);
                                self.scan();
                                self.revision += 1;
                            }
                        }
                        SetupNetworkRow::Wifi {
                            ssid,
                            secured,
                            known,
                            connected,
                            ..
                        } => {
                            if self.wifi.connecting.is_some() {
                                return;
                            }
                            if connected {
                                self.ui_sound(Sfx::Confirm);
                                if let Some(w) = self.welcome.as_mut() {
                                    w.enter_setup(SetupStep::Ready, chosen, now);
                                }
                                self.revision += 1;
                            } else {
                                let failed_before = self
                                    .welcome
                                    .as_ref()
                                    .and_then(|w| w.wifi_failed_ssid.as_deref())
                                    == Some(ssid.as_str());
                                if !secured || (known && !failed_before) {
                                    self.ui_sound(Sfx::Confirm);
                                    self.connect(&ssid, None);
                                    self.revision += 1;
                                } else {
                                    self.ui_sound(Sfx::Confirm);
                                    let title = T::WifiPassphrase.fmt(self.lang(), &[&ssid]);
                                    self.keyboard = Some(Keyboard::passphrase(title, ssid));
                                    self.revision += 1;
                                }
                            }
                        }
                    }
                }
            }
            SetupStep::Ready => {
                if input.pressed(Action::B) {
                    self.ui_sound(Sfx::Back);
                    if let Some(w) = self.welcome.as_mut() {
                        w.enter_setup(SetupStep::Network, chosen, now);
                    }
                    self.revision += 1;
                    return;
                }
                if input.pressed(Action::A) || input.pressed(Action::Start) {
                    self.ui_sound(Sfx::Confirm);
                    if let Some(w) = self.welcome.as_mut() {
                        w.finished = true;
                    }
                }
            }
        }
    }

    fn persist_welcome_language(&mut self, chosen: Language) {
        let concrete = chosen.resolve();
        self.settings.language = concrete;
        self.default_language = Some(concrete);
        self.revision += 1;

        let settings_path = self.settings_path.clone();
        let settings_bytes = self.settings.render().into_bytes();
        let prefix = self.prefix.clone();
        // Persist profile settings.ini and device default-language immediately when chosen;
        // welcome-pending stays until the Setup Wizard completes or is skipped so power cuts
        // mid-onboarding resume cleanly.
        self.bg_writer.run_job(move || {
            gizlet_launcher::write_atomic(&settings_path, &settings_bytes)?;
            crate::settings::save_default_language(&prefix, concrete)?;
            Ok(())
        });
    }

    fn finish_welcome(&mut self) {
        let prefix = self.prefix.clone();
        self.bg_writer.run_job(move || crate::settings::clear_welcome_pending(&prefix));
        self.welcome = None;
        self.enter_mode_active();
        self.revision += 1;
    }

    fn button_test_input(&mut self, input: &Input, dt: f32) {
        if input.pressed(Action::Y) {
            self.button_test.cycle_rumble_mode();
            self.revision += 1;
        }
        if input.pressed(Action::X) {
            self.button_test.cycle_led_pattern();
            self.revision += 1;
        }
        if input.pressed(Action::A) {
            self.button_test.trigger_rumble();
            self.revision += 1;
        }
        if input.held(Action::B) {
            self.test_hold += dt;
            if self.test_hold >= TEST_EXIT_SECONDS {
                self.test_hold = 0.0;
                self.pages.pop();
            }
        } else {
            self.test_hold = 0.0;
        }
    }

    /// Enters PC Gamepad mode (`Page::UsbGamepad`), closing any open drawer.
    pub fn enter_usb_gamepad(&mut self) {
        if self.page() == Page::UsbGamepad {
            return;
        }
        self.redesign.drawer = Drawer::None;
        self.usb_gamepad_hold = 0.0;
        self.pages.push(Page::UsbGamepad);
        self.revision += 1;
    }

    /// Leaves PC Gamepad mode if currently active.
    pub fn exit_usb_gamepad(&mut self) {
        if self.page() != Page::UsbGamepad {
            return;
        }
        self.usb_gamepad_hold = 0.0;
        self.pages.pop();
        self.revision += 1;
    }

    fn usb_gamepad_input(&mut self, input: &Input, dt: f32) {
        if input.held(Action::Select) && input.held(Action::Start) {
            self.usb_gamepad_hold += dt;
            if self.usb_gamepad_hold >= USB_GAMEPAD_EXIT_SECONDS {
                self.exit_usb_gamepad();
            }
        } else {
            self.usb_gamepad_hold = 0.0;
        }
    }

    /// Polls `/run/gizlet/usb-gamepad-request.json` for remote toggles sent by
    /// Gizlet Desktop over `gizlet-usb-relay.service`.
    pub fn poll_usb_gamepad_request(&mut self) {
        self.poll_usb_gamepad_request_from(
            Path::new(gizlet_launcher::usb_gamepad::REQUEST_PATH),
            gizlet_launcher::usb_gamepad::hid_available(),
        );
    }

    pub fn poll_usb_gamepad_request_from(&mut self, req_path: &Path, hid_ready: bool) {
        let Some(req) = gizlet_launcher::usb_gamepad::read_request_from(req_path) else {
            return;
        };
        if req.seq == self.usb_gamepad_request_seq {
            return;
        }
        self.usb_gamepad_request_seq = req.seq;
        if req.active {
            let blocked = self.page() == Page::Welcome
                || self.dialog.is_some()
                || self.keyboard.is_some()
                || self.launching.is_some();
            if !blocked && hid_ready {
                self.enter_usb_gamepad();
            }
        } else if self.page() == Page::UsbGamepad {
            self.exit_usb_gamepad();
        }
    }

    pub fn active_usb_gamepad_host(&self) -> Option<&str> {
        self.snapshot
            .as_ref()
            .and_then(|s| s.active_usb_device_port())
            .and_then(|p| p.relay_host.as_deref())
    }

    pub fn active_usb_gamepad_cable_connected(&self) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|s| s.active_usb_device_port())
            .is_some_and(|p| p.cable_connected)
    }

    pub fn active_usb_gamepad_sharing(&self) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|s| s.active_usb_device_port())
            .is_some_and(|p| p.relay_sharing)
    }

    /// Advances rumble/LED feedback state for `Page::ButtonTest` from analog trigger pulls.
    pub fn step_button_test_feedback(
        &mut self,
        l2_pull: f32,
        r2_pull: f32,
        a_held: bool,
        dt: f32,
    ) -> FeedbackCommand {
        self.button_test.step_feedback(l2_pull, r2_pull, a_held, dt)
    }

    fn on_event(&mut self, event: Event) {
        let l = self.lang();
        match event {
            Event::Snapshot(mut s) => {
                // A report read before the latest change reached the device
                // would move the slider back; the next one reports it.
                if let Some(old) = &self.snapshot {
                    if s.brightness_sets < self.brightness_sent {
                        s.brightness = old.brightness.clone();
                    }
                    if s.volume_sets < self.volume_sent {
                        s.volume = old.volume.clone();
                    }
                }
                if let Some(pending) = self.audio_tuning_pending {
                    if let Some(st) = s.audio_tuning.as_mut() {
                        if st.tuning == st.normalized(pending) {
                            self.audio_tuning_pending = None;
                        } else {
                            st.tuning = st.normalized(pending);
                        }
                    } else {
                        self.audio_tuning_pending = None;
                    }
                }
                if let Ok(w) = &s.wifi {
                    if self.wifi.switching == Some(w.on) {
                        self.wifi.switching = None;
                    }
                    if !w.on || !w.adapter {
                        self.wifi.networks = None;
                        self.wifi.scanning = false;
                    }
                }
                if let Ok(b) = &s.bluetooth {
                    let has_adapter = b.adapter.is_some();
                    if !has_adapter {
                        self.bt.nearby = None;
                        self.bt.scanning = false;
                        self.bt.busy = None;
                    }
                    if bt_remote_adapter_appeared(&mut self.bt_adapter_seen, has_adapter, s.simulated) {
                        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
                        {
                            let prefix = self.prefix.clone();
                            std::thread::spawn(move || {
                                if let Err(error) = gizlet_launcher::bt_remote::ensure_running(&prefix) {
                                    eprintln!("Gizlet launcher: cannot start Bluetooth remote service: {error}");
                                }
                            });
                        }
                    }
                    let old_sink = self
                        .snapshot
                        .as_ref()
                        .and_then(|old| old.bluetooth.as_ref().ok())
                        .and_then(|old| old.active_sink.as_ref())
                        .map(|s| s.sink_name.as_str());
                    let new_sink = b.active_sink.as_ref().map(|s| s.sink_name.as_str());
                    if old_sink != new_sink {
                        self.audio_reset = true;
                    }
                }
                let old_usb_audio = self.snapshot.as_ref().and_then(|old| old.usb_audio.as_ref());
                if old_usb_audio != s.usb_audio.as_ref() {
                    self.audio_reset = true;
                }
                if let Ok(ssh) = &s.ssh {
                    if self.ssh_switching == Some(ssh.on) {
                        self.ssh_switching = None;
                    }
                }
                if let Some((port_id, target)) = &self.usb_port_switching {
                    let settled = match &s.usb_ports {
                        Ok(ports) => ports
                            .iter()
                            .find(|p| p.id == *port_id)
                            .is_none_or(|p| p.mode == *target),
                        Err(_) => true,
                    };
                    if settled {
                        self.usb_port_switching = None;
                    }
                }
                if let Ok(c) = &s.clock {
                    let old_zone = self.snapshot.as_ref().and_then(|old| old.clock.as_ref().ok()).map(|oc| oc.zone.as_str());
                    if old_zone != Some(c.zone.as_str()) {
                        clock::invalidate_tz();
                    }
                    if self.zone_switching.as_deref() == Some(c.zone_selection()) {
                        self.zone_switching = None;
                    }
                }
                // The account lists the device by its hostname: tell it a new one.
                if self.snapshot.as_ref().is_some_and(|old| old.hostname != s.hostname) {
                    self.store.report_device();
                }
                let online = s.has_network();
                if !s.tf2.as_ref().is_some_and(|card| card.target.safe_to_remove()) {
                    self.clear_tf2_safe_toast();
                }
                self.snapshot = Some(*s);
                if self.page() == Page::UsbGamepad
                    && self
                        .snapshot
                        .as_ref()
                        .and_then(|snap| snap.active_usb_device_port())
                        .is_none()
                {
                    self.exit_usb_gamepad();
                }
                if online && !self.was_online {
                    self.online_epoch = self.online_epoch.saturating_add(1);
                    if !self.dropped_gzl_missing_runtime.is_empty() {
                        let retry: Vec<String> = self.dropped_gzl_missing_runtime.keys().cloned().collect();
                        for id in retry {
                            self.dropped_gzl_attempted.remove(&id);
                            self.dropped_gzl_attempt_epoch.remove(&id);
                        }
                        self.dropped_gzl_missing_runtime.clear();
                        self.sync_dropped_gzl_unpacks();
                    }
                }
                self.was_online = online;
            }
            Event::Brightness { value, sets } => {
                if let Some(snap) = &mut self.snapshot {
                    if sets >= self.brightness_sent {
                        snap.brightness = value;
                        snap.brightness_sets = sets;
                    }
                }
            }
            Event::VolumeLevel { value, sets } => {
                if let Some(snap) = &mut self.snapshot {
                    if sets >= self.volume_sent {
                        snap.volume = value;
                        snap.volume_sets = sets;
                    }
                }
            }
            Event::Volume => self.sounds.push((Sfx::Volume, 0.0)),
            Event::WifiNetworks(result) => {
                self.wifi.scanning = false;
                match result {
                    Ok(mut nets) => {
                        nets.sort_by(|a, b| b.signal.cmp(&a.signal));
                        self.wifi.networks = Some(nets);
                    }
                    Err(e) => {
                        self.wifi.networks.get_or_insert_with(Vec::new);
                        self.toast(T::Failed.fmt(l, &[&e]));
                    }
                }
            }
            Event::WifiIpRead { ssid, ip } => self.wifi_ip_read(&ssid, ip),
            Event::WifiIpSaved { ssid, outcome } => self.wifi_ip_saved(&ssid, outcome),
            Event::WifiConnect { ssid, result } => {
                self.wifi.connecting = None;
                match result {
                    Ok(()) => {
                        if let Some(w) = self.welcome.as_mut() {
                            w.wifi_failed_ssid = None;
                        }
                        self.toast(T::WifiConnectedTo.fmt(l, &[&ssid]));
                        self.system.send(Request::Refresh);
                        self.scan();
                    }
                    Err(e) => {
                        if let Some(w) = self.welcome.as_mut() {
                            w.wifi_failed_ssid = Some(ssid.clone());
                        }
                        self.toast(T::WifiConnectFailed.fmt(l, &[&ssid, &e]));
                        // iwd may have saved the profile even if DHCP timed out.
                        self.scan();
                    }
                }
            }
            Event::BtNearby(result) => {
                self.bt.scanning = false;
                match result {
                    Ok(devs) => self.bt.nearby = Some(devs),
                    Err(e) => {
                        self.bt.nearby.get_or_insert_with(Vec::new);
                        self.toast(T::Failed.fmt(l, &[&e]));
                    }
                }
            }
            Event::BtGuidedNearby { result, finished } => {
                if let Some(g) = &mut self.bt_guided {
                    if finished {
                        g.scanning = false;
                    }
                    match result {
                        Ok(devs) => {
                            let prev_addr = g.devices.get(g.focus).map(|d| d.address.clone());
                            g.devices = devs;
                            g.focus = prev_addr
                                .and_then(|a| g.devices.iter().position(|d| d.address == a))
                                .unwrap_or(0)
                                .min(g.devices.len().saturating_sub(1));
                        }
                        Err(e) => {
                            g.scanning = false;
                            self.toast(T::Failed.fmt(l, &[&e]));
                        }
                    }
                }
            }
            Event::BtPasskey(pk) => {
                self.bt_passkey = pk.map(|info| {
                    let opened = self
                        .bt_passkey
                        .as_ref()
                        .filter(|old| old.address == info.address && old.passkey == info.passkey)
                        .map(|old| old.opened)
                        .unwrap_or(self.time);
                    BtPasskeyModal {
                        address: info.address,
                        device_name: info.name,
                        passkey: info.passkey,
                        entered: info.entered,
                        opened,
                    }
                });
            }
            Event::BtAction { address, result } => {
                if self.bt.busy.as_deref() == Some(address.as_str()) {
                    self.bt.busy = None;
                }
                if let Some(g) = &mut self.bt_guided {
                    if g.busy.as_deref() == Some(address.as_str()) {
                        g.busy = None;
                    }
                }
                match result {
                    Ok(()) => {
                        if let Some(nearby) = &mut self.bt.nearby {
                            nearby.retain(|d| !d.address.eq_ignore_ascii_case(&address));
                        }
                        if self.bt_guided.as_ref().is_some() {
                            self.bt_guided = None;
                        }
                        self.bt_remotes = RemoteConfig::load(&self.library.device_dir());
                        self.bt_remote_ipc.send(DaemonCommand::Reload);
                    }
                    Err(e) => self.toast(T::Failed.fmt(l, &[&e])),
                }
            }
            Event::UsbPortSettled => {
                self.usb_port_switching = None;
            }
            Event::UsbPortError { port_id: _, error } => {
                self.usb_port_switching = None;
                match error {
                    crate::system::UsbModeError::CableAttached => {
                        self.dialog = Some(Dialog {
                            title: self.t(T::UsbErrCableAttached).into(),
                            buttons: vec![(self.t(T::Ok).into(), DialogAction::Close)],
                            focus: 0,
                            opened: self.time,
                        });
                    }
                    crate::system::UsbModeError::WifiQuiesceFailed => {
                        self.dialog = Some(Dialog {
                            title: self.t(T::UsbErrQuiesceFailed).into(),
                            buttons: vec![(self.t(T::Ok).into(), DialogAction::Close)],
                            focus: 0,
                            opened: self.time,
                        });
                    }
                    crate::system::UsbModeError::StorageBusy => {
                        self.toast(self.t(T::UsbErrStorageBusy).to_string());
                    }
                    crate::system::UsbModeError::UnsupportedMode => {
                        self.toast(self.t(T::UsbErrUnsupported).to_string());
                    }
                    crate::system::UsbModeError::NoHardware => {
                        self.toast(self.t(T::UsbErrNoHardware).to_string());
                    }
                    crate::system::UsbModeError::Message(msg) => {
                        self.toast(T::Failed.fmt(l, &[&msg]));
                    }
                }
            }
            Event::Tf2Settled { state, result } => {
                use crate::system::tf2::Error;
                let Some(target) = self.tf2_pending.take() else { return };
                if let Some(snap) = &mut self.snapshot {
                    snap.tf2 = state;
                }
                let message = match result {
                    Ok(()) if target.mounted() => T::Tf2Safe,
                    Ok(()) => T::Tf2Mounted,
                    Err(Error::Busy) => T::Tf2Busy,
                    Err(Error::Changed) => T::Tf2Changed,
                    Err(Error::Failed) if target.mounted() => T::Tf2EjectFailed,
                    Err(Error::Failed) => T::Tf2MountFailed,
                };
                self.toast(self.t(message));
            }
            Event::FreqSettled { result } => {
                self.freq_cpu_switching = None;
                self.freq_gpu_switching = None;
                self.freq_ram_switching = None;
                self.freq_resetting = false;
                match result {
                    Ok(()) => {
                        let needs_reboot = self
                            .snapshot
                            .as_ref()
                            .and_then(|s| s.freq.as_ref())
                            .is_some_and(crate::system::FreqState::needs_reboot);
                        if needs_reboot {
                            self.toast(self.t(T::FreqSavedRestart));
                        }
                    }
                    Err(e) => self.toast(T::Failed.fmt(l, &[&e])),
                }
            }
            Event::Failed(e) => {
                self.wifi.switching = None;
                self.bt.busy = None;
                self.bt.scanning = false;
                self.ssh_switching = None;
                self.usb_port_switching = None;
                self.zone_switching = None;
                self.toast(T::Failed.fmt(l, &[&e]));
            }
        }
    }

    fn wifi_ready(&self) -> bool {
        matches!(self.snapshot.as_ref().map(|s| &s.wifi), Some(Ok(w)) if w.on && w.adapter)
    }

    /// True once the focused Settings category has settled (immediately on direct
    /// jump or explicit right-pane entry, or after a brief dwell when scrolling the
    /// sidebar or stepping `L2`/`R2` so flipping past categories never fires bursts
    /// of network/disk work).
    pub(super) fn settings_category_settled(&self, cat: Category) -> bool {
        self.page() == Page::Settings
            && self.focused_category() == cat
            && self.settings_cat_settled_at.is_none_or(|until| self.time >= until)
    }

    /// Looks for networks when the Network page or First-Boot Welcome Setup needs a Wi-Fi list.
    fn auto_scan(&mut self) {
        let welcome_wants_scan = self.page() == Page::Welcome
            && self.welcome.as_ref().is_some_and(|w| {
                matches!(
                    w.stage,
                    WelcomeStage::Welcome { .. }
                        | WelcomeStage::Setup { step: SetupStep::Network, .. }
                )
            });
        let showing = self.settings_category_settled(Category::Wifi) || welcome_wants_scan;
        if showing && self.wifi_ready() && self.wifi.networks.is_none() && !self.wifi.scanning {
            self.scan();
        }
    }

    fn scan(&mut self) {
        if self.wifi_ready() && !self.wifi.scanning {
            self.wifi.scanning = true;
            self.system.send(Request::WifiScan);
        }
    }

    pub fn bt_adapter_present(&self) -> bool {
        matches!(self.snapshot.as_ref().map(|s| &s.bluetooth), Some(Ok(b)) if b.adapter.is_some())
    }

    fn bt_scan(&mut self) {
        if self.bt_adapter_present() && !self.bt.scanning && self.bt.busy.is_none() {
            self.bt.scanning = true;
            self.system.send(Request::BtScan);
        }
    }

    pub fn bt_has_atvv_mic(&self) -> bool {
        matches!(
            self.snapshot.as_ref().map(|s| &s.bluetooth),
            Some(Ok(bt)) if bt.voice_mic().is_some()
        )
    }

    pub fn bt_remote_config_title(&self) -> String {
        let Some(mac) = self.bt_remote_mac.as_deref() else {
            return self.t(T::BtRemoteTitle).into();
        };
        let dev_name = self
            .snapshot
            .as_ref()
            .and_then(|s| s.bluetooth.as_ref().ok())
            .and_then(|bt| bt.devices.iter().find(|d| d.address.eq_ignore_ascii_case(mac)))
            .map(|d| d.name.clone())
            .or_else(|| self.bt_remotes.get(mac).map(|c| c.name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| mac.to_string());
        format!("{dev_name} · {}", self.t(T::BtRemoteTitle))
    }

    fn open_bt_remote_config(&mut self, mac: &str) {
        let canonical = canonical_mac(mac);
        let name = self
            .snapshot
            .as_ref()
            .and_then(|s| s.bluetooth.as_ref().ok())
            .and_then(|bt| bt.devices.iter().find(|d| d.address.eq_ignore_ascii_case(&canonical)))
            .map(|d| d.name.clone())
            .unwrap_or_default();
        self.bt_remotes = RemoteConfig::load(&self.library.device_dir());
        if self.bt_remotes.get(&canonical).is_none() {
            let entry = self.bt_remotes.get_or_insert_mut(&canonical, &name);
            entry.enabled = self
                .snapshot
                .as_ref()
                .and_then(|s| s.bluetooth.as_ref().ok())
                .and_then(|bt| bt.devices.iter().find(|d| d.address.eq_ignore_ascii_case(&canonical)))
                .is_some_and(|d| d.kind == DeviceKind::Remote);
        }
        self.bt_remote_mac = Some(canonical);
        self.focus.item = 0;
        self.push(Page::BtRemoteConfig);
    }

    fn save_bt_remotes(&mut self) {
        if let Err(err) = self.bt_remotes.save(&self.library.device_dir()) {
            self.toast(T::Failed.fmt(self.lang(), &[&err.to_string()]));
            return;
        }
        self.bt_remote_ipc.send(DaemonCommand::Reload);
        self.system.send(Request::Refresh);
        self.revision += 1;
    }

    fn bt_slot_label(&self, slot: GamepadButton) -> &str {
        self.t(match slot {
            GamepadButton::DpadUp => T::BtSlotDpadUp,
            GamepadButton::DpadDown => T::BtSlotDpadDown,
            GamepadButton::DpadLeft => T::BtSlotDpadLeft,
            GamepadButton::DpadRight => T::BtSlotDpadRight,
            GamepadButton::A => T::BtSlotA,
            GamepadButton::B => T::BtSlotB,
            GamepadButton::X => T::BtSlotX,
            GamepadButton::Y => T::BtSlotY,
            GamepadButton::Start => T::BtSlotStart,
            GamepadButton::Select => T::BtSlotSelect,
            GamepadButton::Home => T::BtSlotHome,
            GamepadButton::L1 => T::BtSlotL1,
            GamepadButton::R1 => T::BtSlotR1,
            _ => T::Unknown,
        })
    }

    fn bt_remote_details(&self) -> Vec<Item> {
        const SLOTS: [GamepadButton; 13] = [
            GamepadButton::A,
            GamepadButton::B,
            GamepadButton::Home,
            GamepadButton::Start,
            GamepadButton::Select,
            GamepadButton::DpadUp,
            GamepadButton::DpadDown,
            GamepadButton::DpadLeft,
            GamepadButton::DpadRight,
            GamepadButton::X,
            GamepadButton::Y,
            GamepadButton::L1,
            GamepadButton::R1,
        ];
        let mut items = Vec::new();
        let Some(mac) = self.bt_remote_mac.as_deref() else { return items };
        let cfg = self.bt_remotes.get(mac).cloned().unwrap_or_default();
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();

        items.push(Item::new(ItemId::BtRemoteEnable, t(T::BtRemoteEnable), ItemValue::Toggle(cfg.enabled)));
        if !cfg.enabled {
            return items;
        }

        let preset_label = match cfg.preset {
            RemotePreset::Standard => t(T::BtRemotePresetStandard),
            RemotePreset::Live => t(T::BtRemotePresetLive),
            RemotePreset::Custom => t(T::BtRemotePresetCustom),
        };
        items.push(Item::new(ItemId::BtRemotePreset, t(T::BtRemotePreset), ItemValue::Choice(preset_label)));

        let power_label = match cfg.power_action {
            PowerKeyAction::ScreenToggle => t(T::BtRemotePowerScreen),
            PowerKeyAction::Ignore => t(T::BtRemotePowerIgnore),
            PowerKeyAction::Sleep => t(T::BtRemotePowerSleep),
        };
        items.push(Item::new(ItemId::BtRemotePowerAction, t(T::BtRemotePowerAction), ItemValue::Choice(power_label)));

        let voice_label = match cfg.voice_mode {
            VoiceMode::AtvvDictate => t(T::BtRemoteVoiceDictate),
            VoiceMode::AtvvMic => t(T::BtRemoteVoiceMicOnly),
            VoiceMode::Key => t(T::BtRemoteVoiceKeyOnly),
        };
        items.push(Item::new(ItemId::BtRemoteVoiceMode, t(T::BtRemoteVoiceMode), ItemValue::Choice(voice_label)));

        items.push(Item::section(t(T::BtRemoteKeysSection)));
        for slot in SLOTS {
            let wanted = RemoteTarget::Gamepad(slot);
            let override_str = cfg
                .overrides
                .iter()
                .find(|(_, tgt)| **tgt == wanted)
                .map(|(k, _)| k.clone())
                .unwrap_or_else(|| t(T::BtRemotePresetTag));
            items.push(Item::new(
                ItemId::BtRemoteSlot(slot),
                self.bt_slot_label(slot),
                ItemValue::Choice(override_str),
            ));
        }
        items.push(Item::new(ItemId::BtRemoteResetOverrides, t(T::BtRemoteResetOverrides), ItemValue::Button));
        items
    }

    fn cycle_bt_remote_item(&mut self, id: &ItemId, step: i32) {
        let Some(mac) = self.bt_remote_mac.clone() else { return };
        let name = self
            .snapshot
            .as_ref()
            .and_then(|s| s.bluetooth.as_ref().ok())
            .and_then(|bt| bt.devices.iter().find(|d| d.address.eq_ignore_ascii_case(&mac)))
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let entry = self.bt_remotes.get_or_insert_mut(&mac, &name);
        match id {
            ItemId::BtRemoteEnable => entry.enabled = !entry.enabled,
            ItemId::BtRemotePreset => {
                entry.preset = if step >= 0 {
                    entry.preset.next()
                } else {
                    entry.preset.next().next()
                };
            }
            ItemId::BtRemotePowerAction => {
                entry.power_action = if step >= 0 {
                    entry.power_action.next()
                } else {
                    entry.power_action.next().next()
                };
            }
            ItemId::BtRemoteVoiceMode => {
                entry.voice_mode = if step >= 0 {
                    entry.voice_mode.next()
                } else {
                    entry.voice_mode.next().next()
                };
            }
            _ => return,
        }
        self.save_bt_remotes();
    }

    fn open_bt_learn_modal(&mut self, slot: GamepadButton) {
        let Some(mac) = self.bt_remote_mac.clone() else { return };
        let device_name = self
            .snapshot
            .as_ref()
            .and_then(|s| s.bluetooth.as_ref().ok())
            .and_then(|bt| bt.devices.iter().find(|d| d.address.eq_ignore_ascii_case(&mac)))
            .map(|d| d.name.clone())
            .or_else(|| self.bt_remotes.get(&mac).map(|c| c.name.clone()))
            .unwrap_or_else(|| mac.clone());
        let slot_label = self.bt_slot_label(slot).to_string();
        self.bt_learn = Some(BtLearnModal {
            mac: mac.clone(),
            device_name,
            slot,
            slot_label,
            captured: None,
            button: 2,
            opened: self.time,
        });
        self.bt_remote_ipc.send(DaemonCommand::CaptureStart { mac });
    }

    fn reset_bt_remote_overrides(&mut self) {
        let Some(mac) = self.bt_remote_mac.clone() else { return };
        if let Some(entry) = self.bt_remotes.devices.get_mut(&mac) {
            entry.overrides.clear();
            if entry.preset == RemotePreset::Custom {
                entry.preset = RemotePreset::Standard;
            }
        }
        self.save_bt_remotes();
        self.toast(self.t(T::BtRemoteResetDone));
    }

    fn update_bt_remote(&mut self) {
        let text_session = self.keyboard.as_ref().map(|kb| kb.session_id);
        if text_session != self.bt_text_session {
            self.bt_text_session = text_session;
            self.bt_remote_ipc.send(DaemonCommand::SetTextMode {
                active: text_session.is_some(),
                session_id: text_session.unwrap_or(0),
            });
        }
        while let Some(ev) = self.bt_remote_ipc.try_recv() {
            self.handle_bt_remote_event(ev);
        }
    }

    fn handle_bt_remote_event(&mut self, ev: DaemonEvent) {
        match ev {
            DaemonEvent::Key { mac, code, name, scan } => {
                if let Some(learn) = &mut self.bt_learn {
                    if learn.mac.eq_ignore_ascii_case(&mac) {
                        learn.captured = Some(BtCapturedKey { code, name, scan });
                        learn.button = 0;
                        self.revision += 1;
                    }
                }
            }
            DaemonEvent::VoiceState { state, level } => {
                self.bt_voice = match state.as_str() {
                    "recording" => BtVoiceUi::Recording { level },
                    "transcribing" => BtVoiceUi::Transcribing,
                    _ => BtVoiceUi::Idle,
                };
                self.revision += 1;
            }
            DaemonEvent::Dictation { text, session_id } => {
                if let Some(kb) = &mut self.keyboard {
                    if session_id.is_none_or(|sid| sid == 0 || sid == kb.session_id) {
                        kb.dictate(&text);
                        self.revision += 1;
                    }
                }
            }
            DaemonEvent::DictationError { code, message, session_id } => {
                if session_id.is_some_and(|sid| {
                    sid != 0 && self.keyboard.as_ref().is_none_or(|kb| kb.session_id != sid)
                }) {
                    return;
                }
                let msg = match code.as_str() {
                    "ai_disabled" | "account_required" | "offline" | "rate_limited" | "upstream_error" => {
                        gizlet_launcher::ai::message(&code, self.lang(), "", 0)
                    }
                    _ => message,
                };
                self.toast(msg);
                self.revision += 1;
            }
        }
    }

    fn bt_guided_input(&mut self, input: &Input) {
        let Some(g) = &mut self.bt_guided else { return };
        let mut pair_addr = None;
        let mut rescan = false;
        let mut close = false;
        for &a in &input.pressed {
            match a {
                Action::B => close = true,
                Action::Up if !g.devices.is_empty() => {
                    let n = g.devices.len();
                    g.focus = (g.focus + n - 1) % n;
                }
                Action::Down if !g.devices.is_empty() => {
                    let n = g.devices.len();
                    g.focus = (g.focus + 1) % n;
                }
                Action::Y if !g.scanning && g.busy.is_none() => rescan = true,
                Action::A if g.busy.is_none() => {
                    if g.devices.is_empty() && !g.scanning {
                        rescan = true;
                    } else if let Some(dev) = g.devices.get(g.focus) {
                        pair_addr = Some(dev.address.clone());
                    }
                }
                _ => {}
            }
        }
        if close {
            let cancel_pair = self.bt_guided.as_ref().is_some_and(|g| g.busy.is_some());
            self.system.send(Request::BtGuidedScanStop);
            if cancel_pair {
                self.bt.busy = None;
                self.system.send(Request::BtCancelPair);
            }
            self.bt_guided = None;
        } else if let Some(addr) = pair_addr {
            if let Some(g) = &mut self.bt_guided {
                g.busy = Some(addr.clone());
                g.scanning = false;
            }
            self.bt.busy = Some(addr.clone());
            self.system.send(Request::BtGuidedScanStop);
            self.system.send(Request::BtPair(addr));
        } else if rescan {
            if let Some(g) = &mut self.bt_guided {
                g.devices.clear();
                g.focus = 0;
                g.scanning = true;
            }
            self.system.send(Request::BtGuidedScanStart);
        }
    }

    fn bt_passkey_input(&mut self, input: &Input) {
        if input.pressed(Action::B) {
            self.bt_passkey = None;
            self.bt.busy = None;
            if let Some(g) = &mut self.bt_guided {
                g.busy = None;
            }
            self.system.send(Request::BtCancelPair);
        }
    }

    fn bt_learn_input(&mut self, input: &Input) {
        let Some(learn) = &mut self.bt_learn else { return };
        let mut action_idx = None;
        let mut close = false;
        for &a in &input.pressed {
            match a {
                Action::B => close = true,
                Action::Left | Action::Up => learn.button = (learn.button + 2) % 3,
                Action::Right | Action::Down => learn.button = (learn.button + 1) % 3,
                Action::A => action_idx = Some(learn.button),
                _ => {}
            }
        }
        if close {
            self.bt_learn = None;
            self.bt_remote_ipc.send(DaemonCommand::CaptureStop);
            return;
        }
        if let Some(btn) = action_idx {
            let learn = self.bt_learn.take().unwrap();
            self.bt_remote_ipc.send(DaemonCommand::CaptureStop);
            match btn {
                0 => {
                    if let Some(cap) = learn.captured {
                        let key = if let Some(ref scan) = cap.scan {
                            format!("scan:{scan}")
                        } else {
                            format!("key:{}", cap.code)
                        };
                        let slot_name = learn.slot_label.clone();
                        let entry = self.bt_remotes.get_or_insert_mut(&learn.mac, &learn.device_name);
                        entry.overrides.insert(key.clone(), RemoteTarget::Gamepad(learn.slot));
                        self.save_bt_remotes();
                        let l = self.lang();
                        self.toast(T::BtLearnSaved.fmt(l, &[&key, &slot_name]));
                    } else {
                        // Ignore Confirm if no key pressed yet; keep modal open.
                        self.bt_learn = Some(learn);
                        self.bt_remote_ipc.send(DaemonCommand::CaptureStart {
                            mac: self.bt_remote_mac.clone().unwrap_or_default(),
                        });
                    }
                }
                1 => {
                    let target = RemoteTarget::Gamepad(learn.slot);
                    if let Some(entry) = self.bt_remotes.devices.get_mut(&learn.mac) {
                        entry.overrides.retain(|_, v| *v != target);
                    }
                    self.save_bt_remotes();
                    self.toast(self.t(T::BtLearnCleared));
                }
                _ => {}
            }
        }
    }

    fn nudge_volume(&mut self, step: f32) {
        if let Some(Ok(v)) = self.snapshot.as_ref().map(|s| &s.volume) {
            let v = *v;
            self.slide(&ItemId::Volume, v + step);
        }
    }

    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    pub fn hardware_volume(&mut self, step: u8) {
        let level = f32::from(step) / 20.0;
        self.volume_sent += 1;
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.volume = Ok(level);
        }
        self.system.sync_external_volume(level);
        self.sounds.push((Sfx::Volume, 0.0));
        self.revision += 1;
    }

    pub fn push(&mut self, page: Page) {
        self.pages.push(page);
        if matches!(page, Page::Settings | Page::ServiceDetails) {
            self.focus = SettingsFocus::default();
        }
        self.test_hold = 0.0;
    }

    fn power_dialog(&mut self) {
        let downloading = self.updates.as_ref().is_some_and(Updates::downloading);
        if self.installing_update() && !downloading {
            self.toast(self.t(T::OtaWait));
            return;
        }
        let mut buttons: Vec<(String, DialogAction)> = Vec::new();
        if let Some(s) = &self.snapshot {
            for a in &s.power {
                // gizlet-power does not suspend while the update holds its lock.
                if downloading && *a == PowerAction::Sleep {
                    continue;
                }
                let label = match a {
                    PowerAction::Sleep => T::Sleep,
                    PowerAction::Reboot => T::Reboot,
                    PowerAction::PowerOff => T::PowerOff,
                };
                buttons.push((self.t(label).into(), DialogAction::Power(*a)));
            }
        }
        if buttons.is_empty() {
            return;
        }
        let title = self.t(if downloading { T::OtaPowerCancels } else { T::PowerTitle });
        self.dialog = Some(Dialog { title: title.into(), buttons, focus: 0, opened: self.time });
    }

    /// Cancels the update's download, then restarts or powers off.
    fn power_after_download(&mut self, action: PowerAction) {
        if !self.updates.as_mut().is_some_and(Updates::cancel) {
            self.toast(self.t(T::OtaWait));
            return;
        }
        self.power_after_update = Some(action);
        self.toast(self.t(T::OtaCancelling));
    }

    fn open_library(&mut self) {
        self.grid_tile = 0;
        self.tag_drawer_open = false;
        self.tag_drawer_focus = 0;
        self.maybe_backfill_origin_metadata(10.0);
        self.converge_library_filters();
        self.push(Page::Library);
    }

    fn open_services(&mut self) {
        self.grid_tile = 0;
        self.tag_drawer_open = false;
        self.tag_drawer_focus = 0;
        self.services.asked = f64::NEG_INFINITY;
        self.maybe_backfill_origin_metadata(10.0);
        self.converge_library_filters();
        self.push(Page::Services);
    }

    fn home_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        let n = self.dock().len();
        let slots = self.home_slot_count();
        for &a in &input.pressed {
            match (a, self.home_row) {
                (Action::Down, HomeRow::Tiles) => self.home_row = HomeRow::Buttons,
                (Action::Up, HomeRow::Buttons) if slots > 0 => self.home_row = HomeRow::Tiles,
                (Action::Up, HomeRow::Tiles | HomeRow::Buttons) if self.needs_update_banner() => self.home_row = HomeRow::Banner,
                (Action::Down, HomeRow::Banner) => self.home_row = self.home_row_below_banner(),
                (Action::A, HomeRow::Banner) => return self.update_needing(),
                (Action::B, HomeRow::Banner) => {
                    self.needs_update.dismissed = true;
                    self.home_row = self.home_row_below_banner();
                }
                (Action::Left | Action::Right | Action::L | Action::R, HomeRow::Tiles) if slots > 1 => {
                    let by = match a {
                        Action::Left => -1,
                        Action::Right => 1,
                        Action::L => -(CAROUSEL_JUMP as i32),
                        Action::R => CAROUSEL_JUMP as i32,
                        _ => 0,
                    };
                    self.home_tile = self.step_shelf(SHELF_HOME, self.home_tile, slots, by);
                }
                (Action::Left, HomeRow::Buttons) => self.home_button = (self.home_button + n - 1) % n,
                (Action::Right, HomeRow::Buttons) => self.home_button = (self.home_button + 1) % n,
                (Action::A, HomeRow::Tiles) if slots > 0 => {
                    if self.home_is_view_all() {
                        self.open_library();
                    } else if let Some(package) = self.home_package_at(self.home_tile) {
                        let id = package.id().to_owned();
                        self.launch(&id);
                    }
                    return;
                }
                (Action::Y, HomeRow::Tiles) if slots > 0 => {
                    if let Some(package) = self.home_package_at(self.home_tile) {
                        let (id, kind) = (package.id().to_owned(), package.manifest.kind());
                        self.open_details(id, kind);
                    }
                    return;
                }
                (Action::A, HomeRow::Buttons) => {
                    match self.dock_button() {
                        HomeButton::Library => self.open_library(),
                        HomeButton::Services => self.open_services(),
                        HomeButton::Store => self.open_store(),
                        HomeButton::Settings => self.push(Page::Settings),
                        HomeButton::Power => self.power_dialog(),
                        HomeButton::NowPlaying => self.open_now_playing(),
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    /// Effective runtime platform for `package`, preferring Store `Origin.platform` over
    /// `Manifest.platform` so older packages without manifest platform metadata classify accurately.
    pub fn package_platform<'a>(&'a self, package: &'a apps::App) -> Option<&'a str> {
        self.store
            .origins
            .get(package.id())
            .and_then(|o| o.platform.as_deref())
            .filter(|p| !p.trim().is_empty())
            .or_else(|| package.manifest.platform.as_deref().filter(|p| !p.trim().is_empty()))
    }

    /// Installed platforms for `Page::Library`'s dynamic single-row top bar:
    /// `[All, ...installed]` in canonical [`PlatformFilter::ALL`] order when `>= 2`
    /// distinct platforms are installed; empty (bar hidden) when `< 2`.
    pub fn installed_library_platforms(&self) -> Vec<PlatformFilter> {
        let mut present = Vec::new();
        for &plat in &PlatformFilter::ALL[1..] {
            if self.apps.iter().any(|pkg| {
                pkg.manifest.kind() != apps::Kind::Runtime
                    && !self.is_hidden_from_home(pkg)
                    && plat.matches(self.package_platform(pkg))
            }) {
                present.push(plat);
            }
        }
        if present.len() >= 2 {
            let mut out = Vec::with_capacity(present.len() + 1);
            out.push(PlatformFilter::All);
            out.extend(present);
            out
        } else {
            Vec::new()
        }
    }

    /// Effective platform filter for `Page::Library` (converged to `All` when the
    /// previously selected platform no longer exists or the bar is hidden).
    pub fn effective_library_platform(&self) -> PlatformFilter {
        let tabs = self.installed_library_platforms();
        if tabs.contains(&self.library_platform) {
            self.library_platform
        } else {
            PlatformFilter::All
        }
    }

    /// A Store update can explicitly clear all tags. Only missing tags fall back to the manifest.
    pub(crate) fn package_tags<'a>(&'a self, package: &'a apps::App) -> &'a [String] {
        self.store.origins.get(package.id()).and_then(|o| o.tags.as_deref()).unwrap_or(&package.manifest.tags)
    }

    /// Whether an installed package is a Store Installer (`subcategories = ["installer"]`),
    /// excluded from Home (My Pocket) shelves, grids, lists, and kids mode.
    pub fn is_installer_package(&self, package: &apps::App) -> bool {
        package.manifest.kind() == apps::Kind::App && installer_tagged(self.package_tags(package))
    }

    /// Whether an installed package is an emulator ROM app (managed exclusively in `我的 ROM`).
    pub fn is_emulator_package(&self, package: &apps::App) -> bool {
        package.manifest.kind() == apps::Kind::App && is_emulator_platform(self.package_platform(package))
    }

    /// Whether an installed app is hidden from Home (My Pocket), Library, and Kids mode
    /// (legacy Store installers and emulator ROM apps, which belong in `我的 ROM`).
    pub fn is_hidden_from_home(&self, package: &apps::App) -> bool {
        self.is_installer_package(package) || self.is_emulator_package(package)
    }

    /// Bitmask of [`CANONICAL_TAGS`] matching `package`.
    pub fn package_tag_mask(&self, package: &apps::App) -> u32 {
        let kind = package.manifest.kind();
        if kind == apps::Kind::Runtime {
            return 0;
        }
        let mut mask = 0u32;
        for tag in self.package_tags(package) {
            if let Some(bit) = tag_index(tag, kind) {
                mask |= 1u32 << bit;
            }
        }
        if kind == apps::Kind::App {
            let cat = self.store.origins.get(package.id())
                .and_then(|o| o.category.as_deref())
                .or(package.manifest.category.as_deref());
            if cat == Some("learning") {
                if let Some(bit) = tag_index("learning", kind) {
                    mask |= 1u32 << bit;
                }
            }
        }
        mask
    }

    fn package_card_key(&self, package: &apps::App) -> Option<&'static str> {
        if package.manifest.kind() != apps::Kind::App {
            return None;
        }
        crate::assets::app_card_key(self.package_platform(package), self.package_tags(package))
    }

    /// Canonical tags with `>= 1` matching package on `page` (scoped by active platform on `Library`).
    pub fn available_tags_on(&self, page: Page) -> Vec<(&'static str, usize)> {
        let mut counts = [0usize; CANONICAL_TAGS.len()];
        let want_service = page == Page::Services;
        match page {
            Page::Library => {
                let plat = self.effective_library_platform();
                for pkg in &self.apps {
                    if pkg.manifest.kind() != apps::Kind::Runtime
                        && !self.is_hidden_from_home(pkg)
                        && plat.matches(self.package_platform(pkg))
                    {
                        let mask = self.package_tag_mask(pkg);
                        for (idx, count) in counts.iter_mut().enumerate() {
                            if (mask & (1u32 << idx)) != 0 {
                                *count += 1;
                            }
                        }
                    }
                }
            }
            Page::Services => {
                for svc in self.installed_services() {
                    let mask = self.package_tag_mask(&svc.package);
                    for (idx, count) in counts.iter_mut().enumerate() {
                        if (mask & (1u32 << idx)) != 0 {
                            *count += 1;
                        }
                    }
                }
            }
            _ => return Vec::new(),
        }
        CANONICAL_TAGS
            .iter()
            .enumerate()
            .filter(|(idx, def)| def.service == want_service && counts[*idx] > 0)
            .map(|(idx, def)| (def.id, counts[idx]))
            .collect()
    }

    /// Total packages on `page` in the current platform before tag filtering (used for `All (N)` in the drawer).
    pub fn platform_pool_count_on(&self, page: Page) -> usize {
        match page {
            Page::Library => {
                let plat = self.effective_library_platform();
                self.apps
                    .iter()
                    .filter(|pkg| {
                        pkg.manifest.kind() != apps::Kind::Runtime
                            && !self.is_hidden_from_home(pkg)
                            && plat.matches(self.package_platform(pkg))
                    })
                    .count()
            }
            Page::Services => self.installed_services().len(),
            _ => 0,
        }
    }

    /// Active canonical tag filter on `page`.
    pub fn active_tag_on(&self, page: Page) -> Option<&'static str> {
        match page {
            Page::Library => self.library_tag,
            Page::Services => self.services_tag,
            _ => None,
        }
    }

    /// Keeps platform, tag, and drawer focus valid after installs, removals, or metadata backfills.
    fn converge_library_filters(&mut self) {
        let tabs = self.installed_library_platforms();
        if self.library_platform != PlatformFilter::All && !tabs.contains(&self.library_platform) {
            self.library_platform = PlatformFilter::All;
            self.library_tag = None;
        }
        if let Some(tag) = self.library_tag {
            if !self.available_tags_on(Page::Library).iter().any(|(id, _)| *id == tag) {
                self.library_tag = None;
            }
        }
        if let Some(tag) = self.services_tag {
            if !self.available_tags_on(Page::Services).iter().any(|(id, _)| *id == tag) {
                self.services_tag = None;
            }
        }
        if self.tag_drawer_open {
            let page = self.page();
            if self.platform_pool_count_on(page) == 0 && self.active_tag_on(page).is_none() {
                self.tag_drawer_open = false;
                self.tag_drawer_focus = 0;
            } else {
                let tags = self.available_tags_on(page);
                self.tag_drawer_focus = self.tag_drawer_focus.min(tags.len());
            }
        }
    }

    pub fn grid_packages(&self) -> impl Iterator<Item = &apps::App> {
        self.grid_packages_on(self.page())
    }

    pub fn grid_packages_on(&self, page: Page) -> impl Iterator<Item = &apps::App> {
        let plat = if page == Page::Library { Some(self.effective_library_platform()) } else { None };
        let tag_mask = self
            .active_tag_on(page)
            .and_then(|id| CANONICAL_TAGS.iter().position(|def| def.id == id))
            .map(|bit| 1u32 << bit);
        let ready = self.apps.iter().filter(move |package| {
            page == Page::Library
                && package.manifest.kind() != apps::Kind::Runtime
                && !self.is_hidden_from_home(package)
                && plat.is_none_or(|f| f.matches(self.package_platform(package)))
                && tag_mask.is_none_or(|bit| (self.package_tag_mask(package) & bit) != 0)
                && self.app_playability(package.id()).sort_tier() == 0
        });
        let offline = self.apps.iter().filter(move |package| {
            page == Page::Library
                && package.manifest.kind() != apps::Kind::Runtime
                && !self.is_hidden_from_home(package)
                && plat.is_none_or(|f| f.matches(self.package_platform(package)))
                && tag_mask.is_none_or(|bit| (self.package_tag_mask(package) & bit) != 0)
                && self.app_playability(package.id()).sort_tier() == 1
        });
        let missing = self.apps.iter().filter(move |package| {
            page == Page::Library
                && package.manifest.kind() != apps::Kind::Runtime
                && !self.is_hidden_from_home(package)
                && plat.is_none_or(|f| f.matches(self.package_platform(package)))
                && tag_mask.is_none_or(|bit| (self.package_tag_mask(package) & bit) != 0)
                && self.app_playability(package.id()).sort_tier() >= 2
        });
        let services = if page == Page::Services { self.installed_services() } else { &[] };
        let services = services
            .iter()
            .map(|service| &service.package)
            .filter(move |package| tag_mask.is_none_or(|bit| (self.package_tag_mask(package) & bit) != 0));
        ready.chain(offline).chain(missing).chain(services)
    }

    /// Display kind label for an installed package's details (`Game`, `App`, or `Background Service`).
    /// The Store's category for it wins over its manifest's.
    pub fn package_kind_label(&self, package: &apps::App) -> T {
        if package.manifest.kind() == apps::Kind::Service {
            return T::StoreService;
        }
        if self.is_game(package) {
            T::StoreGame
        } else {
            T::StoreApp
        }
    }

    /// True when an installed app's effective category (Store origin or manifest) is `"game"`.
    pub fn is_game(&self, package: &apps::App) -> bool {
        if package.manifest.kind() != apps::Kind::App {
            return false;
        }
        let origin = self.store.origins.get(package.id());
        origin
            .and_then(|origin| origin.category.as_deref())
            .or(package.manifest.category.as_deref())
            == Some("game")
    }

    pub fn grid_package(&self) -> Option<&apps::App> {
        self.grid_packages().nth(self.grid_tile)
    }

    fn refocus_grid(&mut self, id: Option<&str>) {
        let index = id.and_then(|id| self.grid_packages().position(|package| package.id() == id));
        self.grid_tile = index.unwrap_or_else(|| self.grid_tile.min(self.grid_packages().count().saturating_sub(1)));
    }

    fn grid_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        for &action in &input.pressed {
            let page = self.page();
            if self.tag_drawer_open {
                let tags = self.available_tags_on(page);
                let row_count = 1 + tags.len();
                self.tag_drawer_focus = self.tag_drawer_focus.min(row_count - 1);
                match action {
                    Action::B | Action::X => {
                        self.tag_drawer_open = false;
                        self.revision += 1;
                        return;
                    }
                    Action::Up => {
                        self.tag_drawer_focus = self.tag_drawer_focus.saturating_sub(1);
                    }
                    Action::Down => {
                        if self.tag_drawer_focus + 1 < row_count {
                            self.tag_drawer_focus += 1;
                        }
                    }
                    Action::L => {
                        self.tag_drawer_focus = self.tag_drawer_focus.saturating_sub(5);
                    }
                    Action::R => {
                        self.tag_drawer_focus = (self.tag_drawer_focus + 5).min(row_count - 1);
                    }
                    Action::A => {
                        let focused_id = self.grid_package().map(|p| p.id().to_owned());
                        let chosen = if self.tag_drawer_focus == 0 {
                            None
                        } else {
                            tags.get(self.tag_drawer_focus - 1).map(|(id, _)| *id)
                        };
                        match page {
                            Page::Library => self.library_tag = chosen,
                            Page::Services => self.services_tag = chosen,
                            _ => {}
                        }
                        self.tag_drawer_open = false;
                        self.grid_tile = focused_id
                            .as_deref()
                            .and_then(|id| self.grid_packages().position(|p| p.id() == id))
                            .unwrap_or(0);
                        self.revision += 1;
                        return;
                    }
                    Action::Y => {
                        let focused_id = self.grid_package().map(|p| p.id().to_owned());
                        match page {
                            Page::Library => self.library_tag = None,
                            Page::Services => self.services_tag = None,
                            _ => {}
                        }
                        self.tag_drawer_open = false;
                        self.grid_tile = focused_id
                            .as_deref()
                            .and_then(|id| self.grid_packages().position(|p| p.id() == id))
                            .unwrap_or(0);
                        self.revision += 1;
                        return;
                    }
                    _ => {}
                }
                continue;
            }

            if page == Page::Library && matches!(action, Action::L | Action::R) {
                let tabs = self.installed_library_platforms();
                if !tabs.is_empty() {
                    let cur = tabs.iter().position(|&p| p == self.effective_library_platform()).unwrap_or(0) as isize;
                    let delta = if action == Action::L { -1 } else { 1 };
                    let next = (cur + delta).clamp(0, (tabs.len() - 1) as isize) as usize;
                    if tabs[next] != self.library_platform {
                        self.library_platform = tabs[next];
                        self.library_tag = None;
                        self.grid_tile = 0;
                        self.revision += 1;
                    }
                    continue;
                }
            }

            let count = self.grid_packages().count();
            match action {
                Action::B => {
                    self.pages.pop();
                    return;
                }
                Action::X => {
                    let tags = self.available_tags_on(page);
                    let active = self.active_tag_on(page);
                    if count == 0 && tags.is_empty() && active.is_none() {
                        self.toast(self.t(T::NoTagsAvailable));
                    } else {
                        if tags.is_empty() {
                            self.maybe_backfill_origin_metadata(5.0);
                        }
                        self.tag_drawer_focus = active
                            .and_then(|t| tags.iter().position(|(id, _)| *id == t))
                            .map_or(0, |idx| idx + 1);
                        self.tag_drawer_open = true;
                        self.revision += 1;
                    }
                    return;
                }
                Action::Up | Action::Down | Action::Left | Action::Right | Action::L | Action::R if count > 0 => {
                    self.grid_tile = grid_step_by(self.grid_tile, count, action, GRID_COLUMNS, GRID_PAGE_SIZE);
                }
                Action::Y | Action::A if count > 0 => {
                    if let Some(package) = self.grid_package() {
                        let (id, kind) = (package.id().to_owned(), package.manifest.kind());
                        match (action, self.page()) {
                            (Action::Y, _) => self.open_details(id, kind),
                            (_, Page::Services) => self.open_service(id),
                            _ => self.launch(&id),
                        }
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn open_store(&mut self) {
        self.store.enter(self.time);
        if self.services.list.is_none() {
            self.services.asked = f64::NEG_INFINITY;
        }
        self.push(Page::Store);
    }

    /// What kind of gizlet with this ID is installed, if any.
    pub fn installed_kind(&self, id: &str) -> Option<apps::Kind> {
        if self.apps.iter().any(|app| app.id() == id) {
            Some(apps::Kind::App)
        } else if self.installed_services().iter().any(|service| service.id() == id) {
            Some(apps::Kind::Service)
        } else if self.runtimes.iter().any(|rt| rt.package.id() == id) {
            Some(apps::Kind::Runtime)
        } else {
            None
        }
    }

    /// What the open Store page offers for its gizlet.
    pub fn store_offers(&self) -> Vec<Offer> {
        let id = self.store.detail.as_ref().and_then(|d| d.summary()).map(|s| s.id.as_str());
        let installed = id.and_then(|id| self.installed_kind(id));
        let mut offers = self.store.offers(installed);
        if !self.kids && installed == Some(apps::Kind::App) {
            if let Some(pkg) = id.and_then(|id| self.apps.iter().find(|a| a.id() == id)) {
                let manageable = !launcher::declared(pkg).is_empty()
                    || self.is_hidden_from_home(pkg)
                    || self.is_launcher_candidate(pkg)
                    || !pkg.manifest.assets.is_empty();
                if manageable && !offers.contains(&Offer::Manage) {
                    if let Some(pos) = offers.iter().position(|o| matches!(o, Offer::Open)) {
                        offers.insert(pos + 1, Offer::Manage);
                    }
                }
            }
        }
        offers
    }

    /// Takes in what the Store's workers finished.
    fn update_store(&mut self) {
        // Always advance the Store clock before the idle fast-path so freshness
        // windows and retry backoffs never freeze while the Store is idle.
        self.store.set_clock(self.time);
        if !self.store.has_poll_work() {
            return;
        }
        let focused = matches!(
            self.focused_category(),
            Category::Store | Category::Downloads | Category::Runtimes
        )
        .then(|| self.focused_item())
        .flatten();
        let home_focused = self.home_at_focus();
        let home_grid_id = self.home_grid_focused_id();
        let focused_downloading = (self.page() == Page::Home).then(|| {
            if self.home_on_shelf() {
                self.home_shelf_items().get(self.home_tile).and_then(|item| match item {
                    HomeItem::Downloading(job, _) => Some(job.id.clone()),
                    HomeItem::Unpacking(item, _) => Some(item.id.clone()),
                    HomeItem::Installed(pkg) if self.store.unpack_job_for(pkg.id()).is_some() => {
                        Some(pkg.id().to_owned())
                    }
                    HomeItem::Installed(_) => None,
                })
            } else {
                self.home_grid_focused_item().and_then(|item| match item {
                    HomeItem::Downloading(job, _) => Some(job.id.clone()),
                    HomeItem::Unpacking(item, _) => Some(item.id.clone()),
                    HomeItem::Installed(pkg) if self.store.unpack_job_for(pkg.id()).is_some() => {
                        Some(pkg.id().to_owned())
                    }
                    HomeItem::Installed(_) => None,
                })
            }
        }).flatten();
        let grid_id = matches!(self.page(), Page::Library | Page::Services)
            .then(|| self.grid_package().map(|package| package.id().to_owned()))
            .flatten();
        let lang = self.lang();
        self.store.set_clock(self.time);
        self.store.grid_cols = self.display_cols();
        let (notes, changed) = self.store.poll_with_search(&self.redesign.search, lang);
        if self.page() != Page::Settings {
            if let Some(signing_in) = self.store.signing_in.as_mut() {
                signing_in.qr = false;
            }
        }
        if changed {
            self.revision += 1;
            self.refocus(focused);
            self.converge_library_filters();
            self.refocus_home(home_focused.as_deref());
            self.refocus_home_grid(home_grid_id.as_deref());
            if matches!(self.page(), Page::Library | Page::Services) {
                self.refocus_grid(grid_id.as_deref());
            }
            if self.page() == Page::Roms {
                self.rebuild_roms_games(None);
            }
        }
        let offers = self.store_offers().len();
        self.store.clamp_detail(offers);
        let l = self.lang();
        let mut refresh_apps = false;
        let mut installed_any = false;
        for note in notes {
            match note {
                Note::Cancelled { id, name } => {
                    self.store_last_error = Some(format!("cancelled: {name}"));
                    self.on_rom_install_cancelled(&id);
                    self.toast(T::StoreCancelled.fmt(l, &[&name]));
                }
                Note::Installed { id, name, kind, updated } => {
                    self.services.asked = f64::NEG_INFINITY;
                    refresh_apps = true;
                    installed_any = true;
                    self.on_rom_install_succeeded(&id);
                    let text = match (updated, kind) {
                        (true, _) => T::StoreUpdated.fmt(l, &[&name]),
                        (false, apps::Kind::Service) => T::StoreServiceInstalled.fmt(l, &[&name]),
                        (false, apps::Kind::App | apps::Kind::Runtime) => T::StoreInstalled.fmt(l, &[&name]),
                    };
                    self.toast(text);
                }
                Note::Unpacked { id, name } => {
                    self.dropped_gzl_missing_runtime.remove(&id);
                    self.dropped_gzl_attempted.remove(&id);
                    self.dropped_gzl_attempt_epoch.remove(&id);
                    refresh_apps = true;
                    installed_any = true;
                    self.toast(T::StoreUnpacked.fmt(l, &[&name]));
                }
                Note::UnpackMissingRuntime { id, name, runtimes } => {
                    self.handle_unpack_missing_runtime(id, name, runtimes);
                }
                Note::UnpackFailed { name, message } => {
                    self.store_last_error = Some(format!("unpack failed: {message}"));
                    self.toast(T::DroppedGzlUnpackFailed.fmt(l, &[&name, &message]));
                }
                Note::Removed(name) => {
                    self.services.asked = f64::NEG_INFINITY;
                    refresh_apps = true;
                    if !self.pending_clear_shared.is_empty() {
                        let done: Vec<String> = self
                            .pending_clear_shared
                            .iter()
                            .filter(|id| self.library.get(id).is_err())
                            .cloned()
                            .collect();
                        for id in done {
                            self.pending_clear_shared.remove(&id);
                            let _ = self.library.remove_shared_data(&id);
                        }
                    }
                    self.toast(T::StoreRemoved.fmt(l, &[&name]));
                }
                Note::ChannelSet { name, channel } => {
                    refresh_apps = true;
                    let key = match channel {
                        gizlet_launcher::store::Channel::Stable => T::ChannelNowStable,
                        gizlet_launcher::store::Channel::Dev => T::ChannelNowDev,
                    };
                    self.toast(key.fmt(l, &[&name]));
                }
                Note::JobFailed { id, error } => {
                    self.store_last_error = Some(error.to_string());
                    self.toast(store_error(l, &error));
                    self.on_rom_install_failed(&id);
                }
                Note::Failed(error) => {
                    self.store_last_error = Some(error.to_string());
                    self.toast(store_error(l, &error));
                }
                Note::SignedIn(who) => {
                    self.toast(T::StoreSignedIn.fmt(l, &[&who]));
                    // Wi-Fi Access is on once the handheld is signed in, until switched off.
                    if cfg!(feature = "gizlet-os") {
                        self.remote.set(true);
                    }
                }
                Note::SignInFailed(error) => self.toast(match error.code() {
                    Some("expired_token") => T::StoreSignInExpired.get(l).to_string(),
                    Some("access_denied") => T::StoreSignInDenied.get(l).to_string(),
                    _ => store_error(l, &error),
                }),
                Note::SignedOut => self.toast(T::StoreSignedOut.get(l).to_string()),
                Note::RequestQueued { file, name } => {
                    self.forget_request(&file);
                    self.toast(T::ConfirmInstallQueued.fmt(l, &[&name]));
                }
                Note::RequestRefused { file, name } => {
                    self.forget_request(&file);
                    self.toast(T::ConfirmInstallService.fmt(l, &[&name]));
                }
                Note::RequestFailed { file, error } => {
                    self.forget_request(&file);
                    self.toast(store_error(l, &error));
                }
                // A link opens its page from where it was entered: the Store or its search.
                Note::Open(repo) if matches!(self.page(), Page::Store | Page::StoreSearch) => {
                    self.store.open(&repo, None);
                    self.push(Page::StoreDetail);
                }
                Note::Open(_) => {}
            }
        }
        if installed_any {
            if let Some(id) = focused_downloading.filter(|id| self.store.job_for_id(id).is_none()) {
                self.pending_install_focus = Some(id);
            }
        }
        if refresh_apps {
            self.force_apps_refresh();
        }
    }

    /// Called after presenting a frame. A cached backdrop or a banner hidden
    /// behind another surface must not consume the once-per-boot notices.
    pub fn notice_presented(&mut self, visible: bool) {
        if !visible || self.kids || self.redesign.drawer != Drawer::None || self.is_launching()
            || self.dialog.is_some() || self.keyboard.is_some() || self.remote.qr || self.sign_in_qr_open()
            || self.cast_pin.is_some() || self.bt_guided.is_some() || self.bt_passkey.is_some() || self.bt_learn.is_some()
        {
            self.inbox.summary_since = None;
            return;
        }
        if self.settings_category_settled(Category::Store) {
            self.dismiss_inbox_summary();
        } else if self.home_on_shelf() && matches!(self.inbox_banner(), Some(InboxBanner::Finished { .. })) {
            let plan = self
                .inbox
                .state
                .as_ref()
                .and_then(|s| s.results.as_ref())
                .map(|r| r.plan.clone());
            if plan.is_some() && self.inbox_summary_toasted != plan {
                self.inbox_summary_toasted = plan;
                if let Some((text, _, _)) = self.inbox_banner_text() {
                    self.toast(text);
                }
            }
            let since = *self.inbox.summary_since.get_or_insert(self.time);
            if self.time - since >= INBOX_SUMMARY_SECONDS && self.home_row != HomeRow::Banner {
                self.dismiss_inbox_summary();
            }
        } else if self.home_on_shelf() && !self.needs_update.shown && self.needs_update_banner() {
            self.needs_update.shown = true;
            self.needs_update.mark(NEEDS_UPDATE_SHOWN);
        }
    }

    /// Keep inbox state current via the resident filesystem watcher.
    fn update_inbox(&mut self) {
        let actively_applying = self.inbox.state.as_ref().is_some_and(|s| s.applying);
        let periodic = if cfg!(target_os = "linux") && !cfg!(test) {
            // Linux inotify watches `/run/gizlet-inbox/` live progress directly;
            // keep only a slow safety fallback poll while applying.
            actively_applying && self.time - self.inbox.checked >= 3.0
        } else if actively_applying {
            self.time - self.inbox.checked >= 0.35
        } else {
            self.time - self.inbox.checked >= INBOX_REFRESH
        };
        if self.inbox.work.is_none() && (self.inbox.state.is_none() || periodic) {
            self.inbox.checked = self.time;
            self.inbox.work = Some(());
            self.fs_watch.check_inbox(self.library.profile().to_path_buf());
        }
    }

    /// Takes in what the inbox changed: the apps and services it installed or removed.
    fn adopt_inbox_changes(&mut self) {
        let prefix = self.prefix.clone();
        let profile = self.library.profile().to_path_buf();
        self.bg_writer.run_job(move || {
            inbox::discard_legacy_stars(&prefix, Some(&profile));
            Ok(())
        });
        self.services.asked = f64::NEG_INFINITY;
        let _ = self.sync_pending_ota_state();
        if self.snapshot.as_ref().and_then(|s| s.freq.as_ref()).is_some() {
            self.system.send(Request::RefreshFreq);
        }
        self.force_apps_refresh();
    }

    fn dismiss_inbox_summary(&mut self) {
        let Some(plan) = self.inbox.state.as_ref().and_then(|state| state.results.as_ref()).map(|results| results.plan.clone()) else { return };
        if self.inbox.seen.as_deref() == Some(plan.as_str()) || !matches!(self.inbox_banner(), Some(InboxBanner::Finished { .. })) {
            return;
        }
        let prefix = self.prefix.clone();
        let plan_for_disk = plan.clone();
        self.bg_writer.run_job(move || {
            inbox::mark_summary_seen(&prefix, &plan_for_disk)
                .map_err(|e| std::io::Error::other(e.to_string()))
        });
        self.inbox.seen = Some(plan);
        self.inbox.summary_since = None;
        self.revision += 1;
    }

    /// What Home's banner says about the changes from a computer, if anything: their progress
    /// while they are made, then a summary until it has been shown.
    pub fn inbox_banner(&self) -> Option<InboxBanner> {
        let state = self.inbox.state.as_ref()?;
        if let Some((done, total)) = state.progress() {
            return Some(InboxBanner::Applying { done, total });
        }
        let results = state.results.as_ref()?;
        if !state.this_boot || state.applying || self.inbox.seen.as_deref() == Some(results.plan.as_str()) {
            return None;
        }
        use inbox::Status;
        Some(InboxBanner::Finished {
            done: results.count(Status::Done),
            failed: results.count(Status::Rejected),
            waiting: results.count(Status::Deferred),
            unstarred: results.unstarred(),
        })
    }

    /// The text of Home's banner, how far the changes are, and whether some were not made.
    pub fn inbox_banner_text(&self) -> Option<(String, Option<f32>, bool)> {
        let lang = self.lang();
        Some(match self.inbox_banner()? {
            InboxBanner::Applying { done, total } => {
                (T::InboxBannerApplying.fmt(lang, &[&done.to_string(), &total.to_string()]), Some(done as f32 / total.max(1) as f32), false)
            }
            InboxBanner::Finished { failed: 0, waiting: 0, unstarred: 0, .. } => (self.t(T::InboxBannerDone).to_string(), None, false),
            InboxBanner::Finished { done, failed: 0, waiting: 0, unstarred } => {
                (T::InboxBannerUnstarred.fmt(lang, &[&done.to_string(), &unstarred.to_string()]), None, true)
            }
            InboxBanner::Finished { done, failed, waiting, .. } => {
                (T::InboxBannerSome.fmt(lang, &[&done.to_string(), &(failed + waiting).to_string()]), None, true)
            }
        })
    }

    /// Settings → Store: each change from a computer and how it ended.
    fn inbox_items(&self, items: &mut Vec<Item>) {
        let Some(state) = &self.inbox.state else { return };
        let plan = state.plan();
        let newer = matches!(state.pending, inbox::Pending::Newer { .. });
        if state.results.is_none() && plan.is_none() && !newer {
            return;
        }
        let lang = self.lang();
        items.push(Item::section(self.t(T::InboxSection)));
        if newer {
            items.push(Item::notice(self.t(T::InboxNeedsUpdate), self.t(T::InboxNeedsUpdateBody)));
        }
        let results = state.results.as_ref();
        let from = results.map(|results| results.from.as_str()).or(plan.map(|plan| plan.from.as_str())).filter(|from| !from.is_empty());
        let from = from.map(|from| T::InboxFrom.fmt(lang, &[from])).unwrap_or_default();
        if let Some((done, total)) = state.progress() {
            items.push(Item::new(ItemId::None, T::InboxApplying.fmt(lang, &[&done.to_string(), &total.to_string()]), ItemValue::Busy));
        } else if let Some(results) = results {
            use inbox::Status;
            let (done, not) = (results.count(Status::Done), results.count(Status::Rejected) + results.count(Status::Deferred));
            let unstarred = results.unstarred();
            if not == 0 && unstarred == 0 {
                items.push(Item::notice(T::InboxSummaryDone.fmt(lang, &[&done.to_string()]), from.clone()));
            } else if not == 0 {
                items.push(Item::notice(T::InboxSummaryUnstarred.fmt(lang, &[&done.to_string(), &unstarred.to_string()]), from.clone()));
            } else {
                items.push(Item::notice(T::InboxSummarySome.fmt(lang, &[&done.to_string(), &not.to_string()]), from.clone()));
            }
        }
        // The waiting plan's changes when the results are its own, else the results'.
        let outcomes = results.map(|results| results.results.as_slice()).unwrap_or_default();
        match plan.filter(|plan| results.is_none_or(|results| results.plan == plan.id)) {
            Some(plan) => {
                for (i, change) in plan.changes.iter().enumerate() {
                    let (version, tag) = match change {
                        inbox::Change::Install(install) => (Some(install.version.as_str()), None),
                        inbox::Change::System { tag, .. } => (None, Some(tag.as_str())),
                        _ => (None, None),
                    };
                    items.push(self.inbox_item(state, change.op(), change.id(), version, tag, outcomes.get(i)));
                }
            }
            None => {
                for outcome in outcomes {
                    items.push(self.inbox_item(state, &outcome.op, outcome.id.as_deref(), outcome.version.as_deref(), outcome.tag.as_deref(), Some(outcome)));
                }
            }
        }
    }

    fn inbox_item(&self, state: &inbox::State, op: &str, id: Option<&str>, version: Option<&str>, tag: Option<&str>, outcome: Option<&inbox::Outcome>) -> Item {
        use inbox::{Code, Status};
        let lang = self.lang();
        // Installed programs by their manifest as last scanned, never waiting for an install in progress.
        let name = id.map(|id| {
            self.apps.iter().chain(self.installed_services().iter().map(|service| &service.package))
                .find(|package| package.id() == id)
                .map_or_else(|| state.name(id, self.lang_code()), |package| package.manifest.name_for(self.lang_code()).to_owned())
        }).unwrap_or_default();
        let label = match op {
            "install" => T::InboxInstall.fmt(lang, &[&[name.as_str(), version.unwrap_or("")].join(" ").trim_end().to_string()]),
            "uninstall" => T::InboxUninstall.fmt(lang, &[&name]),
            "system" => T::InboxSystem.fmt(lang, &[tag.unwrap_or("")]),
            other => [other, name.as_str()].join(" ").trim().to_string(),
        };
        let value = match outcome {
            None => T::InboxStatusWaiting,
            Some(outcome) => match (outcome.status, outcome.code) {
                (Status::Done, Some(Code::Star)) => T::InboxStatusNotStarred,
                (Status::Done, _) if op == "system" && outcome.message.is_none() => T::InboxStatusRestart,
                (Status::Done, _) if op == "system" => T::InboxStatusCurrent,
                (Status::Done, _) => T::InboxStatusDone,
                (Status::Deferred, _) => T::InboxStatusDeferred,
                (Status::Rejected, code) => match code.unwrap_or(Code::Failed) {
                    Code::Checksum => T::InboxCodeChecksum,
                    Code::Target => T::InboxCodeTarget,
                    Code::Tier => T::InboxCodeTier,
                    Code::Id => T::InboxCodeId,
                    Code::Origin => T::InboxCodeOrigin,
                    Code::Signature => T::InboxCodeSignature,
                    Code::Space => T::InboxCodeSpace,
                    Code::Running => T::InboxCodeRunning,
                    Code::Invalid => T::InboxCodeInvalid,
                    Code::Missing => T::InboxCodeMissing,
                    Code::Failed | Code::Star => T::InboxCodeFailed,
                },
            },
        };
        Item::info(label, self.t(value))
    }

    fn store_search_keyboard(&mut self) {
        let current = self.store.search.as_ref().map_or("", |search| search.query.as_str());
        self.keyboard = Some(Keyboard::text(self.t(T::StoreSearchTitle).into(), keyboard::Purpose::StoreSearch, current));
    }

    fn store_link_dialog(&mut self, mode: keyboard::StoreLink) {
        let buttons = vec![
            (self.t(T::StoreLinkGithub).into(), DialogAction::StoreLink(keyboard::StoreLink::Github)),
            (self.t(T::StoreLinkShortId).into(), DialogAction::StoreLink(keyboard::StoreLink::ShortId)),
        ];
        self.dialog = Some(Dialog {
            title: self.t(T::StoreLinkTitle).into(),
            buttons,
            focus: usize::from(mode == keyboard::StoreLink::ShortId),
            opened: self.time,
        });
    }

    fn open_store_card(&mut self, card: gizlet_launcher::store::Summary) {
        self.store.open(&card.repo.clone(), Some(card));
        self.push(Page::StoreDetail);
    }

    fn store_input(&mut self, input: &Input) {
        self.store.set_clock(self.time);
        for &action in &input.pressed {
            match action {
                Action::B => {
                    self.pages.pop();
                    return;
                }
                Action::Y => return self.store_search_keyboard(),
                Action::X => return self.store_link_dialog(keyboard::StoreLink::Github),
                Action::Up | Action::Down | Action::Left | Action::Right | Action::L | Action::R | Action::L2 | Action::R2 => {
                    self.store.move_home(action, STORE_COLUMNS)
                }
                Action::A if self.store.bar_focused => {
                    if self.store.shown().is_some_and(|row| row.slots() > 0) {
                        self.store.bar_focused = false;
                    } else {
                        match self.store.active_catalog_status() {
                            storefront::CatalogStatus::Failed(gizlet_launcher::store::Error::Offline) => self.open_wifi_settings(),
                            storefront::CatalogStatus::Failed(_) => self.store.retry_active_catalog(),
                            _ => {}
                        }
                    }
                    return;
                }
                Action::A if self.store.update_all_focused() => {
                    match self.store.upgrade_all(self.lang_code()) {
                        Ok(1) => self.toast(self.t(T::StoreUpdateQueued)),
                        Ok(queued) if queued > 1 => self.toast(T::StoreUpdatesQueued.fmt(self.lang(), &[&queued.to_string()])),
                        Ok(_) => {}
                        Err(error) => self.toast(store_error(self.lang(), &error)),
                    }
                    return;
                }
                Action::A => {
                    if let Some(card) = self.store.focused().cloned() {
                        return self.open_store_card(card);
                    }
                    if self.store.rows.is_empty() {
                        match &self.store.home {
                            storefront::Load::Failed(gizlet_launcher::store::Error::Offline) => self.open_wifi_settings(),
                            storefront::Load::Failed(_) => self.store.reload(self.time),
                            _ => {}
                        }
                    } else {
                        match self.store.active_catalog_status() {
                            storefront::CatalogStatus::Failed(gizlet_launcher::store::Error::Offline) => self.open_wifi_settings(),
                            storefront::CatalogStatus::Failed(_) => self.store.retry_active_catalog(),
                            _ => {}
                        }
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    fn open_wifi_settings(&mut self) {
        self.push(Page::Settings);
        self.focus.category = self.categories().iter().position(|c| *c == Category::Wifi).unwrap_or(0);
    }

    fn store_detail_input(&mut self, input: &Input) {
        let offers = self.store_offers();
        for &action in &input.pressed {
            let Some(detail) = self.store.detail.as_mut() else { return };
            if let Some(link) = detail.qr {
                let links = detail.data.ready().map_or(0, |d| d.follow_links().len());
                match action {
                    Action::Left | Action::L => detail.qr = Some(link.saturating_sub(1)),
                    Action::Right | Action::R => detail.qr = Some((link + 1).min(links.saturating_sub(1))),
                    Action::A | Action::B | Action::Start => detail.qr = None,
                    _ => {}
                }
                if let Some(link) = detail.qr {
                    detail.focus = DetailFocus::Links(link);
                }
                continue;
            }
            if let Some(shot) = detail.viewer {
                let shots = detail.data.ready().map_or(0, |d| d.device_screenshots.len());
                match action {
                    Action::Left | Action::L => detail.viewer = Some(shot.saturating_sub(1)),
                    Action::Right | Action::R => detail.viewer = Some((shot + 1).min(shots.saturating_sub(1))),
                    Action::A | Action::B | Action::Start => detail.viewer = None,
                    _ => {}
                }
                if let Some(shot) = detail.viewer {
                    detail.focus = DetailFocus::Shots(shot);
                }
                self.store.want_shown();
                continue;
            }
            match action {
                Action::B => {
                    self.pages.pop();
                    if self.page() != Page::StoreDetail {
                        self.store.close_detail();
                    }
                    if matches!(self.page(), Page::Store | Page::Roms) && self.redesign.quick_list {
                        self.redesign.drawer = Drawer::Search;
                        self.redesign.search.focus_list = true;
                    }
                    return;
                }
                Action::Up | Action::Down | Action::Left | Action::Right => self.store.move_detail(action, offers.len()),
                Action::A => match detail.focus {
                    DetailFocus::Shots(i) => {
                        detail.viewer = Some(i);
                        self.store.want_shown();
                    }
                    DetailFocus::Actions(i) => {
                        if let Some(offer) = offers.get(i).cloned() {
                            self.store_offer(offer);
                        }
                        return;
                    }
                    DetailFocus::Links(i) => detail.qr = Some(i),
                    DetailFocus::About => {}
                },
                Action::Start => {
                    if let Some(summary) = detail.summary().cloned() {
                        if self.installed_package(&summary.id).is_none() {
                            if let Some(rom_game) = self
                                .roms
                                .all_playable_games
                                .iter()
                                .find(|g| g.id == summary.id)
                                .cloned()
                            {
                                self.activate_rom_game(rom_game);
                                return;
                            }
                        }
                        self.launch_store_summary(&summary);
                    } else {
                        // Pinned downloads can open before their Store metadata arrives.
                        let fallback = if matches!(detail.data, storefront::Load::Loading) { T::StoreOpening } else { T::StorePageFailed };
                        let repo = detail.repo.clone();
                        if let Some((job, _)) = self.store.job_for(&repo) {
                            let (id, name) = (job.id.clone(), job.name.clone());
                            self.start_package(&id, &name, Some(&repo));
                        } else {
                            self.toast(self.t(fallback));
                        }
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    /// Does what the open Store page offers.
    fn store_offer(&mut self, offer: Offer) {
        // A download can be cancelled before, or without, the page's details.
        if let Offer::CancelDownload(id) = &offer {
            let result = self.store.cancel(id);
            self.store_job_result(result);
            return;
        }
        let Some(detail) = &self.store.detail else { return };
        let Some(summary) = detail.summary() else { return };
        let (repo, summary) = (detail.repo.clone(), summary.clone());
        self.store_offer_for(&repo, &summary, offer);
    }

    /// Does `offer` for the gizlet `summary` from the repository `repo`.
    fn store_offer_for(&mut self, repo: &str, summary: &gizlet_launcher::store::Summary, offer: Offer) {
        if let Offer::CancelDownload(id) = &offer {
            let result = self.store.cancel(id);
            self.store_job_result(result);
            return;
        }
        let (repo, id) = (repo.to_string(), summary.id.clone());
        let name = summary.name_for(self.lang_code()).to_string();
        let kind = self.installed_kind(&id).unwrap_or_else(|| {
            if summary.is_service() {
                apps::Kind::Service
            } else if summary.is_runtime() {
                apps::Kind::Runtime
            } else {
                apps::Kind::App
            }
        });
        let service = kind == apps::Kind::Service;
        let l = self.lang();
        match offer {
            Offer::Install(channel) if service => {
                let buttons = vec![
                    (self.t(T::StoreInstall).into(), DialogAction::StoreInstall { repo, id, name: name.clone(), channel }),
                    (self.t(T::Cancel).into(), DialogAction::Close),
                ];
                let capabilities = crate::i18n::capabilities_text(l, summary.capabilities.as_deref());
                self.dialog = Some(Dialog { title: T::StoreServiceConfirm.fmt(l, &[&name, &capabilities]), buttons, focus: 1, opened: self.time });
            }
            Offer::Install(channel) => {
                let result = self.store.install(&repo, &id, &name, kind, channel);
                self.store_job_result(result);
            }
            Offer::Channel(_) => {
                let installed = self.installed_kind(&id);
                let result = self.store.switch_detail_channel(installed, &name);
                self.store_job_result(result);
            }
            Offer::Update(..) => {
                if let Some(update) = self.store.update_for(&id).cloned() {
                    let result = self.store.upgrade(&update, &name);
                    self.store_job_result(result);
                }
            }
            Offer::Open => self.launch(&id),
            Offer::Manage => self.open_details(id, kind),
            Offer::Uninstall => self.ask_uninstall(repo, id, name, service),
            Offer::CancelDownload(_) => unreachable!(),
        }
    }

    /// Asks before uninstalling, with Cancel focused. `repo` is the
    /// repository it came from, empty for a gizlet installed from a file.
    fn ask_uninstall(&mut self, repo: String, id: String, name: String, service: bool) {
        let shared_bytes = if service { 0 } else { self.library.shared_data_size(&id) };
        if shared_bytes > 0 {
            let l = self.lang();
            let title = T::StoreUninstallConfirmShared.fmt(l, &[&name, &human_size(shared_bytes)]);
            let buttons = vec![
                (
                    self.t(T::StoreUninstallWithShared).into(),
                    DialogAction::StoreRemoveWithShared { repo: repo.clone(), id: id.clone(), name: name.clone() },
                ),
                (
                    self.t(T::StoreUninstallKeepShared).into(),
                    DialogAction::StoreRemove { repo, id, name },
                ),
                (self.t(T::Cancel).into(), DialogAction::Close),
            ];
            self.dialog = Some(Dialog { title, buttons, focus: 2, opened: self.time });
            return;
        }
        let title = if service { T::StoreUninstallServiceConfirm } else { T::StoreUninstallConfirm };
        let title = title.fmt(self.lang(), &[&name]);
        let buttons = vec![
            (self.t(T::StoreUninstall).into(), DialogAction::StoreRemove { repo, id, name }),
            (self.t(T::Cancel).into(), DialogAction::Close),
        ];
        self.dialog = Some(Dialog { title, buttons, focus: 1, opened: self.time });
    }

    fn store_search_input(&mut self, input: &Input) {
        let count = self.store.search.as_ref().and_then(|s| s.results.as_ref()).and_then(storefront::Load::ready).map_or(0, Vec::len);
        for &action in &input.pressed {
            let focused = || self.store.search.as_ref().and_then(|s| s.results.as_ref()?.ready()?.get(s.focus).cloned());
            match action {
                Action::B => {
                    self.store.search = None;
                    self.pages.pop();
                    return;
                }
                Action::Y => return self.store_search_keyboard(),
                Action::X => return self.store_link_dialog(keyboard::StoreLink::Github),
                Action::Left | Action::Right | Action::Up | Action::Down | Action::L | Action::R if count > 0 => {
                    if let Some(search) = self.store.search.as_mut() {
                        search.focus = grid_step_by(search.focus, count, action, STORE_COLUMNS, STORE_PAGE_SIZE);
                    }
                    self.store.want_shown();
                }
                Action::A => {
                    if let Some(card) = focused() {
                        return self.open_store_card(card);
                    }
                }
                Action::Start => {
                    if let Some(card) = focused() {
                        self.launch_store_summary(&card);
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn open_service(&mut self, id: String) {
        self.ask_channels(&id);
        self.service_id = Some(id);
        self.push(Page::ServiceDetails);
        self.focus.item = self.service_items().iter().position(|item| item.id != ItemId::None).unwrap_or(1);
    }

    /// Switches the system update channel off-thread; rechecks once persisted.
    fn switch_system_channel(&mut self) {
        if self.inbox_staging_system().is_some() {
            return;
        }
        let Some(updates) = &mut self.updates else { return };
        if updates.switch_channel() {
            self.revision += 1;
        }
    }

    /// For the details of a gizlet installed from the Store: what each channel offers of it,
    /// and whether there is an update on the one it follows.
    fn ask_channels(&mut self, id: &str) {
        let Some(repo) = self.store.origins.get(id).map(|origin| origin.repo.clone()) else { return };
        self.store.want_channels(&repo);
        if !self.store.checking {
            self.store.check_updates();
        }
    }

    /// The details of the installed app or service `id`, which Y opens on its tile.
    fn open_details(&mut self, id: String, kind: apps::Kind) {
        if kind == apps::Kind::Service {
            return self.open_service(id);
        }
        self.ask_channels(&id);
        self.app_id = Some(id);
        self.push(Page::AppDetails);
        self.focus.item = self.app_items().iter().position(|item| item.id != ItemId::None).unwrap_or(1);
    }

    pub fn selected_service(&self) -> Option<&Service> {
        let id = self.service_id.as_deref()?;
        self.installed_services().iter().find(|service| service.id() == id)
    }

    pub fn selected_app(&self) -> Option<&apps::App> {
        let id = self.app_id.as_deref()?;
        self.apps.iter().find(|app| app.id() == id)
    }

    /// The installed app or service whose details are open.
    fn details_package(&self) -> Option<&apps::App> {
        match self.page() {
            Page::AppDetails => self.selected_app(),
            Page::ServiceDetails => self.selected_service().map(|service| &service.package),
            _ => None,
        }
    }

    pub fn detail_items(&self) -> Vec<Item> {
        match self.page() {
            Page::ProfileDetails => self.profile_details(),
            Page::BtRemoteConfig => self.bt_remote_details(),
            Page::AppDetails => self.app_items(),
            _ => self.service_items(),
        }
    }

    /// Closes an app's or service's details, focusing its tile where they were opened from.
    fn close_details(&mut self) {
        let id = match self.pages.pop() {
            Some(Page::AppDetails) => self.app_id.clone(),
            _ => self.service_id.clone(),
        };
        // A service's details opened again from its Store page keep it for the ones beneath.
        if !self.pages.contains(&Page::ServiceDetails) {
            self.service_id = None;
        }
        if !self.pages.contains(&Page::AppDetails) {
            self.app_id = None;
        }
        self.package_size = None;
        self.size_work = None;
        match self.page() {
            Page::Library => {
                self.refocus_grid(id.as_deref());
                if self.in_home_list() {
                    self.refocus_home_list(id.as_deref());
                    if self.redesign.quick_list {
                        self.redesign.drawer = Drawer::Search;
                    }
                } else {
                    self.refocus_home_grid(id.as_deref());
                }
            }
            Page::Services => {
                self.refocus_grid(id.as_deref());
                if let Some(svc_id) = id.as_deref() {
                    if let Some(pos) = self.installed_services().iter().position(|s| s.package.id() == svc_id) {
                        self.redesign.services_sel = pos;
                    }
                }
            }
            Page::Home => {
                if self.in_home_list() {
                    self.refocus_home_list(id.as_deref());
                    if self.redesign.quick_list {
                        self.redesign.drawer = Drawer::Search;
                    }
                } else {
                    match self.redesign.home_view {
                        HomeView::Shelf => self.refocus_home(id.as_deref()),
                        HomeView::Updates => {
                            let max = self.store.app_update_cards.len();
                            self.redesign.home_grid_sel = self.redesign.home_grid_sel.min(max);
                        }
                        HomeView::Services => self.refocus_home_services(id.as_deref()),
                        HomeView::List => self.refocus_home_list(id.as_deref()),
                        HomeView::All | HomeView::Games | HomeView::Apps | HomeView::Launchers | HomeView::Platforms => {
                            self.refocus_home_grid(id.as_deref())
                        }
                    }
                }
            }
            Page::Roms => {
                if self.in_roms_list() && self.redesign.quick_list {
                    self.redesign.drawer = Drawer::Search;
                    self.redesign.search.focus_list = true;
                }
            }
            _ => {}
        }
    }

    /// Measures the open details' package off the UI thread, takes in the
    /// size, and closes details whose gizlet is no longer installed, as
    /// once it is uninstalled.
    fn update_details(&mut self) {
        if let Some(work) = &self.size_work {
            match work.try_recv() {
                Ok((dir, size)) => {
                    self.size_work = None;
                    if let Some((_, slot)) = self.package_size.as_mut().filter(|(measured, _)| *measured == dir) {
                        *slot = Some(size);
                    }
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.size_work = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let gone = match self.page() {
            Page::AppDetails => self.selected_app().is_none(),
            // A list that cannot be read says so on the page instead.
            Page::ServiceDetails => matches!(self.services.list, Some(Ok(_))) && self.selected_service().is_none(),
            _ => return,
        };
        if gone {
            return self.close_details();
        }
        let Some(dir) = self.details_package().map(|package| package.dir.clone()) else { return };
        if self.package_size.as_ref().is_some_and(|(measured, _)| *measured == dir) {
            return;
        }
        let (send, work) = mpsc::channel();
        self.package_size = Some((dir.clone(), None));
        self.size_work = Some(work);
        std::thread::spawn(move || {
            let size = apps::disk_size(&dir);
            let _ = send.send((dir, size));
        });
    }

    fn details_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        let items = self.detail_items();
        for &action in &input.pressed {
            match action {
                Action::B if self.page() == Page::ProfileDetails => {
                    self.close_profile();
                    return;
                }
                Action::B if self.page() == Page::BtRemoteConfig => {
                    self.pages.pop();
                    self.focus.item = 0;
                    return;
                }
                Action::B => return self.close_details(),
                Action::Left | Action::Right if self.page() == Page::BtRemoteConfig => {
                    let step = if action == Action::Right { 1 } else { -1 };
                    if let Some(item) = items.get(self.focus.item) {
                        self.cycle_bt_remote_item(&item.id, step);
                    }
                    return;
                }
                // The 主屏启动器 row steps through the launchers both ways, as the choices in Settings do.
                Action::Left | Action::Right
                    if self.page() == Page::ProfileDetails && items.get(self.focus.item).is_some_and(|item| item.id == ItemId::LauncherChoice) =>
                {
                    self.step_profile_launcher(if action == Action::Right { 1 } else { -1 });
                    return;
                }
                // Through the information below the controls too, as in Settings, so the page scrolls to it.
                // Up from the first control leaves the focus on the heading, and the page
                // scrolls back to what is above it, such as a long description.
                Action::Up => {
                    self.focus.item = (0..self.focus.item.min(items.len())).rev().find(|&index| items[index].focusable()).unwrap_or(0);
                }
                Action::Down => {
                    if let Some(index) = (self.focus.item + 1..items.len()).find(|&index| items[index].focusable()) {
                        self.focus.item = index;
                    }
                }
                Action::Start if self.page() == Page::AppDetails => {
                    if let Some(id) = self.app_id.clone() {
                        self.launch_installed_app(&id);
                    }
                    return;
                }
                Action::A => {
                    if let Some(item) = items.get(self.focus.item).filter(|item| item.id != ItemId::None) {
                        let (page, at) = (self.page(), self.focus.item);
                        self.activate(item);
                        // What A changed can take a row above away, as the first switch on an
                        // app's page answers the notice of new permissions: the focus stays on
                        // the row pressed, unless A went elsewhere.
                        if self.page() == page && self.focus.item == at {
                            if let Some(index) = self.detail_items().iter().position(|i| i.id == item.id) {
                                self.focus.item = index;
                            }
                        }
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    fn settings_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        // The sign-in QR code covers the page until B, A, or Home.
        if self.sign_in_qr_open() {
            if input.pressed(Action::B) || input.pressed(Action::A) || input.pressed(Action::Home) {
                if let Some(signing_in) = self.store.signing_in.as_mut() {
                    signing_in.qr = false;
                }
                self.revision += 1;
            }
            return;
        }
        // The web page's QR code covers the page until B or A.
        if self.remote.qr {
            if input.pressed(Action::B) || input.pressed(Action::A) || input.pressed(Action::Home) {
                self.remote.qr = false;
                self.revision += 1;
            }
            return;
        }
        self.revision += 1;
        for &a in &input.pressed {
            if !self.focus.in_content {
                let n = self.categories().len();
                match a {
                    Action::Up => {
                        if !self.kids && self.page() == Page::Settings && self.focus.category == 0 {
                            self.enter_top_nav_focus();
                            return;
                        }
                        self.focus.category = (self.focus.category + n - 1) % n;
                        self.settings_cat_settled_at = Some(self.time + 0.25);
                    }
                    Action::Down => {
                        self.focus.category = (self.focus.category + 1) % n;
                        self.settings_cat_settled_at = Some(self.time + 0.25);
                    }
                    Action::A | Action::Right => {
                        // A category opens even with nothing to focus, to show what it says.
                        let items = self.settings_items(self.focused_category());
                        self.focus.item = items.iter().position(Item::focusable).unwrap_or(0);
                        self.focus.in_content = true;
                        self.settings_cat_settled_at = None;
                    }
                    Action::B => {
                        self.pages.pop();
                        return;
                    }
                    _ => {}
                }
                continue;
            }
            let items = self.settings_items(self.focused_category());
            let sel = self.focus.item.min(items.len().saturating_sub(1));
            let item = items.get(sel).cloned();
            match a {
                Action::Up | Action::Down => {
                    let focusable: Vec<usize> = (0..items.len()).filter(|&i| items[i].focusable()).collect();
                    if let Some(pos) = focusable.iter().position(|&i| i >= sel) {
                        let next = if a == Action::Up { pos.checked_sub(1) } else { Some(pos + usize::from(focusable[pos] == sel)) };
                        if let Some(&i) = next.and_then(|p| focusable.get(p)) {
                            self.focus.item = i;
                        }
                    }
                }
                Action::Left | Action::Right => {
                    let step = if a == Action::Left { -1.0 } else { 1.0 };
                    match item.as_ref().map(|i| (&i.id, &i.value)) {
                        Some((id, ItemValue::Slider(v))) => self.slide(id, *v + step * 0.05),
                        Some((id @ (ItemId::WifiIpMode | ItemId::WifiIpDns), _)) => {
                            self.change_wifi_ip(id);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::Theme, _)) => {
                            let theme = if a == Action::Left { Theme::Dark } else { Theme::Light };
                            if self.settings.theme != theme {
                                self.toggle_theme();
                                self.ui_sound(Sfx::Move);
                            }
                        }
                        Some((ItemId::CastQuality, _)) => {
                            let quality = if a == Action::Left { CastQuality::Smooth } else { CastQuality::Standard };
                            if self.cast.config.quality != quality {
                                self.cast.set_quality(quality);
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                            }
                        }
                        Some((ItemId::CastAudioMode, _)) => {
                            let mode = if a == Action::Left { CastAudioMode::TvOnly } else { CastAudioMode::Both };
                            if self.cast.config.audio_mode != mode {
                                self.cast.set_audio_mode(mode);
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                            }
                        }
                        Some((ItemId::PrintPaper, _)) => {
                            self.cycle_paper(step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::SleepAfter, _)) => {
                            self.cycle_sleep_after(false, step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::SystemChannel, _)) => {
                            let wanted = if a == Action::Left { ota::Channel::Stable } else { ota::Channel::Dev };
                            if self.updates.as_ref().and_then(|u| u.channel).is_some_and(|c| c != wanted) {
                                self.switch_system_channel();
                                self.ui_sound(Sfx::Move);
                            }
                        }
                        Some((ItemId::SleepAfterCharging, _)) => {
                            self.cycle_sleep_after(true, step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::RgbLedMode, _)) => {
                            self.cycle_rgb_led_mode(step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::RgbLedColor, _)) => {
                            self.cycle_rgb_led_color(step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::AudioBoostMax, _))
                            if self.step_audio_boost(step as i32, false) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::AudioHeadroom, _))
                            if self.step_audio_headroom(step as i32, false) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::AudioLineOut, _))
                            if self.step_audio_line_out(step as i32, false) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::FreqCpuMin, _))
                            if self.step_freq_bound(
                                crate::system::FreqDomain::Cpu,
                                crate::system::FreqBound::Min,
                                step as i32,
                                false,
                            ) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::FreqCpuMax, _))
                            if self.step_freq_bound(
                                crate::system::FreqDomain::Cpu,
                                crate::system::FreqBound::Max,
                                step as i32,
                                false,
                            ) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::FreqGpuMin, _))
                            if self.step_freq_bound(
                                crate::system::FreqDomain::Gpu,
                                crate::system::FreqBound::Min,
                                step as i32,
                                false,
                            ) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::FreqGpuMax, _))
                            if self.step_freq_bound(
                                crate::system::FreqDomain::Gpu,
                                crate::system::FreqBound::Max,
                                step as i32,
                                false,
                            ) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::FreqRamMin, _))
                            if self.step_freq_bound(
                                crate::system::FreqDomain::Ram,
                                crate::system::FreqBound::Min,
                                step as i32,
                                false,
                            ) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::FreqRamMax, _))
                            if self.step_freq_bound(
                                crate::system::FreqDomain::Ram,
                                crate::system::FreqBound::Max,
                                step as i32,
                                false,
                            ) =>
                        {
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::RuntimeCatalogChannel, _)) => {
                            let wanted = if a == Action::Left {
                                gizlet_launcher::store::Channel::Stable
                            } else {
                                gizlet_launcher::store::Channel::Dev
                            };
                            if self.store.runtime_catalog_channel != wanted {
                                self.store.ensure_runtime_catalog(wanted, true);
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                            }
                        }
                        Some((ItemId::RuntimeChannel { repo, id, name, .. }, _)) => {
                            let wanted = if a == Action::Left {
                                gizlet_launcher::store::Channel::Stable
                            } else {
                                gizlet_launcher::store::Channel::Dev
                            };
                            if self.store.channel_of(id).unwrap_or(gizlet_launcher::store::Channel::Stable) != wanted {
                                let res = self.store.set_channel(repo, id, name, wanted);
                                self.store_job_result(res);
                                self.ui_sound(Sfx::Move);
                            }
                        }
                        Some((ItemId::SiteRegion, _)) => {
                            self.step_site_region(step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        Some((ItemId::SiteMirror, _)) => {
                            self.step_site_mirror(step as i32);
                            self.ui_sound(Sfx::Move);
                        }
                        _ => {}
                    }
                }
                Action::A => {
                    if let Some(item) = item.filter(Item::focusable) {
                        self.activate(&item);
                    }
                }
                Action::B if self.wifi.editor.is_some() => self.close_wifi_ip(),
                Action::Y if self.focused_category() == Category::Wifi && self.wifi.editor.is_none() => {
                    self.wifi.networks = None;
                    self.scan();
                }
                Action::Y if self.focused_category() == Category::Bluetooth => {
                    self.bt_scan();
                }
                Action::Y if self.focused_category() == Category::Usb => {
                    self.system.send(Request::Refresh);
                }
                Action::Y if self.focused_category() == Category::Downloads => {
                    self.store.check_updates();
                    self.revision += 1;
                }
                Action::Y if self.focused_category() == Category::Runtimes && self.redesign.runtime_detail_id.is_none() => {
                    self.store.ensure_runtime_catalog(self.store.runtime_catalog_channel, true);
                    self.store.check_updates();
                    self.force_apps_refresh();
                    self.revision += 1;
                }
                Action::Y if self.focused_category() == Category::Services => {
                    self.services.asked = f64::NEG_INFINITY;
                    self.revision += 1;
                }
                Action::Y if self.focused_category() == Category::Nets => {
                    if self.store.account.is_some() {
                        self.lan.refresh_gateways();
                        self.revision += 1;
                    }
                }
                Action::X if self.focused_category() == Category::Nets => {
                    if self.lan.is_connected() {
                        self.lan.show_peers = !self.lan.show_peers;
                        self.focus.item = 0;
                        self.revision += 1;
                    }
                }
                Action::X if self.focused_category() == Category::Display => {
                    if !self.cast.is_screen_casting() && !self.cast.is_connecting_screen() && !self.cast.scanning {
                        self.cast.scan();
                        self.revision += 1;
                    }
                }
                Action::X if self.focused_category() == Category::Sound => {
                    if !self.cast.is_audio_casting() && !self.cast.is_connecting_audio() && !self.cast.scanning {
                        self.cast.scan();
                        self.revision += 1;
                    }
                }
                Action::X => {
                    if let Some(ItemId::WifiNetwork(ssid)) = item.as_ref().map(|i| &i.id) {
                        if self.can_manage_wifi_network(ssid) {
                            self.network_menu(ssid, self.wifi_ssid() == Some(ssid));
                        }
                    }
                }
                Action::B if self.kids => {
                    self.pages.pop();
                    return;
                }
                Action::B if self.focused_category() == Category::Runtimes && self.redesign.runtime_detail_id.is_some() => {
                    self.redesign.runtime_detail_id = None;
                    self.focus.item = 0;
                    self.revision += 1;
                }
                Action::B if self.focused_category() == Category::Nets && self.lan.show_peers => {
                    self.lan.show_peers = false;
                    self.focus.item = 0;
                    self.revision += 1;
                }
                Action::B => self.focus.in_content = false,
                _ => {}
            }
        }
        // The list can shrink under the focus, as when a scan finishes.
        if self.focus.in_content {
            let items = self.settings_items(self.focused_category());
            if !items.get(self.focus.item).is_some_and(Item::focusable) {
                let sel = self.focus.item;
                let best = (0..items.len()).filter(|&i| items[i].focusable()).min_by_key(|&i| i.abs_diff(sel));
                self.focus.item = best.unwrap_or(0);
            }
        }
    }

    /// The settings row in focus, to find again after the list changes.
    fn focused_item(&mut self) -> Option<Item> {
        if self.page() != Page::Settings || !self.focus.in_content {
            return None;
        }
        let key = (self.revision, self.page(), self.focused_category(), self.focus.item);
        if let Some((rev, page, cat, item, ref cached)) = self.focused_item_cache {
            if (rev, page, cat, item) == key {
                return cached.clone();
            }
        }
        let found = self.settings_items(key.2).get(key.3).cloned();
        self.focused_item_cache = Some((key.0, key.1, key.2, key.3, found.clone()));
        found
    }

    /// Keeps the focus on the same row when a device report adds or removes
    /// rows above it, as the battery's Time Left does when the charger is
    /// plugged in: by its id, or by its label for information rows.
    fn refocus(&mut self, before: Option<Item>) {
        let Some(before) = before else { return };
        let items = self.settings_items(self.focused_category());
        if items.get(self.focus.item).is_some_and(|i| i.id == before.id && i.label == before.label) {
            return;
        }
        let found = if before.id == ItemId::None {
            items.iter().position(|i| i.id == ItemId::None && i.label == before.label && i.focusable())
        } else if matches!(before.id, ItemId::Tf2(_)) {
            items.iter().position(|i| matches!(i.id, ItemId::Tf2(_)))
        } else {
            items.iter().position(|i| i.id == before.id)
        };
        if let Some(i) = found {
            self.focus.item = i;
        } else if !items.get(self.focus.item).is_some_and(Item::focusable) {
            let sel = self.focus.item;
            let best = (0..items.len()).filter(|&i| items[i].focusable()).min_by_key(|&i| i.abs_diff(sel));
            self.focus.item = best.unwrap_or(0);
        }
    }

    fn display_test_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        self.revision += 1;
        for &a in &input.pressed {
            match a {
                Action::B => {
                    self.ui_sound(Sfx::Back);
                    self.pages.pop();
                    return;
                }
                Action::Left => {
                    self.display_test.step(-1);
                    self.ui_sound(Sfx::Move);
                }
                Action::Right | Action::A => {
                    self.display_test.step(1);
                    self.ui_sound(Sfx::Move);
                }
                Action::L | Action::Down => self.adjust_brightness_step(-0.05),
                Action::R | Action::Up => self.adjust_brightness_step(0.05),
                Action::X | Action::Y => {
                    self.display_test.show_hud = !self.display_test.show_hud;
                    self.ui_sound(Sfx::Move);
                }
                _ => {}
            }
        }
    }

    fn adjust_brightness_step(&mut self, delta: f32) {
        if let Some(Ok(current)) = self.snapshot.as_ref().map(|s| &s.brightness) {
            let next = *current + delta;
            self.slide(&ItemId::Brightness, next);
        }
    }

    /// Sets the brightness, volume, or stick LED brightness to `v`, on a 5% grid.
    /// The page shows it at once; reports read before the device has it keep that value.
    fn slide(&mut self, id: &ItemId, v: f32) {
        if matches!(id, ItemId::RgbLedBrightness) {
            if self.rgb_leds.set_brightness_fraction(v) {
                self.save_and_apply_rgb_leds();
                self.ui_sound(Sfx::Move);
            }
            return;
        }
        let v = (v * 20.0).round() / 20.0;
        let v = v.clamp(0.0, 1.0);
        let Some(s) = self.snapshot.as_mut() else { return };
        match id {
            ItemId::Brightness => {
                let moved = s.brightness.as_ref().map_or(true, |old| (old - v).abs() > 0.001);
                s.brightness = Ok(v);
                self.brightness_sent += 1;
                self.system.send(Request::SetBrightness(v));
                if moved {
                    self.ui_sound(Sfx::Move);
                }
            }
            // The device answers with Event::Volume, which plays the volume's sound at the new level.
            ItemId::Volume => {
                s.volume = Ok(v);
                self.volume_sent += 1;
                self.system.send(Request::SetVolume(v));
            }
            _ => {}
        }
    }

    fn save_and_apply_rgb_leds(&mut self) {
        self.bg_writer.write_atomic(
            self.rgb_leds_path.clone(),
            self.rgb_leds.render().into_bytes(),
        );
        self.notify_rgb_leds(self.rgb_leds);
        self.revision += 1;
    }

    fn cycle_rgb_led_mode(&mut self, step: i32) {
        self.rgb_leds.mode = self.rgb_leds.mode.cycle(step);
        self.save_and_apply_rgb_leds();
    }

    fn cycle_rgb_led_color(&mut self, step: i32) {
        self.rgb_leds.color = self.rgb_leds.color.cycle(step);
        self.save_and_apply_rgb_leds();
    }

    pub fn rgb_mode_label(&self, mode: RgbLedMode) -> String {
        let key = match mode {
            RgbLedMode::Off => T::RgbModeOff,
            RgbLedMode::Solid => T::RgbModeSolid,
            RgbLedMode::Breathing => T::RgbModeBreathing,
            RgbLedMode::Rainbow => T::RgbModeRainbow,
            RgbLedMode::Cycle => T::RgbModeCycle,
        };
        self.t(key).to_string()
    }

    pub fn rgb_color_label(&self, color: RgbLedColor) -> String {
        let key = match color {
            RgbLedColor::Cyan => T::RgbColorCyan,
            RgbLedColor::White => T::RgbColorWhite,
            RgbLedColor::Blue => T::RgbColorBlue,
            RgbLedColor::Purple => T::RgbColorPurple,
            RgbLedColor::Pink => T::RgbColorPink,
            RgbLedColor::Red => T::RgbColorRed,
            RgbLedColor::Orange => T::RgbColorOrange,
            RgbLedColor::Yellow => T::RgbColorYellow,
            RgbLedColor::Green => T::RgbColorGreen,
        };
        self.t(key).to_string()
    }

    fn cycle_sleep_after(&mut self, charging: bool, step: i32) {
        self.power.cycle(charging, step);
        self.bg_writer.write_atomic(
            self.power.file_path().to_path_buf(),
            self.power.render().into_bytes(),
        );
    }

    /// A sleep choice as shown: minutes, or never.
    pub fn sleep_after_label(&self, seconds: u32) -> String {
        match seconds {
            0 => self.t(T::Never).to_string(),
            s => T::Minutes.fmt(self.lang(), &[&(s / 60).to_string()]),
        }
    }

    fn step_freq_bound(
        &mut self,
        domain: crate::system::FreqDomain,
        bound: crate::system::FreqBound,
        delta: i32,
        wrap: bool,
    ) -> bool {
        if self.freq_saving() {
            return false;
        }
        let Some(dom) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.freq.as_ref())
            .and_then(|f| f.domain(domain))
        else {
            return false;
        };
        let Some(target) = dom.step_bound(dom.configured, bound, delta, wrap) else {
            return false;
        };
        match domain {
            crate::system::FreqDomain::Cpu => self.freq_cpu_switching = Some(target),
            crate::system::FreqDomain::Gpu => self.freq_gpu_switching = Some(target),
            crate::system::FreqDomain::Ram => self.freq_ram_switching = Some(target),
        }
        self.system.send(Request::SetFreqRange { domain, range: target });
        true
    }

    pub(super) fn commit_audio_tuning(
        &mut self,
        next: gizlet_launcher::audio_tuning::AudioTuning,
        caps: &gizlet_launcher::audio_tuning::AudioTuningCaps,
        write_hardware: bool,
    ) -> Result<gizlet_launcher::audio_tuning::AudioTuning, String> {
        let saved = gizlet_launcher::audio_tuning::normalize_for_caps(next, caps);
        if saved.is_empty() {
            let prefix = self.prefix.clone();
            self.bg_writer.run_job(move || gizlet_launcher::audio_tuning::remove(&prefix));
        } else {
            let mut bytes = serde_json::to_vec_pretty(&saved).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            let path = gizlet_launcher::audio_tuning::audio_tuning_path(&self.prefix);
            self.bg_writer.write_atomic(path, bytes);
        }
        self.audio_tuning_pending = Some(saved);
        if let Some(snap) = self.snapshot.as_mut() {
            if let Some(st) = snap.audio_tuning.as_mut() {
                st.tuning = saved;
            }
        }
        if write_hardware {
            self.notify_audio_tuning(saved);
            self.system.send(Request::SetAudioTuning(saved));
        } else {
            self.system.send(Request::SyncAudioTuning(saved));
        }
        self.revision += 1;
        Ok(saved)
    }

    fn apply_audio_tuning_step(&mut self, next: gizlet_launcher::audio_tuning::AudioTuning) -> bool {
        let Some(caps) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.audio_tuning.as_ref())
            .map(|st| st.caps.clone())
        else {
            return false;
        };
        if let Err(err) = self.commit_audio_tuning(next, &caps, true) {
            self.toast(T::Failed.fmt(self.lang(), &[&err]));
            return false;
        }
        true
    }

    fn step_audio_boost(&mut self, delta: i32, wrap: bool) -> bool {
        let Some(next) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.audio_tuning.as_ref())
            .and_then(|st| st.step_boost(delta, wrap))
        else {
            return false;
        };
        self.apply_audio_tuning_step(next)
    }

    fn step_audio_headroom(&mut self, delta: i32, wrap: bool) -> bool {
        let Some(next) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.audio_tuning.as_ref())
            .and_then(|st| st.step_headroom(delta, wrap))
        else {
            return false;
        };
        self.apply_audio_tuning_step(next)
    }

    fn step_audio_line_out(&mut self, delta: i32, wrap: bool) -> bool {
        let Some(next) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.audio_tuning.as_ref())
            .and_then(|st| st.step_line_out(delta, wrap))
        else {
            return false;
        };
        self.apply_audio_tuning_step(next)
    }

    fn reset_audio_tuning(&mut self) {
        if self.apply_audio_tuning_step(gizlet_launcher::audio_tuning::AudioTuning::default()) {
            self.toast(self.t(T::AudioTuningResetDone));
        }
    }

    fn freq_range_summary(
        l: Language,
        dom: &crate::system::FreqDomainState,
        range: crate::system::FreqRange,
    ) -> String {
        let oc = dom.is_overclock(range);
        if range.min_mhz == range.max_mhz {
            let key = if oc { T::FreqSummaryOverclockFixed } else { T::FreqSummaryFixed };
            key.fmt(l, &[&range.min_mhz.to_string()])
        } else {
            let key = if oc { T::FreqSummaryOverclock } else { T::FreqSummaryDynamic };
            key.fmt(l, &[&range.min_mhz.to_string(), &range.max_mhz.to_string()])
        }
    }

    fn freq_range_bar_item(
        l: Language,
        label: &str,
        dom: &crate::system::FreqDomainState,
        range: crate::system::FreqRange,
    ) -> Item {
        let min_idx = dom.opps_mhz.iter().position(|&v| v == range.min_mhz).unwrap_or(0);
        let max_idx = dom.opps_mhz.iter().position(|&v| v == range.max_mhz).unwrap_or(min_idx);
        let stock_max_idx = dom
            .opps_mhz
            .iter()
            .position(|&v| v == dom.stock_max_mhz)
            .unwrap_or_else(|| dom.opps_mhz.len().saturating_sub(1));
        Item::new(
            ItemId::None,
            label,
            ItemValue::FreqRange {
                summary: Self::freq_range_summary(l, dom, range),
                opps_mhz: dom.opps_mhz.clone(),
                min_idx,
                max_idx,
                stock_max_idx,
                warn: dom.is_overclock(range),
            },
        )
    }

    fn toggle_theme(&mut self) {
        self.settings.theme = match self.settings.theme {
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::Dark,
        };
        self.save();
    }

    fn activate(&mut self, item: &Item) {
        if !matches!(item.id, ItemId::Brightness | ItemId::Volume | ItemId::RgbLedBrightness | ItemId::None) {
            self.ui_sound(Sfx::Confirm);
        }
        let current = match &item.value {
            ItemValue::Toggle(on) => *on,
            _ => false,
        };
        if self.activate_runtime_or_download(&item.id) {
            return;
        }
        match &item.id {
            ItemId::Mute
            | ItemId::BgmOn
            | ItemId::OpenRuntimes
            | ItemId::OpenService(_)
            | ItemId::OpenSystemService(_)
            | ItemId::OpenStoreUpdates
            | ItemId::RuntimeOpen(_)
            | ItemId::RuntimeBack
            | ItemId::RuntimeCatalogChannel
            | ItemId::RuntimeUpdateAll
            | ItemId::RuntimeCleanUnused
            | ItemId::RuntimeInstall { .. }
            | ItemId::RuntimeUpgrade(_)
            | ItemId::RuntimeRemove { .. }
            | ItemId::RuntimeChannel { .. } => {}
            id @ (ItemId::Permission(..)
            | ItemId::LauncherSet(_)
            | ItemId::LauncherTry(_)
            | ItemId::LauncherChoice
            | ItemId::LauncherPermissions(_)) => self.activate_launcher_item(id),
            ItemId::StoreCancel(id) => {
                let result = self.store.cancel(id);
                self.store_job_result(result);
            }
            ItemId::StoreSignIn => self.store.sign_in(),
            ItemId::StoreSignInQr => {
                if let Some(signing_in) = self.store.signing_in.as_mut().filter(|s| s.code.is_some()) {
                    signing_in.qr = true;
                    self.revision += 1;
                }
            }
            ItemId::StoreSignInCancel => self.store.cancel_sign_in(),
            ItemId::StoreSignOut => {
                self.lan.clear_account();
                self.store.sign_out();
            }
            ItemId::SystemPower(action) => self.trigger_power_action(*action),
            ItemId::AiEnabled => match self.ai.set_enabled(!current) {
                Ok(()) => self.revision += 1,
                Err(error) => self.toast(T::Failed.fmt(self.lang(), &[&error.to_string()])),
            },
            ItemId::AiTest => {
                self.ai.start_test(self.lang());
                self.revision += 1;
            }
            ItemId::WifiPower => {
                self.wifi.switching = Some(!current);
                self.system.send(Request::WifiPower(!current));
            }
            ItemId::OpenUsbSettings => {
                self.focus.category = self
                    .categories()
                    .iter()
                    .position(|c| *c == Category::Usb)
                    .unwrap_or(self.focus.category);
                self.focus.item = 0;
                self.revision += 1;
            }
            ItemId::StartUsbGamepad => {
                self.enter_usb_gamepad();
            }
            ItemId::UsbPortMode(port_id, target) => {
                if self.usb_port_switching.is_some() {
                    return;
                }
                let port = self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.usb_ports.as_ref().ok())
                    .and_then(|ports| ports.iter().find(|p| p.id == *port_id))
                    .cloned();
                let Some(port) = port else { return };
                if port.mode == *target
                    && port.error.is_none()
                    && !(port.shares_wifi() && *target == crate::system::UsbPortMode::Disabled)
                {
                    return;
                }
                if *target == crate::system::UsbPortMode::Host {
                    self.dialog_hold = DialogHold::default();
                    if port.mode != crate::system::UsbPortMode::Host && port.cable_connected {
                        self.dialog = Some(Dialog {
                            title: self.t(T::UsbErrCableAttached).into(),
                            buttons: vec![(self.t(T::Ok).into(), DialogAction::Close)],
                            focus: 0,
                            opened: self.time,
                        });
                        self.revision += 1;
                        return;
                    }
                    let l = self.lang();
                    let port_name = Self::usb_port_name(Some(&port.label), !port.is_switchable(), l);
                    let title = T::UsbConfirmHostTitle.fmt(l, &[port_name]);
                    self.dialog = Some(Dialog {
                        title,
                        buttons: vec![
                            (
                                self.t(T::UsbConfirmHostHold).into(),
                                DialogAction::SetUsbHost { port_id: port_id.clone() },
                            ),
                            (self.t(T::Cancel).into(), DialogAction::Close),
                        ],
                        focus: 0,
                        opened: self.time,
                    });
                    self.revision += 1;
                    return;
                }
                self.start_usb_port_mode(port_id.clone(), *target);
            }
            ItemId::Ssh => {
                self.ssh_switching = Some(!current);
                self.system.send(Request::Ssh(!current));
            }
            ItemId::RemoteWeb => {
                self.remote.set(!current);
                self.revision += 1;
            }
            ItemId::RemoteQr => {
                if !self.remote_addresses().is_empty() {
                    self.remote.qr = true;
                    self.revision += 1;
                }
            }
            ItemId::RemoteClient(id) => {
                if let Some(client) = self.remote.clients.iter().find(|c| c.id == *id) {
                    let title = T::RemoteDisconnectAsk.fmt(self.lang(), &[&client.label()]);
                    let buttons = vec![(self.t(T::RemoteDisconnect).into(), DialogAction::RemoteDisconnect(id.clone())), (self.t(T::Cancel).into(), DialogAction::Close)];
                    self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
                }
            }
            ItemId::RemoteBrowsers => {
                if let Err(error) = self.remote.set_browsers(!current) {
                    self.toast(T::Failed.fmt(self.lang(), &[&error]));
                }
                self.revision += 1;
            }
            ItemId::RemoteWifi => {
                self.focus.category = self.categories().iter().position(|c| *c == Category::Wifi).unwrap_or(self.focus.category);
                self.focus.item = 0;
                self.revision += 1;
            }
            ItemId::ServiceSettings(id) => self.open_service_settings(id),
            ItemId::PackageOpen(id) => self.launch(id),
            ItemId::PackageStorePage(repo) => {
                self.store.enter(self.time);
                self.store.open(repo, None);
                self.push(Page::StoreDetail);
            }
            ItemId::PackageChannel(id, channel) => {
                let origin = self.store.origins.get(id).cloned();
                let name = self.apps.iter().chain(self.installed_services().iter().map(|service| &service.package))
                    .find(|package| package.id() == id).map(|package| package.manifest.name_for(self.lang_code()).to_string());
                if let (Some(origin), Some(name)) = (origin, name) {
                    if origin.channel != *channel {
                        let result = self.store.set_channel(&origin.repo, id, &name, *channel);
                        self.store_job_result(result);
                    }
                }
            }
            ItemId::PackageUpdate(id) => {
                let name = self.apps.iter().chain(self.installed_services().iter().map(|service| &service.package))
                    .find(|package| package.id() == id).map(|package| package.manifest.name_for(self.lang_code()).to_string());
                if let (Some(update), Some(name)) = (self.store.update_for(id).cloned(), name) {
                    let result = self.store.upgrade(&update, &name);
                    self.store_job_result(result);
                }
            }
            ItemId::ClearShared(id) => {
                if self.kids || self.shared_scan.is_some() { return; }
                let title = format!("{}\n{id}", self.t(T::SharedConfirm));
                let buttons = vec![(self.t(T::Cancel).into(), DialogAction::Close), (self.t(T::SharedClear).into(), DialogAction::ClearShared(id.clone()))];
                self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
            }
            ItemId::AssetsScan => {
                self.start_asset_scan_with_options(None, gizlet_launcher::local_assets::ScanMode::Fast);
            }
            ItemId::AssetsRematch => {
                self.start_asset_scan_with_options(None, gizlet_launcher::local_assets::ScanMode::Rematch);
            }
            ItemId::AssetsDeepScan => {
                self.start_asset_scan_with_options(None, gizlet_launcher::local_assets::ScanMode::Deep);
            }
            ItemId::UsbEject(drive) => self.confirm_usb_eject(drive),
            ItemId::AssetScanRoot(root) => {
                self.start_asset_scan_with_options(
                    Some(vec![root.clone()]),
                    gizlet_launcher::local_assets::ScanMode::Fast,
                );
            }
            ItemId::OpenAssetsScan => {
                if let Some(idx) = self
                    .categories()
                    .iter()
                    .position(|c| *c == Category::AssetsScan)
                {
                    self.focus.category = idx;
                    self.focus.in_content = true;
                    self.settings_cat_settled_at = None;
                    self.focus.item = 0;
                    self.revision += 1;
                }
            }
            ItemId::StorageMigrateV2 => {
                self.open_storage_migrate_v2_dialog();
            }
            ItemId::Tf2(target) => {
                if self.kids || self.tf2_pending.is_some() || !matches!(item.value, ItemValue::Button) {
                    return;
                }
                if !self.snapshot.as_ref().and_then(|s| s.tf2.as_ref()).is_some_and(|s| &s.target == target) {
                    self.toast(self.t(T::Tf2Changed));
                    return;
                }
                if target.mounted() && (self.asset_scan_running() || self.asset_scan_action.is_some() || self.asset_op.is_some()) {
                    self.toast(self.t(T::Tf2Busy));
                    return;
                }
                self.clear_tf2_safe_toast();
                self.tf2_pending = Some(target.clone());
                self.system.send(Request::Tf2(target.clone()));
                self.revision += 1;
            }
            ItemId::AssetsScanCancel => {
                self.cancel_asset_scan();
            }
            ItemId::AssetVolume(vol_key) => {
                self.open_asset_volume_dialog(vol_key);
            }
            ItemId::AssetUnignoreVolume(vol_key) => {
                match gizlet_launcher::local_assets::unignore_volume(&self.prefix, vol_key) {
                    Ok(_) => {
                        self.asset_prompt_dismissed.remove(vol_key);
                        self.refresh_asset_state();
                        self.toast(self.t(T::AssetsIgnoredRestored));
                        self.revision += 1;
                    }
                    Err(err) => self.toast(T::Failed.fmt(self.lang(), &[&err])),
                }
            }
            ItemId::AssetDiscovered(repo) => {
                self.store.open(repo, None);
                self.push(Page::StoreDetail);
            }
            ItemId::AppAsset(app_id, slot_name) => {
                self.open_asset_slot_dialog(app_id, slot_name);
            }
            ItemId::AppRescanAssets(app_id) => {
                if let Some(pkg) = self.apps.iter().find(|a| a.id() == app_id).cloned() {
                    let _ = gizlet_launcher::local_assets::bind_single_app_from_file_index(
                        &self.prefix,
                        &pkg.manifest,
                        &self.mounted_volumes,
                    );
                    self.refresh_asset_state();
                }
                self.start_asset_scan_with_options(None, gizlet_launcher::local_assets::ScanMode::Fast);
            }
            ItemId::PackageUninstall(id) => {
                let installed = self.apps.iter().chain(self.installed_services().iter().map(|service| &service.package))
                    .find(|package| package.id() == id);
                if let Some(package) = installed {
                    let name = package.manifest.name_for(self.lang_code()).to_string();
                    let service = package.manifest.kind() == apps::Kind::Service;
                    let repo = self.store.origins.get(id).map(|origin| origin.repo.clone()).unwrap_or_default();
                    self.ask_uninstall(repo, id.clone(), name, service);
                }
            }
            ItemId::ServiceRunning(id) | ItemId::ServiceBoot(id) if !self.services.busy() => {
                let op = match &item.id {
                    ItemId::ServiceRunning(_) => ServiceOp::Run(id.clone(), !current),
                    _ => ServiceOp::Boot(id.clone(), !current),
                };
                self.services.switching = Some((item.id.clone(), !current));
                self.services.send(op, self.time);
            }
            ItemId::SshPassword => {
                let current = match self.snapshot.as_ref().map(|s| &s.ssh) {
                    Some(Ok(s)) => s.password.clone().unwrap_or_default(),
                    _ => String::new(),
                };
                self.keyboard = Some(Keyboard::ssh_password(self.t(T::SshPasswordTitle).into(), &current));
            }
            ItemId::Hostname => {
                let current = self.snapshot.as_ref().map(|s| s.hostname.clone()).unwrap_or_default();
                self.keyboard = Some(Keyboard::hostname(self.t(T::HostnameTitle).into(), &current));
            }
            ItemId::Profile(id) if !self.profiles.busy() => self.open_profile(id),
            ItemId::ProfileCreate if !self.kids && !self.profiles.busy() => {
                self.keyboard = Some(Keyboard::profile_name(self.t(T::ProfileNameTitle).into(), None, ""));
            }
            ItemId::Profile(_) | ItemId::ProfileCreate => {}
            ItemId::ProfileSwitch | ItemId::ProfileRename | ItemId::ProfileDelete | ItemId::ProfileDone |
            ItemId::ParentalEnabled | ItemId::ParentalUnlock | ItemId::ParentalPin | ItemId::ParentalApp(_) => self.edit_profile(&item.id),
            ItemId::RefreshPublicIp => self.refresh_public_ip(),
            ItemId::Printer(_) | ItemId::PrintPaper | ItemId::PrintJob(_) | ItemId::PrinterAdd(_) | ItemId::PrinterSearch | ItemId::PrinterAddress => {
                self.activate_printer(&item.id)
            }
            ItemId::SiteRegion => self.choose_site_region(),
            ItemId::SiteMirror => self.choose_site_mirror(),
            ItemId::LanOpenCategory => {
                self.focus.category = self.categories().iter().position(|c| *c == Category::Nets).unwrap_or(self.focus.category);
                self.focus.in_content = true;
                self.settings_cat_settled_at = None;
                self.focus.item = 0;
                self.revision += 1;
            }
            ItemId::LanOpenAccount => {
                self.focus.category = self.categories().iter().position(|c| *c == Category::Account).unwrap_or(self.focus.category);
                self.focus.in_content = true;
                self.settings_cat_settled_at = None;
                self.focus.item = 0;
                self.revision += 1;
            }
            ItemId::LanConnect(id, name) => {
                let hostname = self.snapshot.as_ref().map(|s| s.hostname.clone());
                self.lan.connect(id.clone(), name.clone(), hostname);
                self.revision += 1;
            }
            ItemId::LanAcceptInvite(id, name) => {
                if let Some(account) = &self.store.account {
                    if !account.user_id.is_empty() {
                        self.lan.accept_invite(id.clone(), name.clone(), account.user_id.clone());
                        self.revision += 1;
                    }
                }
            }
            ItemId::LanDisconnect => {
                self.lan.disconnect();
                self.revision += 1;
            }
            ItemId::LanTogglePeers => {
                self.lan.show_peers = !self.lan.show_peers;
                self.focus.item = 0;
                self.revision += 1;
            }
            ItemId::LanApplyCode => {
                self.keyboard = Some(Keyboard::lan_join_code(self.t(T::LanJoinCodeTitle).into()));
            }
            ItemId::LanRefresh => {
                self.lan.refresh_gateways();
                self.revision += 1;
            }
            ItemId::SystemChannel => self.switch_system_channel(),
            ItemId::CheckUpdate => {
                if !self.sync_pending_ota() && !self.waiting_for_site() {
                    let target = self.site_target();
                    if let Some(updates) = &mut self.updates { updates.check(target); }
                }
            }
            ItemId::InstallUpdate => {
                if self.sync_pending_ota() {
                    return;
                }
                self.dialog = Some(Dialog {
                    title: self.t(T::OtaConfirm).into(),
                    buttons: vec![
                        (self.t(T::Close).into(), DialogAction::Close),
                        (self.t(T::OtaDownload).into(), DialogAction::InstallUpdate),
                    ],
                    focus: 0,
                    opened: self.time,
                });
            }
            ItemId::CancelUpdate => {
                if let Some(updates) = &mut self.updates { updates.cancel(); }
            }
            ItemId::RestartUpdate => {
                self.dialog = Some(Dialog {
                    title: self.t(T::OtaRestart).into(),
                    buttons: vec![
                        (self.t(T::Close).into(), DialogAction::Close),
                        (self.t(T::Reboot).into(), DialogAction::Power(PowerAction::Reboot)),
                    ],
                    focus: 0,
                    opened: self.time,
                });
            }
            ItemId::WifiScan => {
                self.wifi.networks = None;
                self.scan();
            }
            ItemId::WifiDisconnect => self.system.send(Request::WifiDisconnect),
            ItemId::WifiNetwork(ssid) => self.choose_network(ssid),
            ItemId::WifiIp(ssid) => self.open_wifi_ip(ssid),
            ItemId::WifiIpMode | ItemId::WifiIpDns => self.change_wifi_ip(&item.id),
            ItemId::WifiIpField(field) => self.edit_wifi_ip(*field),
            ItemId::WifiIpSave => self.save_wifi_ip(),
            ItemId::BtScan => self.bt_scan(),
            ItemId::BtPairRemote => {
                if self.bt_adapter_present() && self.bt.busy.is_none() {
                    self.bt_guided = Some(BtGuidedModal {
                        scanning: true,
                        devices: Vec::new(),
                        focus: 0,
                        busy: None,
                        opened: self.time,
                    });
                    self.system.send(Request::BtGuidedScanStart);
                }
            }
            ItemId::BtRemoteEnable
            | ItemId::BtRemotePreset
            | ItemId::BtRemotePowerAction
            | ItemId::BtRemoteVoiceMode => {
                self.cycle_bt_remote_item(&item.id, 1);
            }
            ItemId::BtRemoteSlot(slot) => self.open_bt_learn_modal(*slot),
            ItemId::BtRemoteResetOverrides => self.reset_bt_remote_overrides(),
            ItemId::UsbRefresh => self.system.send(Request::Refresh),
            ItemId::BtDevice(addr) => self.bt_menu(addr),
            ItemId::BtNearby(addr) => {
                if self.bt.busy.is_none() {
                    self.bt.busy = Some(addr.clone());
                    self.system.send(Request::BtPair(addr.clone()));
                }
            }
            ItemId::Theme => self.toggle_theme(),
            ItemId::HardwareDiagnostics => self.open_diagnostics(),
            ItemId::CastDevice(id) => {
                if let Some(dev) = self.cast.devices.iter().flatten().find(|d| &d.id == id).cloned() {
                    self.cast.connect(dev, CastMode::Screen);
                    self.revision += 1;
                }
            }
            ItemId::CastScan | ItemId::AirPlayAudioScan => {
                self.cast.scan();
                self.revision += 1;
            }
            ItemId::CastDisconnect | ItemId::AirPlayAudioDisconnect => {
                self.cast.disconnect();
                self.revision += 1;
            }
            ItemId::AirPlayAudioDevice(id) => {
                if let Some(dev) = self.cast.devices.iter().flatten().find(|d| &d.id == id).cloned() {
                    self.cast.connect(dev, CastMode::Audio);
                    self.revision += 1;
                }
            }
            ItemId::CastQuality => {
                let next = match self.cast.config.quality {
                    CastQuality::Smooth => CastQuality::Standard,
                    CastQuality::Standard => CastQuality::Smooth,
                };
                self.cast.set_quality(next);
                self.revision += 1;
            }
            ItemId::CastAudioMode => {
                let next = match self.cast.config.audio_mode {
                    CastAudioMode::TvOnly => CastAudioMode::Both,
                    CastAudioMode::Both => CastAudioMode::TvOnly,
                };
                self.cast.set_audio_mode(next);
                self.revision += 1;
            }
            ItemId::SleepAfter => self.cycle_sleep_after(false, 1),
            ItemId::SleepAfterCharging => self.cycle_sleep_after(true, 1),
            ItemId::BatteryPercent => {
                self.settings.battery_percent = !self.settings.battery_percent;
                self.save();
            }
            ItemId::AudioBoostMax => {
                self.step_audio_boost(1, true);
            }
            ItemId::AudioHeadroom => {
                self.step_audio_headroom(1, true);
            }
            ItemId::AudioLineOut => {
                self.step_audio_line_out(1, true);
            }
            ItemId::AudioTuningReset => self.reset_audio_tuning(),
            ItemId::FreqCpuMin => {
                self.step_freq_bound(crate::system::FreqDomain::Cpu, crate::system::FreqBound::Min, 1, true);
            }
            ItemId::FreqCpuMax => {
                self.step_freq_bound(crate::system::FreqDomain::Cpu, crate::system::FreqBound::Max, 1, true);
            }
            ItemId::FreqGpuMin => {
                self.step_freq_bound(crate::system::FreqDomain::Gpu, crate::system::FreqBound::Min, 1, true);
            }
            ItemId::FreqGpuMax => {
                self.step_freq_bound(crate::system::FreqDomain::Gpu, crate::system::FreqBound::Max, 1, true);
            }
            ItemId::FreqRamMin => {
                self.step_freq_bound(crate::system::FreqDomain::Ram, crate::system::FreqBound::Min, 1, true);
            }
            ItemId::FreqRamMax => {
                self.step_freq_bound(crate::system::FreqDomain::Ram, crate::system::FreqBound::Max, 1, true);
            }
            ItemId::FreqReset => {
                if self.freq_saving() {
                    return;
                }
                self.freq_resetting = true;
                self.system.send(Request::ResetFreq);
            }
            ItemId::Zram => {
                if !self.zram.supported {
                    return;
                }
                self.zram.configured = !self.zram.configured;
                self.bg_writer.write_atomic(
                    gizlet_launcher::zram::config_path(&self.prefix),
                    gizlet_launcher::zram::render_config(self.zram.configured).into_bytes(),
                );
                if self.zram.needs_reboot() {
                    self.toast(self.t(T::ZramSavedRestart));
                }
                self.revision += 1;
            }
            ItemId::RestartPerf => {
                if self.freq_saving() {
                    self.toast(self.t(T::FreqWait));
                    return;
                }
                let freq_pending = self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.freq.as_ref())
                    .is_some_and(crate::system::FreqState::needs_reboot);
                let zram_pending = self.zram.needs_reboot();
                let confirm = match (freq_pending, zram_pending) {
                    (true, true) => T::PerfRestartConfirm,
                    (false, true) => T::ZramRestartConfirm,
                    _ => T::FreqRestartConfirm,
                };
                self.dialog = Some(Dialog {
                    title: self.t(confirm).into(),
                    buttons: vec![
                        (self.t(T::Close).into(), DialogAction::Close),
                        (self.t(T::Reboot).into(), DialogAction::Power(PowerAction::Reboot)),
                    ],
                    focus: 0,
                    opened: self.time,
                });
            }
            ItemId::UiSounds => {
                self.settings.ui_sounds = !self.settings.ui_sounds;
                self.save();
                // Heard when they come on.
                self.sounds.retain(|&(s, _)| s == Sfx::Volume);
                self.ui_sound(Sfx::Confirm);
            }
            ItemId::SwapAb => {
                self.settings.swap_ab = !self.settings.swap_ab;
                let resolved = self.bt_input_swap_override.unwrap_or(self.settings.swap_ab);
                self.sync_resolved_swap_ab(resolved);
                self.save();
            }
            ItemId::RgbLedMode => self.cycle_rgb_led_mode(1),
            ItemId::RgbLedColor => self.cycle_rgb_led_color(1),
            ItemId::Language(lang) => {
                self.settings.language = *lang;
                self.save();
                self.refresh_asset_state();
            }
            ItemId::Clock24 => {
                self.settings.clock_24h = !self.settings.clock_24h;
                self.save();
            }
            ItemId::TimeZone(zone) => {
                if item.value != ItemValue::Radio(true) {
                    self.zone_switching = Some(zone.clone());
                    self.system.send(Request::TimeZone(zone.clone()));
                }
            }
            // One service switch at a time: the next waits for the worker.
            ItemId::ServiceRunning(_) | ItemId::ServiceBoot(_) => {}
            ItemId::Brightness | ItemId::Volume | ItemId::RgbLedBrightness | ItemId::None => {}
        }
    }

    fn choose_network(&mut self, ssid: &str) {
        if self.wifi.connecting.is_some() {
            return;
        }
        let connected = matches!(self.snapshot.as_ref().map(|s| &s.wifi), Some(Ok(w)) if w.link.ssid.as_deref() == Some(ssid));
        let network = self.wifi.networks.as_ref().and_then(|n| n.iter().find(|n| n.ssid == ssid)).cloned();
        if connected {
            self.network_menu(ssid, true);
        } else if network.is_some_and(|n| n.known || !n.secured) {
            // Saved and open networks need no passphrase.
            self.connect(ssid, None);
        } else {
            let title = T::WifiPassphrase.fmt(self.lang(), &[ssid]);
            self.keyboard = Some(Keyboard::passphrase(title, ssid.into()));
        }
    }

    /// Manage a saved network even when it hasn't obtained an address.
    fn can_manage_wifi_network(&self, ssid: &str) -> bool {
        self.wifi_ssid() == Some(ssid) || self.wifi.networks.iter().flatten().any(|n| n.known && n.ssid == ssid)
    }

    fn network_menu(&mut self, ssid: &str, connected: bool) {
        let mut buttons = vec![(self.t(T::WifiIp).into(), DialogAction::WifiIp(ssid.into()))];
        if connected {
            buttons.push((self.t(T::WifiDisconnect).into(), DialogAction::WifiDisconnect));
        }
        buttons.push((self.t(T::WifiForget).into(), DialogAction::WifiForget(ssid.into())));
        buttons.push((self.t(T::Close).into(), DialogAction::Close));
        self.dialog = Some(Dialog { title: ssid.into(), buttons, focus: 0, opened: self.time });
    }

    fn connect(&mut self, ssid: &str, passphrase: Option<String>) {
        self.wifi.connecting = Some(ssid.into());
        self.system.send(Request::WifiConnect { ssid: ssid.into(), passphrase });
    }

    fn bt_menu(&mut self, address: &str) {
        if self.bt.busy.is_some() {
            return;
        }
        let Some(Ok(bt)) = self.snapshot.as_ref().map(|s| &s.bluetooth) else { return };
        let Some(dev) = bt.devices.iter().find(|d| d.address == address) else { return };
        let can_connect_audio = bt.adapter.as_ref().is_some_and(|a| a.br_edr) && bt.audio_ready;
        let title = if dev.connected && dev.audio_output {
            match self.snapshot.as_ref().and_then(|s| s.volume.as_ref().ok()) {
                Some(v) => format!("{} · {} ({:.0}%)", dev.name, self.t(T::AudioOutput), v * 100.0),
                None => format!("{} · {}", dev.name, self.t(T::AudioOutput)),
            }
        } else {
            dev.name.clone()
        };
        let mut buttons = Vec::new();
        if dev.connected {
            buttons.push((self.t(T::WifiDisconnect).into(), DialogAction::BtDisconnect(dev.address.clone())));
        } else if dev.kind != DeviceKind::Speaker || can_connect_audio {
            buttons.push((self.t(T::BtConnect).into(), DialogAction::BtConnect(dev.address.clone())));
        }
        if dev.kind != DeviceKind::Speaker {
            buttons.push((self.t(T::BtConfigureRemote).into(), DialogAction::BtConfigureRemote(dev.address.clone())));
        }
        buttons.push((self.t(T::BtForget).into(), DialogAction::BtForget(dev.address.clone())));
        buttons.push((self.t(T::Close).into(), DialogAction::Close));
        self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
    }

    fn dialog_input(&mut self, input: &Input) {
        if self.confirm_input(input) {
            return;
        }
        let Some(d) = self.dialog.as_mut() else { return };
        let n = d.buttons.len().max(1);
        let region_picker = matches!(d.buttons.first(), Some((_, DialogAction::SiteRegion(None))));
        for &a in &input.pressed {
            match a {
                Action::Up | Action::Left => {
                    d.focus = (d.focus + n - 1) % n;
                    self.dialog_hold.elapsed = 0.0;
                }
                Action::Down | Action::Right => {
                    d.focus = (d.focus + 1) % n;
                    self.dialog_hold.elapsed = 0.0;
                }
                Action::L if region_picker => d.focus = d.focus.saturating_sub(10),
                Action::R if region_picker => d.focus = (d.focus + 10).min(n - 1),
                Action::B => {
                    // B on an app's install request is its Cancel.
                    let decline = d.buttons.iter().find(|(_, action)| matches!(action, DialogAction::ConfirmDecline(_))).map(|(_, action)| action.clone());
                    self.dialog = None;
                    self.dialog_hold = DialogHold::default();
                    if let Some(decline) = decline {
                        self.dialog_action(decline);
                    }
                    return;
                }
                Action::A => {
                    let action = d.buttons.get(d.focus).map(|b| b.1.clone()).unwrap_or(DialogAction::Close);
                    if matches!(action, DialogAction::SetUsbHost { .. }) {
                        // Hold-to-confirm action: a fresh A press arms the 2-second hold
                        // rather than firing on a single tap.
                        self.dialog_hold.armed = true;
                        return;
                    }
                    self.dialog = None;
                    self.dialog_hold = DialogHold::default();
                    self.dialog_action(action);
                    return;
                }
                _ => {}
            }
        }
    }

    fn step_dialog_hold(&mut self, input: &Input, dt: f32) {
        let target_port = self
            .dialog
            .as_ref()
            .and_then(|d| d.buttons.get(d.focus))
            .and_then(|(_, action)| match action {
                DialogAction::SetUsbHost { port_id } => Some(port_id.clone()),
                _ => None,
            });
        let Some(port_id) = target_port else {
            if self.dialog_hold.elapsed > 0.0 {
                self.dialog_hold.elapsed = 0.0;
                self.revision += 1;
            }
            return;
        };
        if !input.held(Action::A) {
            self.dialog_hold.armed = true;
            if self.dialog_hold.elapsed > 0.0 {
                self.dialog_hold.elapsed = 0.0;
                self.revision += 1;
            }
            return;
        }
        if !self.dialog_hold.armed {
            return;
        }
        self.dialog_hold.elapsed += dt;
        self.revision += 1;
        if self.dialog_hold.elapsed >= USB_HOST_HOLD_SECONDS {
            self.dialog = None;
            self.dialog_hold = DialogHold::default();
            self.ui_sound(Sfx::Confirm);
            self.start_usb_port_mode(port_id, crate::system::UsbPortMode::Host);
        }
    }

    /// Does what a dialog's button chose.
    fn dialog_action(&mut self, action: DialogAction) {
                    match action {
                        DialogAction::Power(PowerAction::Reboot | PowerAction::PowerOff) if self.store.busy() => {
                            self.toast(self.t(T::StoreWait));
                        }
                        DialogAction::Power(PowerAction::Reboot | PowerAction::PowerOff) if self.freq_saving() => {
                            self.toast(self.t(T::FreqWait));
                        }
                        DialogAction::Power(PowerAction::Reboot | PowerAction::PowerOff)
                            if self.inbox.state.as_ref().is_some_and(|s| s.applying) =>
                        {
                            self.toast(self.t(T::InboxPowerWait));
                        }
                        DialogAction::Power(p @ (PowerAction::Reboot | PowerAction::PowerOff)) if self.installing_update() => {
                            self.power_after_download(p);
                        }
                        DialogAction::Power(p) => {
                            if matches!(p, PowerAction::Reboot | PowerAction::PowerOff) {
                                self.flush_writes();
                            }
                            self.system.send(Request::Power(p));
                            let label = match p {
                                PowerAction::Sleep => T::Sleep,
                                PowerAction::Reboot => T::Reboot,
                                PowerAction::PowerOff => T::PowerOff,
                            };
                            self.toast(self.t(label));
                        }
                        DialogAction::WifiIp(ssid) => self.open_wifi_ip(&ssid),
                        DialogAction::WifiDisconnect => self.system.send(Request::WifiDisconnect),
                        DialogAction::WifiForget(ssid) => {
                            self.system.send(Request::WifiForget(ssid));
                            self.wifi.networks = None;
                        }
                        DialogAction::BtConnect(addr) => {
                            self.bt.busy = Some(addr.clone());
                            self.system.send(Request::BtConnect(addr));
                        }
                        DialogAction::BtConfigureRemote(addr) => {
                            self.open_bt_remote_config(&addr);
                        }
                        DialogAction::BtDisconnect(addr) => {
                            self.bt.busy = Some(addr.clone());
                            self.system.send(Request::BtDisconnect(addr));
                        }
                        DialogAction::BtForget(addr) => {
                            self.bt.busy = Some(addr.clone());
                            self.system.send(Request::BtForget(addr));
                        }
                        DialogAction::InstallUpdate
                            if !self.waiting_for_site() && self.inbox_staging_system().is_none() =>
                        {
                            if !self.sync_pending_ota() {
                                if let Some(updates) = &mut self.updates { updates.install(); }
                            }
                        }
                        DialogAction::InstallUpdate => {}
                        DialogAction::SiteRegion(region) => self.change_site(|preferences| preferences.region = region),
                        DialogAction::SiteMirror(host) => self.change_site(|preferences| preferences.mirror = host),
                        DialogAction::StoreLink(mode) => {
                            let title = match mode {
                                keyboard::StoreLink::Github => T::StoreLinkGithubPrompt,
                                keyboard::StoreLink::ShortId => T::StoreLinkShortIdPrompt,
                            };
                            self.keyboard = Some(Keyboard::text(self.t(title).into(), keyboard::Purpose::StoreLink(mode), ""));
                        }
                        DialogAction::StoreInstall { repo, id, name, channel } => {
                            let result = self.store.install(&repo, &id, &name, apps::Kind::Service, channel);
                            self.store_job_result(result);
                        }
                        DialogAction::StoreRemove { repo, id, name } => {
                            let result = self.store.remove(&repo, &id, &name);
                            self.store_job_result(result);
                        }
                        DialogAction::StoreRemoveWithShared { repo, id, name } => {
                            let clear_id = id.clone();
                            let result = self.store.remove(&repo, &id, &name);
                            if result.is_ok() {
                                self.pending_clear_shared.insert(clear_id);
                            }
                            self.store_job_result(result);
                        }
                        DialogAction::ConfirmStorageMigrateV2 => {
                            self.start_storage_migrate_v2();
                        }
                        DialogAction::ClearShared(id) => {
                            #[cfg(unix)]
                            self.scan_shared_storage(Some(id));
                        }
                        DialogAction::RuntimeCleanUnused => {
                            self.start_runtime_gc();
                        }
                        DialogAction::UsbEject(drive) => self.start_usb_eject(drive),
                        DialogAction::AssetScanNow => {
                            self.start_manual_asset_scan();
                        }
                        DialogAction::AssetScanRoot { root, mode } => {
                            self.start_asset_scan_with_options(Some(vec![root]), mode);
                        }
                        DialogAction::AssetOpenDetails(id) => {
                            let kind = self
                                .installed_package(&id)
                                .map_or(apps::Kind::App, |p| p.manifest.kind());
                            self.open_details(id, kind);
                        }
                        DialogAction::AssetOpenStore(repo) => {
                            self.store.open(&repo, None);
                            self.push(Page::StoreDetail);
                        }
                        DialogAction::AssetRemoveVolume(vol_key) => {
                            match gizlet_launcher::local_assets::remove_volume_index(
                                &self.library,
                                &vol_key,
                                &self.mounted_volumes,
                            ) {
                                Ok(_) => {
                                    // Keep this mount dismissed so removing cache does not immediately re-prompt.
                                    self.asset_prompt_dismissed.insert(vol_key);
                                    self.refresh_asset_state();
                                    self.toast(self.t(T::AssetsVolumeRemoved));
                                    self.apps_revision += 1;
                                    self.revision += 1;
                                }
                                Err(err) => self.toast(T::Failed.fmt(self.lang(), &[&err])),
                            }
                        }
                        DialogAction::AssetIgnoreVolume(vol_key) => {
                            match gizlet_launcher::local_assets::ignore_volume(&self.prefix, &vol_key) {
                                Ok(_) => {
                                    self.asset_prompt_dismissed.insert(vol_key);
                                    self.refresh_asset_state();
                                    self.toast(self.t(T::AssetsIgnoredDone));
                                    self.revision += 1;
                                }
                                Err(err) => self.toast(T::Failed.fmt(self.lang(), &[&err])),
                            }
                        }
                        DialogAction::AssetDownload { repo, id, app_name, slot } => {
                            let label = format!("{app_name} · {slot}");
                            let result = self.store.install_asset(&repo, &id, &label, &slot);
                            self.store_job_result(result);
                        }
                        DialogAction::AssetUninstall { repo, id, app_name, slot } => {
                            let label = format!("{app_name} · {slot}");
                            let result = self.store.remove_asset(&repo, &id, &label, &slot);
                            self.store_job_result(result);
                        }
                        DialogAction::AssetBrowse { id, slot, dir, kind } => {
                            self.open_asset_browser_dialog(id, slot, dir, kind);
                        }
                        DialogAction::AssetBindPath { id, slot, path } => {
                            self.bind_local_asset_path(&id, &slot, &path);
                        }
                        DialogAction::AssetEnterPath { id, slot } => {
                            let title = self.t(T::AssetBindTitle).to_string();
                            let initial = if self.mounted_volumes.media_root_present(&self.prefix, Path::new("/media/tf2")) { "/media/tf2/" } else { "/" };
                            self.keyboard = Some(Keyboard::text(
                                title,
                                keyboard::Purpose::AssetBindPath { id, slot },
                                initial,
                            ));
                        }
                        DialogAction::AssetImportPrompt { id, slot } => {
                            let title = self.t(T::AssetImportTitle).to_string();
                            let initial = if self.mounted_volumes.media_root_present(&self.prefix, Path::new("/media/tf2")) { "/media/tf2/" } else { "/" };
                            self.keyboard = Some(Keyboard::text(
                                title,
                                keyboard::Purpose::AssetImportPath { id, slot },
                                initial,
                            ));
                        }
                        DialogAction::AssetUnbind { id, slot, .. } => {
                            match gizlet_launcher::local_assets::unbind(&self.library, &id, &slot) {
                                Ok(_) => {
                                    self.refresh_asset_state();
                                    self.toast(self.t(T::AssetUnboundOk));
                                    self.apps_revision += 1;
                                    self.revision += 1;
                                }
                                Err(err) => self.toast(T::Failed.fmt(self.lang(), &[&err])),
                            }
                        }
                        DialogAction::ProfileSwitch(id) => self.switch_profile(id, None),
                        DialogAction::ProfileDelete(id) => {
                            let label = self.t(T::Delete).to_string();
                            let parental = self.parental.clone();
                            self.start_profile_op(label, T::ProfileDeleted, true, move |prefix| {
                                let result = Profiles::new(prefix.clone()).delete(&id);
                                let mut updated_parental = None;
                                if result.is_ok() && parental.is_child(&id) {
                                    let mut next = parental;
                                    next.set_child(&id, false);
                                    if next.save(&Parental::path_in(&prefix)).is_ok() {
                                        updated_parental = Some(next);
                                    }
                                }
                                (result, updated_parental)
                            });
                        }
                        action @ (DialogAction::PrinterTestPage(_) | DialogAction::PrinterDefault(_) | DialogAction::PrinterRemoveAsk(_) |
                        DialogAction::PrinterRemove(_) | DialogAction::PrintCancel(_)) => self.printer_dialog_action(action),
                        DialogAction::RemoteDisconnect(id) => {
                            if let Err(error) = self.remote.disconnect(&id) {
                                self.toast(T::Failed.fmt(self.lang(), &[&error]));
                            }
                            self.revision += 1;
                        }
                        DialogAction::SetUsbHost { port_id } => {
                            self.start_usb_port_mode(port_id, crate::system::UsbPortMode::Host);
                        }
                        DialogAction::ConfirmInstall(path) => {
                            // Read again: it is installed as it is now, and only while it still waits.
                            match confirm::pending(&self.confirm.dir).into_iter().find(|p| p.path == path) {
                                Some(request) if !self.kids => self.store.install_requested(path, &request.request, request.channel),
                                _ => self.forget_request(&path),
                            }
                        }
                        DialogAction::ConfirmDecline(path) => self.forget_request(&path),
                        DialogAction::Close => {}
                    }
    }

    fn keyboard_input(&mut self, input: &Input) {
        let Some(kb) = self.keyboard.as_mut() else { return };
        let mut submit = None;
        let mut cancel = false;
        for e in &input.text {
            match e {
                TextInput::Char(c) => kb.type_char(*c),
                TextInput::Backspace => kb.backspace(),
                TextInput::Submit => submit = kb.submit(),
                TextInput::Cancel if kb.ime.composing() => kb.ime.cancel(),
                TextInput::Cancel => cancel = true,
            }
        }
        for &a in &input.pressed {
            if kb.allows_ime() {
                if let Some(ime_action) = crate::ime::action(a) {
                    if kb.ime.control(ime_action) {
                        continue;
                    }
                }
            }
            match a {
                Action::Up => kb.move_by(0, -1),
                Action::Down => kb.move_by(0, 1),
                Action::Left => kb.move_by(-1, 0),
                Action::Right => kb.move_by(1, 0),
                // B deletes; on an empty field it closes the keyboard.
                Action::B if kb.text.is_empty() && !kb.ime.composing() => cancel = true,
                Action::B => kb.backspace(),
                Action::Y => kb.type_char(if kb.is_ipv4() { '.' } else { ' ' }),
                Action::X if kb.is_ipv4() => {
                    kb.text.clear();
                    kb.invalid_ipv4 = false;
                }
                Action::X if kb.hideable() => kb.masked = !kb.masked,
                Action::Start => submit = kb.submit(),
                _ => {}
            }
        }
        if let keyboard::Outcome::Submit(text) = kb.a_input(input.pressed(Action::A), input.held(Action::A), self.time) {
            submit = Some(text);
        }
        if cancel {
            if let Some(Keyboard { purpose: keyboard::Purpose::StoreLink(mode), .. }) = self.keyboard.take() {
                self.store_link_dialog(mode);
            }
        } else if let Some(text) = submit {
            let purpose = kb.purpose.clone();
            // A name that cannot be used keeps the keyboard open to fix it.
            let name = text.trim().to_ascii_lowercase();
            if purpose == keyboard::Purpose::Hostname && !name.is_empty() && !valid_hostname(&name) {
                self.toast(self.t(T::HostnameInvalid));
                return;
            }
            if kb.is_ipv4() && !text.is_empty() && text.parse::<std::net::Ipv4Addr>().is_err() {
                // The keyboard covers the page's normal toast area.
                kb.invalid_ipv4 = true;
                return;
            }
            if purpose == keyboard::Purpose::PrinterAddress && !printer_settings::is_printer_address(&text) {
                self.toast(self.t(T::PrintAddressInvalid));
                return;
            }
            if purpose == keyboard::Purpose::LanJoinCode {
                let code = text.trim();
                let valid = (4..=16).contains(&code.len())
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                if !valid {
                    self.toast(self.t(T::LanJoinCodeInvalid));
                    return;
                }
            }
            // A lookup by GitHub repository needs its owner too; the prompt says how.
            if let keyboard::Purpose::StoreLink(mode) = &purpose {
                let link = text.trim();
                if link.is_empty() || (*mode == keyboard::StoreLink::Github && !link.contains('/')) {
                    let prompt = kb.title.clone();
                    self.toast(prompt);
                    return;
                }
            }
            if let keyboard::Purpose::ProfileName(id) = &purpose {
                if profiles::name_problem(&text).is_some() {
                    self.toast(self.t(T::ProfileNameInvalid));
                    return;
                }
                let taken = self.profiles.list.iter().any(|p| Some(&p.id) != id.as_ref() && self.profile_label(p).to_lowercase() == text.to_lowercase());
                if taken {
                    self.toast(self.t(T::ProfileNameTaken));
                    return;
                }
            }
            if purpose == keyboard::Purpose::ParentPin(keyboard::Pin::New) && parental::pin_problem(&text).is_some() {
                self.toast(self.t(T::PinInvalid));
                return;
            }
            self.keyboard = None;
            match purpose {
                // The same name is not stored, so a default one keeps following the adapter.
                keyboard::Purpose::Hostname if self.snapshot.as_ref().is_some_and(|s| s.hostname == name) => {}
                keyboard::Purpose::Hostname => {
                    let saved = if name.is_empty() { self.t(T::HostnameDefault).into() } else { T::HostnameSaved.fmt(self.lang(), &[&name]) };
                    self.system.send(Request::Hostname(name));
                    self.toast(saved);
                }
                keyboard::Purpose::WifiPassphrase(ssid) => self.connect(&ssid, Some(text)),
                keyboard::Purpose::WifiIp(field) => self.set_wifi_ip_field(field, text),
                keyboard::Purpose::StoreSearch => {
                    self.store.search(text);
                    if self.page() != Page::StoreSearch {
                        self.push(Page::StoreSearch);
                    }
                }
                keyboard::Purpose::StoreLink(mode) => {
                    // A Short ID is looked up as one, even with a '.' that would read as an address.
                    let link = text.trim();
                    let link = match mode {
                        keyboard::StoreLink::ShortId if !link.contains('/') => format!("gizlet.io/{}", link.to_ascii_lowercase()),
                        _ => link.to_string(),
                    };
                    self.store.resolve(link);
                    self.toast(self.t(T::StoreOpening));
                }
                keyboard::Purpose::PrinterAddress => self.add_printer_at(&text),
                keyboard::Purpose::LanJoinCode => {
                    self.lan.apply_join_code(text.trim().to_ascii_uppercase());
                    self.revision += 1;
                }
                keyboard::Purpose::ProfileName(None) => {
                    let label = self.t(T::ProfileCreate).to_string();
                    self.start_profile_op(label, T::ProfileCreated, false, move |prefix| {
                        (Profiles::new(prefix).create(&text), None)
                    });
                }
                keyboard::Purpose::ProfileName(Some(id)) => {
                    let label = self.t(T::ProfileRename).to_string();
                    self.start_profile_op(label, T::ProfileRenamed, false, move |prefix| {
                        (Profiles::new(prefix).rename(&id, &text), None)
                    });
                }
                keyboard::Purpose::ParentPin(pin) => self.pin_entered(pin, text),
                keyboard::Purpose::SshPassword if text.is_empty() => {}
                keyboard::Purpose::SshPassword => {
                    self.system.send(Request::SshPassword(text));
                    self.toast(self.t(T::SshPasswordSaved));
                }
                keyboard::Purpose::AssetBindPath { id, slot } => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        self.bind_local_asset_path(&id, &slot, std::path::Path::new(trimmed));
                    }
                }
                keyboard::Purpose::AssetImportPath { id, slot } => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        self.start_asset_archive_import(id, slot, PathBuf::from(trimmed));
                    }
                }
            }
        }
    }

    fn missing(&self, m: &Missing, no_hw: T, no_hw_body: Option<T>) -> Item {
        let l = self.lang();
        match m {
            Missing::NoHardware => Item::notice(no_hw.get(l), no_hw_body.map(|b| b.get(l)).unwrap_or("")),
            Missing::NoService(name) => Item::notice(T::MissingService.fmt(l, &[name]), T::MissingServiceBody.get(l)),
            Missing::ManagedBySystem => Item::notice(T::ManagedBySystem.get(l), T::ManagedBySystemBody.get(l)),
            Missing::Error(e) => Item::notice(T::DeviceError.fmt(l, &[e]), ""),
        }
    }

    /// The rows of a settings category, from the current state.
    fn site_target(&self) -> String {
        sites::env_override().unwrap_or_else(|| {
            self.site_preferences.host(&self.site_mirrors, self.source.as_ref()).to_owned()
        })
    }

    fn site_host(&self) -> String {
        sites::env_override()
            .map(|origin| origin.strip_prefix("https://").map(str::to_owned).unwrap_or(origin))
            .unwrap_or_else(|| self.site_preferences.host(&self.site_mirrors, self.source.as_ref()).to_owned())
    }

    fn waiting_for_site(&self) -> bool {
        sites::env_override().is_none() && self.site_preferences.mirror.is_none() && self.source_work.is_some()
    }

    fn sync_update_site(&mut self) {
        let target = self.site_target();
        if self.updates.as_ref().is_some_and(|updates| {
            !updates.installing() && updates.source.as_deref().is_some_and(|source| source != target)
        }) {
            let focused = self.focused_item();
            self.updates.as_mut().unwrap().reset_check();
            self.revision += 1;
            self.refocus(focused);
        }
    }

    fn choose_site_mirror(&mut self) {
        let mut buttons = vec![(self.t(T::SiteMirrorAutomatic).into(), DialogAction::SiteMirror(None))];
        buttons.extend(self.site_mirrors.hosts().into_iter().map(|host| {
            (host.into(), DialogAction::SiteMirror(Some(host.into())))
        }));
        let selected = DialogAction::SiteMirror(self.site_preferences.mirror.clone());
        let focus = buttons.iter().position(|(_, action)| action == &selected).unwrap_or(0);
        self.dialog = Some(Dialog { title: self.t(T::SiteMirror).into(), buttons, focus, opened: self.time });
    }

    fn region_name(&self, chinese: &'static str, english: &'static str) -> &'static str {
        if self.lang() == Language::ZhCn { chinese } else { english }
    }

    fn choose_site_region(&mut self) {
        let mut buttons = vec![(self.t(T::SiteRegionAutomatic).into(), DialogAction::SiteRegion(None))];
        let mut regions: Vec<_> = sites::regions().map(|(code, chinese, english)| {
            let label = format!("{} · {}", code.to_ascii_uppercase(), self.region_name(chinese, english));
            (label, DialogAction::SiteRegion(Some(code.to_ascii_lowercase())))
        }).collect();
        regions.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        buttons.extend(regions);
        let selected = DialogAction::SiteRegion(self.site_preferences.region.clone());
        let focus = buttons.iter().position(|(_, action)| action == &selected).unwrap_or(0);
        self.dialog = Some(Dialog { title: self.t(T::SiteRegion).into(), buttons, focus, opened: self.time });
    }

    fn step_site_mirror(&mut self, delta: i32) {
        let mut options: Vec<Option<String>> = vec![None];
        options.extend(self.site_mirrors.hosts().into_iter().map(|h| Some(h.to_owned())));
        if options.len() <= 1 {
            return;
        }
        let cur = options.iter().position(|o| o == &self.site_preferences.mirror).unwrap_or(0) as i32;
        let next = options[(cur + delta).rem_euclid(options.len() as i32) as usize].clone();
        self.change_site(|preferences| preferences.mirror = next);
    }

    fn step_site_region(&mut self, delta: i32) {
        let mut options: Vec<Option<String>> = vec![None];
        let mut regions: Vec<(String, String)> = sites::regions()
            .map(|(code, chinese, english)| {
                let label = format!("{} · {}", code.to_ascii_uppercase(), self.region_name(chinese, english));
                (label, code.to_ascii_lowercase())
            })
            .collect();
        regions.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        options.extend(regions.into_iter().map(|(_, code)| Some(code)));
        if options.len() <= 1 {
            return;
        }
        let cur = options.iter().position(|o| o == &self.site_preferences.region).unwrap_or(0) as i32;
        let next = options[(cur + delta).rem_euclid(options.len() as i32) as usize].clone();
        self.change_site(|preferences| preferences.region = next);
    }

    fn change_site(&mut self, change: impl FnOnce(&mut sites::Preferences)) {
        let old_target = self.site_target();
        let mut preferences = self.site_preferences.clone();
        change(&mut preferences);
        self.site_preferences = preferences.clone();
        sites::invalidate_site_cache();
        let prefix = self.prefix.clone();
        self.bg_writer.run_job(move || preferences.save(&prefix));
        if old_target != self.site_target() {
            self.refresh_store_site();
        }
        self.sync_update_site();
        self.revision += 1;
    }

    fn public_ip_items(&self, items: &mut Vec<Item>) {
        items.push(Item::section(self.t(T::NetworkInternet)));
        let (ip, region) = match &self.source {
            Some(source) => {
                let unavailable = self.t(T::SourceUnavailable);
                let ip = source.ip.map(|ip| ip.to_string()).unwrap_or_else(|| unavailable.into());
                (ip, source.region.as_deref().unwrap_or(unavailable))
            }
            None => (self.t(T::SourceDetecting).into(), self.t(T::SourceDetecting)),
        };
        items.push(Item::new(ItemId::None, self.t(T::PublicIp), ItemValue::WideInfo(ip)));
        items.push(Item::new(ItemId::None, self.t(T::IpRegion), ItemValue::WideInfo(region.into())));
        if self.source_work.is_some() {
            items.push(Item::new(ItemId::None, self.t(T::PublicIpRefreshing), ItemValue::Busy));
        } else {
            items.push(Item::new(ItemId::RefreshPublicIp, self.t(T::PublicIpRefresh), ItemValue::Button));
        }
    }

    fn store_job_result<Done>(&mut self, result: Result<Done, gizlet_launcher::store::Error>) {
        if let Err(error) = result {
            self.toast(store_error(self.lang(), &error));
        }
    }

    /// Settings → Gizlet Account: the handheld's account, which the Store,
    /// apps' AI and cloud sync share, and whether apps may use AI.
    fn account_settings(&self) -> Vec<Item> {
        let mut items = vec![Item::section(self.t(T::StoreAccount))];
        match (&self.store.signing_in, &self.store.account) {
            (Some(_), _) => self.sign_in_items(&mut items),
            (None, Some(account)) => {
                items.push(Item::new(ItemId::None, self.t(T::StoreSignedInAs), ItemValue::WideInfo(account.label().into())));
                if !account.name.trim().is_empty() && !account.email.is_empty() {
                    items.push(Item::new(ItemId::None, self.t(T::StoreAccountEmail), ItemValue::WideInfo(account.email.clone())));
                }
                items.push(Item::new(ItemId::StoreSignOut, self.t(T::StoreSignOut), ItemValue::Button));
            }
            (None, None) => {
                items.push(Item::notice(self.t(T::StoreSignInWhy), self.t(T::StoreSignInWhyBody)));
                items.push(Item::new(ItemId::StoreSignIn, self.t(T::StoreSignIn), ItemValue::Button));
            }
        }
        self.ai_items(&mut items);
        items
    }

    /// A sign-in under way: where to enter the code, the code, and Cancel.
    /// The same in Settings → Gizlet Account and Remote Connection.
    fn sign_in_items(&self, items: &mut Vec<Item>) {
        let Some(signing_in) = &self.store.signing_in else { return };
        match &signing_in.code {
            None => items.push(Item::new(ItemId::None, self.t(T::StoreSignInStarting), ItemValue::Busy)),
            Some(code) => {
                items.push(Item::new(ItemId::StoreSignInQr, self.t(T::StoreSignInQr), ItemValue::Info(self.t(T::StoreSignInQrHint).into())));
                items.push(Item::new(ItemId::None, self.t(T::StoreSignInOpen), ItemValue::WideInfo(code.address().into())));
                items.push(Item::new(ItemId::None, self.t(T::StoreSignInCode), ItemValue::WideInfo(code.user_code.clone())));
                items.push(Item::new(ItemId::None, self.t(T::StoreSignInWaiting), ItemValue::Busy));
            }
        }
        items.push(Item::new(ItemId::StoreSignInCancel, self.t(T::StoreSignInCancel), ItemValue::Button));
    }

    fn ai_items(&self, items: &mut Vec<Item>) {
        let lang = self.lang();
        items.push(Item::section(self.t(T::AiSection)));
        items.push(Item::new(ItemId::AiEnabled, self.t(T::AiAllow), ItemValue::Toggle(self.ai.enabled)));
        let provider = match self.ai.provider() {
            None | Some(Provider::Checking) => None,
            Some(Provider::Connected) => Some(T::AiProviderConnected),
            Some(Provider::Unlinked) => Some(T::AiProviderUnlinked),
            Some(Provider::SignedOut) => Some(T::AiProviderSignedOut),
            Some(Provider::Unknown) => Some(T::AiProviderUnknown),
        };
        match provider {
            None => items.push(Item::new(ItemId::None, self.t(T::AiProviderChecking), ItemValue::Busy)),
            Some(value) => items.push(Item::new(ItemId::None, self.t(T::AiProvider), ItemValue::Info(self.t(value).into()))),
        }
        if self.ai.provider() == Some(Provider::Unlinked) {
            let address = format!("{}/account", self.site_host());
            items.push(Item::notice(self.t(T::AiConnect), T::AiConnectBody.fmt(lang, &[&address])));
        }
        if self.ai.testing() {
            items.push(Item::new(ItemId::None, self.t(T::AiTesting), ItemValue::Busy));
        } else {
            items.push(Item::new(ItemId::AiTest, self.t(T::AiTest), ItemValue::Button));
        }
        if let Some(why) = &self.ai.failure {
            items.push(Item::notice(self.t(T::AiTestFailed), why.clone()));
        }
        items.push(Item::new(ItemId::None, self.t(T::AiGateway), ItemValue::WideInfo(gizlet_launcher::ai::BASE_URL.into())));
    }

    /// While Settings → Gizlet Account is shown, keeps the AI rows current.
    fn update_ai(&mut self) {
        if self.settings_category_settled(Category::Account) {
            let signed_in = self.store.account.is_some();
            self.ai.refresh(self.store.store(), signed_in, self.time);
        }
        let (changed, passed) = self.ai.poll();
        if changed {
            self.revision += 1;
        }
        if passed {
            self.toast(self.t(T::AiTestPassed));
        }
    }

    /// The AI test's speech, for the main loop to play on the speaker.
    pub fn take_clip(&mut self) -> Option<gizlet_launcher::ai::check::Clip> {
        self.ai.take_clip()
    }

    /// The speaker could not play the AI test's speech.
    pub fn speaker_busy(&mut self) {
        self.toast(self.t(T::AiSpeakerBusy));
    }

    fn store_settings(&self) -> Vec<Item> {
        let lang = self.lang();
        let mut items = vec![Item::section(self.t(T::StoreDownloadCenter))];
        if !self.store.busy() {
            items.push(Item::notice(self.t(T::StoreNoDownloads), ""));
        }
        for (job, status) in self.store.jobs() {
            let id = if job.can_cancel { ItemId::StoreCancel(job.id.clone()) } else { ItemId::None };
            items.push(Item::new(id, job.name.clone(), ItemValue::Info(status.label(lang))));
        }
        self.inbox_items(&mut items);
        items
    }

    /// The web page's addresses: `http://ADDRESS[:PORT]`, then `http://NAME.local[:PORT]`
    /// where the system announces its name.
    pub fn remote_addresses(&self) -> Vec<String> {
        let Some(snap) = self.snapshot.as_ref() else { return Vec::new() };
        let ip = snap.ip();
        let name = snap.can_rename.then_some(snap.hostname.as_str());
        self.remote.addresses(ip.as_deref(), name)
    }

    /// Settings → Remote Connection's Wi-Fi Access: signed out, a way to sign
    /// in; signed in, the switch, the account, the addresses and who is connected.
    fn remote_items(&self, snap: &Snapshot, items: &mut Vec<Item>) {
        let t = |k: T| self.t(k).to_string();
        let lang = self.lang();
        items.push(Item::section(t(T::RemoteSection)));
        if self.store.signing_in.is_some() {
            self.sign_in_items(items);
            return;
        }
        let Some(account) = &self.store.account else {
            items.push(Item::new(ItemId::StoreSignIn, t(T::StoreSignIn), ItemValue::Button));
            items.push(Item::info(t(T::BatteryState), t(T::RemoteNeedsSignIn)));
            items.push(Item::notice(t(T::RemoteAbout), ""));
            return;
        };
        items.push(Item::new(ItemId::RemoteWeb, t(T::RemoteWeb), ItemValue::Toggle(self.remote.on())));
        items.push(Item::info(t(T::RemoteAccount), account.label().to_string()));
        if !self.remote.on() {
            items.push(Item::notice(t(T::RemoteAbout), ""));
            return;
        }
        if self.remote.switching.is_some() || !self.remote.running() {
            items.push(Item::new(ItemId::None, t(T::RemoteStarting), ItemValue::Busy));
            return;
        }
        let addresses = self.remote_addresses();
        if addresses.is_empty() {
            items.push(Item::info(t(T::BatteryState), t(T::RemoteNoNetwork)));
            items.push(Item::new(ItemId::RemoteWifi, t(T::StoreWifi), ItemValue::Button));
            return;
        }
        // Computers find the handheld themselves; browsers, over plain HTTP, only once allowed.
        items.push(Item::new(ItemId::RemoteBrowsers, t(T::RemoteBrowsers), ItemValue::Toggle(self.remote.browsers)));
        if self.remote.browsers {
            for (i, address) in addresses.iter().enumerate() {
                items.push(Item::info(if i == 0 { t(T::RemoteAddress) } else { String::new() }, address.clone()));
            }
            items.push(Item::new(ItemId::RemoteQr, t(T::RemoteQr), ItemValue::Info(t(T::RemoteQrHint))));
            items.push(Item::notice(T::RemoteWarning.fmt(lang, &[account.label()]), t(T::RemoteBrowsersRisk)));
        } else {
            items.push(Item::notice(t(T::RemoteBrowsersOff), ""));
        }
        let _ = snap;
        if !self.remote.clients.is_empty() {
            items.push(Item::section(t(T::RemoteConnected)));
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            for client in &self.remote.clients {
                let kind = match client.kind {
                    gizlet_launcher::remote::lan::ClientKind::Desktop => t(T::RemoteComputer),
                    gizlet_launcher::remote::lan::ClientKind::Browser => t(T::RemoteBrowser),
                };
                let ago = now.saturating_sub(client.last);
                let when = if ago < 60 {
                    t(T::RemoteJustNow)
                } else if ago < 3600 {
                    T::RemoteMinutesAgo.fmt(lang, &[&(ago / 60).to_string()])
                } else {
                    T::RemoteHoursAgo.fmt(lang, &[&(ago / 3600).to_string()])
                };
                items.push(Item::new(ItemId::RemoteClient(client.id.clone()), client.label(), ItemValue::Info(format!("{kind} · {when}"))));
            }
        }
    }

    /// Keeps the web page's state current, and tells what it installed or removed.
    fn update_remote(&mut self) {
        let polled = self.remote.poll(self.time);
        if polled.changed {
            self.revision += 1;
        }
        if let Some(error) = polled.failure {
            self.toast(T::Failed.fmt(self.lang(), &[&error]));
        }
        if self.remote.qr && (self.page() != Page::Settings || self.remote_addresses().is_empty() || !self.remote.browsers) {
            self.remote.qr = false;
        }
        if let Some(notice) = polled.notice {
            use gizlet_launcher::remote::NoticeEvent;
            let lang = self.lang();
            let text = match notice.event {
                NoticeEvent::Installed => T::StoreInstalled.fmt(lang, &[&notice.name]),
                NoticeEvent::Updated => T::RemoteUpdated.fmt(lang, &[&notice.name]),
                NoticeEvent::Uninstalled => T::RemoteUninstalled.fmt(lang, &[&notice.name]),
                NoticeEvent::Runtime => self.t(T::RemoteRuntime).to_string(),
                NoticeEvent::Launcher => T::RemoteLauncher.fmt(lang, &[&notice.name]),
                NoticeEvent::Connected => T::RemoteClientConnected.fmt(lang, &[&notice.name]),
                NoticeEvent::SignedOut => {
                    // The service found gizlet.io signed the handheld out: so does the Launcher.
                    self.store.forget_account();
                    self.revision += 1;
                    self.t(T::RemoteSignedOutOnSite).to_string()
                }
            };
            self.toast(text);
            if matches!(notice.event, NoticeEvent::Installed | NoticeEvent::Updated | NoticeEvent::Uninstalled) {
                self.services.list = None;
                self.revision += 1;
            }
        }
    }

    pub fn settings_items(&self, cat: Category) -> Vec<Item> {
        if let Some(editor) = self.wifi.editor.as_ref().filter(|e| e.category == cat) {
            return self.wifi_ip_items(editor);
        }
        if cat == Category::Account {
            return self.account_settings();
        }
        if cat == Category::Store {
            return self.store_settings();
        }
        if cat == Category::Downloads {
            return self.downloads_settings_items();
        }
        if cat == Category::Runtimes {
            return self.runtimes_settings_items();
        }
        if cat == Category::Services {
            return self.services_settings_items();
        }
        if cat == Category::Profiles {
            let mut items = Vec::new();
            self.profile_items(&mut items);
            return items;
        }
        if cat == Category::Printers {
            let mut items = Vec::new();
            self.printer_items(&mut items);
            return items;
        }
        if cat == Category::AssetsScan {
            let mut items = Vec::new();
            self.assets_scan_items(&mut items);
            return items;
        }
        if cat == Category::Nets {
            let mut items = Vec::new();
            self.lan_items(&mut items);
            return items;
        }
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let mut items = Vec::new();
        if cat == Category::Controls {
            items.push(Item::new(ItemId::SwapAb, t(T::SwapAb), ItemValue::Toggle(self.settings.swap_ab)));
            if self.rgb_leds_available {
                items.push(Item::section(t(T::RgbLedsSection)));
                items.push(Item::new(
                    ItemId::RgbLedMode,
                    t(T::RgbLedMode),
                    ItemValue::Choice(self.rgb_mode_label(self.rgb_leds.mode)),
                ));
                if self.rgb_leds.mode.uses_color() {
                    items.push(Item::new(
                        ItemId::RgbLedColor,
                        t(T::RgbLedColor),
                        ItemValue::Choice(self.rgb_color_label(self.rgb_leds.color)),
                    ));
                }
                if self.rgb_leds.mode.is_lit() {
                    items.push(Item::new(
                        ItemId::RgbLedBrightness,
                        t(T::RgbLedBrightness),
                        ItemValue::Slider(self.rgb_leds.brightness_fraction()),
                    ));
                }
            }
            items.push(Item::section(t(T::Gamepads)));
            if self.gamepads.is_empty() {
                items.push(Item::notice(t(T::NoGamepads), ""));
            }
            for (i, name) in self.gamepads.iter().enumerate() {
                items.push(Item::info(format!("#{}", i + 1), name.clone()));
            }
            return items;
        }
        let Some(snap) = self.snapshot.as_ref() else {
            items.push(Item::new(ItemId::None, t(T::WifiScanning), ItemValue::Busy));
            return items;
        };
        match cat {
            Category::Store | Category::Account | Category::Nets => unreachable!(),
            Category::Network => self.network_items(snap, &mut items),
            Category::Wifi => {
                match &snap.wifi {
                    Err(m) => items.push(self.missing(m, T::WifiNoHardware, Some(T::WifiNoHardwareBody))),
                    Ok(w) => self.wifi_items(snap, w, &mut items),
                }
            }
            Category::Bluetooth => {
                match &snap.bluetooth {
                    Err(m) => items.push(self.missing(m, T::BtNoAdapter, Some(T::BtNoAdapterBody))),
                    Ok(bt) => self.bluetooth_items(bt, &mut items),
                }
            }
            Category::Ssh => {
                self.usb_device_items(snap, &mut items);
                self.remote_items(snap, &mut items);
                items.push(Item::section(t(T::SshSection)));
                match &snap.ssh {
                    Err(m) => items.push(self.missing(m, T::Ssh, None)),
                    Ok(s) => {
                        let on = self.ssh_switching.unwrap_or(s.on);
                        items.push(Item::new(ItemId::Ssh, t(T::Ssh), ItemValue::Toggle(on)));
                        let status = if s.running { t(T::SshRunning) } else { t(T::SshStopped) };
                        items.push(Item::info(t(T::BatteryState), status));
                        let password = s.password.clone().unwrap_or_else(|| t(T::SshPasswordUnset));
                        items.push(Item::new(ItemId::SshPassword, t(T::SshPassword), ItemValue::Info(password)));
                        if s.running {
                            match snap.ip() {
                                // NAME.local where the system announces it, and the address.
                                Some(ip) if snap.can_rename => {
                                    items.push(Item::info(t(T::SshLogin), format!("ssh root@{}.local", snap.hostname)));
                                    items.push(Item::info("", format!("ssh root@{ip}")));
                                }
                                Some(ip) => items.push(Item::info(t(T::SshLogin), format!("ssh root@{ip}"))),
                                None => items.push(Item::info(t(T::SshLogin), t(T::SshNeedsNetwork))),
                            }
                            let keys = match s.keys {
                                Some(0) | None => t(T::SshNoKeys),
                                Some(n) => T::SshKeyCount.fmt(l, &[&n.to_string()]),
                            };
                            items.push(Item::info(t(T::SshKeys), keys));
                        }
                    }
                }
            }
            Category::Display => {
                match &snap.brightness {
                    Ok(v) => items.push(Item::new(ItemId::Brightness, t(T::Brightness), ItemValue::Slider(*v))),
                    Err(m) => items.push(self.missing(m, T::NoBacklight, None)),
                }
                let theme = match self.settings.theme {
                    Theme::Dark => t(T::ThemeDark),
                    Theme::Light => t(T::ThemeLight),
                };
                items.push(Item::new(ItemId::Theme, t(T::ThemeLabel), ItemValue::Choice(theme)));

                items.push(Item::section(t(T::CastSection)));
                let quality_label = match self.cast.config.quality {
                    CastQuality::Smooth => t(T::CastQualitySmooth),
                    CastQuality::Standard => t(T::CastQualityStandard),
                };
                let audio_label = match self.cast.config.audio_mode {
                    CastAudioMode::TvOnly => t(T::CastAudioTvOnly),
                    CastAudioMode::Both => t(T::CastAudioBoth),
                };
                if let Some(dev) = self.cast.active_screen_device() {
                    let reconnecting = self.cast.status.phase == CastPhase::Reconnecting;
                    let status = if reconnecting { t(T::CastReconnecting) } else { t(T::CastCasting) };
                    items.push(Item::new(
                        ItemId::None,
                        dev.name.clone(),
                        ItemValue::CastDevice {
                            status: status.into(),
                            highlight: !reconnecting,
                            busy: reconnecting,
                            audio_only: false,
                        },
                    ));
                    if !self.cast.status.audio_active {
                        items.push(Item::info(t(T::CastVideoOnly), t(T::CastVideoOnlyHint)));
                    }
                    items.push(Item::new(ItemId::CastQuality, t(T::CastQuality), ItemValue::Choice(quality_label.into())));
                    items.push(Item::new(ItemId::CastAudioMode, t(T::CastAudioMode), ItemValue::Choice(audio_label.into())));
                    items.push(Item::new(ItemId::CastDisconnect, t(T::CastDisconnect), ItemValue::Button));
                } else if self.cast.is_connecting_screen() {
                    let name = self
                        .cast
                        .connecting_id
                        .as_deref()
                        .and_then(|id| self.cast.devices.iter().flatten().find(|d| d.id == id))
                        .map(|d| d.name.as_str())
                        .or_else(|| self.cast.status.device.as_ref().map(|d| d.name.as_str()))
                        .unwrap_or("AirPlay");
                    items.push(Item::new(ItemId::None, T::CastConnecting.fmt(l, &[name]), ItemValue::Busy));
                    items.push(Item::new(ItemId::CastDisconnect, t(T::CastCancelConnect), ItemValue::Button));
                } else {
                    if self.cast.scanning {
                        items.push(Item::new(ItemId::None, t(T::CastScanning), ItemValue::Busy));
                    }
                    match self.cast.screen_devices() {
                        Some(list) if !list.is_empty() => {
                            for dev in list {
                                let status = if self.cast.is_connecting_screen()
                                    && self.cast.connecting_id.as_deref() == Some(dev.id.as_str())
                                {
                                    t(T::CastConnectingShort)
                                } else if dev.requires_pin && !self.cast.is_paired(dev) {
                                    t(T::CastPinNeeded)
                                } else {
                                    t(T::CastDirect)
                                };
                                items.push(Item::new(
                                    ItemId::CastDevice(dev.id.clone()),
                                    dev.name.clone(),
                                    ItemValue::CastDevice {
                                        status: status.into(),
                                        highlight: false,
                                        busy: self.cast.is_connecting_screen()
                                            && self.cast.connecting_id.as_deref() == Some(dev.id.as_str()),
                                        audio_only: false,
                                    },
                                ));
                            }
                        }
                        Some(_) if !self.cast.scanning => {
                            items.push(Item::notice(t(T::CastEmpty), t(T::CastEmptyBody)));
                        }
                        _ => {}
                    }
                    if !self.cast.scanning {
                        items.push(Item::new(ItemId::CastScan, t(T::CastScan), ItemValue::Button));
                    }
                    items.push(Item::new(ItemId::CastQuality, t(T::CastQuality), ItemValue::Choice(quality_label.into())));
                    items.push(Item::new(ItemId::CastAudioMode, t(T::CastAudioMode), ItemValue::Choice(audio_label.into())));
                }
            }
            Category::Sound => {
                if !snap.audio_ready {
                    items.push(Item::notice(t(T::AudioNeedsReflash), t(T::AudioNeedsReflashBody)));
                }
                let bt_speaker = snap
                    .bluetooth
                    .as_ref()
                    .ok()
                    .and_then(|bt| bt.active_audio_label());
                if let Some(cast_name) = self.cast.active_audio_name() {
                    items.push(Item::info(t(T::AudioOutput), cast_name.to_string()));
                } else if let Some(speaker_name) = bt_speaker {
                    items.push(Item::info(t(T::AudioOutput), speaker_name));
                } else if let Some(usb) = &snap.usb_audio {
                    let label = if usb.name.to_ascii_lowercase().starts_with("usb") {
                        usb.name.clone()
                    } else {
                        format!("USB · {}", usb.name)
                    };
                    items.push(Item::info(t(T::AudioOutput), label));
                } else if let Some(local) = snap.local_audio {
                    let label = match local {
                        LocalAudioOutput::Headphones => T::AudioOutputHeadphones,
                        LocalAudioOutput::Speaker => T::AudioOutputSpeaker,
                    };
                    items.push(Item::info(t(T::AudioOutput), t(label)));
                }
                if let Ok(bt) = &snap.bluetooth {
                    if let Some(mic) = bt.voice_mic() {
                        items.push(Item::info(t(T::SoundMicInput), format!("{} · ATVV 16 kHz", mic.name)));
                    }
                }
                match &snap.volume {
                    Ok(v) => items.push(Item::new(ItemId::Volume, t(T::Volume), ItemValue::Slider(*v))),
                    Err(m) => items.push(self.missing(m, T::NoAudio, Some(T::NoAudioBody))),
                }
                items.push(Item::new(ItemId::Mute, t(T::MuteLabel), ItemValue::Toggle(self.is_muted())));
                items.push(Item::new(ItemId::UiSounds, t(T::UiSounds), ItemValue::Toggle(self.settings.ui_sounds)));

                items.push(Item::section(t(T::AirPlayAudioSection)));
                if let Some(dev) = self.cast.active_audio_cast_device() {
                    let reconnecting = self.cast.status.phase == CastPhase::Reconnecting;
                    let status = if reconnecting { t(T::CastReconnecting) } else { t(T::AirPlayAudioPlaying) };
                    items.push(Item::new(
                        ItemId::None,
                        dev.name.clone(),
                        ItemValue::CastDevice {
                            status: status.into(),
                            highlight: !reconnecting,
                            busy: reconnecting,
                            audio_only: true,
                        },
                    ));
                    items.push(Item::new(ItemId::AirPlayAudioDisconnect, t(T::AirPlayAudioDisconnect), ItemValue::Button));
                } else if self.cast.is_connecting_audio() {
                    let name = self
                        .cast
                        .connecting_id
                        .as_deref()
                        .and_then(|id| self.cast.devices.iter().flatten().find(|d| d.id == id))
                        .map(|d| d.name.as_str())
                        .or_else(|| self.cast.status.device.as_ref().map(|d| d.name.as_str()))
                        .unwrap_or("AirPlay");
                    items.push(Item::new(ItemId::None, T::CastConnecting.fmt(l, &[name]), ItemValue::Busy));
                    items.push(Item::new(ItemId::AirPlayAudioDisconnect, t(T::CastCancelConnect), ItemValue::Button));
                } else {
                    if self.cast.scanning {
                        items.push(Item::new(ItemId::None, t(T::AirPlayAudioScanning), ItemValue::Busy));
                    }
                    match self.cast.audio_devices() {
                        Some(list) if !list.is_empty() => {
                            for dev in list {
                                let status = if self.cast.is_connecting_audio()
                                    && self.cast.connecting_id.as_deref() == Some(dev.id.as_str())
                                {
                                    t(T::CastConnectingShort)
                                } else if dev.requires_pin && !self.cast.is_paired(dev) {
                                    t(T::CastPinNeeded)
                                } else {
                                    t(T::CastDirect)
                                };
                                items.push(Item::new(
                                    ItemId::AirPlayAudioDevice(dev.id.clone()),
                                    dev.name.clone(),
                                    ItemValue::CastDevice {
                                        status: status.into(),
                                        highlight: false,
                                        busy: self.cast.is_connecting_audio()
                                            && self.cast.connecting_id.as_deref() == Some(dev.id.as_str()),
                                        audio_only: true,
                                    },
                                ));
                            }
                        }
                        Some(_) if !self.cast.scanning => {
                            items.push(Item::notice(t(T::AirPlayAudioEmpty), t(T::AirPlayAudioEmptyBody)));
                        }
                        _ => {}
                    }
                    if !self.cast.scanning {
                        items.push(Item::new(ItemId::AirPlayAudioScan, t(T::CastScan), ItemValue::Button));
                    }
                    items.push(Item::notice(t(T::AirPlayAudioHomePodHint), t(T::AirPlayAudioHomePodHintBody)));
                }

                items.push(Item::section(t(T::BgmSection)));
                items.push(Item::new(ItemId::BgmOn, t(T::BgmLabel), ItemValue::Toggle(self.settings.bgm_on)));
                if let Some(tuning) = snap.audio_tuning.as_ref().filter(|st| st.caps.has_any()) {
                    let external_active = self.cast.active_audio_name().is_some()
                        || snap
                            .bluetooth
                            .as_ref()
                            .ok()
                            .and_then(|bt| bt.active_audio_label())
                            .is_some()
                        || snap.usb_audio.is_some();
                    let headphones_active = !external_active
                        && matches!(snap.local_audio, Some(LocalAudioOutput::Headphones));
                    let bypassed = external_active || headphones_active;
                    let bypass_label = if headphones_active {
                        t(T::AudioTuningBypassHeadphones)
                    } else {
                        t(T::AudioTuningBypassExternal)
                    };
                    items.push(Item::section(t(T::AudioTuningSection)));
                    if tuning.caps.has_boost {
                        let steps = tuning.caps.boost_steps();
                        let cur = tuning.effective_boost_db();
                        let idx = steps.iter().position(|&v| v == cur).unwrap_or(0);
                        let frac = if steps.len() > 1 {
                            idx as f32 / (steps.len() - 1) as f32
                        } else {
                            0.0
                        };
                        let warn = !bypassed && tuning.boost_is_warn();
                        let warn_from = if tuning.caps.max_boost_db > tuning.caps.stock_max_boost_db {
                            steps
                                .iter()
                                .position(|&v| v == tuning.caps.stock_max_boost_db)
                                .map(|i| i as f32 / (steps.len() - 1).max(1) as f32)
                        } else {
                            None
                        };
                        let choice_label = if cur == 0 {
                            t(T::AudioBoostOff)
                        } else {
                            format!("+{cur} dB")
                        };
                        let summary = if bypassed {
                            bypass_label.clone()
                        } else if warn {
                            T::AudioBoostHigh.fmt(l, &[&cur.to_string()])
                        } else {
                            choice_label.clone()
                        };
                        let labels = steps
                            .iter()
                            .map(|&db| if db == 0 { "0".into() } else { format!("+{db}") })
                            .collect();
                        items.push(Item::new(
                            ItemId::None,
                            t(T::AudioBoostBar),
                            ItemValue::AudioGainBar {
                                summary,
                                labels,
                                fraction: if bypassed { 0.0 } else { frac },
                                warn_from,
                                warn,
                                bypassed,
                            },
                        ));
                        items.push(Item::new(
                            ItemId::AudioBoostMax,
                            t(T::AudioBoostMax),
                            ItemValue::Choice(choice_label),
                        ));
                    }
                    if let Some(lo) = &tuning.caps.line_out {
                        let cur = tuning.effective_line_out().unwrap_or(lo.default_level);
                        let choice_label = lo.format_level(cur);
                        let warn = !bypassed && tuning.line_out_is_warn();
                        let warn_from = (lo.stock_max < lo.max).then(|| lo.fraction(lo.stock_max));
                        let summary = if bypassed {
                            bypass_label.clone()
                        } else if warn {
                            T::AudioLineOutHigh.fmt(l, &[&choice_label])
                        } else {
                            choice_label.clone()
                        };
                        items.push(Item::new(
                            ItemId::None,
                            t(T::AudioLineOutBar),
                            ItemValue::AudioGainBar {
                                summary,
                                labels: lo.tick_labels(),
                                fraction: if bypassed {
                                    lo.fraction(lo.headphone_level)
                                } else {
                                    lo.fraction(cur)
                                },
                                warn_from,
                                warn,
                                bypassed,
                            },
                        ));
                        items.push(Item::new(
                            ItemId::AudioLineOut,
                            t(T::AudioLineOut),
                            ItemValue::Choice(choice_label),
                        ));
                    } else if tuning.caps.has_headroom {
                        let steps = tuning.caps.headroom_steps();
                        let cur = tuning.effective_headroom_db();
                        let idx = steps.iter().position(|&v| v == cur).unwrap_or(0);
                        let frac = if steps.len() > 1 {
                            idx as f32 / (steps.len() - 1) as f32
                        } else {
                            0.0
                        };
                        let warn = !bypassed && tuning.headroom_is_warn();
                        let warn_from = (tuning.caps.stock_min_headroom_db
                            > tuning.caps.min_headroom_db)
                            .then(|| {
                                steps
                                    .iter()
                                    .position(|&v| v == tuning.caps.stock_min_headroom_db)
                                    .map(|i| i as f32 / (steps.len() - 1).max(1) as f32)
                            })
                            .flatten();
                        let choice_label = if cur == 0 {
                            t(T::AudioHeadroomFull)
                        } else if cur == tuning.caps.default_headroom_db {
                            T::AudioHeadroomDefault.fmt(l, &[&cur.to_string()])
                        } else {
                            format!("-{cur} dB")
                        };
                        let summary = if bypassed {
                            bypass_label
                        } else {
                            choice_label.clone()
                        };
                        let labels = steps
                            .iter()
                            .map(|&h| if h == 0 { "0 dB".into() } else { format!("-{h}") })
                            .collect();
                        items.push(Item::new(
                            ItemId::None,
                            t(T::AudioHeadroomBar),
                            ItemValue::AudioGainBar {
                                summary,
                                labels,
                                fraction: if bypassed { 1.0 } else { frac },
                                warn_from,
                                warn,
                                bypassed,
                            },
                        ));
                        items.push(Item::new(
                            ItemId::AudioHeadroom,
                            t(T::AudioHeadroom),
                            ItemValue::Choice(choice_label),
                        ));
                    }
                    if !tuning.is_default() {
                        items.push(Item::new(
                            ItemId::AudioTuningReset,
                            t(T::AudioTuningReset),
                            ItemValue::Button,
                        ));
                    }
                    if !bypassed && tuning.any_warn() {
                        items.push(Item::notice(
                            t(T::AudioTuningWarnTitle),
                            t(T::AudioTuningWarnBody),
                        ));
                    } else {
                        items.push(Item::notice(t(T::AudioTuningAbout), ""));
                    }
                }
            }
            Category::Battery => {
                match &snap.battery {
                    Ok(b) => {
                        items.push(Item::new(
                            ItemId::None,
                            t(T::BatteryLevel),
                            ItemValue::Bar { value: format!("{}%", b.percent), fraction: b.percent as f32 / 100.0, warn: b.percent <= 15 },
                        ));
                        let state = match b.charge {
                            crate::system::Charge::Charging => t(T::Charging),
                            crate::system::Charge::Full => t(T::Full),
                            crate::system::Charge::Discharging => t(T::Discharging),
                            crate::system::Charge::Plugged => t(T::Plugged),
                        };
                        items.push(Item::info(t(T::BatteryState), state));
                        if let Some(mw) = b.power_mw {
                            let label = if b.charge == crate::system::Charge::Charging { T::ChargePower } else { T::PowerDraw };
                            items.push(Item::info(t(label), format!("{:.2} W", mw as f32 / 1000.0)));
                        }
                        if let Some(m) = b.minutes_left {
                            let left = if m < 60 {
                                T::Minutes.fmt(l, &[&m.to_string()])
                            } else {
                                T::HoursMinutes.fmt(l, &[&(m / 60).to_string(), &(m % 60).to_string()])
                            };
                            items.push(Item::info(t(T::TimeLeft), left));
                        }
                    }
                    Err(m) => items.push(self.missing(m, T::NoBattery, Some(T::NoBatteryBody))),
                }
                // Only where the device can sleep.
                if snap.power.contains(&PowerAction::Sleep) {
                    let battery = self.sleep_after_label(self.power.sleep_after);
                    let charging = self.sleep_after_label(self.power.sleep_after_charging);
                    items.push(Item::new(ItemId::SleepAfter, t(T::SleepAfter), ItemValue::Choice(battery)));
                    items.push(Item::new(ItemId::SleepAfterCharging, t(T::SleepAfterCharging), ItemValue::Choice(charging)));
                }
                items.push(Item::new(ItemId::BatteryPercent, t(T::BatteryPercent), ItemValue::Toggle(self.settings.battery_percent)));
            }
            Category::Performance => {
                let load = snap.load;
                let freq = snap.freq.as_ref().filter(|f| f.has_any());
                let has_ram = load.ram_mhz.is_some() || freq.is_some_and(|f| f.ram.is_some());
                if load.cpu_mhz.is_some() || load.gpu_mhz.is_some() || load.ram_mhz.is_some() || freq.is_some() {
                    let section = if has_ram { T::FreqSectionWithRam } else { T::FreqSection };
                    items.push(Item::section(t(section)));
                }
                if let Some(mhz) = load.cpu_mhz {
                    let value = match load.cpu_busy {
                        Some(busy) => T::CpuBusy.fmt(l, &[&mhz.to_string(), &busy.to_string()]),
                        None => format!("{mhz} MHz"),
                    };
                    items.push(Item::info(t(T::CpuClock), value));
                }
                if let Some(mhz) = load.gpu_mhz {
                    items.push(Item::info(t(T::GpuClock), format!("{mhz} MHz")));
                }
                if let Some(mhz) = load.ram_mhz {
                    items.push(Item::info(t(T::RamClock), format!("{mhz} MHz")));
                }
                if let Some(f) = freq {
                    if let Some(cpu) = &f.cpu {
                        let range = if self.freq_resetting {
                            cpu.default_range
                        } else {
                            self.freq_cpu_switching.unwrap_or(cpu.configured)
                        };
                        items.push(Self::freq_range_bar_item(l, &t(T::FreqCpuRange), cpu, range));
                        items.push(Item::new(
                            ItemId::FreqCpuMin,
                            t(T::FreqCpuMin),
                            ItemValue::Choice(format!("{} MHz", range.min_mhz)),
                        ));
                        items.push(Item::new(
                            ItemId::FreqCpuMax,
                            t(T::FreqCpuMax),
                            ItemValue::Choice(format!("{} MHz", range.max_mhz)),
                        ));
                    }
                    if let Some(gpu) = &f.gpu {
                        let range = if self.freq_resetting {
                            gpu.default_range
                        } else {
                            self.freq_gpu_switching.unwrap_or(gpu.configured)
                        };
                        items.push(Self::freq_range_bar_item(l, &t(T::FreqGpuRange), gpu, range));
                        items.push(Item::new(
                            ItemId::FreqGpuMin,
                            t(T::FreqGpuMin),
                            ItemValue::Choice(format!("{} MHz", range.min_mhz)),
                        ));
                        items.push(Item::new(
                            ItemId::FreqGpuMax,
                            t(T::FreqGpuMax),
                            ItemValue::Choice(format!("{} MHz", range.max_mhz)),
                        ));
                    }
                    if let Some(ram) = &f.ram {
                        let range = if self.freq_resetting {
                            ram.default_range
                        } else {
                            self.freq_ram_switching.unwrap_or(ram.configured)
                        };
                        items.push(Self::freq_range_bar_item(l, &t(T::FreqRamRange), ram, range));
                        items.push(Item::new(
                            ItemId::FreqRamMin,
                            t(T::FreqRamMin),
                            ItemValue::Choice(format!("{} MHz", range.min_mhz)),
                        ));
                        items.push(Item::new(
                            ItemId::FreqRamMax,
                            t(T::FreqRamMax),
                            ItemValue::Choice(format!("{} MHz", range.max_mhz)),
                        ));
                    }
                    if !self.freq_saving() && !f.is_default() {
                        items.push(Item::new(ItemId::FreqReset, t(T::FreqReset), ItemValue::Button));
                    }
                }
                items.push(Item::section(t(T::ZramSection)));
                if self.zram.supported {
                    items.push(Item::new(
                        ItemId::Zram,
                        t(T::ZramToggle),
                        ItemValue::Toggle(self.zram.configured),
                    ));
                } else {
                    items.push(Item::notice(t(T::ZramToggle), t(T::ZramNeedsReflash)));
                }
                let freq_pending = freq.is_some_and(crate::system::FreqState::needs_reboot);
                let zram_pending = self.zram.needs_reboot();
                if self.freq_saving() {
                    items.push(Item::new(ItemId::None, t(T::FreqSaving), ItemValue::Busy));
                } else if freq_pending || zram_pending {
                    let body = match (freq_pending, zram_pending) {
                        (true, true) => T::PerfRestartBody,
                        (false, true) => T::ZramRestartBody,
                        _ => T::FreqRestartBody,
                    };
                    items.push(Item::notice(t(T::FreqRestartTitle), t(body)));
                    if snap.power.contains(&PowerAction::Reboot) {
                        items.push(Item::new(ItemId::RestartPerf, t(T::FreqRestartButton), ItemValue::Button));
                    }
                } else if freq.is_some() {
                    items.push(Item::notice(t(T::FreqAbout), ""));
                }
            }
            Category::Controls => unreachable!(),
            Category::Usb => self.usb_items(snap, &mut items),
            Category::Language => {
                for lang in Language::ALL {
                    let label = match lang {
                        Language::Auto => t(T::LangAuto),
                        Language::ZhCn => "简体中文".into(),
                        Language::En => "English".into(),
                    };
                    items.push(Item::new(ItemId::Language(lang), label, ItemValue::Radio(self.settings.language == lang)));
                }
            }
            Category::Time => {
                let now = clock::now();
                items.push(Item::info(t(T::TimeNow), format!("{}  {}", now.date(l == Language::ZhCn), now.time(self.settings.clock_24h))));
                if let Ok(c) = &snap.clock {
                    items.push(Item::info(t(T::NetworkTime), if c.synced { t(T::TimeSynced) } else { t(T::TimeNotSynced) }));
                }
                items.push(Item::new(ItemId::Clock24, t(T::Clock24), ItemValue::Toggle(self.settings.clock_24h)));
                items.push(Item::section(t(T::TimeZone)));
                match &snap.clock {
                    Ok(c) => {
                        let current = self.zone_switching.as_deref().unwrap_or_else(|| c.zone_selection());
                        let automatic = current == AUTO_TIME_ZONE;
                        let listed = Zone::find(current);
                        items.push(Item::new(ItemId::TimeZone(AUTO_TIME_ZONE.into()), t(T::TimeZoneAuto), ItemValue::Radio(automatic)));
                        if automatic {
                            use crate::system::AutoTimeZone;

                            let zone = Zone::find(&c.zone).map_or_else(|| c.zone.clone(), |zone| zone.label(l));
                            items.push(Item::info(t(T::TimeZoneCurrent), zone));
                            match &c.automatic {
                                None | Some(AutoTimeZone::Detecting) => {
                                    items.push(Item::info(t(T::TimeZoneLookup), t(T::SourceDetecting)));
                                }
                                Some(AutoTimeZone::Unavailable) => {
                                    items.push(Item::info(t(T::TimeZoneLookup), t(T::SourceUnavailable)));
                                }
                                Some(AutoTimeZone::Failed(error)) => {
                                    items.push(Item::notice(t(T::TimeZoneApplyFailed), error));
                                }
                                Some(AutoTimeZone::Applied) => {}
                            }
                        } else if listed.is_none() {
                            items.push(Item::new(ItemId::TimeZone(current.into()), current, ItemValue::Radio(true)));
                        }
                        for z in ZONES {
                            let selected = listed.is_some_and(|zone| zone.name == z.name);
                            items.push(Item::new(ItemId::TimeZone(z.name.into()), z.label(l), ItemValue::Radio(selected)));
                        }
                    }
                    Err(m) => items.push(self.missing(m, T::TimeZone, None)),
                }
            }
            Category::Profiles | Category::Printers | Category::AssetsScan | Category::Downloads | Category::Runtimes | Category::Services => unreachable!(),
            Category::Storage => {
                let handheld = cfg!(feature = "gizlet-os") || snap.simulated;
                if let Some(tf1) = snap.tf1_storage {
                    self.storage_items(&mut items, T::StorageTf1User, tf1);
                    if let Some(storage) = snap.storage {
                        self.storage_items(&mut items, T::StorageSystemState, storage);
                    }
                } else {
                    let primary = if handheld { T::StorageTf1 } else { T::Storage };
                    if let Some(storage) = snap.storage {
                        self.storage_items(&mut items, primary, storage);
                    } else {
                        items.push(Item::info(t(primary), t(T::StorageUnavailable)));
                    }
                }
                if !self.kids {
                    if let Some(card) = &snap.tf2 {
                        if let Some(storage) = card.storage {
                            self.storage_items(&mut items, T::StorageTf2, storage);
                        } else if card.target.mounted() {
                            items.push(Item::info(t(T::StorageTf2), t(T::StorageUnavailable)));
                        } else if self.tf2_pending.is_none() && card.target.safe_to_remove() {
                            items.push(Item::notice(t(T::Tf2Safe), ""));
                        } else {
                            items.push(Item::section(t(T::StorageTf2)));
                        }
                        let (label, value) = match (card.target.mounted(), self.tf2_pending.is_some()) {
                            (true, false) => (T::Tf2Eject, ItemValue::Button),
                            (true, true) => (T::Tf2Ejecting, ItemValue::Busy),
                            (false, false) => (T::Tf2Remount, ItemValue::Button),
                            (false, true) => (T::Tf2Mounting, ItemValue::Busy),
                        };
                        items.push(Item::new(ItemId::Tf2(card.target.clone()), t(label), value));
                    }
                }
                if !self.kids
                    && self.storage_v2_status.as_ref().is_some_and(|s| {
                        s.layout == gizlet_launcher::storage_v2::StorageLayout::V1ThreePart
                            && s.storage_v2_base
                    })
                {
                    items.push(Item::section(t(T::StorageUpgradeV2Section)));
                    items.push(Item::new(
                        ItemId::StorageMigrateV2,
                        t(T::StorageUpgradeV2Button),
                        ItemValue::Button,
                    ));
                }
                self.runtime_storage_items(&mut items);
                self.usb_storage_items(&mut items);
                if !self.kids && self.shared_usage.iter().any(|(_, size)| *size > 0) {
                    items.push(Item::section(t(T::StorageShared)));
                    for (id, bytes) in &self.shared_usage {
                        if *bytes == 0 { continue; }
                        let label = self.apps.iter().find(|app| app.id() == id).map_or(id.as_str(), |app| app.manifest.name_for(self.lang_code()));
                        items.push(Item::new(ItemId::ClearShared(id.clone()), format!("{} · {} · {}", label, human_size(*bytes), t(T::SharedClear)), ItemValue::Button));
                    }
                }
            }
            Category::System => {
                self.update_items(&mut items);
                items.push(Item::new(ItemId::HardwareDiagnostics, t(T::HardwareDiagnosticsOpen), ItemValue::Button));
                if !snap.power.is_empty() {
                    items.push(Item::section(t(T::Power)));
                    for action in &snap.power {
                        let label = match action {
                            PowerAction::Sleep => T::Sleep,
                            PowerAction::Reboot => T::Reboot,
                            PowerAction::PowerOff => T::PowerOff,
                        };
                        items.push(Item::new(ItemId::SystemPower(*action), t(label), ItemValue::Button));
                    }
                }
                items.push(Item::section(t(T::About)));
                if self.updates.is_none() {
                    items.push(Item::info(t(T::Version), self.release.as_deref().unwrap_or_else(|| T::DevelopmentBuild.get(l))));
                }
                let unknown = || t(T::Unknown);
                items.push(Item::info(t(T::Device), snap.info.model.clone().unwrap_or_else(unknown)));
                items.push(Item::info(t(T::OperatingSystem), snap.info.os.clone()));
                items.push(Item::info(t(T::Kernel), snap.info.kernel.clone()));
                items.push(Item::info(t(T::Arch), snap.info.arch.clone()));
                items.push(Item::info(t(T::Cpus), snap.info.cpus.to_string()));
                items.push(Item::info(t(T::Memory), snap.info.memory_bytes.map(human_size).unwrap_or_else(unknown)));
                if snap.can_rename {
                    items.push(Item::new(ItemId::Hostname, t(T::Hostname), ItemValue::Info(snap.hostname.clone())));
                    items.push(Item::info(t(T::LocalAddress), format!("{}.local", snap.hostname)));
                } else {
                    items.push(Item::info(t(T::Hostname), snap.hostname.clone()));
                }
                if snap.simulated {
                    items.push(Item::info(t(T::Simulated), t(T::SimulatedOn)));
                }
            }
        }
        items
    }

    fn start_usb_port_mode(&mut self, port_id: String, mode: crate::system::UsbPortMode) {
        if self.usb_port_switching.is_some() {
            return;
        }
        self.usb_port_switching = Some((port_id.clone(), mode));
        self.system.send(Request::SetUsbPortMode { port_id, mode });
        self.revision += 1;
    }

    fn usb_port_name(label: Option<&str>, fallback_host: bool, l: Language) -> &'static str {
        match label {
            Some("bottom") => T::UsbPortBottom.get(l),
            Some("top") => T::UsbPortTop.get(l),
            Some("left") => T::UsbPortLeft.get(l),
            Some("right") => T::UsbPortRight.get(l),
            Some("host") => T::UsbPortHost.get(l),
            Some("otg") => T::UsbPortOtg.get(l),
            _ if fallback_host => T::UsbPortHost.get(l),
            _ => T::UsbPortOtg.get(l),
        }
    }

    fn usb_mode_label(mode: crate::system::UsbPortMode, shares_wifi: bool, l: Language) -> &'static str {
        match mode {
            crate::system::UsbPortMode::Disabled if shares_wifi => T::UsbModeDisabledWifi.get(l),
            crate::system::UsbPortMode::Disabled => T::UsbModeDisabled.get(l),
            crate::system::UsbPortMode::Host => T::UsbModeHost.get(l),
            crate::system::UsbPortMode::Device => T::UsbModeDevice.get(l),
        }
    }

    fn push_usb_device_status_rows(
        &self,
        port: &crate::system::UsbPortState,
        items: &mut Vec<Item>,
        include_persisted_hint: bool,
    ) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let port_name = Self::usb_port_name(Some(&port.label), false, l);
        if let Some(host) = &port.relay_host {
            items.push(Item::info(t(T::BatteryState), T::UsbDeviceConnectedTo.fmt(l, &[host])));
            let share_text = if port.relay_sharing {
                t(T::UsbDeviceSharingActive)
            } else {
                t(T::UsbDeviceSharingDirect)
            };
            items.push(Item::info(t(T::UsbDeviceSharingLabel), share_text));
        } else if port.cable_connected {
            items.push(Item::info(t(T::BatteryState), t(T::UsbDeviceConnected)));
            if let Some(ip) = &port.ipv4 {
                items.push(Item::info(t(T::RemoteAddress), ip.clone()));
            }
        } else {
            items.push(Item::info(t(T::BatteryState), t(T::UsbDeviceWaiting)));
            items.push(Item::notice(T::UsbDeviceWaitingBody.fmt(l, &[port_name]), ""));
        }
        if port.gamepad_available {
            items.push(Item::new(
                ItemId::StartUsbGamepad,
                t(T::UsbGamepadButton),
                ItemValue::Button,
            ));
        }
        if include_persisted_hint {
            items.push(Item::notice(t(T::UsbModeDevicePersistedNotice), ""));
        }
    }

    fn push_usb_peripheral_rows(dev: &crate::system::UsbDevice, l: Language, items: &mut Vec<Item>) {
        let t = |k: T| k.get(l).to_string();
        items.push(Item::section(dev.display_name()));
        items.push(Item::new(ItemId::None, t(T::UsbId), ItemValue::WideInfo(dev.id_summary())));
        let driver = if dev.drivers.is_empty() {
            t(T::UsbNoDriver)
        } else {
            dev.drivers.join(", ")
        };
        items.push(Item::new(ItemId::None, t(T::UsbDriver), ItemValue::WideInfo(driver)));
        if !dev.interfaces.is_empty() {
            items.push(Item::new(
                ItemId::None,
                t(T::UsbInterfaces),
                ItemValue::WideInfo(dev.interfaces.join(", ")),
            ));
        }
    }

    /// Settings → Remote Connection's top USB Computer Mode summary + quick jump
    /// to Settings → USB (all USB mode switching lives in Settings → USB).
    fn usb_device_items(&self, snap: &Snapshot, items: &mut Vec<Item>) {
        let Ok(ports) = &snap.usb_ports else { return };
        if ports.is_empty() {
            return;
        }
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        items.push(Item::section(t(T::UsbDeviceSection)));
        if let Some(port) = snap.active_usb_device_port() {
            let port_name = Self::usb_port_name(Some(&port.label), false, l);
            items.push(Item::info(t(T::UsbPortModeLabel), port_name));
            self.push_usb_device_status_rows(port, items, false);
        } else {
            items.push(Item::notice(t(T::UsbRemoteNoneNotice), ""));
        }
        items.push(Item::new(ItemId::OpenUsbSettings, t(T::UsbOpenSettings), ItemValue::Button));
    }

    fn usb_items(&self, snap: &Snapshot, items: &mut Vec<Item>) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let mut shown_devs = vec![false; snap.usb.len()];

        if let Ok(ports) = &snap.usb_ports {
            let single_port = ports.len() == 1;
            for port in ports {
                let port_name = Self::usb_port_name(Some(&port.label), !port.is_switchable(), l);
                items.push(Item::section(port_name));
                let switching_this = self
                    .usb_port_switching
                    .as_ref()
                    .filter(|(id, _)| id == &port.id)
                    .map(|(_, mode)| *mode);

                if port.is_switchable() {
                    let active_mode = switching_this.unwrap_or(port.mode);
                    for &mode in &port.supported_modes {
                        let label = Self::usb_mode_label(mode, port.shares_wifi(), l);
                        items.push(Item::new(
                            ItemId::UsbPortMode(port.id.clone(), mode),
                            label,
                            ItemValue::Radio(active_mode == mode),
                        ));
                    }
                } else {
                    items.push(Item::info(t(T::UsbPortModeLabel), t(T::UsbModeHostFixed)));
                }

                if switching_this.is_some() {
                    items.push(Item::new(ItemId::None, t(T::UsbModeSwitching), ItemValue::Busy));
                    continue;
                }

                if let Some(err) = &port.error {
                    let msg = match err.as_str() {
                        "wifi_quiesce_failed" => t(T::UsbErrQuiesceFailed),
                        "storage_busy" => t(T::UsbErrStorageBusy),
                        "cable_attached" => t(T::UsbErrCableAttached),
                        _ => err.clone(),
                    };
                    items.push(Item::notice(msg, ""));
                }

                match port.mode {
                    crate::system::UsbPortMode::Disabled => {
                        let body = if port.shares_wifi() {
                            T::UsbModeDisabledWifiNotice.fmt(l, &[port_name])
                        } else {
                            T::UsbModeDisabledNotice.fmt(l, &[port_name])
                        };
                        items.push(Item::notice(body, ""));
                    }
                    crate::system::UsbPortMode::Host => {
                        let mut port_has_devs = false;
                        for (idx, dev) in snap.usb.iter().enumerate() {
                            if shown_devs[idx] {
                                continue;
                            }
                            let belongs = port.matches_device(dev)
                                || (single_port && dev.sysfs_path.is_none());
                            if belongs {
                                shown_devs[idx] = true;
                                port_has_devs = true;
                                Self::push_usb_peripheral_rows(dev, l, items);
                            }
                        }
                        if !port_has_devs {
                            items.push(Item::notice(t(T::UsbModeHostReady), ""));
                        }
                    }
                    crate::system::UsbPortMode::Device => {
                        self.push_usb_device_status_rows(port, items, true);
                    }
                }
            }
        }

        let remaining: Vec<&crate::system::UsbDevice> = snap
            .usb
            .iter()
            .enumerate()
            .filter_map(|(i, d)| (!shown_devs[i]).then_some(d))
            .collect();
        if !remaining.is_empty() {
            for dev in remaining {
                Self::push_usb_peripheral_rows(dev, l, items);
            }
        } else if snap.usb_ports.is_err() && snap.usb.is_empty() {
            items.push(Item::notice(t(T::UsbNoDevices), t(T::UsbNoDevicesBody)));
        }

        if let Some(route) = &snap.usb_route {
            let zh = matches!(l, Language::ZhCn);
            items.push(Item::section(t(T::UsbDiagnosticsSection)));
            items.push(Item::new(
                ItemId::None,
                t(T::UsbRoute),
                ItemValue::WideInfo(route.route_value(zh)),
            ));
            items.push(Item::new(
                ItemId::None,
                t(T::UsbVbus),
                ItemValue::WideInfo(route.vbus_value(zh)),
            ));
        }

        self.usb_storage_items(items);
        #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
        if !*USB_STORAGE_INSTALLED {
            items.push(Item::notice(t(T::UsbNeedsImage), ""));
        }
        items.push(Item::new(ItemId::UsbRefresh, t(T::Refresh), ItemValue::Button));
    }

    fn storage_items(&self, items: &mut Vec<Item>, label: T, storage: Storage) {
        let fraction = storage.used as f32 / storage.total as f32;
        items.push(Item::new(
            ItemId::None,
            self.t(label),
            ItemValue::Bar {
                value: format!("{:.0}%", fraction * 100.0),
                fraction,
                warn: storage.available < storage.total.div_ceil(10),
            },
        ));
        items.push(Item::info(
            self.t(T::StorageUsed),
            format!("{} / {}", human_size(storage.used), human_size(storage.total)),
        ));
        items.push(Item::info(self.t(T::StorageAvailable), human_size(storage.available)));
    }

    #[cfg(unix)]
    fn scan_shared_storage(&mut self, clear: Option<String>) {
        if self.shared_scan.is_some() || self.kids { return; }
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.shared_scan = Some(rx);
        std::thread::spawn(move || {
            let library = Library::new(prefix);
            let result = (|| {
                if let Some(id) = clear { gizlet_launcher::downloads::clear(&library, &id)?; }
                gizlet_launcher::downloads::usage(&library, None).map_err(|e| e.to_string())
            })();
            let _ = tx.send(result);
        });
    }

    fn open_storage_migrate_v2_dialog(&mut self) {
        let status = self
            .storage_v2_status
            .clone()
            .unwrap_or_else(|| gizlet_launcher::storage_v2::probe_storage_status(&self.library));
        self.storage_v2_status = Some(status.clone());
        let l = self.lang();
        if !status.eligible_for_migration {
            let reason = status
                .ineligible_reason
                .as_deref()
                .unwrap_or("not eligible");
            self.dialog = Some(Dialog {
                title: T::StorageUpgradeV2Blocked.fmt(l, &[reason]),
                buttons: vec![(T::Ok.get(l).into(), DialogAction::Close)],
                focus: 0,
                opened: self.time,
            });
            return;
        }
        let p3_str = human_size(status.estimated_p3_mib.unwrap_or(2048) * 1024 * 1024);
        let p4_str = human_size(status.estimated_p4_mib.unwrap_or(512) * 1024 * 1024);
        let title = format!(
            "{}\n{}",
            T::StorageUpgradeV2Title.get(l),
            T::StorageUpgradeV2Body.fmt(l, &[&p3_str, &p4_str])
        );
        self.dialog = Some(Dialog {
            title,
            buttons: vec![
                (T::StorageUpgradeV2Confirm.get(l).into(), DialogAction::ConfirmStorageMigrateV2),
                (T::Cancel.get(l).into(), DialogAction::Close),
            ],
            focus: 1,
            opened: self.time,
        });
    }

    fn start_storage_migrate_v2(&mut self) {
        self.bg_writer.flush();
        let l = self.lang();
        match gizlet_launcher::storage_v2::request_migrate_v2(
            &self.library,
            gizlet_launcher::storage_v2::MigrateRequestOpts {
                yes: true,
                no_reboot: false,
                ..Default::default()
            },
        ) {
            Ok(outcome) => {
                if !outcome.reboot_triggered {
                    self.system.send(Request::Power(PowerAction::Reboot));
                }
            }
            Err(err) => {
                self.toast(T::Failed.fmt(l, &[&err]));
            }
        }
    }

    fn probe_storage_v2_async(&mut self) {
        if self.storage_v2_scan.is_some() || self.kids {
            return;
        }
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.storage_v2_scan = Some(rx);
        std::thread::spawn(move || {
            let library = Library::new(prefix);
            let status = gizlet_launcher::storage_v2::probe_storage_status(&library);
            let _ = tx.send(status);
        });
    }

    #[cfg(unix)]
    fn poll_shared_storage(&mut self) {
        let open = !self.kids && self.settings_category_settled(Category::Storage);
        if open && !self.shared_open {
            self.scan_shared_storage(None);
            self.probe_storage_v2_async();
        }
        self.shared_open = !self.kids && self.page() == Page::Settings && self.focused_category() == Category::Storage && (self.shared_open || open);
        if let Some(rx) = &self.storage_v2_scan {
            match rx.try_recv() {
                Ok(status) => {
                    self.storage_v2_status = Some(status);
                    self.storage_v2_scan = None;
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => self.storage_v2_scan = None,
            }
        }
        if let Some(rx) = &self.shared_scan {
            match rx.try_recv() {
                Ok(Ok(rows)) => self.shared_usage = rows,
                Ok(Err(e)) => self.toast(e),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => self.toast(self.t(T::StorageUnavailable)),
            }
            self.shared_scan = None;
        }
    }

    pub fn app_playability(&self, id: &str) -> &gizlet_launcher::local_assets::AppPlayability {
        static READY: gizlet_launcher::local_assets::AppPlayability =
            gizlet_launcher::local_assets::AppPlayability::Ready;
        self.app_playability.get(id).unwrap_or(&READY)
    }

    /// Unified playability sort tier across all Home views:
    /// `0` = Ready to play now,
    /// `1` = Offline removable storage (e.g. TF2 card unplugged) or offline dropped `.gzl` missing runtime,
    /// `2` = Missing required ROM / local asset.
    pub fn package_playability_tier(&self, id: &str) -> u8 {
        match self.app_playability(id) {
            gizlet_launcher::local_assets::AppPlayability::Ready => {
                if self.dropped_gzl_missing_runtime.contains_key(id) {
                    1
                } else {
                    0
                }
            }
            other => other.sort_tier(),
        }
    }

    /// True while `Page::StoreDetail` has an active background local-ROM pre-download probe running.
    pub fn store_asset_probe_checking(&self) -> bool {
        self.store_asset_probe
            .as_ref()
            .is_some_and(|probe| matches!(probe.state, StoreAssetProbeLoad::Checking(_)))
    }

    /// Pre-download local asset readiness status for the currently open `Page::StoreDetail`,
    /// or `None` when the package requires no local-only assets or detail metadata has not loaded yet.
    pub fn store_detail_asset_probe(&self) -> Option<StoreDetailAssetProbe<'_>> {
        let view = self.store.detail.as_ref()?;
        let detail = view.data.ready()?;
        let probe = self.store_asset_probe.as_ref()?;
        if probe.key.repo != view.repo || probe.key.app_id != detail.summary.id {
            return None;
        }
        match &probe.state {
            StoreAssetProbeLoad::Checking(_) => Some(StoreDetailAssetProbe::Checking),
            StoreAssetProbeLoad::Unavailable => Some(StoreDetailAssetProbe::Unavailable),
            StoreAssetProbeLoad::Ready(gizlet_launcher::local_assets::StoreAssetReadiness::NotRequired) => None,
            StoreAssetProbeLoad::Ready(readiness) => Some(StoreDetailAssetProbe::Ready(readiness)),
        }
    }

    fn cancel_store_asset_probe(&mut self) {
        if let Some(prev) = self.store_asset_probe.take() {
            prev.cancel.store(true, Ordering::Release);
        }
    }

    fn sync_store_asset_probe(&mut self) {
        use gizlet_launcher::local_assets::{self, AppPlayability, StoreAssetReadiness};

        let Some(view) = self.store.detail.as_ref().filter(|_| self.page() == Page::StoreDetail && !self.kids) else {
            self.cancel_store_asset_probe();
            return;
        };
        let Some(detail) = view.data.ready() else {
            self.cancel_store_asset_probe();
            return;
        };
        let summary = &detail.summary;
        let channel = self.store.channel_from(&summary.id, &view.repo)
            .filter(|_| self.installed_kind(&summary.id).is_some())
            .unwrap_or_else(|| self.store.detail_channel());
        let version = summary.channels.as_ref().and_then(|c| c.version(channel)).or(summary.version.as_deref());
        // Detail describes a single release. A different channel may even have a package
        // for this target when the displayed one has none. Resolve that offer off-thread.
        let fetch_offer = version != summary.version.as_deref();
        let package = if fetch_offer { None } else { detail.package_here() };
        let package_key = package.map(|p| p.sha256.as_deref().filter(|s| !s.is_empty()).unwrap_or(&p.file));
        let lang = self.lang_code();
        if let Some(probe) = &mut self.store_asset_probe {
            let key = &probe.key;
            if key.repo == view.repo && key.app_id == summary.id && key.channel == channel
                && key.version.as_deref() == version && key.package_key.as_deref() == package_key
                && key.asset_gen == self.asset_state_gen && key.lang == lang
            {
                if let StoreAssetProbeLoad::Checking(rx) = &probe.state {
                    probe.state = match rx.try_recv() {
                        Ok(Some(result)) => StoreAssetProbeLoad::Ready(result),
                        Err(mpsc::TryRecvError::Empty) => return,
                        Ok(None) | Err(mpsc::TryRecvError::Disconnected) => StoreAssetProbeLoad::Unavailable,
                    };
                    self.revision += 1;
                }
                return;
            }
        }
        let required_local: Vec<_> = package.into_iter().flat_map(|p| p.required_local_assets()).cloned().collect();
        if !fetch_offer && required_local.is_empty() {
            self.cancel_store_asset_probe();
            return;
        }
        let key = StoreAssetProbeKey {
            repo: view.repo.clone(), app_id: summary.id.clone(), channel,
            version: version.map(str::to_owned), package_key: package_key.map(str::to_owned),
            asset_gen: self.asset_state_gen, lang,
        };
        // Home reflects the currently installed app. Only reuse it for the same release
        // with exactly the same required slots. An update may add or drop requirements.
        let same_requirements = !fetch_offer && !summary.is_service() && self.apps.iter().any(|pkg| {
            pkg.id() == summary.id && Some(pkg.manifest.version.as_str()) == version
                && pkg.manifest.assets.iter().filter(|a| a.required).count() == required_local.len()
                && required_local.iter().all(|req| pkg.manifest.assets.iter().any(|a| {
                    a.required && !a.download && a.name == req.name && a.kind == req.kind && a.detect == req.detect
                }))
        });
        let (app_id, app_name, app_names) = (summary.id.clone(), summary.name.clone(), summary.names.clone());
        self.cancel_store_asset_probe();
        if same_requirements {
            let readiness = match self.app_playability(&app_id) {
                AppPlayability::Ready => StoreAssetReadiness::Ready { volume_label: String::new() },
                AppPlayability::Offline { slot_title, volume_label } => StoreAssetReadiness::Offline {
                    slot_title: slot_title.clone(),
                    volume_label: volume_label.clone(),
                },
                AppPlayability::Missing { slot_title } => {
                    let manual_only = required_local
                        .iter()
                        .find(|a| a.title_for(lang) == slot_title || a.name == *slot_title)
                        .is_some_and(|a| a.detect.is_empty());
                    StoreAssetReadiness::Missing {
                        slot_title: slot_title.clone(),
                        manual_only,
                    }
                }
            };
            self.store_asset_probe = Some(StoreAssetProbeState {
                key,
                cancel: Arc::new(AtomicBool::new(false)),
                state: StoreAssetProbeLoad::Ready(readiness),
            });
            self.revision += 1;
            return;
        }

        // Services, new installs and changed requirements use the read-only background probe.
        let prefix = self.prefix.clone();
        let mounted = self.mounted_volumes.clone();
        let other_channel = fetch_offer.then(|| (self.store.store().clone(), key.repo.clone(), key.version.clone()));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("gizlet-store-probe".into())
            .spawn(move || {
                let required_local = if let Some((store, repo, expected)) = other_channel {
                    let Ok(offer) = store.offer(&repo, channel) else { return };
                    if offer.id != app_id || Some(&offer.version) != expected.as_ref() {
                        return;
                    }
                    offer.package.assets.unwrap_or_default()
                } else {
                    required_local
                };
                let res = local_assets::probe_store_package_readiness(
                    &prefix,
                    &app_id,
                    &app_name,
                    &app_names,
                    &required_local,
                    &mounted,
                    lang,
                    &worker_cancel,
                );
                let _ = tx.send(res);
            });
        self.store_asset_probe = Some(StoreAssetProbeState {
            key,
            cancel,
            state: StoreAssetProbeLoad::Checking(rx),
        });
        self.revision += 1;
    }

    pub fn asset_scan_job(&self) -> Option<&gizlet_launcher::local_assets::jobs::ScanJob> {
        self.asset_scan_job.as_ref()
    }

    pub fn asset_scan_running(&self) -> bool {
        self.asset_scan_job
            .as_ref()
            .is_some_and(gizlet_launcher::local_assets::jobs::ScanJob::is_running)
    }

    /// Returns `(indexed_volume_count, total_indexed_files, distinct_matched_games)`.
    pub fn asset_index_summary(&self) -> (usize, usize, usize) {
        let vol_count = self.asset_index_cache.volumes.len();
        let file_count: usize = self
            .asset_index_cache
            .volumes
            .values()
            .map(|v| v.indexed_files)
            .sum();
        let mut distinct_games: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for v in self.asset_index_cache.volumes.values() {
            for (app_id, slots) in &v.matches {
                if slots.values().any(|list| !list.is_empty()) {
                    distinct_games.insert(app_id.as_str());
                }
            }
        }
        (vol_count, file_count, distinct_games.len())
    }

    fn refresh_asset_state(&mut self) {
        use gizlet_launcher::local_assets;
        let bindings = local_assets::load_bindings(&self.prefix);
        let index = local_assets::load_index(&self.prefix);
        let rules = local_assets::load_rules(&self.prefix);
        self.apply_asset_state_loaded(bindings, index, rules);
    }

    fn apply_asset_state_loaded(
        &mut self,
        bindings: gizlet_launcher::local_assets::AssetBindings,
        index: gizlet_launcher::local_assets::AssetIndex,
        rules: gizlet_launcher::local_assets::AssetRulesFile,
    ) {
        self.apply_asset_state_loaded_inner(bindings, index, rules, true);
    }

    pub(super) fn apply_asset_state_loaded_inner(
        &mut self,
        bindings: gizlet_launcher::local_assets::AssetBindings,
        index: gizlet_launcher::local_assets::AssetIndex,
        rules: gizlet_launcher::local_assets::AssetRulesFile,
        notify_roms: bool,
    ) {
        use gizlet_launcher::local_assets::{self, AppPlayability};
        let grid_id = (self.page() == Page::Library)
            .then(|| self.grid_package().map(|p| p.id().to_owned()))
            .flatten();
        let shelf_id = (self.page() == Page::Home && self.redesign.home_view == HomeView::Shelf)
            .then(|| self.home_at_focus())
            .flatten();
        let home_grid_id = (self.page() == Page::Home
            && (matches!(self.redesign.home_view, HomeView::All | HomeView::Games | HomeView::Apps | HomeView::Launchers)
                || (self.redesign.home_view == HomeView::Platforms && self.redesign.home_platform.is_some())))
            .then(|| self.home_grid_focused_id())
            .flatten();
        let home_list_id = self.in_home_list().then(|| self.home_list_focused_id()).flatten();
        let kids_id = (self.page() == Page::Kids)
            .then(|| self.kids_apps().get(self.home_tile).map(|pkg| pkg.id().to_owned()))
            .flatten();
        let lang = self.lang_code();
        let mut playability = HashMap::with_capacity(self.apps.len());
        for pkg in &self.apps {
            let state = local_assets::app_playability_with(
                &self.library,
                pkg,
                &self.mounted_volumes,
                &bindings,
                &index,
                lang,
            );
            if state != AppPlayability::Ready {
                playability.insert(pkg.id().to_string(), state);
            }
        }
        self.asset_index_cache = index;
        self.asset_rules_cache = rules;
        self.app_playability = playability;
        self.asset_state_gen = self.asset_state_gen.wrapping_add(1);
        if notify_roms {
            self.on_roms_mounts_or_apps_changed();
        }
        if let Some(id) = grid_id {
            self.refocus_grid(Some(&id));
        }
        if let Some(id) = shelf_id {
            self.refocus_home(Some(&id));
        }
        if let Some(id) = home_grid_id {
            self.refocus_home_grid(Some(&id));
        }
        if let Some(id) = home_list_id {
            self.refocus_home_list(Some(&id));
        }
        if let Some(id) = kids_id {
            if let Some(pos) = self.kids_apps().iter().position(|pkg| pkg.id() == id) {
                self.home_tile = pos;
            }
        }
    }

    fn assets_scan_items(&self, items: &mut Vec<Item>) {
        use gizlet_launcher::local_assets::jobs::{ScanJobState, ScanPhase};
        if self.kids {
            return;
        }
        let l = self.lang();
        let lang_code = self.lang_code();

        // 1) Mounted TF, eMMC and USB volumes, clickable to index or inspect.
        items.push(Item::section(T::AssetsScanStorageSection.get(l)));
        let scannable = self.mounted_volumes.scannable_volumes(&self.prefix);
        let mut any_mounted_has_file_index = false;
        if scannable.is_empty() {
            items.push(Item::info(T::AssetsScanNoRoots.get(l), ""));
        } else {
            for vol in &scannable {
                let mount = vol.mount_root.to_string_lossy();
                let label = if vol.label.is_empty() {
                    mount.to_string()
                } else {
                    format!("{} ({mount})", vol.label)
                };
                if let Some(vol_idx) = self.asset_index_cache.volumes.get(&vol.key) {
                    if vol_idx.indexed_files > 0
                        || gizlet_launcher::local_assets::file_index::file_index_path(
                            &self.prefix,
                            &vol.key,
                        )
                        .is_file()
                    {
                        any_mounted_has_file_index = true;
                    }
                    let games = vol_idx.matched_game_count();
                    let detail = if vol_idx.indexed_files > 0 {
                        T::AssetsVolumeOnlineFiles.fmt(
                            l,
                            &[&format_count(vol_idx.indexed_files), &games.to_string()],
                        )
                    } else {
                        T::AssetsVolumeOnline.fmt(l, &[&games.to_string()])
                    };
                    items.push(Item::new(
                        ItemId::AssetVolume(vol.key.clone()),
                        label,
                        ItemValue::WideInfo(detail),
                    ));
                } else {
                    items.push(Item::new(
                        ItemId::AssetScanRoot(vol.mount_root.clone()),
                        label,
                        ItemValue::WideInfo(T::StorageCardUnindexed.get(l).to_string()),
                    ));
                }
            }
        }

        self.usb_storage_items(items);

        // 2) Background scan/index trigger, live two-phase progress, rematch, deep scan, and cancel.
        items.push(Item::section(T::AssetsScanControlsSection.get(l)));
        let push_idle_triggers = |items: &mut Vec<Item>| {
            items.push(Item::new(
                ItemId::AssetsScan,
                T::AssetsScanTrigger.get(l),
                ItemValue::Button,
            ));
            if any_mounted_has_file_index {
                items.push(Item::new(
                    ItemId::AssetsRematch,
                    T::AssetsRematchTrigger.get(l),
                    ItemValue::Button,
                ));
            }
            items.push(Item::new(
                ItemId::AssetsDeepScan,
                T::AssetsDeepScanTrigger.get(l),
                ItemValue::Button,
            ));
        };
        if let Some(job) = &self.asset_scan_job {
            match &job.state {
                ScanJobState::Running {
                    phase,
                    current_dir,
                    dirs_visited,
                    files_visited,
                    zips_inspected,
                    matches_found,
                    cancelling,
                } => {
                    if *cancelling {
                        items.push(Item::new(
                            ItemId::None,
                            T::AssetsScanCancelling.get(l),
                            ItemValue::Busy,
                        ));
                    } else {
                        let dir_label = if current_dir.is_empty() {
                            job.roots.first().map(String::as_str).unwrap_or("/media")
                        } else {
                            current_dir.as_str()
                        };
                        if *phase == ScanPhase::IndexingFiles {
                            items.push(Item::notice(
                                T::AssetsScanIndexingTitle.fmt(l, &[dir_label]),
                                T::AssetsScanIndexingBody.fmt(
                                    l,
                                    &[&format_count(*files_visited), &format_count(*dirs_visited)],
                                ),
                            ));
                        } else {
                            items.push(Item::notice(
                                T::AssetsScanProgressTitle.fmt(l, &[dir_label]),
                                T::AssetsScanProgressBody.fmt(
                                    l,
                                    &[
                                        &format_count(*files_visited),
                                        &format_count(*zips_inspected),
                                        &matches_found.to_string(),
                                    ],
                                ),
                            ));
                        }
                        items.push(Item::new(
                            ItemId::AssetsScanCancel,
                            T::AssetsScanCancel.get(l),
                            ItemValue::Button,
                        ));
                    }
                }
                ScanJobState::Completed(summary) => {
                    push_idle_triggers(items);
                    let secs = (summary.scan_ms as f64 / 1000.0).max(0.1);
                    let sec_text = if secs >= 10.0 {
                        format!("{secs:.0}")
                    } else {
                        format!("{secs:.1}")
                    };
                    let summary_text = if summary.matched_installable_games > 0 {
                        T::AssetsScanSummaryWithInstallable.fmt(
                            l,
                            &[
                                &summary.matched_installed_games.to_string(),
                                &summary.matched_installable_games.to_string(),
                                &format_count(summary.files_visited),
                                &format_count(summary.zips_inspected),
                                &sec_text,
                            ],
                        )
                    } else {
                        T::AssetsScanSummary.fmt(
                            l,
                            &[
                                &summary.matched_games.to_string(),
                                &format_count(summary.files_visited),
                                &format_count(summary.zips_inspected),
                                &sec_text,
                            ],
                        )
                    };
                    items.push(Item::notice(summary_text, ""));
                }
                ScanJobState::Cancelled => {
                    push_idle_triggers(items);
                    items.push(Item::notice(T::AssetsScanCancelled.get(l), ""));
                }
                ScanJobState::Failed { message } => {
                    push_idle_triggers(items);
                    items.push(Item::notice(T::Failed.fmt(l, &[message]), ""));
                }
            }
        } else if self.asset_scan_action.is_some() {
            items.push(Item::new(
                ItemId::None,
                T::AssetsScanning.get(l),
                ItemValue::Busy,
            ));
        } else {
            push_idle_triggers(items);
        }

        // 3) Indexed volumes (shows file count + distinct matched games; click for details & actions).
        items.push(Item::section(T::AssetsIndexedSection.get(l)));
        if self.asset_index_cache.volumes.is_empty() {
            items.push(Item::info(
                T::AssetsIndexedVolumes.get(l),
                T::AssetsIndexedNone.get(l),
            ));
        } else {
            for (vol_key, vol_idx) in &self.asset_index_cache.volumes {
                let label = if vol_idx.label.is_empty() {
                    vol_key.clone()
                } else {
                    vol_idx.label.clone()
                };
                let games = vol_idx.matched_game_count();
                let online = self.mounted_volumes.is_volume_mounted(vol_key);
                let detail = if vol_idx.indexed_files > 0 {
                    let files = format_count(vol_idx.indexed_files);
                    if online {
                        T::AssetsVolumeOnlineFiles.fmt(l, &[&files, &games.to_string()])
                    } else {
                        T::AssetsVolumeOfflineFiles.fmt(l, &[&files, &games.to_string()])
                    }
                } else if online {
                    T::AssetsVolumeOnline.fmt(l, &[&games.to_string()])
                } else {
                    T::AssetsVolumeOffline.fmt(l, &[&games.to_string()])
                };
                items.push(Item::new(
                    ItemId::AssetVolume(vol_key.clone()),
                    label,
                    ItemValue::WideInfo(detail),
                ));
            }
        }

        // 4) Uninstalled Store games discovered on currently mounted indexed volumes.
        let mut discovered: Vec<(String, String)> = Vec::new();
        let mut seen_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (vol_key, vol_idx) in &self.asset_index_cache.volumes {
            if !self.mounted_volumes.is_volume_mounted(vol_key) {
                continue;
            }
            for app_id in vol_idx.matches.keys() {
                if self.installed_package(app_id).is_some() || !seen_ids.insert(app_id.clone()) {
                    continue;
                }
                if let Some(rule_entry) = self
                    .asset_rules_cache
                    .entries
                    .iter()
                    .find(|e| e.id == *app_id && !e.repo.is_empty())
                {
                    let name = rule_entry
                        .names
                        .get(lang_code)
                        .or_else(|| rule_entry.names.get("en"))
                        .map(String::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            if rule_entry.name.is_empty() {
                                app_id.as_str()
                            } else {
                                rule_entry.name.as_str()
                            }
                        });
                    discovered.push((name.to_string(), rule_entry.repo.clone()));
                }
            }
        }
        if !discovered.is_empty() {
            items.push(Item::section(T::AssetsDiscoveredSection.get(l)));
            for (name, repo) in discovered {
                items.push(Item::new(
                    ItemId::AssetDiscovered(repo),
                    name,
                    ItemValue::WideInfo(T::AssetsDiscoveredInstall.get(l).to_string()),
                ));
            }
        }

        // 5) Ignored cards (user chose "Ignore this card" on first-insert prompt; click to restore).
        if !self.asset_index_cache.ignored_volumes.is_empty() {
            items.push(Item::section(T::AssetsIgnoredSection.get(l)));
            for vol_key in &self.asset_index_cache.ignored_volumes {
                let label = self
                    .mounted_volumes
                    .volumes
                    .iter()
                    .find(|v| v.key == *vol_key && !v.label.is_empty())
                    .map(|v| format!("{} ({vol_key})", v.label))
                    .unwrap_or_else(|| vol_key.clone());
                items.push(Item::new(
                    ItemId::AssetUnignoreVolume(vol_key.clone()),
                    label,
                    ItemValue::WideInfo(T::AssetsIgnoredRestore.get(l).to_string()),
                ));
            }
        }
    }

    fn open_asset_volume_dialog(&mut self, vol_key: &str) {
        use gizlet_launcher::local_assets::{file_index, is_forbidden_path, ScanMode};
        if self.kids {
            return;
        }
        let Some(vol_idx) = self.asset_index_cache.volumes.get(vol_key).cloned() else {
            return;
        };
        let l = self.lang();
        let lang_code = self.lang_code();
        let label = if vol_idx.label.is_empty() {
            vol_key.to_string()
        } else {
            vol_idx.label.clone()
        };
        let mounted_root = self
            .mounted_volumes
            .find_volume(vol_key)
            .map(|v| v.mount_root.clone())
            .or_else(|| {
                let root = Path::new(&vol_idx.root);
                (vol_key.starts_with("path:") && !is_forbidden_path(root, true) && root.is_dir())
                    .then(|| root.to_path_buf())
            });
        let status = if mounted_root.is_some() {
            T::AssetsVolumeStatusOnline.get(l)
        } else {
            T::AssetsVolumeStatusOffline.get(l)
        };
        let mut installed_buttons: Vec<(String, DialogAction)> = Vec::new();
        let mut discovered_buttons: Vec<(String, DialogAction)> = Vec::new();
        for (app_id, slots) in &vol_idx.matches {
            let sample = slots
                .values()
                .flat_map(|v| v.iter())
                .next()
                .map(|m| {
                    Path::new(&m.path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| m.path.clone())
                })
                .unwrap_or_default();
            if let Some(pkg) = self.installed_package(app_id) {
                let name = pkg.manifest.name_for(lang_code);
                let text = if sample.is_empty() {
                    name.to_string()
                } else {
                    format!("{name} · {sample}")
                };
                installed_buttons.push((text, DialogAction::AssetOpenDetails(app_id.clone())));
            } else if let Some(rule_entry) = self
                .asset_rules_cache
                .entries
                .iter()
                .find(|e| e.id == *app_id && !e.repo.is_empty())
            {
                let name = rule_entry
                    .names
                    .get(lang_code)
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if rule_entry.name.is_empty() {
                        app_id.as_str()
                    } else {
                        rule_entry.name.as_str()
                    });
                let text = format!("{name} ({})", T::AssetsDiscoveredInstall.get(l));
                discovered_buttons.push((text, DialogAction::AssetOpenStore(rule_entry.repo.clone())));
            }
        }
        let mut buttons: Vec<(String, DialogAction)> = installed_buttons
            .into_iter()
            .chain(discovered_buttons)
            .take(11)
            .collect();
        if let Some(root) = mounted_root {
            buttons.push((
                T::AssetsVolumeUpdateIndex.get(l).to_string(),
                DialogAction::AssetScanRoot {
                    root: root.clone(),
                    mode: ScanMode::Fast,
                },
            ));
            if vol_idx.indexed_files > 0 || file_index::file_index_path(&self.prefix, vol_key).is_file() {
                buttons.push((
                    T::AssetsVolumeRematch.get(l).to_string(),
                    DialogAction::AssetScanRoot {
                        root: root.clone(),
                        mode: ScanMode::Rematch,
                    },
                ));
            }
            buttons.push((
                T::AssetsVolumeDeepScan.get(l).to_string(),
                DialogAction::AssetScanRoot {
                    root,
                    mode: ScanMode::Deep,
                },
            ));
        }
        buttons.push((
            T::AssetsVolumeRemove.get(l).to_string(),
            DialogAction::AssetRemoveVolume(vol_key.to_string()),
        ));
        buttons.push((T::Close.get(l).to_string(), DialogAction::Close));

        let games = vol_idx.matched_game_count();
        let title = if vol_idx.indexed_files > 0 {
            T::AssetsVolumeDialogTitleFiles.fmt(
                l,
                &[
                    &label,
                    status,
                    &format_count(vol_idx.indexed_files),
                    &format_count(vol_idx.indexed_zips),
                    &games.to_string(),
                    &human_size(vol_idx.file_index_bytes),
                ],
            )
        } else {
            T::AssetsVolumeDialogTitle.fmt(
                l,
                &[
                    &label,
                    status,
                    &games.to_string(),
                    &vol_idx.total_match_hits().to_string(),
                ],
            )
        };
        self.dialog = Some(Dialog {
            title,
            buttons,
            focus: 0,
            opened: self.time,
        });
    }

    fn package_asset_items(&self, items: &mut Vec<Item>, package: &apps::App) {
        use gizlet_launcher::local_assets::{self, BindingMode, SlotStatus};
        let l = self.lang();
        let lang_code = self.lang_code();
        items.push(Item::section(T::AppAssetsSection.get(l)));
        if self.asset_op.is_some() {
            items.push(Item::new(ItemId::None, T::AssetImporting.get(l), ItemValue::Busy));
        }
        let slots = local_assets::resolve_app_slots(&self.library, package, &self.mounted_volumes);
        for slot in slots {
            let label = slot.title_for(lang_code).to_string();
            let status_text = match &slot.status {
                SlotStatus::Hosted { .. } => {
                    if let Some(sz) = slot.size {
                        format!("{} · {}", T::AssetStateHosted.get(l), human_size(sz))
                    } else {
                        T::AssetStateHosted.get(l).to_string()
                    }
                }
                SlotStatus::Bound { mode, zip_entry, .. } => {
                    let base = match mode {
                        BindingMode::Manual => T::AssetStateManual.get(l),
                        BindingMode::Unpacked => T::AssetStateUnpacked.get(l),
                        BindingMode::Auto => T::AssetStateAuto.get(l),
                    };
                    match zip_entry {
                        Some(entry) => format!("{base} · {entry}"),
                        None => base.to_string(),
                    }
                }
                SlotStatus::Offline { volume_label, .. } => {
                    T::AssetStateOffline.fmt(l, &[volume_label])
                }
                SlotStatus::Missing => T::AssetStateMissing.get(l).to_string(),
                SlotStatus::OptionalUninstalled => {
                    if let Some(sz) = slot.size {
                        format!("{} · {}", T::AssetStateOptional.get(l), human_size(sz))
                    } else {
                        T::AssetStateOptional.get(l).to_string()
                    }
                }
            };
            items.push(Item::new(
                ItemId::AppAsset(package.id().to_string(), slot.name),
                label,
                ItemValue::WideInfo(status_text),
            ));
        }
        if package.manifest.assets.iter().any(|a| a.is_local_capable()) {
            if self.asset_scan_running() || self.asset_scan_action.is_some() {
                items.push(Item::new(
                    ItemId::None,
                    T::RomsRescanGame.get(l),
                    ItemValue::Busy,
                ));
            } else {
                items.push(Item::new(
                    ItemId::AppRescanAssets(package.id().to_string()),
                    T::RomsRescanGame.get(l),
                    ItemValue::Button,
                ));
            }
        }
    }

    fn start_manual_asset_scan(&mut self) {
        self.start_asset_scan_with_options(None, gizlet_launcher::local_assets::ScanMode::Fast);
    }

    fn start_asset_scan_with_options(
        &mut self,
        custom_roots: Option<Vec<PathBuf>>,
        mode: gizlet_launcher::local_assets::ScanMode,
    ) {
        use gizlet_launcher::local_assets::{MountedVolumes, ScanMode};
        if self.kids || self.tf2_pending.is_some() || self.asset_scan_running() || self.asset_scan_action.is_some() {
            return;
        }
        let mounted = MountedVolumes::detect();
        let roots = match custom_roots {
            Some(r) if r.iter().any(|root| mounted.usb_mount(root) != self.mounted_volumes.usb_mount(root)) => {
                self.update_storage_mounts(mounted);
                self.toast(self.t(T::UsbChanged));
                return;
            }
            Some(r) => r,
            None if mode == ScanMode::Rematch => mounted.rematchable_roots_for_prefix(&self.prefix),
            None => mounted.default_scan_roots_for_prefix(&self.prefix),
        };
        if roots.is_empty() {
            let msg = if mode == ScanMode::Rematch {
                self.t(T::AssetsIndexedNone)
            } else {
                self.t(T::AssetsScanNoRoots)
            };
            self.toast(msg);
            return;
        }
        let usb = mounted.usb_for_roots(&roots);
        self.mounted_volumes = mounted;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.asset_scan_action = Some(rx);
        self.asset_scan_poll = None;
        self.asset_scan_next_poll = 0.0;
        self.revision += 1;
        std::thread::spawn(move || {
            let res = gizlet_launcher::local_assets::jobs::start_for_mounts(&prefix, roots, mode, usb);
            let _ = tx.send(AssetScanActionDone::Started(res));
        });
    }

    /// Shows a one-time non-intrusive prompt when an identifiable external volume (`uuid:...`)
    /// that has never been indexed and never been ignored is inserted. Already-indexed cards
    /// never prompt automatically; users rebuild/update them manually from Settings.
    ///
    /// If temporary UI blockers (Welcome screen, open dialog, keyboard, active scan) are present,
    /// keeps `asset_new_card_prompt_pending` armed so the prompt triggers once the UI becomes eligible.
    fn maybe_prompt_new_card(&mut self) {
        // A second partition can remain pending throughout a long scan or
        // while the first prompt is open. Avoid mount probes on every frame.
        if self.dialog.is_some() || self.asset_scan_running() || self.asset_scan_action.is_some() {
            return;
        }
        let candidates = self.mounted_volumes.scannable_volumes(&self.prefix);
        self.maybe_prompt_new_card_in(candidates);
    }

    fn maybe_prompt_new_card_in(&mut self, candidates: Vec<gizlet_launcher::local_assets::VolumeInfo>) {
        use gizlet_launcher::local_assets::{MountedVolumes, ScanMode};
        if self.kids {
            self.asset_new_card_prompt_pending = false;
            return;
        }
        if self.dialog.is_some()
            || self.keyboard.is_some()
            || self.profile_editor.is_some()
            || self.welcome.is_some()
            || self.confirm.challenge.is_some()
            || self.tf2_pending.is_some()
            || self.asset_scan_running()
            || self.asset_scan_action.is_some()
            || !matches!(self.page(), Page::Home | Page::Library | Page::Store | Page::Settings)
        {
            return;
        }
        self.asset_new_card_prompt_pending = false;
        let mut candidates = candidates.into_iter();
        let Some(vol) = MountedVolumes::unindexed_promptable_volume_in(
            &mut candidates,
            &self.asset_index_cache,
            &self.asset_prompt_dismissed,
        ) else {
            return;
        };
        self.asset_prompt_dismissed.insert(vol.key.clone());
        // A hub or a partitioned disk can deliver several volumes in one event.
        self.asset_new_card_prompt_pending = MountedVolumes::unindexed_promptable_volume_in(
            candidates, &self.asset_index_cache, &self.asset_prompt_dismissed,
        ).is_some();
        let l = self.lang();
        let label = if vol.label.is_empty() {
            vol.mount_root.to_string_lossy().into_owned()
        } else {
            vol.label.clone()
        };
        let title = if self.mounted_volumes.usb_mount(&vol.mount_root).is_some() {
            T::UsbIndexPrompt
        } else {
            T::AssetsNewCardTitle
        };
        self.dialog = Some(Dialog {
            title: title.fmt(l, &[&label]),
            buttons: vec![
                (
                    T::AssetsNewCardIndex.get(l).to_string(),
                    DialogAction::AssetScanRoot {
                        root: vol.mount_root,
                        mode: ScanMode::Fast,
                    },
                ),
                (T::AssetsNewCardLater.get(l).to_string(), DialogAction::Close),
                (
                    T::AssetsNewCardIgnore.get(l).to_string(),
                    DialogAction::AssetIgnoreVolume(vol.key),
                ),
            ],
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    fn cancel_asset_scan(&mut self) {
        if self.kids || !self.asset_scan_running() || self.asset_scan_action.is_some() {
            return;
        }
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.asset_scan_action = Some(rx);
        self.asset_scan_poll = None;
        self.asset_scan_next_poll = 0.0;
        self.revision += 1;
        std::thread::spawn(move || {
            let res = gizlet_launcher::local_assets::jobs::cancel(&prefix);
            let _ = tx.send(AssetScanActionDone::Cancelled(res));
        });
    }

    fn apply_asset_scan_job(&mut self, job: Option<gizlet_launcher::local_assets::jobs::ScanJob>, from_startup: bool) {
        use gizlet_launcher::local_assets::jobs::ScanJobState;
        let was_running = self.asset_scan_running();
        if self.asset_scan_job == job {
            return;
        }
        self.asset_scan_job = job;
        self.revision += 1;
        if let Some(current) = self.asset_scan_job.clone() {
            match &current.state {
                ScanJobState::Running { .. } => {
                    self.asset_scan_next_poll = self.time + 0.35;
                }
                ScanJobState::Completed(summary) => {
                    self.asset_scan_next_poll = f64::INFINITY;
                    self.mounted_volumes = gizlet_launcher::local_assets::MountedVolumes::detect();
                    self.refresh_asset_state();
                    self.apps_revision += 1;
                    if !from_startup && (was_running || self.asset_scan_notified_id != current.id) {
                        self.asset_scan_notified_id = current.id;
                        let msg = if summary.matched_installable_games > 0 {
                            T::AssetsScanDoneWithInstallable.fmt(
                                self.lang(),
                                &[
                                    &summary.matched_installed_games.to_string(),
                                    &summary.matched_installable_games.to_string(),
                                    &format_count(summary.files_visited),
                                    &summary.protected_bindings_preserved.to_string(),
                                ],
                            )
                        } else {
                            T::AssetsScanDone.fmt(
                                self.lang(),
                                &[
                                    &summary.matched_games.to_string(),
                                    &format_count(summary.files_visited),
                                    &summary.protected_bindings_preserved.to_string(),
                                ],
                            )
                        };
                        self.toast(msg);
                    } else {
                        self.asset_scan_notified_id = current.id;
                    }
                }
                ScanJobState::Cancelled => {
                    self.asset_scan_next_poll = f64::INFINITY;
                    if !from_startup && was_running && self.asset_scan_notified_id != current.id {
                        self.asset_scan_notified_id = current.id;
                        self.toast(self.t(T::AssetsScanCancelled));
                    } else {
                        self.asset_scan_notified_id = current.id;
                    }
                }
                ScanJobState::Failed { message } => {
                    self.asset_scan_next_poll = f64::INFINITY;
                    if !from_startup && was_running && self.asset_scan_notified_id != current.id {
                        self.asset_scan_notified_id = current.id;
                        self.toast(T::Failed.fmt(self.lang(), &[message]));
                    } else {
                        self.asset_scan_notified_id = current.id;
                    }
                }
            }
        } else {
            self.asset_scan_next_poll = f64::INFINITY;
        }
    }

    fn start_asset_archive_import(&mut self, id: String, slot: String, archive: PathBuf) {
        if self.kids || self.asset_op.is_some() {
            return;
        }
        let prefix = self.prefix.clone();
        let l = self.lang();
        let (tx, rx) = mpsc::channel();
        self.asset_op = Some(rx);
        self.revision += 1;
        std::thread::spawn(move || {
            let library = Library::new(prefix);
            let res = gizlet_launcher::local_assets::import_archive(&library, &id, &slot, &archive)
                .map(|(_, files, _)| T::AssetImportedOk.fmt(l, &[&slot, &files.to_string()]));
            let _ = tx.send(res);
        });
    }

    fn poll_asset_tasks(&mut self) {
        if let Some(rx) = &self.asset_enter_work {
            match rx.try_recv() {
                Ok((mounted, bindings, index, rules)) => {
                    self.asset_enter_work = None;
                    self.mounted_volumes = mounted;
                    self.apply_asset_state_loaded(bindings, index, rules);
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => self.asset_enter_work = None,
            }
        }
        let on_scan_page = !self.kids
            && self.page() == Page::Settings
            && self.focused_category() == Category::AssetsScan;
        let scan_settled = !self.kids && self.settings_category_settled(Category::AssetsScan);
        if scan_settled && !self.asset_scan_page_open && self.asset_enter_work.is_none() {
            // Re-sync mounts, local asset rules & index cache off-thread once settled on Asset Scan.
            let prefix = self.prefix.clone();
            let (tx, rx) = mpsc::channel();
            self.asset_enter_work = Some(rx);
            std::thread::spawn(move || {
                use gizlet_launcher::local_assets;
                let library = Library::new(prefix.clone());
                let mounted = local_assets::MountedVolumes::detect();
                let _ = local_assets::try_sync_local_rules(&library);
                let bindings = local_assets::load_bindings(&prefix);
                let index = local_assets::load_index(&prefix);
                let rules = local_assets::load_rules(&prefix);
                let _ = tx.send((mounted, bindings, index, rules));
            });
            if self.asset_scan_poll.is_none() && self.asset_scan_action.is_none() {
                self.asset_scan_next_poll = 0.0;
            }
            self.revision += 1;
        }
        self.asset_scan_page_open = on_scan_page && (self.asset_scan_page_open || scan_settled);

        if let Some(rx) = &self.asset_scan_action {
            match rx.try_recv() {
                Ok(done) => {
                    self.asset_scan_action = None;
                    self.revision += 1;
                    match done {
                        AssetScanActionDone::UsbEjected { disk, unmounted } => {
                            // Mount events can arrive after the helper returns but before this frame.
                            // Never overwrite a more recent hotplug event with a worker snapshot.
                            let mounted = gizlet_launcher::local_assets::MountedVolumes::detect();
                            let safe = unmounted && !mounted.usb_drives().any(|m| m.disk() == disk);
                            self.update_storage_mounts(mounted);
                            if safe {
                                self.toast(T::UsbEjected.fmt(self.lang(), &[&disk]));
                            } else {
                                self.toast(self.t(T::UsbEjectFailed));
                            }
                        }
                        AssetScanActionDone::Started(Ok(job)) => {
                            self.apply_asset_scan_job(Some(job), false);
                            self.asset_scan_next_poll = self.time + 0.25;
                            if !self.asset_scan_page_open {
                                self.toast(self.t(T::AssetsScanStartedBg));
                            }
                        }
                        AssetScanActionDone::Started(Err(err)) => {
                            self.toast(T::Failed.fmt(self.lang(), &[&err]));
                        }
                        AssetScanActionDone::Cancelled(Ok(true)) => {
                            if let Some(gizlet_launcher::local_assets::jobs::ScanJob {
                                state: gizlet_launcher::local_assets::jobs::ScanJobState::Running { cancelling, .. },
                                ..
                            }) = &mut self.asset_scan_job
                            {
                                *cancelling = true;
                            }
                            self.asset_scan_next_poll = self.time + 0.2;
                        }
                        AssetScanActionDone::Cancelled(Ok(false)) => {
                            self.asset_scan_next_poll = 0.0;
                        }
                        AssetScanActionDone::Cancelled(Err(err)) => {
                            self.toast(T::Failed.fmt(self.lang(), &[&err]));
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => {
                    self.asset_scan_action = None;
                    self.revision += 1;
                }
            }
        }

        if let Some(rx) = &self.asset_scan_poll {
            match rx.try_recv() {
                Ok(res) => {
                    self.asset_scan_poll = None;
                    let from_startup = self.asset_scan_job.is_none() && self.asset_scan_notified_id == 0 && self.time < 2.0;
                    match res {
                        Ok(job) => self.apply_asset_scan_job(job, from_startup),
                        Err(_) => {
                            if self.asset_scan_running() {
                                self.asset_scan_next_poll = self.time + 1.0;
                            } else {
                                self.asset_scan_next_poll = f64::INFINITY;
                            }
                        }
                    }
                    if !self.asset_startup_prompt_checked {
                        self.asset_startup_prompt_checked = true;
                        self.asset_new_card_prompt_pending = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => {
                    self.asset_scan_poll = None;
                    if !self.asset_startup_prompt_checked {
                        self.asset_startup_prompt_checked = true;
                        self.asset_new_card_prompt_pending = true;
                    }
                }
            }
        }
        if self.asset_new_card_prompt_pending {
            self.maybe_prompt_new_card();
        }

        let should_poll = !self.kids
            && self.asset_scan_poll.is_none()
            && self.asset_scan_action.is_none()
            && self.time >= self.asset_scan_next_poll;
        if should_poll {
            let prefix = self.prefix.clone();
            let (tx, rx) = mpsc::channel();
            self.asset_scan_poll = Some(rx);
            self.asset_scan_next_poll = if self.asset_scan_running() {
                self.time + 0.35
            } else {
                f64::INFINITY
            };
            std::thread::spawn(move || {
                let _ = tx.send(gizlet_launcher::local_assets::jobs::snapshot(&prefix));
            });
        }

        if let Some(rx) = &self.asset_op {
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    self.asset_op = None;
                    self.refresh_asset_state();
                    self.toast(msg);
                    self.apps_revision += 1;
                    self.revision += 1;
                }
                Ok(Err(err)) => {
                    self.asset_op = None;
                    self.toast(T::Failed.fmt(self.lang(), &[&err]));
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => {
                    self.asset_op = None;
                    self.revision += 1;
                }
            }
        }
        self.sync_store_asset_probe();
    }

    fn open_asset_slot_dialog(&mut self, app_id: &str, slot_name: &str) {
        use gizlet_launcher::local_assets::{self, BindingMode, SlotStatus};
        if self.kids {
            return;
        }
        let Some(pkg) = self.installed_package(app_id).cloned() else { return };
        let slots = local_assets::resolve_app_slots(&self.library, &pkg, &self.mounted_volumes);
        let Some(slot) = slots.into_iter().find(|s| s.name == slot_name) else { return };

        let l = self.lang();
        let app_name = pkg.manifest.name_for(self.lang_code()).to_string();
        let slot_title = slot.title_for(self.lang_code()).to_string();
        let origin = self.store.origins.get(app_id);

        let mut buttons: Vec<(String, DialogAction)> = Vec::new();
        let is_hosted = matches!(slot.status, SlotStatus::Hosted { .. });
        if slot.download && !is_hosted {
            if let Some(origin) = origin {
                let dl_label = match slot.size {
                    Some(sz) => format!("{} ({})", T::AssetActionDownload.get(l), human_size(sz)),
                    None => T::AssetActionDownload.get(l).to_string(),
                };
                buttons.push((
                    dl_label,
                    DialogAction::AssetDownload {
                        repo: origin.repo.clone(),
                        id: app_id.to_string(),
                        app_name: app_name.clone(),
                        slot: slot.name.clone(),
                    },
                ));
            }
        }
        if slot.download && !slot.required && is_hosted {
            let repo = origin.map(|o| o.repo.clone()).unwrap_or_default();
            buttons.push((
                T::AssetActionUninstall.get(l).to_string(),
                DialogAction::AssetUninstall {
                    repo,
                    id: app_id.to_string(),
                    app_name,
                    slot: slot.name.clone(),
                },
            ));
        }

        let browse_root = if self.mounted_volumes.media_root_present(&self.prefix, Path::new("/media/tf2")) {
            PathBuf::from("/media/tf2")
        } else if PathBuf::from("/home").is_dir() {
            PathBuf::from("/home")
        } else {
            std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
        };
        buttons.push((
            T::AssetActionPickBrowse.get(l).to_string(),
            DialogAction::AssetBrowse {
                id: app_id.to_string(),
                slot: slot.name.clone(),
                dir: browse_root,
                kind: slot.kind,
            },
        ));
        buttons.push((
            T::AssetActionEnterPath.get(l).to_string(),
            DialogAction::AssetEnterPath { id: app_id.to_string(), slot: slot.name.clone() },
        ));
        if slot.kind == apps::AssetKind::Dir {
            buttons.push((
                T::AssetActionImportArchive.get(l).to_string(),
                DialogAction::AssetImportPrompt { id: app_id.to_string(), slot: slot.name.clone() },
            ));
        }
        match &slot.status {
            SlotStatus::Bound { mode, .. } | SlotStatus::Offline { mode, .. } => {
                let unpacked = *mode == BindingMode::Unpacked;
                let lbl = if unpacked {
                    T::AssetActionRemoveUnpacked.get(l)
                } else {
                    T::AssetActionUnbind.get(l)
                };
                buttons.push((
                    lbl.to_string(),
                    DialogAction::AssetUnbind {
                        id: app_id.to_string(),
                        slot: slot.name.clone(),
                        unpacked,
                    },
                ));
            }
            _ => {}
        }
        buttons.push((T::Cancel.get(l).to_string(), DialogAction::Close));
        self.dialog = Some(Dialog { title: slot_title, buttons, focus: 0, opened: self.time });
    }

    fn open_asset_browser_dialog(&mut self, id: String, slot: String, dir: PathBuf, kind: apps::AssetKind) {
        let l = self.lang();
        let mut buttons: Vec<(String, DialogAction)> = Vec::new();
        if kind == apps::AssetKind::Dir && !gizlet_launcher::local_assets::is_forbidden_path(&dir, false) {
            buttons.push((
                T::AssetBrowseSelectHere.fmt(l, &[&dir.to_string_lossy()]),
                DialogAction::AssetBindPath { id: id.clone(), slot: slot.clone(), path: dir.clone() },
            ));
        }
        if let Some(parent) = dir.parent().filter(|p| *p != dir) {
            buttons.push((
                T::AssetBrowseParent.get(l).to_string(),
                DialogAction::AssetBrowse {
                    id: id.clone(),
                    slot: slot.clone(),
                    dir: parent.to_path_buf(),
                    kind,
                },
            ));
        }
        let mut entries: Vec<(bool, String, PathBuf)> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let ft = e.file_type().ok()?;
                if ft.is_symlink() {
                    return None;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    return None;
                }
                let path = e.path();
                if ft.is_dir() {
                    if gizlet_launcher::local_assets::is_forbidden_dir_name(&name.to_ascii_lowercase()) {
                        return None;
                    }
                    Some((true, name, path))
                } else if ft.is_file() && kind == apps::AssetKind::File {
                    Some((false, name, path))
                } else {
                    None
                }
            })
            .collect();
        entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        for (is_dir, name, path) in entries.into_iter().take(60) {
            if is_dir {
                buttons.push((
                    format!("{name}/"),
                    DialogAction::AssetBrowse { id: id.clone(), slot: slot.clone(), dir: path, kind },
                ));
            } else {
                buttons.push((
                    name,
                    DialogAction::AssetBindPath { id: id.clone(), slot: slot.clone(), path },
                ));
            }
        }
        if buttons.is_empty() {
            buttons.push((T::AssetBrowseEmpty.get(l).to_string(), DialogAction::Close));
        } else {
            buttons.push((T::Cancel.get(l).to_string(), DialogAction::Close));
        }
        self.dialog = Some(Dialog {
            title: dir.to_string_lossy().into_owned(),
            buttons,
            focus: 0,
            opened: self.time,
        });
    }

    fn bind_local_asset_path(&mut self, id: &str, slot: &str, path: &std::path::Path) {
        self.mounted_volumes = gizlet_launcher::local_assets::MountedVolumes::detect();
        match gizlet_launcher::local_assets::manual_bind(&self.library, id, slot, path, &self.mounted_volumes) {
            Ok(binding) => {
                self.refresh_asset_state();
                let display = binding
                    .zip_entry
                    .as_deref()
                    .map(|e| format!("{}#{e}", binding.path))
                    .unwrap_or(binding.path);
                self.toast(T::AssetBoundOk.fmt(self.lang(), &[&display]));
                self.apps_revision += 1;
                self.revision += 1;
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    fn runtime_storage_items(&self, items: &mut Vec<Item>) {
        if self.kids {
            return;
        }
        let total: u64 = self.runtimes.iter().map(|rt| rt.size).sum();
        let label = if self.runtimes.is_empty() {
            format!("{} · {}", self.t(T::StorageRuntimes), self.t(T::StorageRuntimesNone))
        } else if self.lang() == Language::ZhCn {
            format!("{} · {} 个 · {}", self.t(T::StorageRuntimes), self.runtimes.len(), human_size(total))
        } else {
            format!("{} · {} · {}", self.t(T::StorageRuntimes), self.runtimes.len(), human_size(total))
        };
        items.push(Item::section(self.t(T::StorageRuntimes)));
        items.push(Item::new(ItemId::OpenRuntimes, label, ItemValue::Button));
    }

    pub fn service_items(&self) -> Vec<Item> {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let Some(service) = self.selected_service() else {
            return match &self.services.list {
                None => vec![Item::new(ItemId::None, t(T::ServicesReading), ItemValue::Busy)],
                Some(Err(error)) => vec![Item::notice(t(T::ServicesUnavailable), error.clone())],
                Some(Ok(_)) => vec![Item::notice(t(T::ServicesUnavailable), "")],
            };
        };
        let mut items = Vec::new();
        let switched = |id: &ItemId, now: bool| match &self.services.switching {
            Some((switching, to)) if switching == id => *to,
            _ => now,
        };
        let manifest = &service.package.manifest;
        self.package_heading(&mut items, &service.package);
        let running = ItemId::ServiceRunning(manifest.id.clone());
        let on = switched(&running, service.state.on());
        // While the Store updates or removes it, the service is not started or stopped from here.
        if self.store.job_for_id(&manifest.id).is_none() {
            if manifest.settings.is_some() {
                items.push(Item::new(ItemId::ServiceSettings(manifest.id.clone()), t(T::ServiceSettings), ItemValue::Button));
            } else {
                items.push(Item::notice(t(T::ServiceNeedsUpdate), t(T::ServiceNeedsUpdateBody)));
            }
            items.push(Item::new(running, t(T::ServiceRunning), ItemValue::Toggle(on)));
            let boot = ItemId::ServiceBoot(manifest.id.clone());
            let at_boot = switched(&boot, service.boot);
            items.push(Item::new(boot, t(T::ServiceAtBoot), ItemValue::Toggle(at_boot)));
        }
        let state = match &service.state {
            _ if matches!(self.services.switching, Some((ItemId::ServiceRunning(ref id), _)) if *id == manifest.id) => {
                if on { t(T::ServiceStarting) } else { t(T::ServiceStopping) }
            }
            services::State::Running => t(T::SshRunning),
            services::State::Starting => t(T::ServiceStarting),
            services::State::Stopping => t(T::ServiceStopping),
            services::State::Stopped => t(T::ServiceStopped),
            services::State::Restarting(why) => T::ServiceRestarting.fmt(l, &[why]),
            services::State::Failed(why) => T::ServiceFailed.fmt(l, &[why]),
        };
        items.push(Item::info(t(T::BatteryState), state));
        self.package_items(&mut items, &service.package);
        items
    }

    /// An installed app's details: opening it, its Store page, uninstalling
    /// it, and what it is and where it came from.
    pub fn app_items(&self) -> Vec<Item> {
        let Some(package) = self.selected_app() else { return Vec::new() };
        let mut items = Vec::new();
        self.package_heading(&mut items, package);
        if self.store.job_for_id(package.id()).is_none() && self.inbox_unpack_status(package.id()).is_none() {
            items.push(Item::new(ItemId::PackageOpen(package.id().into()), self.t(T::Open), ItemValue::Button));
        }
        self.app_launcher_items(&mut items, package);
        self.package_items(&mut items, package);
        items
    }

    /// An installed gizlet's name and version, then its description if it has one.
    fn package_heading(&self, items: &mut Vec<Item>, package: &apps::App) {
        let manifest = &package.manifest;
        items.push(Item::section(format!("{} · {}", manifest.name_for(self.lang_code()), manifest.version)));
        if let Some(description) = manifest.description_for(self.lang_code()) {
            items.push(Item::notice(short_description(description), ""));
        }
        if let Some(minimum) = self.needs_update(package) {
            items.push(Item::notice(self.t(T::NeedsUpdate), T::NeedsUpdateBody.fmt(self.lang(), &[minimum])));
        }
    }

    /// What every installed gizlet's details end with: its Store page and
    /// uninstalling, or the Store's work on it, then its kind, source, size and ID.
    fn package_items(&self, items: &mut Vec<Item>, package: &apps::App) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let id = package.id();
        let origin = self.store.origins.get(id);
        if let Some((_, status)) = self.store.job_for_id(id) {
            items.push(Item::new(ItemId::None, status.label(l), ItemValue::Busy));
        } else if let Some(status) = self.inbox_unpack_status(id) {
            items.push(Item::new(ItemId::None, status.label(l), ItemValue::Busy));
        } else {
            if !self.kids && !package.manifest.assets.is_empty() {
                self.package_asset_items(items, package);
            }
            if let Some(origin) = origin.filter(|_| !self.kids) {
                self.channel_items(items, package, origin);
            }
            // Details opened from the Store go back to its page with B instead.
            if let Some(origin) = origin.filter(|_| !self.pages.contains(&Page::StoreDetail)) {
                items.push(Item::new(ItemId::PackageStorePage(origin.repo.clone()), t(T::StorePage), ItemValue::Button));
            }
            items.push(Item::new(ItemId::PackageUninstall(id.into()), t(T::StoreUninstall), ItemValue::Button));
        }
        items.push(Item::section(t(T::PackageAbout)));
        let kind = self.package_kind_label(package);
        items.push(Item::info(t(T::PackageKind), t(kind)));
        // Its owner and name: a GitHub repository's, or a hosted gizlet's (gizlet.io/<owner>/<slug>).
        let source = origin.map_or_else(|| t(T::PackageFromFile), |origin| gizlet_launcher::store::source_name(&origin.repo).to_string());
        items.push(Item::info(t(T::PackageSource), source));
        let size = self.package_size.as_ref().filter(|(dir, _)| *dir == package.dir).and_then(|(_, size)| *size);
        items.push(Item::info(t(T::StoreSize), size.map_or_else(|| "…".into(), human_size)));
        items.push(Item::info(t(T::PackageId), id));
    }

    /// An installed gizlet's update channel: each channel with the version it offers, A choosing
    /// one, then what the Store offers on the one followed, as checked once it was chosen.
    fn channel_items(&self, items: &mut Vec<Item>, package: &apps::App, origin: &gizlet_launcher::store::Origin) {
        use gizlet_launcher::store::{keeps_dev_notice, Channel, Channels};
        let l = self.lang();
        let id = package.id();
        items.push(Item::section(T::UpdateChannel.get(l)));
        let channels: Option<&Channels> = match self.store.channels.get(&origin.repo) {
            Some(storefront::Load::Ready(channels)) => channels.as_ref(),
            _ => None,
        };
        for channel in [Channel::Stable, Channel::Dev] {
            let version = channels.map(|c| match channel {
                Channel::Stable => c.stable.as_ref().map(|r| r.version.as_str()),
                Channel::Dev => c.version(Channel::Dev),
            });
            let label = match (channel, version) {
                (Channel::Stable, Some(None)) => format!("{} · {}", T::ChannelStable.get(l), T::ChannelNoStable.get(l)),
                (Channel::Stable, Some(Some(v))) => T::ChannelStableVersion.fmt(l, &[v]),
                (Channel::Dev, Some(Some(v))) => T::ChannelDevVersion.fmt(l, &[v]),
                (Channel::Stable, _) => T::ChannelStable.get(l).into(),
                (Channel::Dev, _) => T::ChannelDev.get(l).into(),
            };
            items.push(Item::new(ItemId::PackageChannel(id.into(), channel), label, ItemValue::Radio(origin.channel == channel)));
        }
        if self.store.checking {
            items.push(Item::new(ItemId::None, T::OtaChecking.get(l), ItemValue::Busy));
            return;
        }
        let Some(status) = self.store.updates.iter().find(|u| u.id == id) else { return };
        if status.has_update() {
            let version = status.version.as_deref().unwrap_or_default();
            let label = if status.is_downgrade() { T::StoreBackToStableTo } else { T::StoreUpdateTo };
            items.push(Item::new(ItemId::PackageUpdate(id.into()), label.fmt(l, &[version]), ItemValue::Button));
        } else if status.status == "current" {
            let keeps_dev = keeps_dev_notice(origin.channel, channels);
            items.push(Item::notice(T::get(if keeps_dev { T::ChannelKeepsDev } else { T::ChannelLatest }, l), ""));
        }
    }

    fn update_items(&self, items: &mut Vec<Item>) {
        let Some(updates) = &self.updates else { return };
        let lang = self.lang();
        let t = |key: T| key.get(lang);
        items.push(Item::section(t(T::OtaTitle)));
        let Some(installed) = &updates.installed else {
            items.push(Item::new(ItemId::None, t(T::OtaReading), ItemValue::Busy));
            return;
        };
        let launcher_tag = installed.launcher_tag();
        let unknown = t(T::Unknown);
        items.push(Item::info(t(T::OtaRuntime), installed.runtime_tag.as_deref().unwrap_or(unknown)));
        items.push(Item::info(t(T::OtaLauncher), launcher_tag.as_deref().unwrap_or(unknown)));
        if let Some(channel) = updates.channel {
            let name = match channel {
                ota::Channel::Stable => T::ChannelStable,
                ota::Channel::Dev => T::ChannelDev,
            };
            let id = if updates.installing() || updates.action_in_flight() || self.inbox_staging_system().is_some() {
                ItemId::None
            } else {
                ItemId::SystemChannel
            };
            items.push(Item::new(id, t(T::SystemChannel), ItemValue::Choice(t(name).into())));
            // Back on stable, a development Launcher runs until the next boot starts the newest stable one.
            let running_dev = ota::version(&installed.launcher).is_some_and(|v| v.channel() == ota::Channel::Dev);
            if channel == ota::Channel::Stable && running_dev && installed.pending.is_none() && !updates.action_in_flight() {
                items.push(Item::notice(t(T::SystemChannelRestart), ""));
                items.push(Item::new(ItemId::RestartUpdate, t(T::OtaRestart), ItemValue::Button));
                return;
            }
        }
        if let Some(action) = updates.action_busy {
            let busy_label = match action {
                UpdateAction::Starting => t(T::OtaDownload),
                UpdateAction::Cancelling => t(T::OtaCancelling),
                UpdateAction::SwitchingChannel => t(T::OtaChecking),
            };
            items.push(Item::new(ItemId::None, busy_label, ItemValue::Busy));
            return;
        }
        if let Some(job) = updates.job.as_ref().filter(|_| updates.installing()) {
            items.push(Item::info(t(T::OtaMirror), &job.host));
        }
        if let Some((phase, cancelling)) = updates.phase() {
            match phase {
                _ if cancelling => items.push(Item::new(ItemId::None, t(T::OtaCancelling), ItemValue::Busy)),
                ota::Progress::Verify => items.push(Item::new(ItemId::None, t(T::OtaVerifying), ItemValue::Busy)),
                ota::Progress::Runtime(percent) | ota::Progress::Launcher(percent) => {
                    let label = if matches!(phase, ota::Progress::Runtime(_)) {
                        T::OtaPreparingRuntime
                    } else {
                        T::OtaDownloadingLauncher
                    };
                    items.push(Item::new(ItemId::None, t(label), ItemValue::Bar {
                        value: format!("{percent}%"),
                        fraction: f32::from(percent) / 100.0,
                        warn: false,
                    }));
                    items.push(Item::new(ItemId::CancelUpdate, t(T::OtaCancel), ItemValue::Button));
                }
            }
            return;
        }
        if let Some(tag) = &installed.pending {
            items.push(Item::notice(T::OtaStaged.fmt(lang, &[tag]), ""));
            items.push(Item::new(ItemId::RestartUpdate, t(T::OtaRestart), ItemValue::Button));
            return;
        }
        if let Some(tag) = self.inbox_staging_system() {
            items.push(Item::new(ItemId::None, T::OtaStagingCard.fmt(lang, &[tag]), ItemValue::Busy));
            return;
        }
        if updates.work.is_none() && self.waiting_for_site() {
            items.push(Item::new(ItemId::None, t(T::PublicIpRefreshing), ItemValue::Busy));
        }
        match &updates.state {
            UpdateState::Idle => {
                if let Some(tag) = &installed.failed {
                    items.push(Item::notice(T::OtaRolledBack.fmt(lang, &[tag]), t(T::OtaRunningPrevious)));
                }
            }
            UpdateState::Checking => {
                items.push(Item::new(ItemId::None, t(T::OtaChecking), ItemValue::Busy));
                return;
            }
            UpdateState::Current => items.push(Item::notice(t(T::OtaCurrent), "")),
            UpdateState::Available(offer) => {
                let (title, component) = match (offer.runtime_changed, offer.launcher_changed) {
                    (true, true) => (T::OtaAvailable, T::OtaBoth),
                    (true, false) => (T::OtaRuntimeAvailable, T::OtaRuntime),
                    _ => (T::OtaAvailable, T::OtaLauncher),
                };
                let size = human_size(offer.bytes());
                items.push(Item::notice(title.fmt(lang, &[&offer.tag]), format!("{} · {}", t(component), size)));
                if !self.waiting_for_site() {
                    items.push(Item::new(ItemId::InstallUpdate, t(T::OtaDownload), ItemValue::Button));
                }
            }
            UpdateState::NeedsReflash { tag } => {
                items.push(Item::notice(
                    T::OtaNeedsReflash.fmt(lang, &[tag]),
                    t(T::OtaNeedsReflashBody),
                ));
            }
            UpdateState::Failed(install) => items.push(Item::notice(
                t(if *install { T::OtaInstallFailed } else { T::OtaCheckFailed }),
                t(T::OtaRetry),
            )),
        }
        if !self.waiting_for_site() {
            items.push(Item::new(ItemId::CheckUpdate, t(T::OtaCheck), ItemValue::Button));
        }
    }

    /// Whether the device is online, through which connections, and the public IP.
    fn network_items(&self, snap: &Snapshot, items: &mut Vec<Item>) {
        let l = self.lang();
        let wifi_ip = snap.wifi.as_ref().ok().and_then(|w| self.ip_shortcut(&w.link, T::WifiIpSummary));
        if network::SUPPORTED {
            let usb_sharing = snap.usb_internet();
            if !snap.has_network() {
                items.push(Item::notice(T::NetworkOffline.get(l), T::NetworkOfflineBody.get(l)));
                items.extend(wifi_ip);
                self.site_items(items);
                return;
            }
            items.push(Item::info(T::BatteryState.get(l), T::WifiConnected.get(l)));
            items.push(Item::section(T::NetworkConnections.get(l)));
            let usb_port = snap.active_usb_device_port();
            let usb_iface = usb_port.map(|u| u.iface.as_deref().unwrap_or("usb0"));
            if let Some(u) = usb_port {
                if usb_sharing {
                    let addr = u.ipv4.clone().or_else(|| {
                        usb_iface
                            .and_then(|name| snap.network.iter().find(|link| link.name == name))
                            .and_then(|link| link.address().map(|address| address.to_string()))
                    });
                    let value = match (&u.relay_host, addr.as_deref()) {
                        (Some(host), Some(ip)) => format!("{host} · {ip}"),
                        (Some(host), None) => host.clone(),
                        (None, Some(ip)) => ip.to_string(),
                        (None, None) => T::UsbDeviceSharingActive.get(l).to_string(),
                    };
                    items.push(Item::new(ItemId::None, T::LinkUsbSharing.get(l), ItemValue::WideInfo(value)));
                }
            }
            let listed: Vec<&crate::system::Link> = snap
                .network
                .iter()
                .filter(|link| Some(link.name.as_str()) != usb_iface || !usb_sharing)
                .collect();
            for link in &listed {
                let is_gadget = Some(link.name.as_str()) == usb_iface;
                let kind = if is_gadget {
                    T::UsbDeviceSection.get(l)
                } else {
                    match link.kind {
                        LinkKind::Wifi => T::Wifi,
                        LinkKind::Ethernet => T::LinkEthernet,
                        LinkKind::Cellular => T::LinkCellular,
                        LinkKind::Other => T::LinkOther,
                    }.get(l)
                };
                let shared = listed.iter().filter(|other| {
                    let other_is_gadget = Some(other.name.as_str()) == usb_iface;
                    other_is_gadget == is_gadget && (is_gadget || other.kind == link.kind)
                }).count() > 1;
                let label = if shared { format!("{kind} · {}", link.name) } else { kind.to_string() };
                let address = link.address().map(|address| address.to_string()).unwrap_or_default();
                items.push(Item::new(ItemId::None, label, ItemValue::WideInfo(address)));
            }
            if self.lan.is_connected() {
                let name = self.lan.status.gateway_name.as_deref().unwrap_or("LAN");
                let summary = match self.lan.status.ipv4.as_deref() {
                    Some(ip) => format!("{name} · {ip}"),
                    None => name.to_string(),
                };
                items.push(Item::new(ItemId::LanOpenCategory, T::CatNets.get(l), ItemValue::WideInfo(summary)));
            }
        }
        items.extend(wifi_ip);
        self.site_items(items);
        self.public_ip_items(items);
    }

    fn lan_items(&self, items: &mut Vec<Item>) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();

        if self.store.account.is_none() {
            items.push(Item::notice(t(T::LanNeedsSignIn), t(T::LanNeedsSignInBody)));
            items.push(Item::new(ItemId::LanOpenAccount, t(T::LanOpenAccount), ItemValue::Button));
            return;
        }
        if !self.lan.binary_available {
            items.push(Item::notice(t(T::LanBinaryMissing), t(T::LanBinaryMissingBody)));
            return;
        }
        if self.lan.show_peers && self.lan.is_connected() {
            let gw_name = self.lan.status.gateway_name.as_deref().unwrap_or("LAN");
            items.push(Item::section(format!("{} · {}", t(T::LanSectionPeers), gw_name)));
            if let Some(ip) = &self.lan.status.ipv4 {
                items.push(Item::info(t(T::LanAddress), ip.clone()));
            }
            let guard = if self.lan.status.shared { t(T::LanSharedGuard) } else { t(T::LanPrivateMode) };
            items.push(Item::new(ItemId::None, t(T::LanProtection), ItemValue::WideInfo(guard)));
            if self.lan.status.peers.is_empty() {
                items.push(Item::notice(t(T::LanNoPeers), ""));
            } else {
                for peer in &self.lan.status.peers {
                    let label = if peer.hostname.is_empty() { peer.ip.clone() } else { peer.hostname.clone() };
                    let mut detail = peer.ip.clone();
                    if peer.is_gateway() {
                        detail.push_str(&format!(" · {}", t(T::LanHostTag)));
                    } else if let Some(rtt) = peer.rtt_ms {
                        detail.push_str(&format!(" · {rtt}ms"));
                    }
                    items.push(Item::new(ItemId::None, label, ItemValue::WideInfo(detail)));
                }
            }
            items.push(Item::new(ItemId::LanTogglePeers, t(T::LanBackToGateways), ItemValue::Button));
            return;
        }

        if self.lan.is_active() {
            items.push(Item::section(t(T::LanSectionCurrent)));
            let gw_name = self.lan.status.gateway_name.as_deref()
                .or(self.lan.status.gateway_id.as_deref())
                .unwrap_or("LAN")
                .to_string();
            let state_text = match self.lan.status.state.as_str() {
                "connected" => self.lan.status.ipv4.clone().unwrap_or_else(|| t(T::WifiConnected)),
                "reconnecting" => t(T::LanReconnecting),
                _ => t(T::LanConnecting),
            };
            items.push(Item::new(ItemId::None, gw_name, ItemValue::WideInfo(state_text)));
            if self.lan.is_connected() {
                let path = match (&self.lan.status.path, self.lan.status.rtt_ms) {
                    (Some(p), Some(ms)) => format!("{p} · {ms}ms"),
                    (Some(p), None) => p.clone(),
                    (None, Some(ms)) => format!("{ms}ms"),
                    (None, None) => "-".into(),
                };
                items.push(Item::info(t(T::LanPath), path));
                let guard = if self.lan.status.shared { t(T::LanSharedGuard) } else { t(T::LanPrivateMode) };
                items.push(Item::new(ItemId::None, t(T::LanProtection), ItemValue::WideInfo(guard)));
                items.push(Item::new(
                    ItemId::LanTogglePeers,
                    T::LanPeersCount.fmt(l, &[&self.lan.status.peers.len().to_string()]),
                    ItemValue::Button,
                ));
            }
            items.push(Item::new(ItemId::LanDisconnect, t(T::LanDisconnect), ItemValue::Button));
        }

        if let Some(err) = &self.lan.error {
            items.push(Item::notice(err.clone(), ""));
        }

        items.push(Item::section(t(T::LanSectionGateways)));
        if self.lan.loading_gateways && self.lan.gateways.is_none() {
            items.push(Item::new(ItemId::None, t(T::WifiScanning), ItemValue::Busy));
        } else if let Some(gateways) = &self.lan.gateways {
            let active: Vec<_> = gateways.iter().filter(|g| g.status == "active").collect();
            let invited: Vec<_> = gateways.iter().filter(|g| g.status == "invited").collect();
            if active.is_empty() && invited.is_empty() {
                items.push(Item::notice(t(T::LanNoGateways), t(T::LanNoGatewaysBody)));
            }
            for gw in active {
                let is_current = self.lan.status.gateway_id.as_deref() == Some(gw.id.as_str()) && self.lan.is_active();
                let is_busy = self.lan.busy_gateway.as_deref() == Some(gw.id.as_str());
                let badge = if is_busy {
                    t(T::LanConnecting)
                } else if is_current {
                    self.lan.status.ipv4.clone().unwrap_or_else(|| t(T::WifiConnected))
                } else if gw.host_online {
                    format!("{} · {}/{}", t(T::LanHostOnline), gw.online_count, gw.max_devices)
                } else {
                    t(T::LanHostOffline)
                };
                items.push(Item::new(
                    ItemId::LanConnect(gw.id.clone(), gw.name.clone()),
                    gw.name.clone(),
                    if is_busy { ItemValue::Busy } else { ItemValue::Info(badge) },
                ));
            }
            if !invited.is_empty() {
                items.push(Item::section(t(T::LanSectionInvites)));
                for gw in invited {
                    let owner = gw.owner_handle.as_deref().or(gw.owner_name.as_deref()).unwrap_or("");
                    let label = if owner.is_empty() { gw.name.clone() } else { format!("{} (@{owner})", gw.name) };
                    items.push(Item::new(
                        ItemId::LanAcceptInvite(gw.id.clone(), gw.name.clone()),
                        label,
                        ItemValue::Info(t(T::LanInviteAccept)),
                    ));
                }
            }
        }

        items.push(Item::section(t(T::LanSectionActions)));
        items.push(Item::new(ItemId::LanApplyCode, t(T::LanJoinByCode), ItemValue::Button));
        items.push(Item::new(ItemId::LanRefresh, t(T::Refresh), ItemValue::Button));
    }

    fn site_items(&self, items: &mut Vec<Item>) {
        items.push(Item::section(self.t(T::SiteSection)));
        let region = self.site_preferences.region.as_deref().map(|code| code.to_ascii_uppercase())
            .unwrap_or_else(|| self.t(T::SiteRegionAutomatic).into());
        items.push(Item::new(ItemId::SiteRegion, self.t(T::SiteRegion), ItemValue::Choice(region)));
        let effective = self.site_preferences.effective_region(self.source.as_ref())
            .map(str::to_ascii_uppercase).unwrap_or_else(|| {
                self.t(if self.source_work.is_some() { T::SourceDetecting } else { T::SourceUnavailable }).into()
            });
        items.push(Item::info(self.t(T::SiteEffectiveRegion), effective));
        let mirror = self.site_preferences.mirror.as_deref().unwrap_or_else(|| self.t(T::SiteMirrorAutomatic));
        items.push(Item::new(ItemId::SiteMirror, self.t(T::SiteMirror), ItemValue::Choice(mirror.into())));
        items.push(Item::new(ItemId::None, self.t(T::SiteEffective), ItemValue::WideInfo(self.site_host())));
    }

    fn wifi_items(&self, snap: &Snapshot, w: &crate::system::WifiState, items: &mut Vec<Item>) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let on = self.wifi.switching.unwrap_or(w.on);
        items.push(Item::new(ItemId::WifiPower, t(T::Wifi), ItemValue::Toggle(on)));
        if self.wifi.switching == Some(true) && !w.on {
            items.push(Item::new(ItemId::None, t(T::WifiStarting), ItemValue::Busy));
            return;
        }
        if !w.on {
            items.push(Item::notice(t(T::WifiOffBody), ""));
            return;
        }
        if !w.adapter {
            if let Some(port) = snap.shared_wifi_blocked_port() {
                let port_name = Self::usb_port_name(Some(&port.label), false, l);
                let mode_name = Self::usb_mode_label(port.mode, true, l);
                items.push(Item::notice(
                    T::UsbWifiSharedNotice.fmt(l, &[port_name, mode_name, port_name]),
                    "",
                ));
                items.push(Item::new(ItemId::OpenUsbSettings, t(T::UsbOpenSettings), ItemValue::Button));
            } else {
                items.push(Item::notice(t(T::WifiNoHardware), t(T::WifiNoHardwareBody)));
            }
            return;
        }
        items.push(Item::section(t(T::WifiCurrent)));
        match &w.link.ssid {
            Some(ssid) => {
                items.push(Item::info(t(T::Wifi), ssid.clone()));
                items.extend(self.ip_shortcut(&w.link, T::WifiIp));
                items.push(Item::new(ItemId::WifiDisconnect, t(T::WifiDisconnect), ItemValue::Button));
            }
            None => items.push(Item::info(t(T::Wifi), t(T::WifiNotConnected))),
        }
        items.push(Item::section(t(T::WifiAvailable)));
        if self.wifi.scanning && self.wifi.networks.is_none() {
            items.push(Item::new(ItemId::None, t(T::WifiScanning), ItemValue::Busy));
        }
        if let Some(nets) = &self.wifi.networks {
            if nets.is_empty() {
                items.push(Item::notice(t(T::WifiNone), ""));
            }
            for n in nets {
                let status = if self.wifi.connecting.as_deref() == Some(n.ssid.as_str()) {
                    Some(t(T::WifiConnecting))
                } else if w.link.ssid.as_deref() == Some(n.ssid.as_str()) {
                    Some(t(T::WifiConnected))
                } else if n.known {
                    Some(t(T::WifiSaved))
                } else {
                    None
                };
                items.push(Item::new(
                    ItemId::WifiNetwork(n.ssid.clone()),
                    n.ssid.clone(),
                    ItemValue::Network { signal: n.signal, secured: n.secured, status },
                ));
            }
        }
        if self.wifi.scanning && self.wifi.networks.is_some() {
            items.push(Item::new(ItemId::None, t(T::WifiScanning), ItemValue::Busy));
        } else if !self.wifi.scanning {
            items.push(Item::new(ItemId::WifiScan, t(T::WifiScan), ItemValue::Button));
        }
    }

    fn bluetooth_items(&self, bt: &BtState, items: &mut Vec<Item>) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let Some(adapter) = &bt.adapter else {
            items.push(Item::notice(t(T::BtNoAdapter), t(T::BtNoAdapterBody)));
            return;
        };

        if !adapter.br_edr && adapter.onboard_max2 {
            items.push(Item::notice(t(T::BtMax2LeOnly), t(T::BtMax2LeOnlyBody)));
        } else if !adapter.br_edr {
            items.push(Item::notice(t(T::BtLeOnly), t(T::BtLeOnlyBody)));
        } else if !bt.audio_ready {
            items.push(Item::notice(t(T::BtNeedsReflash), t(T::BtNeedsReflashBody)));
        }

        if !bt.devices.is_empty() {
            items.push(Item::section(t(T::BtMyDevices)));
            for dev in &bt.devices {
                let busy = self.bt.busy.as_deref() == Some(dev.address.as_str());
                let (mut status, highlight) = if busy {
                    (t(T::WifiConnecting), false)
                } else if dev.connected && dev.audio_output {
                    (t(T::BtConnectedAudio), true)
                } else if dev.connected {
                    (t(T::WifiConnected), true)
                } else if dev.kind == DeviceKind::Speaker && !bt.audio_ready {
                    (t(T::BtPairedReflash), false)
                } else {
                    (t(T::WifiNotConnected), false)
                };
                if !busy {
                    if dev.has_voice_mic {
                        status = format!("{status} · {}", t(T::BtMicOnline));
                    }
                    if let Some(batt) = dev.battery_percent {
                        status = format!("{status} · {batt}%");
                    }
                }
                items.push(Item::new(
                    ItemId::BtDevice(dev.address.clone()),
                    dev.name.clone(),
                    ItemValue::Bluetooth { kind: dev.kind, status, highlight, busy },
                ));
            }
        }

        items.push(Item::section(t(T::BtNearby)));
        items.push(Item::new(ItemId::BtPairRemote, t(T::BtPairRemote), ItemValue::Button));
        if self.bt.scanning {
            items.push(Item::new(ItemId::None, t(T::BtScanning), ItemValue::Busy));
        } else {
            if let Some(nearby) = &self.bt.nearby {
                let visible: Vec<&BtDevice> = nearby
                    .iter()
                    .filter(|n| !bt.devices.iter().any(|p| p.address.eq_ignore_ascii_case(&n.address)))
                    .collect();
                if visible.is_empty() {
                    items.push(Item::notice(t(T::BtNoneNearby), ""));
                }
                for dev in visible {
                    let busy = self.bt.busy.as_deref() == Some(dev.address.as_str());
                    let kind_label = match dev.kind {
                        DeviceKind::Remote if dev.has_voice_mic => {
                            format!("{} · {}", t(T::BtKindRemote), t(T::BtMicOnline))
                        }
                        DeviceKind::Remote => t(T::BtKindRemote),
                        DeviceKind::Speaker => t(T::BtKindSpeaker),
                        DeviceKind::Gamepad => t(T::BtKindGamepad),
                        DeviceKind::Keyboard => t(T::BtKindKeyboard),
                        DeviceKind::Mouse => t(T::BtKindMouse),
                        DeviceKind::Unknown => t(T::BtKindUnknown),
                    };
                    let mut status = if busy { t(T::WifiConnecting) } else { kind_label };
                    if !busy {
                        if let Some(batt) = dev.battery_percent {
                            status = format!("{status} · {batt}%");
                        }
                    }
                    items.push(Item::new(
                        ItemId::BtNearby(dev.address.clone()),
                        dev.name.clone(),
                        ItemValue::Bluetooth { kind: dev.kind, status, highlight: false, busy },
                    ));
                }
            }
            let scan_label = if self.bt.nearby.is_some() { t(T::BtScanAgain) } else { t(T::BtScan) };
            items.push(Item::new(ItemId::BtScan, scan_label, ItemValue::Button));
        }

        items.push(Item::section(t(T::BtAdapter)));
        let adapter_label = if adapter.onboard_max2 {
            format!("{} · {}", adapter.name, t(T::BtOnboard))
        } else {
            adapter.name.clone()
        };
        let mode = if adapter.br_edr { t(T::BtDualMode) } else { t(T::BtLeMode) };
        items.push(Item::info(adapter_label, mode));
    }
}

/// What went wrong with the Store, as the launcher says it.
pub fn store_error(lang: Language, error: &gizlet_launcher::store::Error) -> String {
    match error {
        gizlet_launcher::store::Error::Offline => T::StoreOffline.get(lang).to_string(),
        gizlet_launcher::store::Error::UpdateGameRequired { asset, .. } => {
            T::AssetUpdateGameFirst.fmt(lang, &[asset])
        }
        gizlet_launcher::store::Error::MissingRuntimeOffline { runtimes, .. } => {
            T::DroppedGzlMissingRuntimeTitle.get(lang).to_string() + ": " + &runtimes.join(", ")
        }
        error if error.code() == Some("unpublished") => T::StoreTakenDown.get(lang).to_string(),
        error if error.code() == Some("blocked") => T::StoreBlocked.get(lang).to_string(),
        error => T::Failed.fmt(lang, &[&error.to_string()]),
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.flush_writes();
    }
}

fn bt_remote_adapter_appeared(seen: &mut bool, has_adapter: bool, simulated: bool) -> bool {
    if simulated {
        *seen = has_adapter;
        return false;
    }
    let appeared = has_adapter && !*seen;
    *seen = has_adapter;
    appeared
}

/// Formats a non-negative integer with thousands separators (e.g. `43092` -> `"43,092"`).
pub fn format_count(n: usize) -> String {
    let raw = n.to_string();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        let rem = bytes.len() - i;
        if i > 0 && rem % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carousel_steps_1d_with_wrap_for_six_or_more_and_edge_nudge_for_fewer() {
        assert_eq!(carousel_step(0, 0, Action::Right), None);
        assert_eq!(carousel_step(0, 6, Action::Up), None);
        assert_eq!(carousel_step(0, 6, Action::Down), None);

        // Wrapping (`count >= SHELF_WRAP_MIN == 6`)
        assert_eq!(carousel_step(0, 6, Action::Left), Some(CarouselMove::Moved { next: 5, by: -1 }));
        assert_eq!(carousel_step(5, 6, Action::Right), Some(CarouselMove::Moved { next: 0, by: 1 }));
        assert_eq!(carousel_step(1, 6, Action::R), Some(CarouselMove::Moved { next: 5, by: 4 }));
        assert_eq!(carousel_step(1, 6, Action::L), Some(CarouselMove::Moved { next: 3, by: -4 }));

        // Non-wrapping (`count < 6`)
        assert_eq!(carousel_step(0, 5, Action::Left), Some(CarouselMove::Edge(-1)));
        assert_eq!(carousel_step(4, 5, Action::Right), Some(CarouselMove::Edge(1)));
        assert_eq!(carousel_step(0, 3, Action::Left), Some(CarouselMove::Edge(-1)));
        assert_eq!(carousel_step(2, 3, Action::Right), Some(CarouselMove::Edge(1)));
        assert_eq!(carousel_step(0, 3, Action::Right), Some(CarouselMove::Moved { next: 1, by: 1 }));
        assert_eq!(carousel_step(0, 3, Action::R), Some(CarouselMove::Moved { next: 2, by: 2 }));
        assert_eq!(carousel_step(0, 1, Action::Right), Some(CarouselMove::Edge(1)));
    }

    #[test]
    fn grid_input_navigates_4col_grid_platforms_and_tag_drawer() {
        let prefix = test_prefix("library-grid-input");
        for i in 0..10 {
            install_app(&prefix, &format!("dev.example.app{i}"));
        }
        let mut app = App::with_prefix(prefix.clone(), None);
        // Tag a couple of apps via Store origin and manifest fallback.
        app.store.origins.insert(
            "dev.example.app0".into(),
            serde_json::from_value(serde_json::json!({
                "repo": "github.com/example/app0", "tags": ["retro", "jump"], "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
            }))
            .unwrap(),
        );
        app.apps.iter_mut().find(|a| a.id() == "dev.example.app1").unwrap().manifest.tags = vec!["puzzle".into()];
        app.open_library();
        assert_eq!(app.page(), Page::Library);
        assert!(app.installed_library_platforms().is_empty(), "single native platform hides platform bar");

        // 4-column D-pad + L/R paging (±8) when platform bar is hidden.
        app.grid_tile = 0;
        app.grid_input(&press(Action::Right));
        assert_eq!(app.grid_tile, 1);
        app.grid_input(&press(Action::Down));
        assert_eq!(app.grid_tile, 5);
        app.grid_input(&press(Action::Up));
        assert_eq!(app.grid_tile, 1);
        app.grid_input(&press(Action::R));
        assert_eq!(app.grid_tile, 9, "R pages +8 clamped to last");
        app.grid_input(&press(Action::L));
        assert_eq!(app.grid_tile, 1, "L pages -8");

        // X opens the Tag filter drawer listing only canonical tags with >= 1 match.
        let avail = app.available_tags_on(Page::Library);
        assert_eq!(avail, vec![("arcade", 1), ("puzzle", 1), ("platformer", 1)]);
        app.grid_input(&press(Action::X));
        assert!(app.tag_drawer_open);
        assert_eq!(app.tag_drawer_focus, 0);
        // Select "puzzle" (row 2 -> index 1 in avail) and apply with A.
        app.grid_input(&press(Action::Down));
        app.grid_input(&press(Action::Down));
        assert_eq!(app.tag_drawer_focus, 2);
        app.grid_input(&press(Action::A));
        assert!(!app.tag_drawer_open);
        assert_eq!(app.library_tag, Some("puzzle"));
        assert_eq!(app.grid_packages().map(|p| p.id()).collect::<Vec<_>>(), ["dev.example.app1"]);
        assert_eq!(app.grid_tile, 0);

        // Re-opening drawer focuses currently active tag row; Y clears filter & closes.
        app.grid_input(&press(Action::X));
        assert!(app.tag_drawer_open);
        assert_eq!(app.tag_drawer_focus, 2);
        app.grid_input(&press(Action::Y));
        assert!(!app.tag_drawer_open);
        assert_eq!(app.library_tag, None);
        assert_eq!(app.grid_packages().count(), 10);

        // B cancels drawer without changing active filter.
        app.grid_input(&press(Action::X));
        app.grid_input(&press(Action::Down));
        app.grid_input(&press(Action::B));
        assert!(!app.tag_drawer_open);
        assert_eq!(app.library_tag, None);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn home_recent_8_plus_1_and_view_all_carousel() {
        let prefix = test_prefix("home-recent-8-plus-1");
        // 0 apps -> empty Home, focus on Dock.
        let app0 = App::with_prefix(prefix.clone(), None);
        assert_eq!(app0.home_slot_count(), 0);
        assert!(!app0.home_has_view_all());
        assert_eq!(app0.home_row, HomeRow::Buttons);

        // 8 apps -> exactly 8 slots, NO View All card.
        for i in 0..8 {
            install_app(&prefix, &format!("dev.example.app{i:02}"));
        }
        let mut app8 = App::with_prefix(prefix.clone(), None);
        assert_eq!(app8.home_slot_count(), 8);
        assert!(!app8.home_has_view_all());
        assert_eq!(app8.home_row, HomeRow::Tiles);
        app8.home_tile = 0;
        app8.home_input(&press(Action::Left));
        assert_eq!(app8.home_tile, 7);
        assert!(!app8.home_is_view_all());

        // 10 apps -> 8 recent + 9th-slot View All card; Left from slot 0 wraps straight to View All, A opens Library.
        for i in 8..10 {
            install_app(&prefix, &format!("dev.example.app{i:02}"));
        }
        let mut app10 = App::with_prefix(prefix.clone(), None);
        assert_eq!(app10.home_packages().len(), 10);
        assert!(app10.home_has_view_all());
        assert_eq!(app10.home_slot_count(), 9);
        assert_eq!(app10.home_row, HomeRow::Tiles);
        app10.home_tile = 0;

        app10.home_input(&press(Action::Left));
        assert_eq!(app10.home_tile, 8);
        assert!(app10.home_is_view_all());
        assert!(app10.home_package_at(8).is_none());
        assert_eq!(app10.redesign.shelf_motion[SHELF_HOME].step_acc, -1);

        // Y on View All does nothing; A opens Page::Library.
        app10.home_input(&press(Action::Y));
        assert_eq!(app10.page(), Page::Home);
        app10.home_input(&press(Action::A));
        assert_eq!(app10.page(), Page::Library);
        assert_eq!(app10.grid_packages().count(), 10);

        // Dropping from 10 to 8 apps (and down to 4) clamps `home_tile` cleanly on the
        // redesigned Shelf without a View All card (`home_shelf_len() == 8` then `4`).
        app10.pages.pop();
        app10.home_tile = 8;
        app10.apps.truncate(8);
        app10.refocus_home(None);
        assert!(!app10.home_has_view_all());
        assert_eq!(app10.home_tile, 7);
        assert!(!app10.home_shelf_on_all());
        app10.apps.truncate(4);
        app10.refocus_home(None);
        assert_eq!(app10.home_tile, 3);
        assert!(!app10.home_shelf_on_all());

        // Dialog animates only during its opening entrance, then sleeps at idle.
        app10.time = 10.0;
        app10.dialog = Some(Dialog { title: "Test".into(), buttons: vec![("OK".into(), DialogAction::Close)], focus: 0, opened: 10.0 });
        assert!(app10.animating());
        app10.time = 10.30;
        assert!(!app10.animating());
        app10.dialog = None;

        // Keyboard relies on 2 Hz caret redraw in main.rs, not 60 FPS animating().
        app10.keyboard = Some(Keyboard::hostname("Title".into(), ""));
        assert!(!app10.animating());
        app10.keyboard = None;

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn services_grid_supports_service_tag_drawer_and_empty_toast() {
        let prefix = test_prefix("services-tag-drawer");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.services.list = Some(Ok(Vec::new()));
        app.open_services();
        assert_eq!(app.page(), Page::Services);
        assert_eq!(app.grid_packages().count(), 0);

        // With no installed services at all, pressing X shows a toast instead of opening a drawer.
        app.grid_input(&press(Action::X));
        assert!(!app.tag_drawer_open);
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::NoTagsAvailable)));

        // With services installed but no tags yet, pressing X opens the drawer showing All + empty/syncing note.
        app.services.list = Some(Ok(simulated_services()));
        assert_eq!(app.grid_packages().count(), 2);
        app.grid_input(&press(Action::X));
        assert!(app.tag_drawer_open);
        assert_eq!(app.tag_drawer_focus, 0);
        app.grid_input(&press(Action::B));
        assert!(!app.tag_drawer_open);

        // Add Store origin tags (using alias "vpn" -> "network" and "backup" -> "sync").
        app.store.origins.insert(
            "io.gizlet.tailscale".into(),
            serde_json::from_value(serde_json::json!({
                "repo": "github.com/gizlet/tailscale", "tags": ["vpn"], "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
            }))
            .unwrap(),
        );
        app.store.origins.insert(
            "dev.example.clock-sync".into(),
            serde_json::from_value(serde_json::json!({
                "repo": "github.com/example/clock-sync", "tags": ["backup"], "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
            }))
            .unwrap(),
        );
        assert_eq!(app.available_tags_on(Page::Services), vec![("network", 1), ("sync", 1)]);

        app.grid_input(&press(Action::X));
        assert!(app.tag_drawer_open);
        app.grid_input(&press(Action::Down));
        app.grid_input(&press(Action::A));
        assert!(!app.tag_drawer_open);
        assert_eq!(app.services_tag, Some("network"));
        assert_eq!(app.grid_packages().map(|p| p.id()).collect::<Vec<_>>(), ["io.gizlet.tailscale"]);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn return_to_the_selected_app_even_after_the_grid_changes() {
        let prefix = test_prefix("return-grid");
        install_app(&prefix, "dev.example.first");
        install_app(&prefix, "dev.example.selected");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.open_library();
        app.refocus_grid(Some("dev.example.selected"));
        assert_eq!(app.grid_package().unwrap().id(), "dev.example.selected");
        let before = app.grid_tile;
        let snapshot = serde_json::to_vec(&app.return_page()).unwrap();

        let mut restored = App::with_prefix(prefix.clone(), None);
        restored.apps.reverse();
        assert!(restored.restore_page(serde_json::from_slice(&snapshot).unwrap()));
        assert_eq!(restored.page(), Page::Library);
        assert_ne!(restored.grid_tile, before);
        assert_eq!(restored.grid_package().unwrap().id(), "dev.example.selected");

        let mut snapshot = app.return_page();
        snapshot.profile = Some("another-profile".into());
        let mut fresh = App::with_prefix(prefix.clone(), None);
        assert!(!fresh.restore_page(snapshot));
        assert_eq!(fresh.page(), Page::Home);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn settings_b_returns_one_level_at_a_time() {
        let prefix = test_prefix("settings-exit");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.open_settings_cat_focus(Category::Display, false);
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.page(), Page::Settings);
        assert!(app.focus.in_content);
        app.handle_input(&press(Action::B), 0.01);
        assert_eq!(app.page(), Page::Settings);
        assert!(!app.focus.in_content);
        app.handle_input(&press(Action::B), 0.01);
        assert_eq!(app.page(), Page::Home);
        // Flush pending writes and stop the filesystem watcher before deleting its tree.
        drop(app);
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn grids_move_four_across_and_two_rows_at_a_time() {
        let grid = |index, count, action| grid_step_by(index, count, action, GRID_COLUMNS, GRID_PAGE_SIZE);
        assert_eq!(grid(3, 11, Action::Right), 3, "the fourth tile ends its row");
        assert_eq!(grid(4, 11, Action::Left), 4, "the fifth starts the next");
        assert_eq!(grid(3, 11, Action::Down), 7);
        assert_eq!(grid(7, 11, Action::Down), 10, "Down to a shorter last row stops at its end");
        assert_eq!(grid(7, 11, Action::Up), 3);
        assert_eq!(grid(1, 11, Action::R), 9);
        assert_eq!(grid(9, 11, Action::R), 9, "R past the last two rows stays");
        assert_eq!(grid(9, 11, Action::L), 1);
        assert_eq!(grid(2, 17, Action::R), 10);
        assert_eq!(grid(10, 17, Action::R), 16, "into a shorter last page stops at its end");
        let store = |index, count, action| grid_step_by(index, count, action, STORE_COLUMNS, STORE_PAGE_SIZE);
        assert_eq!(store(3, 11, Action::Right), 3, "a Store grid row holds four gizlets");
        assert_eq!(store(1, 11, Action::Down), 5);
        assert_eq!(store(1, 11, Action::R), 9);
    }

    #[test]
    fn display_has_brightness_and_theme_and_left_and_right_choose_the_theme() {
        let prefix = test_prefix("display");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        let ids: Vec<ItemId> = app.settings_items(Category::Display).into_iter().map(|item| item.id).filter(|id| *id != ItemId::None).collect();
        let expected_with_brightness = vec![
            ItemId::Brightness,
            ItemId::Theme,
            ItemId::CastScan,
            ItemId::CastQuality,
            ItemId::CastAudioMode,
        ];
        let expected_without_brightness = vec![
            ItemId::Theme,
            ItemId::CastScan,
            ItemId::CastQuality,
            ItemId::CastAudioMode,
        ];
        assert!(
            ids == expected_with_brightness || ids == expected_without_brightness,
            "{ids:?}"
        );

        app.focus.category = app.categories().iter().position(|category| *category == Category::Display).unwrap();
        app.focus.in_content = true;
        app.focus.item = app.settings_items(Category::Display).iter().position(|item| item.id == ItemId::Theme).unwrap();
        assert_eq!(app.settings.theme, Theme::Light);
        app.settings_input(&press(Action::Left));
        assert_eq!(app.settings.theme, Theme::Dark, "Left is dark");
        app.settings_input(&press(Action::Right));
        assert_eq!(app.settings.theme, Theme::Light, "Right is light");
        app.settings_input(&press(Action::Right));
        assert_eq!(app.settings.theme, Theme::Light);
        app.flush_saves();
        assert_eq!(App::with_prefix(prefix.clone(), None).settings.theme, Theme::Light, "kept across a restart");
        app.settings_input(&press(Action::Left));
        app.flush_saves();
        assert_eq!(App::with_prefix(prefix.clone(), None).settings.theme, Theme::Dark);
        assert!(app.focus.in_content, "Left changes the focused row, it does not close the category");
        let _ = std::fs::remove_dir_all(prefix);
    }

    /// A data root of its own, so a test never touches the user's launcher folder.
    #[test]
    fn settings_account_signs_the_device_in_and_out() {
        use gizlet_launcher::store::{Account, DeviceCode, Error};

        let prefix = test_prefix("store-account");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.push(Page::Settings);
        let wait_for = |app: &mut App, done: &dyn Fn(&App) -> bool| {
            for _ in 0..200 {
                app.update_store();
                if done(app) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the sign-in worker never reported: {:?}", app.settings_items(Category::Account));
        };
        let sign_in = Item::new(ItemId::StoreSignIn, app.t(T::StoreSignIn), ItemValue::Button);
        let cancel = Item::new(ItemId::StoreSignInCancel, app.t(T::StoreSignInCancel), ItemValue::Button);
        let code = DeviceCode {
            device_code: "secret".into(),
            user_code: "ABCD2345".into(),
            verification_uri: "https://gizlet.io/device".into(),
            verification_uri_complete: None,
            interval: 5,
            expires_in: 900,
        };
        assert!(app.settings_items(Category::Account).contains(&sign_in));

        // Cancelled while it waits for approval.
        let shown = code.clone();
        app.store.sign_in_with(move |_, show, cancelled| {
            show(shown);
            while !cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(Error::Cancelled)
        });
        let starting = Item::new(ItemId::None, app.t(T::StoreSignInStarting), ItemValue::Busy);
        let items = app.settings_items(Category::Account);
        assert!(items.contains(&starting) && items.contains(&cancel) && !items.contains(&sign_in));
        let code_row = Item::new(ItemId::None, app.t(T::StoreSignInCode), ItemValue::WideInfo("ABCD2345".into()));
        wait_for(&mut app, &|app| app.settings_items(Category::Account).contains(&code_row));
        assert!(app.sign_in_qr_open(), "QR code opens automatically once the code arrives");
        let qr_row = Item::new(ItemId::StoreSignInQr, app.t(T::StoreSignInQr), ItemValue::Info(app.t(T::StoreSignInQrHint).into()));
        let items = app.settings_items(Category::Account);
        assert!(items.contains(&qr_row));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::StoreSignInOpen), ItemValue::WideInfo("gizlet.io/device".into()))));
        assert!(!items.iter().any(|item| matches!(&item.value, ItemValue::WideInfo(v) | ItemValue::Info(v) if v.contains("secret"))));
        let mut close = Input::default();
        close.pressed.push(Action::B);
        app.settings_input(&close);
        assert!(!app.sign_in_qr_open(), "B closes the QR code overlay without cancelling sign-in");
        app.activate(&qr_row);
        assert!(app.sign_in_qr_open(), "selecting the QR row reopens the QR code overlay");
        app.activate(&cancel);
        assert!(!app.sign_in_qr_open());
        assert!(app.settings_items(Category::Account).contains(&sign_in));

        // Approved.
        let mae = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into(), user_id: "u-mae".into(), expires_at: None };
        let account = mae.clone();
        let delayed = code.clone();
        app.store.sign_in_with(move |_, show, _| {
            show(delayed);
            Ok(account)
        });
        wait_for(&mut app, &|app| app.store.account.is_some());
        assert_eq!(app.store.account, Some(mae));
        let items = app.settings_items(Category::Account);
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::StoreSignedInAs), ItemValue::WideInfo("Mae".into()))));

        // Delayed sign-in code arriving after leaving Settings must not open the QR overlay.
        app.activate(&Item::new(ItemId::StoreSignOut, app.t(T::StoreSignOut), ItemValue::Button));
        app.store.sign_in_with(move |_, show, cancelled| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            show(code);
            while !cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(Error::Cancelled)
        });
        app.pages.pop();
        assert_ne!(app.page(), Page::Settings);
        wait_for(&mut app, &|app| app.settings_items(Category::Account).contains(&code_row));
        assert!(!app.sign_in_qr_open());
        assert!(!app.compatibility_has_blocking_overlay());
        app.push(Page::Settings);
        assert!(!app.sign_in_qr_open(), "returning to Settings keeps the delayed QR overlay closed");
        app.activate(&cancel);
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::StoreAccountEmail), ItemValue::WideInfo("mae@example.com".into()))));
        let sign_out = Item::new(ItemId::StoreSignOut, app.t(T::StoreSignOut), ItemValue::Button);
        assert!(items.contains(&sign_out));
        let store = app.settings_items(Category::Store);
        assert!(store.contains(&Item::section(app.t(T::StoreDownloadCenter))));
        assert!(!store.iter().any(|item| item.id == ItemId::StoreSignOut), "the account has its own page");

        app.activate(&sign_out);
        assert!(app.store.account.is_none());
        assert!(app.settings_items(Category::Account).contains(&sign_in));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn settings_account_lets_apps_use_ai_for_the_whole_handheld() {
        let prefix = test_prefix("account-ai");
        let mut app = App::with_prefix(prefix.clone(), None);
        let off = Item::new(ItemId::AiEnabled, app.t(T::AiAllow), ItemValue::Toggle(false));
        let items = app.settings_items(Category::Account);
        assert!(items.contains(&off), "off until turned on");
        assert!(items.contains(&Item::new(ItemId::AiTest, app.t(T::AiTest), ItemValue::Button)));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::AiGateway), ItemValue::WideInfo("http://127.0.0.1:8766/v1".into()))));
        app.activate(&off);
        app.flush_saves();
        assert!(gizlet_launcher::ai::AiSettings::load(&prefix).enabled, "a device setting the gateway reads");
        assert!(app.settings_items(Category::Account).contains(&Item::new(ItemId::AiEnabled, app.t(T::AiAllow), ItemValue::Toggle(true))));
        assert!(App::with_prefix(prefix.clone(), None).ai.enabled, "kept across a restart");

        // Signed out, the page says so rather than asking the site.
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|category| *category == Category::Account).unwrap();
        app.update_ai();
        assert!(app.settings_items(Category::Account).contains(&Item::new(ItemId::None, app.t(T::AiProvider), ItemValue::Info(app.t(T::AiProviderSignedOut).into()))));
        assert!(!app.settings_items(Category::Account).iter().any(|item| item.label == app.t(T::AiConnect)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn kids_mode_has_no_account_page() {
        let prefix = test_prefix("kids-account");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.kids = true;
        assert!(!app.categories().contains(&Category::Account));
        let _ = std::fs::remove_dir_all(prefix);
    }

    pub(super) fn test_prefix(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn installed() -> ota::Installed {
        ota::Installed {
            launcher: "1.2.3".into(),
            runtime: Some("a".repeat(64)),
            runtime_tag: Some("v1.2.2".into()),
            pending: None,
            failed: None,
        }
    }

    #[test]
    fn profile_switch_holds_launcher_open() {
        let prefix = test_prefix("switch-holds-launcher");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (_send, work) = mpsc::channel();
        app.profiles.switching = Some(ProfileSwitch { id: "0123456789abcdef".into(), work: Some(work) });
        app.dialog = Some(Dialog {
            title: String::new(),
            buttons: vec![(String::new(), DialogAction::Close)],
            focus: 0,
            opened: 0.0,
        });
        let input = Input { pressed: vec![Action::A], ..Input::default() };
        assert!(!app.can_leave());
        assert!(app.update(&input, 0.01));
        assert!(app.dialog.is_some());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ime_confirm_and_cancel_do_not_submit_or_dismiss_the_keyboard() {
        let prefix = test_prefix("ime-keyboard");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.keyboard = Some(Keyboard::profile_name("Name".into(), None, ""));
        let type_text = |s: &str| Input { text: s.chars().map(TextInput::Char).collect(), ..Input::default() };
        app.keyboard_input(&press(Action::Select));
        app.keyboard_input(&type_text("n"));
        app.keyboard_input(&press(Action::B));
        assert!(!app.keyboard.as_ref().unwrap().ime.composing());
        app.keyboard_input(&type_text("nihao"));
        app.keyboard_input(&press(Action::Start));
        assert_eq!(app.keyboard.as_ref().unwrap().text, "你好");
        app.keyboard_input(&type_text("x"));
        app.keyboard_input(&press(Action::X));
        let kb = app.keyboard.as_ref().unwrap();
        assert!(!kb.ime.composing() && !kb.masked);
        app.keyboard_input(&press(Action::Select));
        app.keyboard_input(&type_text("sakura"));
        app.keyboard_input(&press(Action::R));
        app.keyboard_input(&press(Action::Y));
        assert_eq!(app.keyboard.as_ref().unwrap().text, "你好サクラ");
        app.keyboard_input(&press(Action::Select));
        app.keyboard_input(&type_text("abc"));
        assert_eq!(app.keyboard.as_ref().unwrap().text, "你好サクラabc");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn github_lookup_needs_an_owner() {
        let prefix = test_prefix("github-lookup-owner");
        let mut app = App::with_prefix(prefix.clone(), None);
        let purpose = keyboard::Purpose::StoreLink(keyboard::StoreLink::Github);
        app.keyboard = Some(Keyboard::text(app.t(T::StoreLinkGithubPrompt).into(), purpose, "overeaten"));
        app.keyboard_input(&Input { text: vec![TextInput::Submit], ..Input::default() });
        assert!(app.keyboard.is_some(), "the keyboard stays open to add the owner");
        assert_eq!(app.store.resolving, None, "nothing is looked up");
        assert_eq!(app.toasts.last().map(|toast| toast.text.as_str()), Some(app.t(T::StoreLinkGithubPrompt)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[cfg(not(feature = "gizlet-os"))]
    #[test]
    fn launcher_reloads_profile_after_external_switch() {
        let prefix = test_prefix("external-profile-switch");
        let mut app = App::with_prefix(prefix.clone(), None);
        let profiles = Profiles::new(prefix.clone());
        let profile = profiles.create("Ann").unwrap();
        let path = crate::settings::settings_path(&profiles.dir().join(&profile.id));
        let settings = Settings { theme: Theme::Light, ..Settings::default() };
        settings.save(&path).unwrap();
        profiles::prepare_switch(&app.library, &profiles, &profile.id, None).unwrap();

        assert!(app.update(&Input::default(), 0.01));
        assert_eq!(app.profiles.current.as_deref(), Some(profile.id.as_str()));
        assert_eq!(app.settings_path, path);
        assert_eq!(app.settings, settings);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn storage_settings_shows_v2_upgrade_dialog_and_gates() {
        use gizlet_launcher::storage_v2::{StorageLayout, StorageStatus};
        let prefix = test_prefix("storage-v2-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));

        let status = StorageStatus {
            layout: StorageLayout::V1ThreePart,
            storage_v2_base: true,
            prefix: prefix.to_string_lossy().into_owned(),
            disk_bytes: Some(32u64 << 30),
            p3_total_bytes: Some(30u64 << 30),
            p3_used_bytes: Some(2u64 << 30),
            p3_free_bytes: Some(28u64 << 30),
            p4_mounted: false,
            p4_mount: None,
            p4_total_bytes: None,
            p4_used_bytes: None,
            p4_free_bytes: None,
            apps_count: 3,
            shared_bytes: 0,
            eligible_for_migration: true,
            ineligible_reason: None,
            estimated_p3_mib: Some(4096),
            estimated_p4_mib: Some(28_000),
            battery_percent: Some(85),
            external_power: Some(false),
            power_ok: true,
            migration_pending: false,
            stage5_pending: false,
        };
        app.storage_v2_status = Some(status.clone());
        let items = app.settings_items(Category::Storage);
        assert!(items.iter().any(|i| i.id == ItemId::StorageMigrateV2));

        // Eligible card opens confirmation dialog with Cancel focused.
        app.open_storage_migrate_v2_dialog();
        let d = app.dialog.as_ref().expect("confirmation dialog");
        assert_eq!(d.focus, 1);
        assert_eq!(d.buttons[0].1, DialogAction::ConfirmStorageMigrateV2);
        assert_eq!(d.buttons[1].1, DialogAction::Close);

        // Ineligible card (e.g. battery < 50% discharging) opens blocked dialog with OK only.
        app.storage_v2_status = Some(StorageStatus {
            eligible_for_migration: false,
            ineligible_reason: Some("battery below 50%".into()),
            ..status
        });
        app.open_storage_migrate_v2_dialog();
        let d2 = app.dialog.as_ref().expect("blocked dialog");
        assert_eq!(d2.buttons.len(), 1);
        assert_eq!(d2.buttons[0].1, DialogAction::Close);
        assert!(d2.title.contains("battery below 50%"), "{}", d2.title);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn uninstall_dialog_offers_shared_cleanup_only_when_shared_data_exists() {
        let prefix = test_prefix("uninstall-shared-ui");
        let mut app = App::with_prefix(prefix.clone(), None);

        // Without shared data: classic 2-button dialog.
        app.ask_uninstall(String::new(), "dev.example.demo".into(), "Demo".into(), false);
        let d1 = app.dialog.as_ref().unwrap();
        assert_eq!(d1.buttons.len(), 2);
        assert_eq!(d1.focus, 1);

        // With non-empty shared/<id>/: 3-button dialog offering optional shared cleanup.
        let shared = app.library.shared_rw("dev.example.demo");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("assets.pak"), vec![1u8; 4096]).unwrap();
        app.ask_uninstall(String::new(), "dev.example.demo".into(), "Demo".into(), false);
        let d2 = app.dialog.as_ref().unwrap();
        assert_eq!(d2.buttons.len(), 3);
        assert_eq!(d2.focus, 2);
        assert!(matches!(d2.buttons[0].1, DialogAction::StoreRemoveWithShared { .. }));
        assert!(matches!(d2.buttons[1].1, DialogAction::StoreRemove { .. }));
        assert_eq!(d2.buttons[2].1, DialogAction::Close);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ota_spinner_keeps_only_system_settings_animating() {
        let prefix = test_prefix("ota-spinner");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.go_module(NavModule::Home, -1.0);
        let (send, work) = mpsc::channel();
        app.updates = Some(Updates { work: Some(work), ..Updates::default() });
        assert!(!app.animating());

        app.push(Page::Settings);
        assert!(!app.animating());
        app.focus.category = Category::ALL.iter().position(|&category| category == Category::System).unwrap();
        assert!(app.animating());

        let updates = app.updates.as_mut().unwrap();
        updates.installed = Some(installed());
        updates.state = UpdateState::Checking;
        assert!(app.animating());
        send.send(UpdateEvent::Checked(Ok(ota::CheckOutcome::Current))).unwrap();
        let updates = app.updates.as_mut().unwrap();
        assert!(updates.poll().changed);
        updates.apply_job(Some(ota_job(jobs::State::Working { phase: ota::Progress::Runtime(50), cancelling: false })));
        assert!(!app.animating());
        app.updates.as_mut().unwrap().apply_job(Some(ota_job(jobs::State::Working { phase: ota::Progress::Verify, cancelling: false })));
        assert!(app.animating());

        assert!(app.updates.as_mut().unwrap().apply_job(Some(ota_job(jobs::State::Staged))));
        assert!(!app.animating());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn storage_settings_tf2_eject_busy_remount_and_removal() {
        use crate::system::tf2;
        let prefix = test_prefix("tf2-eject");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        let action = |app: &App| app.settings_items(Category::Storage).into_iter()
            .find(|i| matches!(i.id, ItemId::Tf2(_)));
        assert!(action(&app).is_none());
        let mounted = tf2::fixture(true);
        app.snapshot.as_mut().unwrap().tf2 = Some(mounted.clone());
        let eject = action(&app).unwrap();
        assert_eq!(eject.label, app.t(T::Tf2Eject));
        assert!(app.settings_items(Category::Storage).iter().any(|i|
            i.label == app.t(T::StorageTf2) && matches!(i.value, ItemValue::Bar { fraction: 0.75, .. })));
        app.kids = true;
        assert!(action(&app).is_none());
        app.activate(&eject);
        assert!(requests.try_recv().is_err());
        app.kids = false;
        let (_tx, rx) = mpsc::channel();
        app.asset_scan_action = Some(rx);
        app.activate(&eject);
        assert!(requests.try_recv().is_err());
        assert_eq!(app.toasts.last().unwrap().text, app.t(T::Tf2Busy));
        app.asset_scan_action = None;
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::Storage).unwrap();
        app.focus.in_content = true;
        app.focus.item = app.settings_items(Category::Storage).iter().position(|i| i == &eject).unwrap();
        app.settings_input(&press(Action::A));
        assert_eq!(requests.try_recv().unwrap(), Request::Tf2(mounted.target.clone()));
        assert_eq!(app.focused_item().unwrap().value, ItemValue::Busy);
        app.settings_input(&press(Action::A));
        assert!(requests.try_recv().is_err());
        app.on_event(Event::Tf2Settled { state: Some(mounted.clone()), result: Err(tf2::Error::Busy) });
        assert_eq!(action(&app).unwrap(), eject);
        assert_eq!(app.toasts.last().unwrap().text, app.t(T::Tf2Busy));
        app.activate(&eject);
        assert_eq!(requests.try_recv().unwrap(), Request::Tf2(mounted.target.clone()));
        let ejected = tf2::fixture(false);
        let before = app.focused_item();
        app.on_event(Event::Tf2Settled { state: Some(ejected.clone()), result: Ok(()) });
        app.revision += 1;
        app.refocus(before);
        assert_eq!(app.toasts.last().unwrap().text, app.t(T::Tf2Safe));
        let remount = app.focused_item().unwrap();
        assert_eq!(remount.label, app.t(T::Tf2Remount));
        app.activate(&eject);
        assert!(requests.try_recv().is_err(), "stale rows cannot operate on a changed mount");
        app.settings_input(&press(Action::A));
        assert_eq!(requests.try_recv().unwrap(), Request::Tf2(ejected.target));
        assert!(!app.toasts.iter().any(|t| t.text == app.t(T::Tf2Safe)));
        assert_eq!(app.focused_item().unwrap().label, app.t(T::Tf2Mounting));
        app.on_event(Event::Tf2Settled { state: Some(mounted), result: Ok(()) });
        assert_eq!(action(&app).unwrap(), eject);
        assert_eq!(app.toasts.last().unwrap().text, app.t(T::Tf2Mounted));
        app.activate(&eject);
        app.on_event(Event::Tf2Settled { state: None, result: Err(tf2::Error::Changed) });
        assert!(action(&app).is_none());
        assert_eq!(app.toasts.last().unwrap().text, app.t(T::Tf2Changed));
        // Reinsert before the next capacity poll. Retract both the row and toast immediately.
        app.snapshot.as_mut().unwrap().tf2 = Some(tf2::fixture(false));
        app.toast(app.t(T::Tf2Safe));
        let inserted = gizlet_launcher::local_assets::MountedVolumes::from_volumes(vec![
            gizlet_launcher::local_assets::VolumeInfo {
                key: "uuid:REPLACEMENT".into(), label: "Games".into(), mount_root: "/media/tf2".into(),
            },
        ]);
        app.update_tf2_mounts(&inserted);
        assert!(action(&app).is_none());
        assert!(!app.toasts.iter().any(|t| t.text == app.t(T::Tf2Safe)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn storage_settings_show_data_partition_usage() {
        let prefix = test_prefix("storage");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut snapshot = crate::system::probe(std::env::temp_dir());
        snapshot.simulated = true;
        snapshot.storage = Some(Storage { total: 10 << 30, used: 5 << 30, available: 4 << 30 });
        app.snapshot = Some(snapshot);
        let items = app.settings_items(Category::Storage);
        assert!(items.contains(&Item::info(app.t(T::StorageUsed), "5.0 GB / 10.0 GB")));
        assert!(items.contains(&Item::info(app.t(T::StorageAvailable), "4.0 GB")));
        assert!(items.contains(&Item::new(
            ItemId::None,
            app.t(T::StorageTf1),
            ItemValue::Bar { value: "50%".into(), fraction: 0.5, warn: false },
        )));
        let _ = std::fs::remove_dir_all(prefix);
    }

    /// Ticks `app` until it holds the inbox as it is on disk now. Waiting for its own check to
    /// end is not enough on Linux: the watcher also reads the inbox when inotify reports a change,
    /// and a read made while the test was still writing can arrive after the check was asked for
    /// and end it.
    fn tick_inbox(app: &mut App, dt: f32) {
        let want = inbox::state(&app.prefix);
        app.update(&Input::default(), dt);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.inbox.state.as_ref() != Some(&want) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.update(&Input::default(), 0.0);
        }
        assert_eq!(app.inbox.state.as_ref(), Some(&want), "the Launcher did not read the inbox in time");
    }

    #[test]
    fn home_shows_the_changes_from_a_computer_and_settings_lists_them() {
        let prefix = test_prefix("inbox");
        install_app(&prefix, "io.gizlet.live");
        let dir = inbox::dir(&prefix);
        let boot = inbox::runtime_dir(&prefix);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&boot).unwrap();
        let change = |id: &str, version: &str| serde_json::json!({ "op": "install", "file": format!("{id}.gzl"), "id": id, "version": version,
            "kind": "app", "size": 1, "sha256": "0".repeat(64) });
        std::fs::write(dir.join(inbox::PLAN), serde_json::json!({ "schema": 1, "id": "p-1", "from": "Gizlet for macOS 0.2.0",
            "changes": [change("io.gizlet.live", "1.0.0"), change("io.gizlet.pixel", "0.2.0")] }).to_string()).unwrap();
        let outcome = |id: &str, version: &str, status: &str, code: Option<&str>| serde_json::json!({ "op": "install", "id": id, "version": version,
            "status": status, "code": code, "message": code.map(|_| "it needs a full-tier device"), "at": "2026-12-07T09:41:10Z" });
        let results = |finished: Option<&str>, outcomes: Vec<serde_json::Value>| serde_json::json!({ "schema": 1, "plan": "p-1",
            "from": "Gizlet for macOS 0.2.0", "started": "2026-12-07T09:41:02Z", "finished": finished, "results": outcomes }).to_string();
        std::fs::write(dir.join(inbox::RESULTS), results(None, vec![outcome("io.gizlet.live", "1.0.0", "done", None)])).unwrap();
        std::fs::write(boot.join("applied"), "p-1\n").unwrap();
        // gizlet-inbox.service runs beside the Launcher: Home shows how far it is.
        let apply = std::fs::File::create(boot.join("lock")).unwrap();
        apply.lock().unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        tick_inbox(&mut app, 0.01);
        assert_eq!(app.inbox_banner(), Some(InboxBanner::Applying { done: 1, total: 2 }));
        assert_eq!(app.inbox_banner_text(), Some((T::InboxBannerApplying.fmt(app.lang(), &["1", "2"]), Some(0.5), false)));
        let items = app.settings_items(Category::Store);
        assert!(items.contains(&Item::info(T::InboxInstall.fmt(app.lang(), &["io.gizlet.live 1.0.0"]), app.t(T::InboxStatusDone))));
        assert!(items.contains(&Item::info(T::InboxInstall.fmt(app.lang(), &["io.gizlet.pixel 0.2.0"]), app.t(T::InboxStatusWaiting))));
        // It finishes, one change rejected, and discards any legacy inbox-stars file.
        let stars = inbox::stars_path(app.library.profile());
        std::fs::write(&stars, "io.gizlet.live\n").unwrap();
        std::fs::write(dir.join(inbox::RESULTS), results(Some("2026-12-07T09:42:31Z"), vec![
            outcome("io.gizlet.live", "1.0.0", "done", None), outcome("io.gizlet.pixel", "0.2.0", "rejected", Some("tier"))])).unwrap();
        std::fs::remove_file(dir.join(inbox::PLAN)).unwrap();
        // The apply ends. Unlike gizlet-inbox.service, this test holds the lock in the Launcher's own
        // process, whose threads start processes that share the lock file until they exec and
        // would keep it locked past `drop`: unlock it first.
        apply.unlock().unwrap();
        drop(apply);
        tick_inbox(&mut app, 1.0);
        app.flush_writes();
        assert_eq!(app.inbox_banner(), Some(InboxBanner::Finished { done: 1, failed: 1, waiting: 0, unstarred: 0 }));
        assert_eq!(app.inbox_banner_text(), Some((T::InboxBannerSome.fmt(app.lang(), &["1", "1"]), None, true)));
        assert!(!stars.exists(), "legacy inbox-stars file is discarded cleanly");
        let items = app.settings_items(Category::Store);
        assert!(items.contains(&Item::section(app.t(T::InboxSection))));
        assert!(items.contains(&Item::notice(T::InboxSummarySome.fmt(app.lang(), &["1", "1"]), T::InboxFrom.fmt(app.lang(), &["Gizlet for macOS 0.2.0"]))));
        assert!(items.contains(&Item::info(T::InboxInstall.fmt(app.lang(), &["io.gizlet.pixel 0.2.0"]), app.t(T::InboxCodeTier))));
        // Polling alone and drawing behind a drawer cannot consume a new summary.
        tick_inbox(&mut app, INBOX_SUMMARY_SECONDS as f32 + 1.0);
        app.open_drawer(Drawer::Quick);
        app.notice_presented(true);
        assert!(app.inbox.summary_since.is_none());
        assert!(app.inbox_banner().is_some());
        app.close_drawer();
        app.redesigned_home_input(&[Action::Up, Action::A]);
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.focused_category(), Category::Store);
        app.pages.pop();
        app.notice_presented(true);
        assert!(app.inbox.summary_since.is_some());
        tick_inbox(&mut app, INBOX_SUMMARY_SECONDS as f32 + 1.0);
        app.notice_presented(true);
        app.flush_writes();
        assert_eq!(app.inbox_banner(), None);
        assert_eq!(inbox::summary_seen(&prefix).as_deref(), Some("p-1"));
        let mut again = App::with_prefix(prefix.clone(), None);
        tick_inbox(&mut again, 0.01);
        assert_eq!(again.inbox_banner(), None);
        assert!(again.settings_items(Category::Store).contains(&Item::section(again.t(T::InboxSection))), "Settings keeps the list");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn an_install_the_inbox_could_not_star_says_so() {
        let prefix = test_prefix("inbox-unstarred");
        install_app(&prefix, "io.gizlet.live");
        install_app(&prefix, "io.gizlet.pixel");
        let dir = inbox::dir(&prefix);
        let boot = inbox::runtime_dir(&prefix);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&boot).unwrap();
        let outcome = |id: &str, code: Option<&str>| serde_json::json!({ "op": "install", "id": id, "version": "1.0.0", "status": "done",
            "code": code, "message": code.map(|_| "installed, but not starred: no space"), "at": "2026-12-07T09:41:10Z" });
        std::fs::write(dir.join(inbox::RESULTS), serde_json::json!({ "schema": 1, "plan": "p-1", "from": "Gizlet for Windows 0.2.1",
            "started": "2026-12-07T09:41:02Z", "finished": "2026-12-07T09:42:31Z",
            "results": [outcome("io.gizlet.live", Some("star")), outcome("io.gizlet.pixel", None)] }).to_string()).unwrap();
        std::fs::write(boot.join("applied"), "p-1\n").unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        tick_inbox(&mut app, 0.01);
        // Both are installed; Home says one is not starred, as a warning.
        assert_eq!(app.inbox_banner(), Some(InboxBanner::Finished { done: 2, failed: 0, waiting: 0, unstarred: 1 }));
        assert_eq!(app.inbox_banner_text(), Some((T::InboxBannerUnstarred.fmt(app.lang(), &["2", "1"]), None, true)));
        let items = app.settings_items(Category::Store);
        assert!(items.contains(&Item::notice(T::InboxSummaryUnstarred.fmt(app.lang(), &["2", "1"]), T::InboxFrom.fmt(app.lang(), &["Gizlet for Windows 0.2.1"]))));
        assert!(items.contains(&Item::info(T::InboxInstall.fmt(app.lang(), &["io.gizlet.live 1.0.0"]), app.t(T::InboxStatusNotStarred))), "{items:?}");
        assert!(items.contains(&Item::info(T::InboxInstall.fmt(app.lang(), &["io.gizlet.pixel 1.0.0"]), app.t(T::InboxStatusDone))));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn the_launcher_discards_legacy_inbox_stars_on_boot_and_shows_installed_apps_on_home() {
        let prefix = test_prefix("inbox-stars-discard");
        install_app(&prefix, "io.gizlet.live");
        install_app(&prefix, "io.gizlet.emu");
        let profile = Library::new(prefix.clone()).profile().to_path_buf();
        std::fs::create_dir_all(prefix.join("device")).unwrap();
        std::fs::create_dir_all(profile.join("launcher")).unwrap();
        std::fs::write(inbox::stars_path(&profile), "io.gizlet.live\nio.gizlet.emu\n").unwrap();
        std::fs::write(inbox::device_stars_path(&prefix), "io.gizlet.live\n").unwrap();
        let app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.home_row, HomeRow::Tiles);
        assert_eq!(app.home_slot_count(), 2);
        assert!(!inbox::stars_path(&profile).exists());
        assert!(!inbox::device_stars_path(&prefix).exists());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn system_settings_show_one_launcher_version() {
        let prefix = test_prefix("one-version");
        let mut app = App::with_prefix(prefix.clone(), Some("v1.2.3".into()));
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        let version_rows = |app: &App| {
            app.settings_items(Category::System).into_iter()
                .filter(|item| item.label == app.t(T::Version) || item.label == app.t(T::OtaLauncher))
                .collect::<Vec<_>>()
        };
        assert_eq!(version_rows(&app), vec![Item::info(app.t(T::Version), "v1.2.3")]);

        let (_send, work) = mpsc::channel();
        app.updates = Some(Updates { work: Some(work), ..Updates::default() });
        assert!(version_rows(&app).is_empty());
        app.updates.as_mut().unwrap().installed = Some(installed());
        assert_eq!(version_rows(&app), vec![Item::info(app.t(T::OtaLauncher), "v1.2.3")]);
        assert!(app.settings_items(Category::System).contains(&Item::info(app.t(T::OtaRuntime), "v1.2.2")));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "a computer's Remote Connection: off until switched on, run by the Launcher")]
    fn remote_connection_puts_wifi_access_above_ssh_for_the_signed_in_account() {
        use gizlet_launcher::store::Account;
        let prefix = test_prefix("remote");
        let mut app = App::with_prefix(prefix.clone(), None);
        // The system's own reports would replace the address this test gives.
        let online = |app: &mut App| {
            let mut snapshot = crate::system::probe(std::env::temp_dir());
            snapshot.network = vec![crate::system::Link { name: "wlan0".into(), kind: LinkKind::Wifi, addresses: vec!["192.168.1.23".parse().unwrap()], connection: 1 }];
            snapshot.hostname = "Gizlet-A1B2".into();
            snapshot.can_rename = true;
            app.snapshot = Some(snapshot);
        };
        online(&mut app);
        assert_eq!(app.t(Category::Ssh.title()), "Remote Connection");

        // Signed out: only a way to sign in, which is the Store's.
        let items = app.settings_items(Category::Ssh);
        let sign_in = Item::new(ItemId::StoreSignIn, app.t(T::StoreSignIn), ItemValue::Button);
        assert_eq!(items[..4], [
            Item::section(app.t(T::RemoteSection)),
            sign_in,
            Item::info(app.t(T::BatteryState), app.t(T::RemoteNeedsSignIn)),
            Item::notice(app.t(T::RemoteAbout), ""),
        ]);
        assert_eq!(items[4], Item::section(app.t(T::SshSection)), "SSH follows, as it was");
        assert!(!items.iter().any(|item| item.id == ItemId::RemoteWeb), "no switch while signed out");

        // Signed in: the switch and the account; on a computer it is off until switched on.
        let mae = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into(), user_id: "u-mae".into(), expires_at: None };
        // As a sign-in leaves it: the check the Launcher started with no longer counts.
        app.store.forget_account();
        app.store.account = Some(mae);
        let items = app.settings_items(Category::Ssh);
        let web = Item::new(ItemId::RemoteWeb, app.t(T::RemoteWeb), ItemValue::Toggle(false));
        assert_eq!(items[1..4], [web.clone(), Item::info(app.t(T::RemoteAccount), "Mae"), Item::notice(app.t(T::RemoteAbout), "")]);

        // Turned on, it is saved for the whole device and shows its addresses once it runs.
        app.activate(&web);
        assert!(app.settings_items(Category::Ssh).contains(&Item::new(ItemId::None, app.t(T::RemoteStarting), ItemValue::Busy)));
        app.update(&Input::default(), 0.01);
        assert!(gizlet_launcher::remote::RemoteSettings::load(&prefix).enabled);
        let run = gizlet_launcher::remote::run_dir(&prefix);
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("remote.json"), format!(r#"{{"port":80,"tls_port":443,"pid":{}}}"#, std::process::id())).unwrap();
        app.time += 2.0;
        app.update(&Input::default(), 0.01);
        online(&mut app);
        assert!(app.remote.running());
        // Computers find it themselves; browsers, over plain HTTP, only once Browser Access is on.
        let items = app.settings_items(Category::Ssh);
        let browsers = Item::new(ItemId::RemoteBrowsers, app.t(T::RemoteBrowsers), ItemValue::Toggle(false));
        assert!(items.contains(&browsers) && items.contains(&Item::notice(app.t(T::RemoteBrowsersOff), "")));
        assert!(!items.iter().any(|item| item.id == ItemId::RemoteQr), "no address for browsers yet");
        app.activate(&browsers);
        assert!(gizlet_launcher::remote::RemoteSettings::load(&prefix).browsers);
        let items = app.settings_items(Category::Ssh);
        assert!(items.contains(&Item::info(app.t(T::RemoteAddress), "http://192.168.1.23")));
        assert!(items.contains(&Item::info("", "http://gizlet-a1b2.local")));
        assert!(items.contains(&Item::notice("Only computers and browsers signed in as Mae can open these addresses.", app.t(T::RemoteBrowsersRisk))));
        assert!(!items.contains(&Item::section(app.t(T::RemoteConnected))), "nobody is connected yet");
        let qr = items.iter().find(|item| item.id == ItemId::RemoteQr).unwrap().clone();

        // A shows the address as a QR code over the page; B takes it away.
        app.push(Page::Settings);
        app.activate(&qr);
        assert!(app.remote.qr);
        app.handle_input(&press(Action::B), 0.01);
        assert!(!app.remote.qr);
        assert_eq!(app.page(), Page::Settings, "B closed only the QR code");

        // What the page installs, and who connects, the Launcher says.
        std::fs::write(run.join("remote-notice.json"), r#"{"seq":5,"event":"updated","name":"Overeaten"}"#).unwrap();
        app.time += 2.0;
        app.update(&Input::default(), 0.01);
        assert!(app.toasts.iter().any(|toast| toast.text == "Updated Overeaten"));
        std::fs::write(run.join("remote-notice.json"), r#"{"seq":6,"event":"connected","name":"Mae's MacBook"}"#).unwrap();
        app.time += 2.0;
        app.update(&Input::default(), 0.01);
        assert!(app.toasts.iter().any(|toast| toast.text == "Mae's MacBook connected"));

        // Each client connected is a row; A on one asks, and Disconnect asks the service to end it.
        let now = gizlet_launcher::remote::lan::unix_now();
        let clients = serde_json::json!({ "clients": [
            { "id": "0a1b2c3d4e5f6a7b", "kind": "desktop", "name": "Mae's MacBook", "address": "10.0.8.41", "since": now - 10, "last": now - 10 },
            { "id": "1122334455667788", "kind": "browser", "name": "Safari", "address": "10.0.8.42", "since": now - 400, "last": now - 300 },
        ] });
        std::fs::write(run.join("remote-clients.json"), clients.to_string()).unwrap();
        app.time += 2.0;
        app.update(&Input::default(), 0.01);
        let items = app.settings_items(Category::Ssh);
        assert!(items.contains(&Item::section(app.t(T::RemoteConnected))));
        let mac = Item::new(ItemId::RemoteClient("0a1b2c3d4e5f6a7b".into()), "Mae's MacBook", ItemValue::Info("Computer · just now".into()));
        assert!(items.contains(&mac), "{items:?}");
        assert!(items.contains(&Item::new(ItemId::RemoteClient("1122334455667788".into()), "Safari · 10.0.8.42", ItemValue::Info("Browser · 5 min ago".into()))));
        app.activate(&mac);
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "Disconnect Mae's MacBook? It has to confirm with gizlet.io again to reconnect.");
        assert_eq!(dialog.buttons[0].1, DialogAction::RemoteDisconnect("0a1b2c3d4e5f6a7b".into()));
        app.dialog_input(&Input { pressed: vec![Action::A], ..Input::default() });
        assert!(gizlet_launcher::remote::disconnect_dir(&prefix).join("0a1b2c3d4e5f6a7b").exists(), "the service is asked to end it");
        assert!(!app.settings_items(Category::Ssh).contains(&mac), "gone from the list at once");

        // Without a network, the way to Wi-Fi.
        let mut snapshot = app.snapshot.take().unwrap();
        snapshot.network.clear();
        app.snapshot = Some(snapshot);
        let items = app.settings_items(Category::Ssh);
        assert!(items.contains(&Item::info(app.t(T::BatteryState), app.t(T::RemoteNoNetwork))));
        let wifi = items.iter().find(|item| item.id == ItemId::RemoteWifi).unwrap().clone();
        app.activate(&wifi);
        assert_eq!(app.focused_category(), Category::Wifi);

        // gizlet.io signed the handheld out: the Launcher says so and is signed out too.
        std::fs::write(run.join("remote-notice.json"), r#"{"seq":7,"event":"signed_out","name":""}"#).unwrap();
        app.time += 2.0;
        app.update(&Input::default(), 0.01);
        assert!(app.toasts.iter().any(|toast| toast.text == app.t(T::RemoteSignedOutOnSite)));
        assert!(app.store.account.is_none());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "on Gizlet OS the Launcher looks its site up whenever it is online, over the network")]
    fn network_lists_each_connection_and_moves_the_public_ip_off_system() {
        let prefix = test_prefix("network");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut snapshot = crate::system::probe(std::env::temp_dir());
        snapshot.network = Vec::new();
        app.snapshot = Some(snapshot);
        let items = app.settings_items(Category::Network);
        assert!(items.contains(&Item::notice(app.t(T::NetworkOffline), app.t(T::NetworkOfflineBody))));
        assert!(items.iter().any(|item| item.id == ItemId::SiteRegion));

        let link = |name: &str, kind, address: &str| crate::system::Link {
            name: name.into(), kind, addresses: vec![address.parse().unwrap()], connection: 1,
        };
        app.snapshot.as_mut().unwrap().network = vec![
            link("eth0", LinkKind::Ethernet, "10.0.0.2"),
            link("wlan0", LinkKind::Wifi, "192.168.1.5"),
            link("wwan0", LinkKind::Cellular, "100.64.1.9"),
        ];
        let items = app.settings_items(Category::Network);
        assert!(items.contains(&Item::info(app.t(T::BatteryState), app.t(T::WifiConnected))));
        for (label, address) in [(T::LinkEthernet, "10.0.0.2"), (T::Wifi, "192.168.1.5"), (T::LinkCellular, "100.64.1.9")] {
            assert!(items.contains(&Item::new(ItemId::None, app.t(label), ItemValue::WideInfo(address.into()))));
        }
        assert!(items.iter().any(|item| item.label == app.t(T::PublicIp)));
        assert!(items.iter().any(|item| item.label == app.t(T::IpRegion)));
        let refresh = Item::new(ItemId::RefreshPublicIp, app.t(T::PublicIpRefresh), ItemValue::Button);
        assert!(items.contains(&refresh));
        let (send, work) = mpsc::channel();
        app.source_work = Some(work);
        app.activate(&refresh);
        let busy = Item::new(ItemId::None, app.t(T::PublicIpRefreshing), ItemValue::Busy);
        let items = app.settings_items(Category::Network);
        assert!(items.contains(&busy));
        assert!(!items.contains(&refresh));
        drop(send);
        app.update_source();
        assert!(app.settings_items(Category::Network).contains(&refresh));
        assert_eq!(app.snapshot.as_ref().unwrap().ip().as_deref(), Some("10.0.0.2"));
        for category in [Category::System, Category::Store, Category::Wifi] {
            assert!(!app.settings_items(category).iter().any(|item| item.label == app.t(T::PublicIp)), "{category:?}");
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn time_settings_keep_showing_the_current_zone_while_automatic_detection_runs() {
        use crate::system::{AutoTimeZone, ClockState};

        let prefix = test_prefix("automatic-zone");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut snapshot = crate::system::probe(std::env::temp_dir());
        let current = "Example/Current";
        for (status, label) in [
            (AutoTimeZone::Detecting, Some(T::SourceDetecting)),
            (AutoTimeZone::Unavailable, Some(T::SourceUnavailable)),
            (AutoTimeZone::Failed("apply failed".into()), None),
            (AutoTimeZone::Applied, None),
        ] {
            snapshot.clock = Ok(ClockState { zone: current.into(), automatic: Some(status.clone()), synced: true });
            app.snapshot = Some(snapshot.clone());
            let items = app.settings_items(Category::Time);
            assert!(items.contains(&Item::info(app.t(T::TimeZoneCurrent), current)));
            let lookup = items.iter().find(|item| item.label == app.t(T::TimeZoneLookup));
            assert_eq!(lookup.cloned(), label.map(|label| Item::info(app.t(T::TimeZoneLookup), app.t(label))));
            if let AutoTimeZone::Failed(error) = status {
                assert!(items.contains(&Item::notice(app.t(T::TimeZoneApplyFailed), error)));
            }
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    fn ota_job(state: jobs::State) -> jobs::Job {
        jobs::Job { tag: "v1.2.4".into(), host: "gizlet.cc".into(), state }
    }

    fn downloading_update(app: &mut App, phase: ota::Progress) {
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        app.updates = Some(Updates {
            installed: Some(installed()),
            job: Some(ota_job(jobs::State::Working { phase, cancelling: false })),
            next_job_poll: f64::INFINITY,
            ..Updates::default()
        });
    }

    #[test]
    fn network_site_can_change_without_interrupting_the_ota_download() {
        let prefix = test_prefix("settings-sources");
        let path = prefix.join("device/settings/mirrors.txt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "cn: gizlet.cc, jp: jp.gizlet.io").unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        downloading_update(&mut app, ota::Progress::Runtime(10));
        app.change_site(|preferences| preferences.mirror = Some("jp.gizlet.io".into()));

        assert!(app.settings_items(Category::System).contains(&Item::info(app.t(T::OtaMirror), "gizlet.cc")));
        assert!(app.settings_items(Category::Network).contains(&Item::new(
            ItemId::None, app.t(T::SiteEffective), ItemValue::WideInfo("jp.gizlet.io".into()),
        )));
        assert_eq!(app.site_host(), "jp.gizlet.io");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn system_settings_wait_for_the_mirror_lookup_before_checking_for_updates() {
        let prefix = test_prefix("settings-mirror-lookup");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        app.updates = Some(Updates {
            installed: Some(installed()),
            ..Updates::default()
        });
        let check = Item::new(ItemId::CheckUpdate, app.t(T::OtaCheck), ItemValue::Button);
        let items = app.settings_items(Category::System);
        assert!(items.contains(&check));

        let (send, work) = mpsc::channel();
        app.source_work = Some(work);
        let items = app.settings_items(Category::System);
        assert!(!items.contains(&check));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::PublicIpRefreshing), ItemValue::Busy)));

        drop(send);
        app.update_source();
        let items = app.settings_items(Category::System);
        assert!(items.contains(&check));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn automatic_mirror_change_discards_checks_from_the_previous_host() {
        let prefix = test_prefix("obsolete-ota-check");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        let (send, work) = mpsc::channel();
        app.updates = Some(Updates {
            installed: Some(installed()),
            state: UpdateState::Checking,
            source: Some("gizlet.cc".into()),
            work: Some(work),
            ..Updates::default()
        });

        app.sync_update_site();
        let updates = app.updates.as_ref().unwrap();
        assert!(updates.work.is_none());
        assert!(matches!(updates.state, UpdateState::Idle));
        assert!(send.send(UpdateEvent::Checked(Ok(ota::CheckOutcome::Current))).is_err());
        assert!(app.settings_items(Category::Network).contains(&Item::new(
            ItemId::None, app.t(T::SiteEffective), ItemValue::WideInfo(sites::DEFAULT_HOST.into()),
        )));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn network_pickers_save_a_region_and_site_and_restore_automatic_selection() {
        let prefix = test_prefix("network-site-picker");
        let path = prefix.join("device/settings/mirrors.txt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "cn: gizlet.cc, jp: jp.gizlet.io").unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        let confirm = Input { pressed: vec![Action::A], ..Input::default() };
        app.choose_site_region();
        let dialog = app.dialog.as_mut().unwrap();
        dialog.focus = dialog.buttons.iter().position(|(_, action)| {
            *action == DialogAction::SiteRegion(Some("cn".into()))
        }).unwrap();
        app.dialog_input(&confirm);
        assert_eq!(app.site_host(), "gizlet.cc");
        app.choose_site_mirror();
        let dialog = app.dialog.as_mut().unwrap();
        assert_eq!(dialog.buttons[dialog.focus].1, DialogAction::SiteMirror(None));
        dialog.focus = dialog.buttons.iter().position(|(_, action)| {
            *action == DialogAction::SiteMirror(Some("jp.gizlet.io".into()))
        }).unwrap();
        app.dialog_input(&confirm);
        app.flush_saves();

        let mut app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.site_host(), "jp.gizlet.io");
        assert_eq!(app.site_preferences.region.as_deref(), Some("cn"));
        app.choose_site_mirror();
        let dialog = app.dialog.as_mut().unwrap();
        assert_eq!(dialog.buttons[dialog.focus].0, "jp.gizlet.io");
        dialog.focus = 0;
        app.dialog_input(&confirm);
        assert_eq!(app.site_host(), "gizlet.cc");
        app.choose_site_region();
        app.dialog.as_mut().unwrap().focus = 0;
        app.dialog_input(&confirm);
        app.flush_saves();
        assert_eq!(App::with_prefix(prefix.clone(), None).site_host(), sites::DEFAULT_HOST);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_update_ignores_requirements_removed_from_the_offered_package() {
        use gizlet_launcher::local_assets::{self, AppPlayability, StoreAssetReadiness};
        let prefix = test_prefix("store-update-drops-slot");
        let id = "dev.example.two-files";
        let repo = "github.com/fixture/two-files";
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let rom = serde_json::json!({
            "name": "rom", "title": "ROM", "kind": "file", "mount": "rom/game.gb",
            "download": false, "required": true
        });
        let old = serde_json::json!({
            "schema": 5, "kind": "app", "id": id, "name": "Example", "version": "1.0.0",
            "target": apps::device_target(), "tier": "lite", "entry": "rom/game.gb", "runtime": 1,
            "assets": [rom, {"name": "extra", "title": "Extra", "kind": "dir", "mount": "extra",
                             "download": false, "required": true}]
        });
        std::fs::write(dir.join("manifest.json"), old.to_string()).unwrap();
        let path = prefix.join("game.gb");
        std::fs::write(&path, b"sample").unwrap();
        let bindings = serde_json::from_value(serde_json::json!({
            "apps": { (id): {"rom": {"mode": "manual", "kind": "file", "path": path}} }
        })).unwrap();
        local_assets::save_bindings(&prefix, &bindings).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        assert!(matches!(app.app_playability(id), AppPlayability::Missing { slot_title } if slot_title == "Extra"));
        let detail = serde_json::from_value(serde_json::json!({
            "repo": repo, "id": id, "name": "Example", "version": "2.0.0",
            "packages": [{"file": "example.gzl", "target": apps::device_target(), "tier": "lite", "assets": [rom]}]
        })).unwrap();
        app.push(Page::StoreDetail);
        app.store.detail = Some(storefront::DetailView {
            repo: repo.into(), preview: None, data: storefront::Load::Ready(detail),
            focus: DetailFocus::Actions(0), viewer: None, qr: None,
            about_step: 0, about_steps: Default::default(), channel: None,
        });
        app.sync_store_asset_probe();
        wait_for(&mut app, |a| !a.store_asset_probe_checking());
        assert!(matches!(app.store_detail_asset_probe(), Some(StoreDetailAssetProbe::Ready(StoreAssetReadiness::Ready { .. }))));
        assert!(matches!(app.app_playability(id), AppPlayability::Missing { .. }));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_checks_required_files_for_an_installed_service() {
        use gizlet_launcher::local_assets::StoreAssetReadiness;

        let prefix = test_prefix("store-service-assets");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut service = simulated_services().remove(0);
        let pkg = &mut service.package;
        let slot = serde_json::json!({
            "name": "data", "title": "Local data", "mount": "data", "kind": "dir",
            "required": true, "download": false
        });
        pkg.manifest = apps::Manifest::parse(&serde_json::json!({
            "schema": 5, "id": "dev.example.local-service", "name": "Library", "kind": "service",
            "version": "1.0.0", "target": apps::device_target(), "tier": "lite", "runtime": 1,
            "entry": "bin/service", "settings": "bin/settings", "assets": [slot]
        }).to_string()).unwrap();
        let repo = "github.com/fixture/local-service";
        let detail = serde_json::from_value(serde_json::json!({
            "repo": repo, "id": pkg.id(), "name": "Library", "kind": "service", "version": "1.0.0",
            "packages": [{"file": "library.gzl", "target": apps::device_target(), "tier": "lite", "assets": [slot]}]
        })).unwrap();
        app.services.list = Some(Ok(vec![service]));
        app.push(Page::StoreDetail);
        app.store.detail = Some(storefront::DetailView {
            repo: repo.into(), preview: None, data: storefront::Load::Ready(detail),
            focus: DetailFocus::Actions(0), viewer: None, qr: None,
            about_step: 0, about_steps: Default::default(), channel: None,
        });
        app.sync_store_asset_probe();
        wait_for(&mut app, |a| !a.store_asset_probe_checking());
        assert_eq!(
            app.store_detail_asset_probe(),
            Some(StoreDetailAssetProbe::Ready(&StoreAssetReadiness::Missing {
                slot_title: "Local data".into(), manual_only: true,
            }))
        );
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn changing_sites_reloads_a_store_detail_beneath_settings() {
        let prefix = test_prefix("suspended-store-site");
        let path = prefix.join("device/settings/mirrors.txt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "cn: localhost.invalid").unwrap();
        sites::Preferences { mirror: Some("localhost.invalid".into()), ..Default::default() }
            .save(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.push(Page::Store);
        app.push(Page::StoreDetail);
        app.store.open("github.com/fixture/service", None);
        app.push(Page::Settings);

        app.refresh_store_site();
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.store.detail.as_ref().map(|detail| detail.repo.as_str()), Some("github.com/fixture/service"));
        assert!(matches!(app.store.detail.as_ref().unwrap().data, storefront::Load::Loading));
        let back = Input { pressed: vec![Action::B], ..Input::default() };
        app.settings_input(&back);
        assert_eq!(app.page(), Page::StoreDetail);
        app.store_detail_input(&back);
        assert_eq!(app.page(), Page::Store);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ota_settings_show_background_download_and_cancellation() {
        let prefix = test_prefix("ota-cancel");
        let mut app = App::with_prefix(prefix.clone(), None);
        downloading_update(&mut app, ota::Progress::Launcher(30));
        let cancel_button = Item::new(ItemId::CancelUpdate, app.t(T::OtaCancel), ItemValue::Button);
        assert!(app.settings_items(Category::System).contains(&cancel_button));

        app.updates.as_mut().unwrap().apply_job(Some(ota_job(jobs::State::Working {
            phase: ota::Progress::Launcher(30), cancelling: true,
        })));
        let items = app.settings_items(Category::System);
        assert!(!items.contains(&cancel_button));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::OtaCancelling), ItemValue::Busy)));
        assert!(app.updates.as_ref().unwrap().has_spinner());

        assert!(app.updates.as_mut().unwrap().apply_job(Some(ota_job(jobs::State::Cancelled))));
        assert!(!app.installing_update());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn the_system_channel_shows_only_on_a_card_whose_boot_follows_it() {
        let prefix = test_prefix("ota-channel");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        let row = |app: &App| app.settings_items(Category::System).into_iter().find(|item| item.label == app.t(T::SystemChannel));
        // A card without /usr/lib/gizlet/features/system-channel: no channel to choose.
        app.updates = Some(Updates { installed: Some(installed()), next_job_poll: f64::INFINITY, ..Updates::default() });
        assert_eq!(row(&app), None);
        app.updates.as_mut().unwrap().channel = Some(ota::Channel::Dev);
        assert_eq!(row(&app), Some(Item::new(ItemId::SystemChannel, app.t(T::SystemChannel), ItemValue::Choice(app.t(T::ChannelDev).into()))));
        // Back on stable while a development Launcher runs: the next boot goes back.
        let updates = app.updates.as_mut().unwrap();
        updates.channel = Some(ota::Channel::Stable);
        updates.installed.as_mut().unwrap().launcher = "1.2.4-dev.7".into();
        let items = app.settings_items(Category::System);
        assert!(items.contains(&Item::notice(app.t(T::SystemChannelRestart), "")));
        assert!(items.iter().any(|item| item.id == ItemId::RestartUpdate));
        assert!(!items.iter().any(|item| item.id == ItemId::CheckUpdate));
        assert!(items.contains(&Item::info(app.t(T::OtaLauncher), "v1.2.4-dev.7")), "the full development version");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn power_dialog_lists_only_system_power_actions() {
        let prefix = test_prefix("power-no-quit");
        let mut app = App::with_prefix(prefix.clone(), None);

        // Without system power actions yet, no empty dialog opens.
        app.power_dialog();
        assert!(app.dialog.is_none());

        let mut snapshot = crate::system::probe(prefix.clone());
        snapshot.power = vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff];
        app.snapshot = Some(snapshot);
        app.power_dialog();
        let dialog = app.dialog.as_ref().expect("the power dialog opens with system power actions");
        let actions: Vec<_> = dialog.buttons.iter().map(|button| button.1.clone()).collect();
        assert_eq!(
            actions,
            [
                DialogAction::Power(PowerAction::Sleep),
                DialogAction::Power(PowerAction::Reboot),
                DialogAction::Power(PowerAction::PowerOff),
            ]
        );
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ota_verification_cannot_be_cancelled() {
        let prefix = test_prefix("ota-verify");
        let mut app = App::with_prefix(prefix.clone(), None);
        downloading_update(&mut app, ota::Progress::Verify);
        assert!(!app.settings_items(Category::System).iter().any(|item| item.id == ItemId::CancelUpdate));
        assert!(!app.updates.as_mut().unwrap().cancel());
        app.power_dialog();
        assert!(app.dialog.is_none());
        assert_eq!(app.toasts.last().map(|toast| toast.text.as_str()), Some(app.t(T::OtaWait)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ota_download_allows_leaving_and_staging_offers_a_manual_restart() {
        let prefix = test_prefix("ota-background");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        downloading_update(&mut app, ota::Progress::Runtime(40));
        app.snapshot.as_mut().unwrap().power = vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff];
        assert!(app.can_leave());
        assert!(!app.settings_items(Category::System).iter().any(|item| item.id == ItemId::RestartUpdate));
        app.power_dialog();
        let actions: Vec<_> = app.dialog.as_ref().unwrap().buttons.iter().map(|button| button.1.clone()).collect();
        assert_eq!(actions, [DialogAction::Power(PowerAction::Reboot), DialogAction::Power(PowerAction::PowerOff)]);
        app.dialog = None;
        let (send, work) = mpsc::channel();
        app.updates.as_mut().unwrap().job_work = Some(work);
        send.send(Ok(Some(ota_job(jobs::State::Staged)))).unwrap();
        assert!(app.update(&Input::default(), 0.01));
        let items = app.settings_items(Category::System);
        let restart = Item::new(ItemId::RestartUpdate, app.t(T::OtaRestart), ItemValue::Button);
        assert!(items.contains(&restart));
        assert!(requests.try_recv().is_err(), "staging must not restart the device");
        app.activate(&restart);
        assert!(requests.try_recv().is_err(), "the confirmation must not restart the device");
        app.dialog.as_mut().unwrap().focus = 1;
        assert!(app.update(&Input { pressed: vec![Action::A], ..Input::default() }, 0.01));
        assert!(matches!(requests.try_recv(), Ok(Request::Power(PowerAction::Reboot))));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[cfg(unix)]
    #[test]
    fn ota_adopts_pending_update_staged_by_inbox_and_shows_busy_while_applying() {
        use std::os::unix::fs::symlink;

        let prefix = test_prefix("ota-inbox-pending");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        app.updates = Some(Updates {
            installed: Some(ota::Installed {
                launcher: "0.26.0".into(),
                runtime: None,
                runtime_tag: Some("r1-3b4b1f38".into()),
                pending: None,
                failed: None,
            }),
            channel: Some(ota::Channel::Dev),
            state: UpdateState::Available(ota::Offer::for_test("v0.26.0", true, false, 108_654_592, 23_429_439)),
            next_job_poll: f64::INFINITY,
            ..Updates::default()
        });

        // Runtime-only offer on the same Launcher tag uses the runtime-specific title.
        let items = app.settings_items(Category::System);
        let expected_title = T::OtaRuntimeAvailable.fmt(app.lang(), &["v0.26.0"]);
        assert!(items.iter().any(|item| item.label == expected_title));
        assert!(!items.iter().any(|item| item.label == T::OtaAvailable.fmt(app.lang(), &["v0.26.0"])));

        // While gizlet-inbox.service is actively staging system-v0.26.0, System updates shows busy
        // and disables download/check/channel controls.
        let plan = inbox::Plan {
            id: "p-sys".into(),
            from: "Gizlet".into(),
            created: None,
            changes: vec![inbox::Change::System { tag: "v0.26.0".into(), dir: "system-v0.26.0".into() }],
        };
        app.apply_inbox_poll(InboxPoll {
            state: inbox::State {
                pending: inbox::Pending::Plan(plan),
                results: None,
                applying: true,
                this_boot: true,
                names: std::collections::BTreeMap::new(),
                live: None,
            },
            seen: None,
        });
        let items = app.settings_items(Category::System);
        assert!(items.contains(&Item::new(ItemId::None, T::OtaStagingCard.fmt(app.lang(), &["v0.26.0"]), ItemValue::Busy)));
        assert!(!items.iter().any(|item| matches!(item.id, ItemId::InstallUpdate | ItemId::CheckUpdate | ItemId::SystemChannel)));

        // Once inbox finishes and writes device/ota/pending, adopting the poll switches straight to Restart.
        let ota_dir = prefix.join("device/ota");
        std::fs::create_dir_all(&ota_dir).unwrap();
        symlink("v0.26.0.a1B2c3", ota_dir.join("pending")).unwrap();
        app.apply_inbox_poll(InboxPoll {
            state: inbox::State {
                pending: inbox::Pending::Nothing,
                results: None,
                applying: false,
                this_boot: true,
                names: std::collections::BTreeMap::new(),
                live: None,
            },
            seen: None,
        });
        let items = app.settings_items(Category::System);
        assert!(items.contains(&Item::notice(T::OtaStaged.fmt(app.lang(), &["v0.26.0"]), "")));
        assert!(items.contains(&Item::new(ItemId::RestartUpdate, app.t(T::OtaRestart), ItemValue::Button)));
        assert!(!items.iter().any(|item| matches!(item.id, ItemId::InstallUpdate | ItemId::CheckUpdate)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[cfg(unix)]
    #[test]
    fn ota_refreshes_externally_staged_pending_on_enter_action_or_start_failure() {
        use std::os::unix::fs::symlink;

        let prefix = test_prefix("ota-external-pending");
        let ota_dir = prefix.join("device/ota");
        std::fs::create_dir_all(&ota_dir).unwrap();
        symlink("v0.26.0.a1B2c3", ota_dir.join("pending")).unwrap();

        // 1. Entering Settings → System adopts pending without needing an inbox event.
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        app.updates = Some(Updates {
            installed: Some(installed()),
            state: UpdateState::Available(ota::Offer::for_test("v0.26.0", true, true, 108_654_592, 23_429_439)),
            next_job_poll: f64::INFINITY,
            ..Updates::default()
        });
        assert!(app.settings_items(Category::System).iter().any(|item| item.label == T::OtaAvailable.fmt(app.lang(), &["v0.26.0"])));
        app.push(Page::Settings);
        app.focus.category = Category::ALL.iter().position(|&c| c == Category::System).unwrap();
        app.update(&Input::default(), 0.01);
        let items = app.settings_items(Category::System);
        assert!(items.contains(&Item::notice(T::OtaStaged.fmt(app.lang(), &["v0.26.0"]), "")));
        assert!(items.contains(&Item::new(ItemId::RestartUpdate, app.t(T::OtaRestart), ItemValue::Button)));

        // 2. Activating InstallUpdate or receiving a start failure ("Restart to finish the pending update")
        // switches to Restart instead of showing OtaInstallFailed.
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        let (tx, rx) = mpsc::channel();
        app.updates = Some(Updates {
            installed: Some(installed()),
            state: UpdateState::Available(ota::Offer::for_test("v0.26.0", true, false, 108_654_592, 23_429_439)),
            action_busy: Some(UpdateAction::Starting),
            action_work: Some(rx),
            next_job_poll: f64::INFINITY,
            ..Updates::default()
        });
        tx.send(UpdateActionDone::Started(Err("Restart to finish the pending update".into()))).unwrap();
        app.update(&Input::default(), 0.01);
        let items = app.settings_items(Category::System);
        assert!(!items.iter().any(|item| item.label == app.t(T::OtaInstallFailed)));
        assert!(items.contains(&Item::notice(T::OtaStaged.fmt(app.lang(), &["v0.26.0"]), "")));
        assert!(items.contains(&Item::new(ItemId::RestartUpdate, app.t(T::OtaRestart), ItemValue::Button)));

        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(std::env::temp_dir()));
        app.updates = Some(Updates {
            installed: Some(installed()),
            state: UpdateState::Available(ota::Offer::for_test("v0.26.0", true, false, 108_654_592, 23_429_439)),
            next_job_poll: f64::INFINITY,
            ..Updates::default()
        });
        app.activate(&Item::new(ItemId::InstallUpdate, app.t(T::OtaDownload), ItemValue::Button));
        assert!(app.dialog.is_none(), "must not prompt to download when pending already exists on disk");
        assert!(app.settings_items(Category::System).contains(&Item::new(ItemId::RestartUpdate, app.t(T::OtaRestart), ItemValue::Button)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn reboot_and_power_off_flush_bg_writer_before_sending_power_request() {
        let prefix = test_prefix("power-flush-bg-writer");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;

        // Queue a slow BgWriter job followed by a real settings toggle, then immediately reboot.
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate_worker = Arc::clone(&gate);
        app.bg_writer.run_job(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            gate_worker.store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        });
        app.activate(&Item::new(ItemId::Theme, "", ItemValue::Choice(String::new())));
        app.dialog_action(DialogAction::Power(PowerAction::Reboot));

        assert!(gate.load(std::sync::atomic::Ordering::Acquire), "BgWriter must be flushed before reboot");
        assert_eq!(Settings::load(&app.settings_path).theme, Theme::Dark);
        assert!(matches!(requests.try_recv(), Ok(Request::Power(PowerAction::Reboot))));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn dropping_app_flushes_pending_bg_writer_and_fast_worker_writes() {
        let prefix = test_prefix("drop-flush-bg-writer");
        let settings_path;
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let mut app = App::with_prefix(prefix.clone(), None);
            settings_path = app.settings_path.clone();
            let persister = gizlet_launcher::device_levels::LevelPersister::with_stamps(
                prefix.clone(),
                Arc::clone(&app.bg_writer),
                prefix.join("b.restored"),
                prefix.join("v.restored"),
            );
            app.system = System::start_fake_with_persister(
                prefix.clone(),
                Arc::clone(&app.bg_writer),
                persister,
            );
            let gate_worker = Arc::clone(&gate);
            app.bg_writer.run_job(move || {
                std::thread::sleep(std::time::Duration::from_millis(60));
                gate_worker.store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            });
            app.activate(&Item::new(ItemId::Theme, "", ItemValue::Choice(String::new())));
            app.system.send(Request::SetBrightness(0.45));
            app.system.send(Request::SetVolume(0.55));
            // Drop `app` immediately (normal Launcher exit / app handoff).
        }

        assert!(gate.load(std::sync::atomic::Ordering::Acquire), "Drop for App must flush BgWriter");
        assert_eq!(Settings::load(&settings_path).theme, Theme::Dark);
        assert_eq!(gizlet_launcher::device_levels::load_brightness(&prefix), Some(45));
        assert_eq!(
            gizlet_launcher::device_levels::AudioVolumeStore::load(&prefix).onboard,
            Some(gizlet_launcher::device_levels::SavedVolume::new(55, false))
        );
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn power_off_after_ota_cancellation_does_not_interrupt_the_store() {
        let prefix = test_prefix("ota-power-off");
        let mut app = App::with_prefix(prefix.clone(), None);
        downloading_update(&mut app, ota::Progress::Runtime(40));
        app.snapshot.as_mut().unwrap().power = vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff];
        app.power_dialog();
        let title = app.t(T::OtaPowerCancels);
        let dialog = app.dialog.as_ref().expect("the power dialog opens during a download");
        assert_eq!(dialog.title, title);
        let actions: Vec<_> = dialog.buttons.iter().map(|button| button.1.clone()).collect();
        assert_eq!(actions, [DialogAction::Power(PowerAction::Reboot), DialogAction::Power(PowerAction::PowerOff)]);

        app.dialog = None;
        app.power_after_update = Some(PowerAction::PowerOff);
        app.updates.as_mut().unwrap().apply_job(Some(ota_job(jobs::State::Working {
            phase: ota::Progress::Runtime(40), cancelling: true,
        })));
        assert_eq!(app.power_after_update, Some(PowerAction::PowerOff));
        assert!(app.update(&Input::default(), 0.01));
        assert_eq!(app.power_after_update, Some(PowerAction::PowerOff), "waits for the download to stop");

        // The Store started work while the download stopped: it is not interrupted.
        let store_dir = Library::new(prefix.clone()).device_dir().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let lock = std::fs::File::create(store_dir.join(".lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(app.store.remove("", "dev.example.missing", "Missing").unwrap(), 1);
        assert!(app.store.busy());
        app.updates.as_mut().unwrap().apply_job(Some(ota_job(jobs::State::Cancelled)));
        assert!(app.update(&Input::default(), 0.01));
        assert!(!app.installing_update());
        assert_eq!(app.power_after_update, None);
        assert_eq!(app.toasts.last().map(|toast| toast.text.as_str()), Some(app.t(T::StoreWait)));
        drop(lock);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.store.busy() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.store.poll();
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    fn press(action: Action) -> Input {
        Input { pressed: vec![action], ..Input::default() }
    }

    /// Types `text` into the open keyboard and submits it.
    fn submit(app: &mut App, text: &str) {
        app.keyboard.as_mut().expect("a keyboard is open").text = text.into();
        app.update(&Input { text: vec![TextInput::Submit], ..Input::default() }, 0.01);
    }

    fn install_app(prefix: &std::path::Path, id: &str) {
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema": 1, "id": id, "name": id, "version": "1.0.0",
            "target": apps::device_target(), "tier": "lite", "entry": "bin/app",
        });
        std::fs::write(dir.join(apps::MANIFEST), manifest.to_string()).unwrap();
    }

    #[test]
    fn home_dock_opens_unified_library_and_services_and_maps_legacy_pages() {
        let prefix = test_prefix("home-categories");
        let library = "dev.example.library";
        let puzzle = "dev.example.puzzle";
        let legacy = "dev.example.legacy";
        for id in [library, puzzle, legacy] {
            install_app(&prefix, id);
        }
        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps.iter_mut().find(|app| app.id() == puzzle).unwrap().manifest.category = Some("game".into());
        app.store.origins.insert(library.into(), serde_json::from_value(serde_json::json!({
            "repo": "github.com/idy/my-pocket-library", "category": "learning",
            "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
        })).unwrap());
        assert_eq!(HomeButton::ALL, [HomeButton::Library, HomeButton::Services, HomeButton::Store, HomeButton::Settings, HomeButton::Power]);
        assert_eq!(serde_json::from_str::<Page>("\"Games\"").unwrap(), Page::Library);
        assert_eq!(serde_json::from_str::<Page>("\"Apps\"").unwrap(), Page::Library);
        assert_eq!(serde_json::from_str::<Page>("\"Learning\"").unwrap(), Page::Library);
        assert_eq!(serde_json::from_str::<Page>("\"FavoriteOrder\"").unwrap(), Page::Home);
        let mut old = serde_json::to_value(app.return_page()).unwrap();
        old.as_object_mut().unwrap().remove("home_shortcut");
        old["home_button"] = 2.into();
        old["pages"] = serde_json::json!(["Home", "Learning"]);
        assert!(app.restore_page(serde_json::from_value(old).unwrap()));
        assert_eq!(app.page(), Page::Library);
        assert_eq!(HomeButton::ALL[app.home_button], HomeButton::Library);
        app.grid_input(&press(Action::B));
        app.home_row = HomeRow::Buttons;
        for (index, (page, expected_count)) in [(Page::Library, 3usize), (Page::Services, 0usize)].into_iter().enumerate() {
            app.home_button = index;
            app.home_input(&press(Action::A));
            assert_eq!(app.page(), page);
            assert_eq!(app.grid_packages().count(), expected_count);
            app.grid_input(&press(Action::B));
        }
        // Legacy "learning" category automatically exposes the canonical "learning" tag in Library.
        assert_eq!(app.available_tags_on(Page::Library), vec![("learning", 1)]);
        let _ = std::fs::remove_dir_all(prefix);
    }

    /// The value of the details row labeled `label`.
    fn info(app: &App, items: &[Item], label: T) -> Option<String> {
        items.iter().find(|item| item.label == app.t(label)).and_then(|item| match &item.value {
            ItemValue::Info(value) => Some(value.clone()),
            _ => None,
        })
    }

    /// Runs frames until `done`, for up to three seconds.
    fn wait_for(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !done(app) {
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.update(&Input::default(), 0.01);
        }
    }

    #[test]
    fn y_switches_the_update_channel_of_a_gizlet_from_the_store() {
        use gizlet_launcher::store::Channel;
        let prefix = test_prefix("app-channel");
        let stored = "dev.example.stored";
        install_app(&prefix, stored);
        std::fs::create_dir_all(prefix.join("device/store")).unwrap();
        std::fs::write(prefix.join("device/store/origins.json"), serde_json::json!({ stored: {
            "repo": "github.com/example/stored", "category": "game", "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
        } }).to_string()).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.open_library();
        app.refocus_grid(Some(stored));
        app.grid_input(&press(Action::Y));
        let radios = |app: &App| -> Vec<(Channel, bool)> {
            app.app_items().iter().filter_map(|item| match (&item.id, &item.value) {
                (ItemId::PackageChannel(_, channel), ItemValue::Radio(on)) => Some((*channel, *on)),
                _ => None,
            }).collect()
        };
        // A file from before channels follows stable, with no DEV badge.
        assert_eq!(radios(&app), [(Channel::Stable, true), (Channel::Dev, false)]);
        assert!(!app.follows_dev(stored));
        app.focus.item = app.app_items().iter().position(|item| item.id == ItemId::PackageChannel(stored.into(), Channel::Dev)).unwrap();
        app.handle_input(&press(Action::A), 0.01);
        wait_for(&mut app, |app| app.follows_dev(stored) && !app.store.busy());
        assert_eq!(radios(&app), [(Channel::Stable, false), (Channel::Dev, true)]);
        let origins: serde_json::Value = serde_json::from_slice(&std::fs::read(prefix.join("device/store/origins.json")).unwrap()).unwrap();
        assert_eq!(origins[stored]["channel"], "dev", "for every profile, beside where it came from");
        assert_eq!(origins[stored]["version"], "1.0.0", "what is installed stays until an update replaces it");
        assert!(app.toasts.iter().any(|toast| toast.text == T::ChannelNowDev.fmt(app.lang(), &[stored])));
        // A gizlet installed from a file has no channel.
        let sideloaded = "dev.example.sideloaded";
        install_app(&prefix, sideloaded);
        app.handle_input(&press(Action::B), 0.01);
        let mut app = App::with_prefix(prefix.clone(), None);
        app.open_library();
        app.refocus_grid(Some(sideloaded));
        app.grid_input(&press(Action::Y));
        assert_eq!(app.selected_app().unwrap().id(), sideloaded);
        assert!(radios(&app).is_empty());
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn y_shows_an_installed_apps_details_and_uninstalls_it() {
        let prefix = test_prefix("app-details");
        let (stored, sideloaded) = ("dev.example.stored", "dev.example.sideloaded");
        install_app(&prefix, stored);
        install_app(&prefix, sideloaded);
        std::fs::write(prefix.join("device/packages/apps").join(stored).join("data.bin"), [0; 3000]).unwrap();
        // Where it came from is on the card: the Store reads it again after checking for updates.
        std::fs::create_dir_all(prefix.join("device/store")).unwrap();
        std::fs::write(prefix.join("device/store/origins.json"), serde_json::json!({ stored: {
            "repo": "github.com/example/stored", "category": "game", "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
        } }).to_string()).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);

        // A game from the Store: Y shows where it came from and links its Store page.
        app.open_library();
        app.refocus_grid(Some(stored));
        app.grid_input(&press(Action::Y));
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.selected_app().unwrap().id(), stored);
        let items = app.app_items();
        let actions: Vec<_> = items.iter().map(|item| item.id.clone()).filter(|id| *id != ItemId::None).collect();
        assert_eq!(actions, [
            ItemId::PackageOpen(stored.into()),
            ItemId::PackageChannel(stored.into(), gizlet_launcher::store::Channel::Stable),
            ItemId::PackageChannel(stored.into(), gizlet_launcher::store::Channel::Dev),
            ItemId::PackageStorePage("github.com/example/stored".into()),
            ItemId::PackageUninstall(stored.into()),
        ]);
        assert_eq!(items[app.focus.item].id, ItemId::PackageOpen(stored.into()), "focus starts on Open");
        assert_eq!(info(&app, &items, T::PackageKind).as_deref(), Some(app.t(T::StoreGame)));
        assert_eq!(info(&app, &items, T::PackageSource).as_deref(), Some("example/stored"));
        assert_eq!(info(&app, &items, T::PackageId).as_deref(), Some(stored));
        wait_for(&mut app, |app| app.package_size.as_ref().is_some_and(|(_, size)| size.is_some()));
        let size = apps::disk_size(&app.selected_app().unwrap().dir);
        assert!(size >= 3000);
        assert_eq!(info(&app, &app.app_items(), T::StoreSize), Some(human_size(size)), "measured off the UI thread");
        for _ in 0..12 {
            app.handle_input(&press(Action::Down), 0.01);
        }
        assert_eq!(app.app_items()[app.focus.item].label, app.t(T::PackageId), "Down reaches the information at the end");
        for _ in 0..12 {
            app.handle_input(&press(Action::Up), 0.01);
        }
        assert_eq!(app.focus.item, 0, "Up past Open leaves the page at its top, above any description");
        app.handle_input(&press(Action::Down), 0.01);
        assert_eq!(app.app_items()[app.focus.item].id, ItemId::PackageOpen(stored.into()));
        app.handle_input(&press(Action::B), 0.01);
        assert_eq!(app.page(), Page::Library);
        assert_eq!(app.grid_package().unwrap().id(), stored);
        assert!(app.package_size.is_none(), "measured again next time");

        // An app installed from a file has no Store page, and uninstalls from its details.
        app.refocus_grid(Some(sideloaded));
        app.grid_input(&press(Action::Y));
        assert_eq!(app.selected_app().unwrap().id(), sideloaded);
        let items = app.app_items();
        assert!(!items.iter().any(|item| matches!(item.id, ItemId::PackageStorePage(_))));
        assert_eq!(info(&app, &items, T::PackageSource).as_deref(), Some(app.t(T::PackageFromFile)));
        assert_eq!(info(&app, &items, T::PackageKind).as_deref(), Some(app.t(T::StoreApp)));
        app.focus.item = items.iter().position(|item| item.id == ItemId::PackageUninstall(sideloaded.into())).unwrap();
        app.handle_input(&press(Action::A), 0.01);
        let dialog = app.dialog.as_ref().expect("uninstalling asks first");
        assert_eq!(dialog.title, T::StoreUninstallConfirm.fmt(app.lang(), &[sideloaded]));
        let remove = DialogAction::StoreRemove { repo: String::new(), id: sideloaded.into(), name: sideloaded.into() };
        assert_eq!(dialog.buttons.iter().map(|button| button.1.clone()).collect::<Vec<_>>(), [remove, DialogAction::Close]);
        assert_eq!(dialog.focus, 1, "Cancel is focused");

        // Held by another Store command, the removal waits, and the page says so instead of offering anything.
        let store_dir = Library::new(prefix.clone()).device_dir().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let lock = std::fs::File::create(store_dir.join(".lock")).unwrap();
        lock.lock().unwrap();
        app.handle_input(&press(Action::Left), 0.01);
        app.handle_input(&press(Action::A), 0.01);
        assert!(app.dialog.is_none());
        let items = app.app_items();
        assert!(items.iter().all(|item| item.id == ItemId::None), "{items:?}");
        assert!(items.iter().any(|item| item.value == ItemValue::Busy));
        drop(lock);
        wait_for(&mut app, |app| !app.store.busy());
        app.apps_stamp = None;
        app.refresh_apps();
        app.update(&Input::default(), 0.01);
        assert_eq!(app.page(), Page::Library, "the details close once it is gone");
        assert!(!prefix.join("device/packages/apps").join(sideloaded).exists());
        assert!(app.toasts.iter().any(|toast| toast.text == T::StoreRemoved.fmt(app.lang(), &[sideloaded])));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn details_cut_a_description_longer_than_the_stores_limit() {
        let fits = "吃".repeat(DESCRIPTION_CHARS);
        assert_eq!(short_description(&fits), fits);
        let cut = short_description(&format!("{fits}更多"));
        assert_eq!(cut.chars().count(), DESCRIPTION_CHARS);
        assert!(cut.ends_with("吃…"));
        assert_eq!(short_description("Short."), "Short.");
        assert_eq!(short_description("One\n\ntwo\n  three\n"), "One two three", "one paragraph");
    }

    #[test]
    fn start_confirms_the_selected_service_control() {
        let prefix = test_prefix("service-detail-start");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.pages = vec![Page::Home, Page::Services];
        app.services.work = None;
        app.services.simulated = true;
        app.services.list = Some(Ok(simulated_services()));
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.page(), Page::ServiceDetails);
        let service = app.selected_service().unwrap();
        let boot = ItemId::ServiceBoot(service.id().into());
        let expected = !service.boot;
        app.focus.item = app.service_items().iter().position(|item| item.id == boot).unwrap();
        app.handle_input(&press(Action::Start), 0.01);
        assert_eq!(app.services.switching, Some((boot, expected)));
        assert_eq!(app.page(), Page::ServiceDetails);
        assert!(!app.is_launching());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn y_on_a_home_app_or_a_service_opens_its_details() {
        let prefix = test_prefix("home-app-details");
        let id = "dev.example.favorite";
        install_app(&prefix, id);
        let mut app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.home_row, HomeRow::Tiles);
        app.home_input(&press(Action::Y));
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.selected_app().unwrap().id(), id);

        // After an app opened from here quits, its details come back, unless it is gone by then.
        let saved = serde_json::to_vec(&app.return_page()).unwrap();
        let mut restored = App::with_prefix(prefix.clone(), None);
        assert!(restored.restore_page(serde_json::from_slice(&saved).unwrap()));
        assert_eq!(restored.page(), Page::AppDetails);
        assert_eq!(restored.selected_app().unwrap().id(), id);
        let mut old = serde_json::to_value(app.return_page()).unwrap();
        old.as_object_mut().unwrap().remove("app_id");
        old["pages"] = serde_json::json!(["Home"]);
        assert!(App::with_prefix(prefix.clone(), None).restore_page(serde_json::from_value(old).unwrap()), "an earlier launcher's page");
        std::fs::remove_dir_all(prefix.join("device/packages/apps").join(id)).unwrap();
        let mut restored = App::with_prefix(prefix.clone(), None);
        assert!(restored.restore_page(serde_json::from_slice(&saved).unwrap()));
        assert_eq!(restored.page(), Page::Home);

        app.handle_input(&press(Action::B), 0.01);
        assert_eq!(app.page(), Page::Home);

        // A service's details are its controls, which now also uninstall it.
        app.services.work = None;
        app.services.asked = app.time;
        app.services.list = Some(Ok(simulated_services()));
        app.push(Page::Services);
        app.grid_tile = 0;
        app.grid_input(&press(Action::Y));
        assert_eq!(app.page(), Page::ServiceDetails);
        let items = app.service_items();
        assert!(!items.iter().any(|item| matches!(item.id, ItemId::PackageStorePage(_))), "not from the Store");
        assert_eq!(info(&app, &items, T::PackageKind).as_deref(), Some(app.t(T::StoreService)));
        app.focus.item = items.iter().position(|item| item.id == ItemId::PackageUninstall("io.gizlet.tailscale".into())).unwrap();
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.dialog.as_ref().unwrap().title, T::StoreUninstallServiceConfirm.fmt(app.lang(), &["Tailscale"]));
        app.dialog = None;

        // From the Store, its page links back instead; Manage there opens the details again, and going back keeps both.
        let tailscale = "io.gizlet.tailscale";
        app.store.origins.insert(tailscale.into(), serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/tailscale", "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
        })).unwrap());
        assert!(app.service_items().contains(&Item::new(ItemId::PackageStorePage("github.com/gizlet/tailscale".into()), app.t(T::StorePage), ItemValue::Button)));
        app.push(Page::StoreDetail);
        app.open_service(tailscale.into());
        assert!(!app.service_items().iter().any(|item| matches!(item.id, ItemId::PackageStorePage(_))));
        app.handle_input(&press(Action::B), 0.01);
        assert_eq!(app.page(), Page::StoreDetail);
        app.pages.pop();
        assert_eq!(app.selected_service().map(Service::id), Some(tailscale));
        app.update(&Input::default(), 0.01);
        assert_eq!(app.page(), Page::ServiceDetails, "still installed, so still open");
        let _ = std::fs::remove_dir_all(prefix);
    }

    /// A device with the parent PIN 2468 and a child profile, Kid, that may
    /// open dev.example.game but not dev.example.other. Returns the prefix
    /// and the IDs of the first profile and of Kid.
    fn kids_device(name: &str) -> (PathBuf, String, String) {
        let prefix = test_prefix(name);
        let profiles = Profiles::new(prefix.clone());
        let parent = profiles.current().unwrap().id;
        let kid = profiles.create("Kid").unwrap().id;
        install_app(&prefix, "dev.example.game");
        install_app(&prefix, "dev.example.other");
        let mut parental = Parental::default();
        parental.set_pin("2468").unwrap();
        parental.set_child(&kid, true);
        parental.set_allowed(&kid, "dev.example.game", true);
        parental.save(&Parental::path_in(&prefix)).unwrap();
        (prefix, parent, kid)
    }

    #[cfg(not(feature = "gizlet-os"))]
    #[test]
    fn a_child_profile_stays_in_kids_mode_across_restarts() {
        let (prefix, _, kid) = kids_device("kids-restart");
        profiles::prepare_switch(&Library::new(prefix.clone()), &Profiles::new(prefix.clone()), &kid, None).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        assert!(app.kids);
        assert_eq!(app.page(), Page::Kids);
        assert_eq!(app.categories(), [Category::Profiles]);
        assert_eq!(app.kids_apps().iter().map(|a| a.id()).collect::<Vec<_>>(), ["dev.example.game"]);
        for action in [Action::B, Action::Start, Action::Select, Action::X, Action::Y, Action::L, Action::R, Action::L2, Action::R2] {
            app.update(&press(action), 0.01);
            assert_eq!((app.page(), app.depth()), (Page::Kids, 1), "{action:?} leaves no way out");
            assert!(app.dialog.is_none() && app.keyboard.is_none());
        }
        app.power_dialog();
        let buttons = app.dialog.take().map(|dialog| dialog.buttons).unwrap_or_default();
        assert!(buttons.iter().all(|(_, action)| matches!(action, DialogAction::Power(_))), "kids mode power dialog only offers system power actions");

        app.launch("dev.example.other");
        let refused = T::KidsNotAllowed.fmt(app.lang(), &["dev.example.other"]);
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(refused.as_str()));

        // After an app exits or fails, or the device sleeps or restarts, the launcher starts again here.
        let again = App::with_prefix(prefix.clone(), None);
        assert_eq!(again.page(), Page::Kids);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[cfg(not(feature = "gizlet-os"))]
    #[test]
    fn leaving_kids_mode_needs_the_parent_pin() {
        let (prefix, parent, kid) = kids_device("kids-leave");
        let profiles = Profiles::new(prefix.clone());
        let sibling = profiles.create("Sibling").unwrap().id;
        let mut controls = Parental::load(&Parental::path_in(&prefix));
        controls.set_child(&sibling, true);
        controls.save(&Parental::path_in(&prefix)).unwrap();
        profiles::prepare_switch(&Library::new(prefix.clone()), &profiles, &kid, None).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        for (source, target) in [(&kid, &sibling), (&sibling, &parent)] {
            // Down must not move focus to the removed invisible dock row.
            app.update(&press(Action::Down), 0.01);
            assert_eq!(app.home_row, HomeRow::Tiles);
            // Profiles are opened through the restricted `Fn` quick-settings drawer (tile 2).
            app.update(&press(Action::Home), 0.01);
            assert_eq!(app.redesign.drawer, Drawer::Quick);
            app.update(&press(Action::Right), 0.01);
            app.update(&press(Action::Right), 0.01);
            app.update(&press(Action::A), 0.01);
            assert_eq!(app.page(), Page::Settings);
            let items = app.settings_items(Category::Profiles);
            assert!(!items.iter().any(|item| item.id == ItemId::ProfileCreate));
            app.focus.item = items.iter().position(|item| item.id == ItemId::Profile(target.clone())).unwrap();
            for attempt in [None, Some("1111"), Some("2468")] {
                app.update(&press(Action::A), 0.01);
                let dialog = app.dialog.as_mut().unwrap();
                dialog.focus = dialog.buttons.iter().position(|(_, action)| action == &DialogAction::ProfileSwitch(target.clone())).unwrap();
                app.update(&press(Action::A), 0.01);
                let keyboard = app.keyboard.as_ref().expect("a fresh PIN for this destination");
                assert!(keyboard.masked);
                assert_eq!(keyboard.purpose, keyboard::Purpose::ParentPin(keyboard::Pin::Switch(target.clone())));
                if let Some(pin) = attempt {
                    submit(&mut app, pin);
                } else {
                    app.update(&press(Action::B), 0.01);
                }
                if !app.switching_profile() {
                    assert_eq!(profiles.next_id().as_ref(), Some(source));
                    assert_eq!(app.profiles.current.as_ref(), Some(source));
                }
            }
            assert!(app.switching_profile());
            for _ in 0..500 {
                app.update(&Input::default(), 0.01);
                if !app.switching_profile() { break; }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(app.profiles.current.as_ref(), Some(target));
            assert_eq!(app.page(), if target == &parent { Page::Home } else { Page::Kids });
            assert!(app.profile_editor.is_none());
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    fn drain_parental(app: &mut App) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.saving_parental() && std::time::Instant::now() < deadline {
            app.update(&Input::default(), 0.01);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.saving_parental(), "async parental fsync did not complete");
    }

    fn choose_detail(app: &mut App, id: ItemId) {
        assert_eq!(app.page(), Page::ProfileDetails);
        app.focus.item = app.profile_details().iter().position(|item| item.id == id).unwrap();
        app.update(&press(Action::A), 0.01);
        drain_parental(app);
    }

    #[cfg(not(feature = "gizlet-os"))]
    #[test]
    fn a_parent_changes_the_allowed_apps_in_kids_mode_with_the_pin() {
        let (prefix, _, kid) = kids_device("kids-apps");
        profiles::prepare_switch(&Library::new(prefix.clone()), &Profiles::new(prefix.clone()), &kid, None).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.open_profile(&kid);
        choose_detail(&mut app, ItemId::ParentalUnlock);
        submit(&mut app, "2468");
        let other = ItemId::ParentalApp("dev.example.other".into());
        assert!(app.profile_details().iter().any(|item| item.id == other && item.value == ItemValue::Toggle(false)));
        choose_detail(&mut app, other);
        assert_eq!(app.kids_apps().len(), 2);
        assert!(Parental::load(&Parental::path_in(&prefix)).allowed(&kid, "dev.example.other"), "saved");

        app.update(&press(Action::B), 0.01);
        assert_eq!(app.page(), Page::Kids);
        app.open_profile(&kid);
        assert!(!app.profile_details().iter().any(|item| matches!(item.id, ItemId::ParentalApp(_))));
        choose_detail(&mut app, ItemId::ParentalEnabled);
        submit(&mut app, "1111");
        assert!(app.kids);
        choose_detail(&mut app, ItemId::ParentalEnabled);
        submit(&mut app, "2468");
        drain_parental(&mut app);
        assert_eq!(app.page(), Page::Home);
        assert!(!Parental::load(&Parental::path_in(&prefix)).kids(&kid));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn parental_controls_need_the_pin_and_new_apps_need_permission() {
        let (prefix, _, kid) = kids_device("kids-parental");
        let mut app = App::with_prefix(prefix.clone(), None);
        assert!(!app.kids, "the first profile is not a child's");
        assert!(!app.categories().iter().any(|cat| cat.title() == T::ParentalControls));
        app.push(Page::Settings);
        let row = app.settings_items(Category::Profiles).into_iter().find(|item| item.id == ItemId::Profile(kid.clone())).unwrap();
        app.activate(&row);
        assert_eq!(app.edited_profile_label(), "Kid");
        app.edit_profile(&ItemId::ParentalApp("dev.example.other".into()));
        assert!(!app.parental.allowed(&kid, "dev.example.other"), "locked without the PIN");

        choose_detail(&mut app, ItemId::ParentalUnlock);
        submit(&mut app, "2468");
        // Within one clock tick, Linux may leave the apps folder's time as it was.
        std::thread::sleep(std::time::Duration::from_millis(20));
        install_app(&prefix, "dev.example.later");
        app.refresh_apps();
        let later = app.profile_details().into_iter().find(|item| item.id == ItemId::ParentalApp("dev.example.later".into())).unwrap();
        assert_eq!(later.value, ItemValue::Toggle(false), "an app installed later needs its own permission");
        choose_detail(&mut app, ItemId::ProfileDone);
        assert_eq!(app.page(), Page::Settings);
        assert!(app.profile_editor.is_none());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn a_parent_sets_the_pin_twice_and_wrong_pins_wait() {
        let prefix = test_prefix("kids-pin");
        let mut app = App::with_prefix(prefix.clone(), None);
        let current = app.profiles.current.clone().unwrap();
        install_app(&prefix, "dev.example.game");
        app.refresh_apps();
        app.open_profile(&current);
        choose_detail(&mut app, ItemId::ParentalEnabled);
        submit(&mut app, "12");
        assert!(app.keyboard.is_some(), "too short a PIN keeps the keyboard open");
        submit(&mut app, "1357");
        assert_eq!(app.keyboard.as_ref().map(|k| k.purpose.clone()), Some(keyboard::Purpose::ParentPin(keyboard::Pin::Confirm("1357".into()))));
        submit(&mut app, "1358");
        assert!(!app.kids && !app.parental.has_pin());
        assert_eq!(app.keyboard.as_ref().map(|k| k.purpose.clone()), Some(keyboard::Purpose::ParentPin(keyboard::Pin::New)), "a mismatch starts again");
        submit(&mut app, "1357");
        submit(&mut app, "1357");
        drain_parental(&mut app);
        assert!(app.parental.check_pin("1357"));
        assert!(Parental::load(&Parental::path_in(&prefix)).check_pin("1357"), "saved");

        assert!(app.kids && app.kids_apps().is_empty());
        choose_detail(&mut app, ItemId::ParentalApp("dev.example.game".into()));
        choose_detail(&mut app, ItemId::ProfileDone);
        assert_eq!(app.page(), Page::Kids);
        assert_eq!(app.kids_apps()[0].id(), "dev.example.game");
        app.open_profile(&current);
        for _ in 0..parental::FREE_TRIES {
            choose_detail(&mut app, ItemId::ParentalUnlock);
            submit(&mut app, "0000");
        }
        let mut app = App::with_prefix(prefix.clone(), None);
        app.open_profile(&current);
        choose_detail(&mut app, ItemId::ParentalUnlock);
        assert!(app.keyboard.is_none(), "the next try waits");
        assert!(parental::pin_wait_left(&prefix) > 0);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn bluetooth_settings_cover_adapter_modes_and_speaker_routing() {
        use crate::system::AdapterInfo;

        let prefix = test_prefix("bluetooth-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        let mut snap = crate::system::probe(prefix.clone());
        snap.volume = Ok(0.6);

        // 1. No adapter
        snap.bluetooth = Ok(BtState { adapter: None, audio_ready: true, active_sink: None, devices: vec![] });
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Bluetooth);
        assert!(items.contains(&Item::notice(app.t(T::BtNoAdapter), app.t(T::BtNoAdapterBody))));

        // 2. R36MAX2 onboard LE-only
        snap.bluetooth = Ok(BtState {
            adapter: Some(AdapterInfo { name: "AIC8800DC".into(), br_edr: false, onboard_max2: true, usb_id: Some(("a69c".into(), "88dc".into())) }),
            audio_ready: true,
            active_sink: None,
            devices: vec![],
        });
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Bluetooth);
        assert!(items.contains(&Item::notice(app.t(T::BtMax2LeOnly), app.t(T::BtMax2LeOnlyBody))));
        assert!(items.contains(&Item::info(format!("AIC8800DC · {}", app.t(T::BtOnboard)), app.t(T::BtLeMode))));

        // 3. Old card (audio_ready = false) with paired speaker
        let speaker = BtDevice {
            address: "11:22:33:44:55:66".into(),
            name: "Soundcore 2".into(),
            kind: DeviceKind::Speaker,
            paired: true,
            connected: false,
            trusted: true,
            audio_output: false,
            has_name: true,
            ..BtDevice::default()
        };
        snap.bluetooth = Ok(BtState {
            adapter: Some(AdapterInfo { name: "RTL8761B".into(), br_edr: true, onboard_max2: false, usb_id: None }),
            audio_ready: false,
            active_sink: None,
            devices: vec![speaker.clone()],
        });
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Bluetooth);
        assert!(items.contains(&Item::notice(app.t(T::BtNeedsReflash), app.t(T::BtNeedsReflashBody))));
        assert!(items.contains(&Item::new(
            ItemId::BtDevice(speaker.address.clone()),
            "Soundcore 2",
            ItemValue::Bluetooth { kind: DeviceKind::Speaker, status: app.t(T::BtPairedReflash).into(), highlight: false, busy: false },
        )));
        app.bt_menu(&speaker.address);
        let actions: Vec<DialogAction> = app.dialog.take().unwrap().buttons.into_iter().map(|b| b.1).collect();
        assert_eq!(actions, [DialogAction::BtForget(speaker.address.clone()), DialogAction::Close]);

        // 4. Dual-mode with connected speaker -> audio_reset on snapshot transition, Sound shows output + codec, Y scans
        let mut active_speaker = speaker;
        active_speaker.connected = true;
        active_speaker.audio_output = true;
        snap.bluetooth = Ok(BtState {
            adapter: Some(AdapterInfo { name: "RTL8761B".into(), br_edr: true, onboard_max2: false, usb_id: None }),
            audio_ready: true,
            active_sink: Some(crate::system::ActiveBtAudio {
                sink_name: "bluez_output.11_22_33_44_55_66.1".into(),
                mac: "11:22:33:44:55:66".into(),
                codec: Some("aptx_ll".into()),
                sample_rate: Some(48_000),
            }),
            devices: vec![active_speaker.clone()],
        });
        app.on_event(Event::Snapshot(Box::new(snap)));
        assert!(app.take_audio_reset(), "switching to a Bluetooth speaker triggers sound player reset");
        assert!(!app.take_audio_reset());

        let sound_items = app.settings_items(Category::Sound);
        assert!(sound_items.contains(&Item::info(app.t(T::AudioOutput), "Soundcore 2 · aptX LL · 48 kHz")));

        app.bt_menu(&active_speaker.address);
        let actions: Vec<DialogAction> = app.dialog.take().unwrap().buttons.into_iter().map(|b| b.1).collect();
        assert_eq!(actions, [
            DialogAction::BtDisconnect(active_speaker.address.clone()),
            DialogAction::BtForget(active_speaker.address.clone()),
            DialogAction::Close,
        ]);

        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::Bluetooth).unwrap();
        app.focus.in_content = true;
        app.settings_input(&press(Action::Y));
        assert!(app.bt.scanning);
        assert_eq!(requests.try_recv().ok(), Some(Request::BtScan));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn usb_devices_settings_list_devices_and_refresh() {
        use crate::system::UsbDevice;

        let prefix = test_prefix("usb-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        let mut snap = crate::system::probe(prefix.clone());

        // 1. No USB devices attached -> empty notice + Refresh button when usb_ports is absent.
        snap.usb_ports = Err(crate::system::Missing::NoHardware);
        snap.usb = vec![];
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Usb);
        assert!(items.contains(&Item::notice(app.t(T::UsbNoDevices), app.t(T::UsbNoDevicesBody))));
        assert!(items.contains(&Item::new(ItemId::UsbRefresh, app.t(T::Refresh), ItemValue::Button)));

        // 2. Bound ESP32-S31 + unbound unknown device.
        snap.usb = vec![
            UsbDevice {
                bus_path: "1-1".into(),
                vendor_id: "303a".into(),
                product_id: "4002".into(),
                manufacturer: Some("Espressif".into()),
                product: Some("ESP-Hosted Wi-Fi Transport".into()),
                speed_mbps: Some("480".into()),
                drivers: vec!["esp_usb".into()],
                interfaces: vec!["hci0".into(), "wlan0".into()],
                sysfs_path: None,
            },
            UsbDevice {
                bus_path: "1-2".into(),
                vendor_id: "1234".into(),
                product_id: "5678".into(),
                manufacturer: None,
                product: None,
                speed_mbps: None,
                drivers: vec![],
                interfaces: vec![],
                sysfs_path: None,
            },
        ];
        app.snapshot = Some(snap);
        let items = app.settings_items(Category::Usb);
        assert!(items.contains(&Item::section("ESP-Hosted Wi-Fi Transport")));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::UsbId), ItemValue::WideInfo("303a:4002 · USB 480M · 1-1".into()))));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::UsbDriver), ItemValue::WideInfo("esp_usb".into()))));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::UsbInterfaces), ItemValue::WideInfo("hci0, wlan0".into()))));
        assert!(items.contains(&Item::section("USB 1234:5678")));
        assert!(items.contains(&Item::new(ItemId::None, app.t(T::UsbDriver), ItemValue::WideInfo(app.t(T::UsbNoDriver).into()))));

        // 3. Both Y shortcut and Refresh button trigger Request::Refresh.
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::Usb).unwrap();
        app.focus.in_content = true;
        app.settings_input(&press(Action::Y));
        assert_eq!(requests.try_recv().ok(), Some(Request::Refresh));

        let refresh_btn = Item::new(ItemId::UsbRefresh, app.t(T::Refresh), ItemValue::Button);
        app.activate(&refresh_btn);
        assert_eq!(requests.try_recv().ok(), Some(Request::Refresh));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn screen_cast_ui_handles_scan_connect_pin_quality_and_sound_output() {
        use gizlet_launcher::cast::CastConfig;

        let prefix = test_prefix("screen-cast");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.cast.set_simulated_for_test(crate::cast_ui::simulated_devices());
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::Display).unwrap();
        app.focus.in_content = true;

        // 1. Display shows Screen Cast section with AirPlay 1 (direct) & AirPlay 2 (PIN) screens.
        let items = app.settings_items(Category::Display);
        assert!(items.contains(&Item::section(app.t(T::CastSection))));
        let tv_idx = items
            .iter()
            .position(|i| i.id == ItemId::CastDevice("11:22:33:44:55:66".into()))
            .expect("Xiaomi TV listed in Display");
        let atv_idx = items
            .iter()
            .position(|i| i.id == ItemId::CastDevice("AA:BB:CC:DD:EE:02".into()))
            .expect("Apple TV listed in Display");
        assert!(matches!(&items[tv_idx].value, ItemValue::CastDevice { status, .. } if status == app.t(T::CastDirect)));
        assert!(matches!(&items[atv_idx].value, ItemValue::CastDevice { status, .. } if status == app.t(T::CastPinNeeded)));

        // 2. Selecting AirPlay 1 connects immediately without PIN and routes Sound output to the TV.
        app.focus.item = tv_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(app.cast.is_casting());
        assert!(app.cast_pin.is_none());
        assert!(app.take_audio_reset(), "cast audio start triggers sound player reset");
        let sound_items = app.settings_items(Category::Sound);
        assert!(sound_items.contains(&Item::info(app.t(T::AudioOutput), "客厅的小米电视 S85")));

        // 3. Left/Right on CastQuality and CastAudioMode persist across restarts.
        let display_casting = app.settings_items(Category::Display);
        let q_idx = display_casting.iter().position(|i| i.id == ItemId::CastQuality).unwrap();
        app.focus.item = q_idx;
        app.settings_input(&press(Action::Right));
        app.flush_saves();
        assert_eq!(app.cast.config.quality, CastQuality::Standard);
        assert_eq!(CastConfig::load(&prefix).quality, CastQuality::Standard);

        let a_idx = display_casting.iter().position(|i| i.id == ItemId::CastAudioMode).unwrap();
        app.focus.item = a_idx;
        app.settings_input(&press(Action::Right));
        app.update_cast();
        app.flush_saves();
        assert_eq!(app.cast.config.audio_mode, CastAudioMode::Both);
        assert_eq!(CastConfig::load(&prefix).audio_mode, CastAudioMode::Both);
        assert!(app.take_audio_reset(), "switching cast audio mode resets open audio player");

        // 4. Disconnecting returns to idle and resets audio output back off cast.
        let disc_idx = display_casting.iter().position(|i| i.id == ItemId::CastDisconnect).unwrap();
        app.focus.item = disc_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(!app.cast.is_casting());
        assert!(app.take_audio_reset(), "cast audio stop triggers sound player reset");

        // 5. Selecting AirPlay 2 opens the 4-digit PIN modal; wrong code 0000 shows error; 1000 succeeds.
        let items = app.settings_items(Category::Display);
        app.focus.item = items.iter().position(|i| i.id == ItemId::CastDevice("AA:BB:CC:DD:EE:02".into())).unwrap();
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(app.cast_pin.is_some(), "AirPlay 2 opens 4-digit PIN modal");

        // Submit default 0000 -> rejected in simulation
        app.handle_input(&press(Action::A), 0.016);
        app.update_cast();
        assert!(app.cast_pin.as_ref().and_then(|p| p.error.as_ref()).is_some());
        assert!(!app.cast.is_casting());

        // Adjust first digit to 1 (1000) and confirm -> paired & casting!
        app.handle_input(&press(Action::Up), 0.016);
        assert_eq!(app.cast_pin.as_ref().unwrap().code(), "1000");
        app.handle_input(&press(Action::A), 0.016);
        app.update_cast();
        assert!(app.cast_pin.is_none());
        assert!(app.cast.is_casting());
        assert_eq!(app.cast.active_device().unwrap().name, "Living Room Apple TV");

        // 6. Disconnect and reconnect to the same AirPlay 2 screen -> skips PIN modal!
        app.cast.disconnect();
        app.update_cast();
        assert!(!app.cast.is_casting());
        let items = app.settings_items(Category::Display);
        let atv_idx = items.iter().position(|i| i.id == ItemId::CastDevice("AA:BB:CC:DD:EE:02".into())).unwrap();
        assert!(matches!(&items[atv_idx].value, ItemValue::CastDevice { status, .. } if status == app.t(T::CastDirect)));
        app.focus.item = atv_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(app.cast_pin.is_none(), "paired AirPlay 2 screen reconnects without PIN");
        assert!(app.cast.is_casting());
        assert!(app.cast.is_screen_casting());

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn airplay_audio_in_sound_lists_speakers_routes_audio_and_switches_mutually_with_screen_cast() {
        let prefix = test_prefix("airplay-audio-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.cast.set_simulated_for_test(crate::cast_ui::simulated_devices());
        app.push(Page::Settings);

        // 1. Display only lists screen-capable devices (HomePod Mini & JBL BAR 1300 are audio-only).
        let display_items = app.settings_items(Category::Display);
        assert!(display_items.iter().any(|i| i.id == ItemId::CastDevice("11:22:33:44:55:66".into())));
        assert!(!display_items.iter().any(|i| i.id == ItemId::CastDevice("D6:E3:38:31:30:3F".into())));
        assert!(!display_items.iter().any(|i| i.id == ItemId::CastDevice("40:72:18:5B:F7:80".into())));

        // 2. Sound lists ALL castable audio-capable AirPlay devices (HomePod Mini, JBL BAR 1300, TV, Apple TV).
        app.focus.category = app.categories().iter().position(|c| *c == Category::Sound).unwrap();
        app.focus.in_content = true;
        let sound_items = app.settings_items(Category::Sound);
        assert!(sound_items.contains(&Item::section(app.t(T::AirPlayAudioSection))));
        assert!(sound_items.contains(&Item::notice(
            app.t(T::AirPlayAudioHomePodHint),
            app.t(T::AirPlayAudioHomePodHintBody),
        )));
        let hp_idx = sound_items
            .iter()
            .position(|i| i.id == ItemId::AirPlayAudioDevice("D6:E3:38:31:30:3F".into()))
            .expect("HomePod Mini listed under Settings -> Sound -> AirPlay Audio");
        let atv_idx = sound_items
            .iter()
            .position(|i| i.id == ItemId::AirPlayAudioDevice("AA:BB:CC:DD:EE:02".into()))
            .expect("Apple TV also listed under AirPlay Audio");
        assert!(matches!(
            &sound_items[hp_idx].value,
            ItemValue::CastDevice { status, audio_only: true, .. } if status == app.t(T::CastDirect)
        ));
        assert!(matches!(
            &sound_items[atv_idx].value,
            ItemValue::CastDevice { status, audio_only: true, .. } if status == app.t(T::CastPinNeeded)
        ));

        // 3. Selecting HomePod Mini connects directly in Audio mode without PIN,
        //    updates Audio Output, and does NOT mark Display as screen-casting.
        app.focus.item = hp_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(app.cast.is_audio_casting());
        assert!(!app.cast.is_screen_casting());
        assert!(app.cast_pin.is_none());
        assert!(app.take_audio_reset(), "AirPlay audio start resets open sound player");

        let sound_active = app.settings_items(Category::Sound);
        assert!(sound_active.contains(&Item::info(app.t(T::AudioOutput), "HomePod Mini")));
        assert!(sound_active.iter().any(|i| i.id == ItemId::AirPlayAudioDisconnect));
        assert!(!sound_active.contains(&Item::notice(
            app.t(T::AirPlayAudioHomePodHint),
            app.t(T::AirPlayAudioHomePodHintBody),
        )));
        let display_while_audio = app.settings_items(Category::Display);
        assert!(
            !display_while_audio.iter().any(|i| i.id == ItemId::CastDisconnect),
            "Display must remain ready to pick a screen while Audio-only AirPlay is active"
        );

        // 4. Starting Screen Cast from Display seamlessly switches from Audio mode to Screen mode.
        app.focus.category = app.categories().iter().position(|c| *c == Category::Display).unwrap();
        let tv_idx = display_while_audio
            .iter()
            .position(|i| i.id == ItemId::CastDevice("11:22:33:44:55:66".into()))
            .unwrap();
        app.focus.item = tv_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(app.cast.is_screen_casting());
        assert!(!app.cast.is_audio_casting());
        assert_eq!(app.cast.active_audio_name(), Some("客厅的小米电视 S85"));

        // 5. Selecting Apple TV from Sound opens PIN modal and finishes in Audio mode.
        app.focus.category = app.categories().iter().position(|c| *c == Category::Sound).unwrap();
        let sound_while_screen = app.settings_items(Category::Sound);
        let atv_audio_idx = sound_while_screen
            .iter()
            .position(|i| i.id == ItemId::AirPlayAudioDevice("AA:BB:CC:DD:EE:02".into()))
            .unwrap();
        app.focus.item = atv_audio_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(app.cast_pin.is_some());
        app.handle_input(&press(Action::Up), 0.016); // 1000
        app.handle_input(&press(Action::A), 0.016);
        app.update_cast();
        assert!(app.cast_pin.is_none());
        assert!(app.cast.is_audio_casting());
        assert!(!app.cast.is_screen_casting());
        assert_eq!(app.cast.active_audio_cast_device().unwrap().name, "Living Room Apple TV");

        // 6. Disconnecting AirPlay Audio returns to idle and resets audio output.
        let sound_atv = app.settings_items(Category::Sound);
        let disc_idx = sound_atv.iter().position(|i| i.id == ItemId::AirPlayAudioDisconnect).unwrap();
        app.focus.item = disc_idx;
        app.settings_input(&press(Action::A));
        app.update_cast();
        assert!(!app.cast.is_casting());
        assert!(app.take_audio_reset());

        // 7. Empty speaker scan still keeps the HomePod access setup notice visible.
        app.cast.set_simulated_for_test(Vec::new());
        let sound_empty = app.settings_items(Category::Sound);
        assert!(sound_empty.contains(&Item::notice(
            app.t(T::AirPlayAudioEmpty),
            app.t(T::AirPlayAudioEmptyBody),
        )));
        assert!(sound_empty.contains(&Item::notice(
            app.t(T::AirPlayAudioHomePodHint),
            app.t(T::AirPlayAudioHomePodHintBody),
        )));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn button_test_opens_from_settings_controls_and_not_home_dock() {
        let prefix = test_prefix("button-test-in-settings");
        let mut app = App::with_prefix(prefix.clone(), None);

        // Home dock is centered 5-button layout without Button Test or split Games/Apps.
        assert_eq!(
            HomeButton::ALL,
            [
                HomeButton::Library,
                HomeButton::Services,
                HomeButton::Store,
                HomeButton::Settings,
                HomeButton::Power,
            ]
        );

        // Saved return pages from older Launchers pointing at ButtonTest map to Settings,
        // and Games/Apps map to Library.
        let mut saved = serde_json::to_value(app.return_page()).unwrap();
        saved["home_shortcut"] = serde_json::json!("ButtonTest");
        assert!(app.restore_page(serde_json::from_value(saved).unwrap()));
        assert_eq!(HomeButton::ALL[app.home_button], HomeButton::Settings);

        for (legacy_index, expected) in [
            (0, HomeButton::Library),
            (1, HomeButton::Library),
            (2, HomeButton::Library),
            (3, HomeButton::Services),
            (4, HomeButton::Store),
            (5, HomeButton::Settings),
            (6, HomeButton::Settings),
            (7, HomeButton::Power),
            (99, HomeButton::Power),
        ] {
            let mut old = serde_json::to_value(app.return_page()).unwrap();
            old.as_object_mut().unwrap().remove("home_shortcut");
            old["home_button"] = legacy_index.into();
            assert!(app.restore_page(serde_json::from_value(old).unwrap()));
            assert_eq!(HomeButton::ALL[app.home_button], expected);
        }

        // Open Settings -> System -> Hardware Diagnostics -> Gamepad Test,
        // then hold Back to return to Diagnostics (all tests live under Diagnostics).
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::System).unwrap();
        app.settings_input(&press(Action::A));
        assert!(app.focus.in_content);
        let sys_items = app.settings_items(Category::System);
        app.focus.item = sys_items.iter().position(|i| i.id == ItemId::HardwareDiagnostics).unwrap();
        app.settings_input(&press(Action::A));
        assert_eq!(app.page(), Page::Diagnostics);

        let jump_idx = app
            .diagnostics
            .rows()
            .iter()
            .position(|r| *r == DiagnosticsRow::QuickJump(DiagQuickJump::GamepadRumbleLed))
            .unwrap();
        app.diagnostics.focus = jump_idx;
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::ButtonTest);

        let hold_b = Input { held: vec![Action::B], ..Input::default() };
        app.update(&hold_b, TEST_EXIT_SECONDS / 2.0);
        assert_eq!(app.page(), Page::ButtonTest);
        app.update(&hold_b, TEST_EXIT_SECONDS);
        assert_eq!(app.page(), Page::Diagnostics);

        let _ = std::fs::remove_dir_all(prefix);
    }

    /// Background audio: the dock's Now Playing button and the Now Playing page,
    /// with a fake system UI service that records what it is sent.
    #[cfg(unix)]
    mod now_playing {
        use super::*;
        use crate::app::now_playing::Row;
        use gizlet_launcher::system_ui::client::{fake_now_playing, NowPlaying as State};
        use gizlet_launcher::system_ui::proto::{Command, ControlLine};

        const LIVE: &str = "io.gizlet.live";
        const DLNA: &str = "io.gizlet.dlna";

        /// The service reports Live in the background, playing, and a paused DLNA receiver.
        fn playing(app: &mut App) {
            app.now_playing.watch.report(fake_now_playing());
            app.update(&Input::default(), 0.01);
        }

        fn last_sent(app: &App) -> Option<&ControlLine> {
            app.now_playing.watch.sent().last()
        }

        fn step(app: &mut App, action: Action) {
            app.update(&press(action), 0.01);
        }

        fn place(app: &App) -> (Row, usize) {
            (app.now_playing.row, app.now_playing.index)
        }

        #[test]
        fn the_dock_shows_now_playing_between_store_and_settings_and_keeps_the_focused_button() {
            let prefix = test_prefix("np-dock");
            let mut app = App::with_prefix(prefix.clone(), None);
            assert_eq!(
                NavModule::visible(app.now_playing_shown()),
                [NavModule::Home, NavModule::Store, NavModule::Roms, NavModule::Settings],
                "nothing plays: four top-level modules (My Pocket, Store, My ROMs, Settings)"
            );
            assert_eq!(app.dock(), HomeButton::ALL, "nothing plays: the usual five");
            app.home_row = HomeRow::Buttons;
            app.focus_dock(HomeButton::Power);
            playing(&mut app);
            assert_eq!(
                NavModule::visible(app.now_playing_shown()),
                [
                    NavModule::Home,
                    NavModule::Store,
                    NavModule::Roms,
                    NavModule::NowPlaying,
                    NavModule::Settings,
                ],
                "playing: Now Playing slots between My ROMs and Settings"
            );
            use HomeButton::*;
            assert_eq!(app.dock(), [Library, Services, Store, NowPlaying, Settings, Power]);
            assert_eq!(app.dock_button(), Power, "the focus stays on the same button, one place on");
            app.focus_dock(Settings);

            app.now_playing.watch.report(State::default());
            app.update(&Input::default(), 0.01);
            assert_eq!(app.dock(), HomeButton::ALL, "the others go back to their places");
            assert_eq!((app.dock_button(), app.home_button), (Settings, 3));

            playing(&mut app);
            app.focus_dock(NowPlaying);
            // A saved return page never names Now Playing, which a Launcher from before it cannot read.
            let saved = serde_json::to_value(app.return_page()).unwrap();
            assert_eq!(saved["home_shortcut"], "Settings");
            app.now_playing.watch.report(State::default());
            app.update(&Input::default(), 0.01);
            assert_eq!(app.dock_button(), Settings, "Settings takes the place of a Now Playing that went");
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[test]
        fn back_from_the_background_the_focus_is_on_now_playing() {
            let prefix = test_prefix("np-return");
            install_app(&prefix, LIVE);
            let mut app = App::with_prefix(prefix.clone(), None);
            app.open_library();
            let mut saved = serde_json::to_value(app.return_page()).unwrap();
            assert!(saved["launched"].is_null());
            saved["launched"] = LIVE.into();

            // Live went to the background: Home, on Now Playing.
            let mut back = App::with_prefix(prefix.clone(), None);
            assert!(back.restore_page(serde_json::from_value(saved.clone()).unwrap()));
            back.update(&Input::default(), 0.01);
            assert_eq!(back.page(), Page::Library, "no state yet");
            playing(&mut back);
            assert_eq!((back.page(), back.home_row, back.dock_button()), (Page::Home, HomeRow::Buttons, HomeButton::NowPlaying));

            // Another app was launched, and Live plays from before: the page stays.
            saved["launched"] = "dev.example.other".into();
            let mut other = App::with_prefix(prefix.clone(), None);
            assert!(other.restore_page(serde_json::from_value(saved.clone()).unwrap()));
            playing(&mut other);
            assert_eq!(other.page(), Page::Library);

            // A saved page from before `launched` still reads.
            saved.as_object_mut().unwrap().remove("launched");
            let mut old = App::with_prefix(prefix.clone(), None);
            assert!(old.restore_page(serde_json::from_value(saved).unwrap()));
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[test]
        fn kids_mode_has_no_now_playing() {
            let prefix = test_prefix("np-kids");
            let mut app = App::with_prefix(prefix.clone(), None);
            app.go_module(NavModule::Home, -1.0);
            app.now_playing.watch.report(fake_now_playing());
            app.kids = true;
            app.update(&Input::default(), 0.01);
            assert_eq!(last_sent(&app), Some(&ControlLine::Kids(true)));
            assert!(app.now_playing_current().is_none());
            assert!(!app.dock().contains(&HomeButton::NowPlaying));
            app.expect_return(Some(LIVE.into()));
            app.update(&Input::default(), 0.01);
            assert_eq!(app.page(), Page::Home, "no return to Now Playing either");
            app.kids = false;
            app.update(&Input::default(), 0.01);
            assert_eq!(last_sent(&app), Some(&ControlLine::Kids(false)));
            assert!(app.dock().contains(&HomeButton::NowPlaying));
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[test]
        fn the_page_moves_between_its_rows_and_sends_the_commands() {
            let prefix = test_prefix("np-page");
            let mut app = App::with_prefix(prefix.clone(), None);
            playing(&mut app);
            app.open_now_playing();
            assert_eq!(app.page(), Page::NowPlaying);
            assert_eq!(app.now_playing.shown, LIVE, "the current session");
            assert_eq!(place(&app), (Row::Controls, 1), "on ⏯");
            assert_eq!(app.now_playing_rows(), [Row::Sources, Row::Controls, Row::Actions], "live: no progress bar or volume row");

            step(&mut app, Action::A);
            assert_eq!(last_sent(&app), Some(&ControlLine::Command(LIVE.into(), Command::Pause)));
            app.update(&Input::default(), 0.01);
            assert!(!app.now_playing_session().unwrap().playing());

            // The chips show another source; the current session stays.
            step(&mut app, Action::Up);
            assert_eq!(place(&app), (Row::Sources, 0));
            step(&mut app, Action::Right);
            assert_eq!((app.now_playing.shown.as_str(), app.now_playing.index), (DLNA, 1));
            assert_eq!(app.now_playing_current().unwrap().id, LIVE);
            assert_eq!(app.now_playing_rows(), [Row::Sources, Row::Progress, Row::Controls], "a service: no Open, Close, or Volume");

            // Left and Right seek 10 seconds from where it is.
            step(&mut app, Action::Down);
            assert_eq!(place(&app), (Row::Progress, 0));
            step(&mut app, Action::Right);
            assert_eq!(last_sent(&app), Some(&ControlLine::Command(DLNA.into(), Command::Seek(93.0))));
            step(&mut app, Action::Left);
            assert_eq!(last_sent(&app), Some(&ControlLine::Command(DLNA.into(), Command::Seek(83.0))));

            // ⏯ on the source shown plays it, which makes it the current session.
            step(&mut app, Action::Down);
            assert_eq!(place(&app), (Row::Controls, 1));
            step(&mut app, Action::A);
            assert_eq!(last_sent(&app), Some(&ControlLine::Command(DLNA.into(), Command::Play)));
            app.update(&Input::default(), 0.01);
            assert_eq!(app.now_playing_current().unwrap().id, DLNA);
            assert_eq!((app.page(), app.now_playing.shown.as_str()), (Page::NowPlaying, DLNA));
            assert_eq!(place(&app), (Row::Controls, 1));

            // Music volume lives in the Fn drawer (via adjust_now_playing_volume).
            app.adjust_now_playing_volume(-5);
            assert_eq!(last_sent(&app), Some(&ControlLine::Volume(DLNA.into(), 95)));
            assert_eq!(app.now_playing_session().unwrap().volume, 95);
            step(&mut app, Action::Down);
            assert_eq!(place(&app), (Row::Controls, 1), "controls is the last row");

            // B: Home.
            step(&mut app, Action::B);
            assert_eq!(app.page(), Page::Home);
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[test]
        fn right_of_the_last_button_enters_the_list_and_left_comes_back() {
            let prefix = test_prefix("np-list");
            let mut app = App::with_prefix(prefix.clone(), None);
            playing(&mut app);
            app.open_now_playing();
            step(&mut app, Action::Right);
            step(&mut app, Action::Right);
            assert_eq!(place(&app), (Row::Controls, 3), "⏹");
            step(&mut app, Action::Right);
            assert_eq!((app.now_playing.row, app.now_playing.item), (Row::List, 0), "on what plays");
            step(&mut app, Action::Down);
            step(&mut app, Action::Down);
            step(&mut app, Action::A);
            assert_eq!(last_sent(&app), Some(&ControlLine::Command(LIVE.into(), Command::SkipTo(2))));
            app.update(&Input::default(), 0.01);
            assert_eq!(app.now_playing_session().unwrap().current, Some(2));
            step(&mut app, Action::Up);
            assert_eq!(app.now_playing.item, 1);
            step(&mut app, Action::Left);
            assert_eq!(place(&app), (Row::Controls, 3), "back where it came from");

            // Without skipto the list is only shown.
            let mut state = app.now_playing.watch.now.clone();
            state.sessions.iter_mut().for_each(|s| s.commands.retain(|c| c != "skipto"));
            app.now_playing.watch.report(state);
            app.update(&Input::default(), 0.01);
            step(&mut app, Action::Right);
            assert_eq!(place(&app), (Row::Controls, 3));
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[test]
        fn changing_source_leaves_an_unavailable_queue_and_resets_the_position() {
            let prefix = test_prefix("np-source-reentry");
            let mut app = App::with_prefix(prefix.clone(), None);
            let mut state = fake_now_playing();
            state.sessions.iter_mut().find(|s| s.id == LIVE).unwrap().list = None;
            app.now_playing.watch.report(state);
            app.update(&Input::default(), 0.01);
            app.open_now_playing();
            step(&mut app, Action::Up);
            step(&mut app, Action::Right);
            assert_eq!(app.now_playing.shown, DLNA);
            let before = app.now_playing.source_seq;
            step(&mut app, Action::Right);
            assert_eq!(app.now_playing.row, Row::List);
            step(&mut app, Action::L2);
            assert_eq!(app.now_playing.shown, LIVE);
            assert_ne!(app.now_playing.source_seq, before);
            assert_eq!(place(&app), (Row::Sources, 0));
            assert_eq!(app.now_playing.item, 0);
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[test]
        fn closing_the_last_session_goes_back_home() {
            let prefix = test_prefix("np-close");
            let mut app = App::with_prefix(prefix.clone(), None);
            playing(&mut app);
            app.home_row = HomeRow::Buttons;
            app.focus_dock(HomeButton::NowPlaying);
            app.open_now_playing();
            step(&mut app, Action::Down);
            step(&mut app, Action::Down);
            assert_eq!(place(&app), (Row::Actions, 0), "打开 Live");
            step(&mut app, Action::Right);
            step(&mut app, Action::A);
            assert_eq!(last_sent(&app), Some(&ControlLine::Close(LIVE.into())));
            app.update(&Input::default(), 0.01);
            assert_eq!((app.page(), app.now_playing.shown.as_str()), (Page::NowPlaying, DLNA), "the one left");
            assert_eq!(place(&app), (Row::Controls, 1));

            step(&mut app, Action::Right);
            step(&mut app, Action::Right);
            step(&mut app, Action::A);
            assert_eq!(last_sent(&app), Some(&ControlLine::Command(DLNA.into(), Command::Stop)));
            app.update(&Input::default(), 0.01);
            assert_eq!(app.page(), Page::Home);
            assert_eq!((app.dock(), app.dock_button()), (HomeButton::ALL.to_vec(), HomeButton::Settings));
            let _ = std::fs::remove_dir_all(prefix);
        }

        #[cfg(not(feature = "gizlet-os"))]
        #[test]
        fn heavy_apps_and_profile_switches_end_the_app_in_the_background() {
            let prefix = test_prefix("np-heavy");
            install_app(&prefix, LIVE);
            let mut app = App::with_prefix(prefix.clone(), None);
            playing(&mut app);
            app.heavy_launch("dev.example.heavy");
            let stopped = T::BackgroundStopped.fmt(app.lang(), &[LIVE]);
            assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(stopped.as_str()));
            let toasts = app.toasts.len();
            app.heavy_launch(LIVE);
            assert_eq!(app.toasts.len(), toasts, "opening the background app itself stops nothing");

            let other = Profiles::new(prefix.clone()).create("Other").unwrap().id;
            app.switch_profile(other.clone(), None);
            assert_eq!(last_sent(&app), Some(&ControlLine::StopBackground));
            for _ in 0..500 {
                app.update(&Input::default(), 0.01);
                if !app.switching_profile() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(app.profiles.current.as_ref(), Some(&other));
            let _ = std::fs::remove_dir_all(prefix);
        }
    }

    #[test]
    fn bluetooth_remote_guided_passkey_config_and_dictation_flows() {
        let prefix = test_prefix("bt-remote-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        let mut snap = crate::system::probe(prefix.clone());

        let remote = BtDevice {
            address: "66:77:88:99:AA:BB".into(),
            name: "小米蓝牙遥控器 2 Pro".into(),
            kind: DeviceKind::Remote,
            paired: true,
            connected: true,
            trusted: true,
            has_voice_mic: true,
            has_hog: true,
            has_name: true,
            battery_percent: Some(85),
            appearance: Some(0x0180),
            ..BtDevice::default()
        };
        snap.bluetooth = Ok(BtState {
            adapter: Some(crate::system::AdapterInfo { name: "AIC8800DC".into(), br_edr: false, onboard_max2: true, usb_id: None }),
            audio_ready: true,
            active_sink: None,
            devices: vec![remote.clone()],
        });
        app.snapshot = Some(snap);

        // Settings -> Bluetooth shows remote + Mic + battery 85% and + Pair TV Remote button.
        let bt_items = app.settings_items(Category::Bluetooth);
        assert!(bt_items.iter().any(|i| {
            i.id == ItemId::BtDevice(remote.address.clone())
                && matches!(&i.value, ItemValue::Bluetooth { kind: DeviceKind::Remote, status, .. }
                    if status.contains("85%") && status.contains(app.t(T::BtMicOnline)))
        }));
        assert!(bt_items.iter().any(|i| i.id == ItemId::BtPairRemote));

        // Settings -> Sound displays ATVV wireless microphone row.
        let sound_items = app.settings_items(Category::Sound);
        assert!(sound_items.contains(&Item::info(app.t(T::SoundMicInput), "小米蓝牙遥控器 2 Pro · ATVV 16 kHz")));

        // Open remote configuration subpage from dialog menu and cycle options.
        app.bt_menu(&remote.address);
        assert!(app.dialog.as_ref().unwrap().buttons.iter().any(|(_, a)| matches!(a, DialogAction::BtConfigureRemote(_))));
        app.open_bt_remote_config(&remote.address);
        assert_eq!(app.page(), Page::BtRemoteConfig);
        app.cycle_bt_remote_item(&ItemId::BtRemotePreset, 1);
        app.cycle_bt_remote_item(&ItemId::BtRemotePowerAction, 1);
        assert_eq!(app.bt_remotes.get(&remote.address).unwrap().preset, RemotePreset::Live);
        assert_eq!(app.bt_remotes.get(&remote.address).unwrap().power_action, PowerKeyAction::Ignore);

        // Key learning captures event and saves "scan:<hex>" override cleanly.
        app.open_bt_learn_modal(GamepadButton::Start);
        assert!(app.bt_learn.is_some());
        if let Some(learn) = &mut app.bt_learn {
            learn.captured = Some(BtCapturedKey { code: 139, name: "KEY_MENU".into(), scan: Some("c0040".into()) });
            learn.button = 0;
        }
        app.bt_learn_input(&press(Action::A));
        assert!(app.bt_learn.is_none());
        assert_eq!(
            app.bt_remotes.get(&remote.address).unwrap().overrides.get("scan:c0040"),
            Some(&RemoteTarget::Gamepad(GamepadButton::Start))
        );

        // Guided remote pairing modal updates and triggers pairing on A.
        while requests.try_recv().is_ok() {}
        app.pages.pop();
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::Bluetooth).unwrap();
        app.focus.in_content = true;
        app.activate(&Item::new(ItemId::BtPairRemote, "", ItemValue::Button));
        assert!(app.bt_guided.is_some());
        assert_eq!(requests.try_recv().ok(), Some(Request::BtGuidedScanStart));
        app.on_event(Event::BtGuidedNearby { result: Ok(vec![remote.clone()]), finished: true });
        app.bt_guided_input(&press(Action::A));
        let _ = requests.try_recv(); // BtGuidedScanStop
        assert_eq!(requests.try_recv().ok(), Some(Request::BtPair(remote.address.clone())));

        // Guided pairing with >4 candidates navigates past index 3 and pairs the 6th device.
        app.bt.busy = None;
        app.bt_guided = None;
        let mut many: Vec<BtDevice> = (0..6)
            .map(|i| BtDevice {
                address: format!("AA:BB:CC:DD:EE:{i:02}"),
                name: format!("Remote {i}"),
                kind: DeviceKind::Remote,
                has_hog: true,
                has_name: true,
                ..BtDevice::default()
            })
            .collect();
        app.activate(&Item::new(ItemId::BtPairRemote, "", ItemValue::Button));
        let _ = requests.try_recv();
        app.on_event(Event::BtGuidedNearby {
            result: Ok(many.clone()),
            finished: true,
        });
        for _ in 0..5 {
            app.bt_guided_input(&press(Action::Down));
        }
        assert_eq!(app.bt_guided.as_ref().unwrap().focus, 5);
        app.bt_guided_input(&press(Action::A));
        let _ = requests.try_recv(); // BtGuidedScanStop
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::BtPair(many.pop().unwrap().address))
        );
        // Pressing B while guided pairing is active cancels the queued/running pair cleanly.
        assert!(app.bt.busy.is_some());
        app.bt_guided_input(&press(Action::B));
        assert!(app.bt_guided.is_none());
        assert!(app.bt.busy.is_none());
        assert_eq!(requests.try_recv().ok(), Some(Request::BtGuidedScanStop));
        assert_eq!(requests.try_recv().ok(), Some(Request::BtCancelPair));

        // Passkey modal started from guided pairing updates entered count and clears bt_guided.busy on cancel.
        app.bt_guided = Some(BtGuidedModal {
            devices: vec![remote.clone()],
            focus: 0,
            scanning: false,
            busy: Some("33:44:55:66:77:88".into()),
            opened: 0.0,
        });
        app.bt.busy = Some("33:44:55:66:77:88".into());
        app.on_event(Event::BtPasskey(Some(crate::system::BtPasskey {
            address: "33:44:55:66:77:88".into(),
            name: "Keyboard K380".into(),
            passkey: "482910".into(),
            entered: 0,
        })));
        app.on_event(Event::BtPasskey(Some(crate::system::BtPasskey {
            address: "33:44:55:66:77:88".into(),
            name: "Keyboard K380".into(),
            passkey: "482910".into(),
            entered: 4,
        })));
        assert_eq!(app.bt_passkey.as_ref().unwrap().entered, 4);
        app.bt_passkey_input(&press(Action::B));
        assert!(app.bt_passkey.is_none());
        assert!(app.bt.busy.is_none());
        assert!(app.bt_guided.as_ref().unwrap().busy.is_none());
        assert_eq!(requests.try_recv().ok(), Some(Request::BtCancelPair));
        app.bt_guided = None;

        // On-screen keyboard accepts voice dictation chars ONLY for matching keyboard session.
        let kb_first = Keyboard::text("Search".to_string(), keyboard::Purpose::StoreSearch, "");
        let first_session = kb_first.session_id;
        app.keyboard = Some(kb_first);
        app.bt_voice = BtVoiceUi::Recording { level: 0.7 };
        app.handle_bt_remote_event(DaemonEvent::Dictation {
            text: "超级马里奥".into(),
            session_id: Some(first_session),
        });
        assert_eq!(app.keyboard.as_ref().unwrap().text, "超级马里奥");

        // Delayed dictation result from previous session MUST NOT populate a newly opened field.
        app.keyboard = Some(Keyboard::passphrase("Wi-Fi".into(), "HomeNet".into()));
        app.handle_bt_remote_event(DaemonEvent::Dictation {
            text: "stale search".into(),
            session_id: Some(first_session),
        });
        assert_eq!(app.keyboard.as_ref().unwrap().text, "");

        let _ = std::fs::remove_dir_all(prefix);
    }

    /// Presses the directions the open request dialog shows, each once, as the person does.
    fn enter_sequence(app: &mut App) {
        let keys = app.confirm.challenge.as_ref().expect("a request is asked about").sequence.keys();
        for key in keys {
            let action = match key {
                confirm::Direction::Up => Action::Up,
                confirm::Direction::Down => Action::Down,
                confirm::Direction::Left => Action::Left,
                confirm::Direction::Right => Action::Right,
            };
            app.dialog_input(&press(action));
            assert!(app.dialog.is_some(), "a right direction keeps it open");
        }
    }

    fn install_request(target: &str) -> confirm::InstallRequest {
        confirm::InstallRequest {
            action: confirm::Action::Install,
            requester_id: "io.gizlet.emulation-center".into(),
            requester_name: "Emulation Center".into(),
            target_key: format!("github.com/gizlet/{}", target.to_lowercase()),
            target_name: target.into(),
            version: "1.20.0".into(),
            size_bytes: 52 << 20,
            detail: None,
        }
    }

    #[test]
    fn the_launcher_asks_about_installs_apps_left_for_it() {
        let prefix = test_prefix("confirm-asks");
        let queue = confirm::queue_dir(&prefix);
        let retroarch = confirm::defer(&queue, &install_request("RetroArch")).unwrap();
        let ppsspp = confirm::defer(&queue, &install_request("PPSSPP")).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        // A press made before it showed, here A to open something, does not answer it.
        app.update(&press(Action::A), 0.01);
        assert!(app.dialog.is_some() && retroarch.exists() && app.store.job_for_id("io.gizlet.retroarch").is_none());
        app.update(&Input::default(), 0.01);

        // The oldest first, as a dialog: who asks, what, the version and size, and the sequence to press.
        let dialog = app.dialog.as_ref().expect("the request is asked about");
        let arrows = app.confirm.challenge.as_ref().unwrap().sequence.arrows();
        assert_eq!(dialog.title, format!("{} {}", T::ConfirmInstallTitle.fmt(app.lang(), &["Emulation Center", "RetroArch", "v1.20.0", "52.0 MB"]),
            T::ConfirmInstallPrompt.fmt(app.lang(), &[&arrows])));
        assert!(matches!(&dialog.buttons[..], [(_, DialogAction::ConfirmInstall(a)), (_, DialogAction::ConfirmDecline(b))] if *a == retroarch && *b == retroarch));
        assert_eq!(dialog.focus, 0);

        // B cancels: the request goes, the app may ask again, and the next one is asked about.
        app.dialog_input(&press(Action::B));
        assert!(app.dialog.is_none() && !retroarch.exists());
        assert!(!confirm::locked_out(&queue, "io.gizlet.emulation-center"), "a plain B carries no penalty");
        app.update(&Input::default(), CONFIRM_REFRESH as f32);
        let dialog = app.dialog.as_ref().expect("the next request is asked about");
        assert!(dialog.title.contains("PPSSPP"), "{}", dialog.title);

        // The sequence, then A, installs: the request stays until the Store's queue has it, and is
        // not asked again meanwhile.
        enter_sequence(&mut app);
        app.dialog_input(&press(Action::A));
        assert!(app.dialog.is_none());
        assert!(ppsspp.exists() && app.confirm.asked.contains(&ppsspp));
        app.update(&Input::default(), CONFIRM_REFRESH as f32);
        assert!(app.dialog.is_none(), "an accepted request is not asked about again");

        // Kids mode installs nothing: what waits is refused.
        let later = confirm::defer(&queue, &install_request("SuperTux")).unwrap();
        app.kids = true;
        app.update(&Input::default(), CONFIRM_REFRESH as f32);
        assert!(app.dialog.is_none() && !later.exists());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn an_app_cannot_answer_its_own_request_by_pressing_a() {
        let prefix = test_prefix("confirm-injected");
        let queue = confirm::queue_dir(&prefix);
        let other = confirm::InstallRequest { requester_id: "io.gizlet.other".into(), requester_name: "Other".into(), ..install_request("PPSSPP") };
        let first = confirm::defer(&queue, &install_request("RetroArch")).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.update(&Input::default(), 0.01);
        // A alone, as an app writing presses into a controller would send it: nothing is installed,
        // and the app that asked is kept out until the next boot.
        app.dialog_input(&press(Action::A));
        assert!(app.dialog.is_none() && !first.exists() && app.store.job_for_id("io.gizlet.retroarch").is_none());
        assert!(confirm::locked_out(&queue, "io.gizlet.emulation-center"));
        assert_eq!(app.toasts.last().map(|t| t.text.clone()), Some(T::ConfirmInstallWrong.fmt(app.lang(), &["Emulation Center"])));
        // It asking again is dropped unasked; another app still gets asked, with a sequence of its own.
        let again = confirm::defer(&queue, &install_request("SuperTux")).unwrap();
        let asks = confirm::defer(&queue, &other).unwrap();
        app.update(&Input::default(), CONFIRM_REFRESH as f32);
        assert!(!again.exists(), "a kept-out app's request goes unasked");
        let challenge = app.confirm.challenge.as_ref().expect("the other app is asked");
        assert_eq!(challenge.path, asks);
        // A wrong direction declines too; an arrow held down does not count twice.
        let [right, second, _] = challenge.sequence.keys();
        let wrong = [confirm::Direction::Up, confirm::Direction::Down, confirm::Direction::Left, confirm::Direction::Right]
            .into_iter().find(|d| *d != second && *d != right).unwrap();
        let action = |d: confirm::Direction| match d {
            confirm::Direction::Up => Action::Up,
            confirm::Direction::Down => Action::Down,
            confirm::Direction::Left => Action::Left,
            confirm::Direction::Right => Action::Right,
        };
        let held = Input {
            pressed: vec![action(right)],
            repeated: Vec::new(),
            held: vec![action(right)],
            text: Vec::new(),
        };
        app.dialog_input(&held);
        app.dialog_input(&held);
        assert!(app.dialog.is_some(), "the repeat of a held arrow is not a second press");
        app.dialog_input(&press(action(wrong)));
        assert!(app.dialog.is_none() && !asks.exists() && confirm::locked_out(&queue, "io.gizlet.other"));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn a_request_the_broker_defers_is_the_one_the_launchers_dialog_asks_about() {
        use gizlet_launcher::cli::{request_install, Requested};
        let prefix = test_prefix("confirm-broker");
        let library = gizlet_launcher::apps::Library::new(prefix.clone());
        // The broker's CLI, without an overlay to ask on: the request waits, and nothing is queued yet.
        let request = install_request("RetroArch");
        let dev = Some(gizlet_launcher::store::Channel::Dev);
        let answer = request_install(&library, &request, dev, || panic!("queued before anyone was asked"));
        assert_eq!(answer, Ok(Requested::Waiting));
        let waiting = confirm::pending(&confirm::queue_dir(&prefix));
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].request, request);
        assert_eq!(waiting[0].channel, dev, "the dialog installs from the channel the app asked for");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&confirm::queue_dir(&prefix)), mode(&waiting[0].path)), (0o700, 0o600));
        }
        // The same app asking again before anyone answered replaces its request.
        assert_eq!(request_install(&library, &request, dev, || panic!("queued twice")), Ok(Requested::Waiting));
        assert_eq!(confirm::pending(&confirm::queue_dir(&prefix)).len(), 1);
        // The Launcher, back on screen, asks about exactly that request.
        let mut app = App::with_prefix(prefix.clone(), None);
        app.update(&Input::default(), 0.01);
        let dialog = app.dialog.as_ref().expect("the broker's request is asked about");
        assert!(dialog.title.starts_with(&T::ConfirmInstallTitle.fmt(app.lang(), &["Emulation Center", "RetroArch", "v1.20.0", "52.0 MB"])));
        assert!(matches!(&dialog.buttons[0].1, DialogAction::ConfirmInstall(path) if *path == waiting[0].path));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn gizlets_below_their_minimum_need_an_update_and_home_updates_them_all() {
        use gizlet_launcher::store::{Minimum, Origin};
        let prefix = test_prefix("needs-update");
        let (old, current) = ("dev.example.old", "dev.example.current");
        install_app(&prefix, old);
        install_app(&prefix, current);
        let mut app = App::with_prefix(prefix.clone(), None);
        app.home_row = HomeRow::Tiles;
        let package = |app: &App, id: &str| app.apps.iter().find(|p| p.id() == id).unwrap().clone();
        assert!(app.needing_update().is_empty() && !app.needs_update_banner());

        // Both 1.0.0 from the Store: below 1.1.0, at 1.0.0.
        for (id, minimum) in [(old, "1.1.0"), (current, "1.0.0")] {
            let repo = format!("github.com/example/{id}");
            app.store.origins.insert(id.into(), Origin { repo: repo.clone(), version: "1.0.0".into(), ..Origin::default() });
            app.store.minimums.insert(id.into(), Minimum { repo, version: minimum.into() });
        }
        assert_eq!(app.needs_update(&package(&app, old)), Some("1.1.0"));
        assert_eq!(app.needs_update(&package(&app, current)), None, "at the minimum");
        app.store.minimums.get_mut(current).unwrap().version = "0.9.3".into();
        assert_eq!(app.needs_update(&package(&app, current)), None, "above it");
        assert!(app.needs_update_id(old) && !app.needs_update_id(current));
        // A copy from a file, or from another repository, is not the Store's to update.
        app.store.origins.get_mut(old).unwrap().repo = "github.com/someone/else".into();
        assert_eq!(app.needs_update(&package(&app, old)), None);
        app.store.origins.get_mut(old).unwrap().repo = format!("github.com/example/{old}");
        // Its details say so.
        let mut items = Vec::new();
        app.package_heading(&mut items, &package(&app, old));
        assert!(items.iter().any(|item| item.label == app.t(T::NeedsUpdate)));

        assert_eq!(app.needing_update().iter().map(|p| p.id()).collect::<Vec<_>>(), [old]);
        assert!(app.needs_update_banner());
        assert_eq!(app.needs_update_text(), T::NeedsUpdateOne.fmt(app.lang(), &[old]));

        app.update_needs_update();
        app.notice_presented(false);
        assert!(!app.needs_update.shown);
        app.notice_presented(true);
        assert!(app.needs_update.shown);
        // Exercise the current shelf input handler as well as the legacy Home model.
        app.redesigned_home_input(&[Action::Up]);
        assert_eq!(app.home_row, HomeRow::Banner);
        app.redesigned_home_input(&[Action::B]);
        assert_eq!(app.home_row, HomeRow::Tiles);
        assert!(!app.needs_update_banner());
        app.home_input(&press(Action::Up));
        assert_eq!(app.home_row, HomeRow::Tiles, "nothing to reach once it is put away");

        // Update All queues the updates the check found, and says which have none yet.
        app.needs_update.dismissed = false;
        app.store.minimums.get_mut(current).unwrap().version = "2.0.0".into();
        app.store.checked = true;
        app.store.updates = vec![serde_json::from_value(serde_json::json!({
            "repo": format!("github.com/example/{old}"), "repository_id": 1, "id": old, "installed": "1.0.0", "status": "update",
            "version": "1.1.0", "tag": "v1.1.0", "kind": "app", "min_unprivileged": "1.1.0",
            "package": { "file": "x.gzl", "target": apps::device_target(), "tier": "lite", "size": 1, "sha256": "1".repeat(64), "url": "http://127.0.0.1:9/x.gzl" },
        })).unwrap()];
        let separator = if app.lang() == Language::ZhCn { "、" } else { ", " };
        // In the shelf's order.
        let names: Vec<&str> = app.needing_update().iter().map(|p| p.id()).collect();
        assert_eq!(names.len(), 2);
        assert_eq!(app.needs_update_text(), T::NeedsUpdateMany.fmt(app.lang(), &["2", &names.join(separator)]));
        app.home_input(&press(Action::Up));
        assert_eq!(app.home_row, HomeRow::Banner);
        app.home_input(&press(Action::A));
        assert_eq!(app.home_row, HomeRow::Tiles);
        assert!(!app.needs_update_banner());
        assert!(app.store.job_for_id(old).is_some(), "its update is queued");
        assert!(app.store.job_for_id(current).is_none());
        let toasts: Vec<&str> = app.toasts.iter().map(|t| t.text.as_str()).collect();
        assert!(toasts.contains(&app.t(T::StoreUpdateQueued)), "{toasts:?}");
        assert!(toasts.contains(&T::NeedsUpdateNoneYet.fmt(app.lang(), &[current]).as_str()), "{toasts:?}");

        // Kids mode has no Store: nothing says Needs update there.
        app.kids = true;
        assert_eq!(app.needs_update(&package(&app, old)), None);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn bt_remote_swap_ab_follows_resolved_input_config_over_saved_setting() {
        let prefix = test_prefix("bt-remote-swap-override");
        let lib = Library::new(prefix.clone());
        let settings_path = crate::settings::settings_path(lib.profile());
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();

        // Case 1: saved swap_ab=false, GIZLET_INPUT_CONFIG maps A->south, B->east (swapped).
        Settings { swap_ab: false, ..Settings::default() }.save(&settings_path).unwrap();
        let swapped_cfg = gizlet_device_input::InputConfig::parse(
            r#"{"version":1,"gamepad":{"a":["south"],"b":["east"]}}"#,
        )
        .unwrap();
        let (ipc1, rx1, _ev1) = BtRemoteClient::loopback_for_test();
        let mut app1 = App::with_prefix_and_input(prefix.clone(), None, &swapped_cfg, ipc1);
        assert!(app1.swap_ab_hints);
        assert_eq!(rx1.try_recv().ok(), Some(DaemonCommand::SetSwapAb { swap_ab: true }));

        // Toggling ItemId::SwapAb flips saved setting, while file mapping keeps override=true.
        app1.activate(&Item::new(ItemId::SwapAb, "", ItemValue::Toggle(false)));
        assert!(app1.settings.swap_ab);
        assert!(app1.swap_ab_hints);
        assert!(rx1.try_recv().is_err());

        // Case 2: saved swap_ab=true, GIZLET_INPUT_CONFIG maps A->east, B->south (not swapped).
        Settings { swap_ab: true, ..Settings::default() }.save(&settings_path).unwrap();
        let default_order_cfg = gizlet_device_input::InputConfig::parse(
            r#"{"version":1,"gamepad":{"a":["east"],"b":["south"]}}"#,
        )
        .unwrap();
        let (ipc2, rx2, _ev2) = BtRemoteClient::loopback_for_test();
        let mut app2 = App::with_prefix_and_input(prefix.clone(), None, &default_order_cfg, ipc2);
        assert!(!app2.swap_ab_hints);
        assert_eq!(rx2.try_recv().ok(), Some(DaemonCommand::SetSwapAb { swap_ab: false }));
        app2.activate(&Item::new(ItemId::SwapAb, "", ItemValue::Toggle(true)));
        assert!(!app2.settings.swap_ab);
        assert!(!app2.swap_ab_hints);
        assert!(rx2.try_recv().is_err());

        // Case 3: default config without file override follows setting toggles and sync_resolved_swap_ab.
        Settings { swap_ab: false, ..Settings::default() }.save(&settings_path).unwrap();
        let no_file_cfg = gizlet_device_input::InputConfig::default();
        let (ipc3, rx3, _ev3) = BtRemoteClient::loopback_for_test();
        let mut app3 = App::with_prefix_and_input(prefix.clone(), None, &no_file_cfg, ipc3);
        assert!(!app3.swap_ab_hints);
        assert_eq!(rx3.try_recv().ok(), Some(DaemonCommand::SetSwapAb { swap_ab: false }));
        app3.activate(&Item::new(ItemId::SwapAb, "", ItemValue::Toggle(false)));
        assert!(app3.swap_ab_hints);
        assert_eq!(rx3.try_recv().ok(), Some(DaemonCommand::SetSwapAb { swap_ab: true }));
        app3.sync_resolved_swap_ab(false);
        assert!(!app3.swap_ab_hints);
        assert_eq!(rx3.try_recv().ok(), Some(DaemonCommand::SetSwapAb { swap_ab: false }));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn bt_remote_adapter_appeared_tracks_hotplug_transitions_and_ignores_simulated() {
        let mut seen = false;
        assert!(!bt_remote_adapter_appeared(&mut seen, false, false));
        assert!(!seen);

        // Hot-plugging a dongle triggers daemon startup once until unplugged.
        assert!(bt_remote_adapter_appeared(&mut seen, true, false));
        assert!(seen);
        assert!(!bt_remote_adapter_appeared(&mut seen, true, false));
        assert!(seen);

        // Unplugging resets tracking so replugging triggers startup again.
        assert!(!bt_remote_adapter_appeared(&mut seen, false, false));
        assert!(!seen);
        assert!(bt_remote_adapter_appeared(&mut seen, true, false));

        // Simulated snapshots never start the Linux systemd service.
        let mut sim_seen = false;
        assert!(!bt_remote_adapter_appeared(&mut sim_seen, true, true));
        assert!(sim_seen);
    }

    #[test]
    fn games_platform_filters_exclude_runtimes_and_storage_shows_runtimes() {
        let prefix = test_prefix("games-platform-runtimes");
        let target = gizlet_launcher::apps::device_target();

        let install_pkg = |name: &str, m: serde_json::Value, extra: &[(&str, &[u8], u32)]| {
            let mut files: Vec<(&str, Vec<u8>, u32)> = vec![("manifest.json", m.to_string().into_bytes(), 0o100644)];
            for (k, v, mode) in extra {
                files.push((k, v.to_vec(), *mode));
            }
            let lib = Library::new(prefix.clone());
            // Use raw zip helper via apps dir or install `.gzl`
            let (mut out, mut cd) = (Vec::new(), Vec::new());
            let mut sums = String::new();
            for (fname, data, mode) in &files {
                use sha2::{Digest, Sha256};
                let hex: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
                sums.push_str(&format!("{hex}  {fname}\n"));
                let offset = out.len() as u32;
                out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
                out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(fname.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(fname.as_bytes());
                out.extend_from_slice(data);
                cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
                cd.extend_from_slice(&0x0314u16.to_le_bytes());
                cd.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                cd.extend_from_slice(&0u32.to_le_bytes());
                cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
                cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
                cd.extend_from_slice(&(fname.len() as u16).to_le_bytes());
                cd.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
                cd.extend_from_slice(&(mode << 16).to_le_bytes());
                cd.extend_from_slice(&offset.to_le_bytes());
                cd.extend_from_slice(fname.as_bytes());
            }
            let sum_bytes = sums.as_bytes();
            let offset = out.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(sum_bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&(sum_bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&(9u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(b"CHECKSUMS");
            out.extend_from_slice(sum_bytes);
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&0x0314u16.to_le_bytes());
            cd.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(sum_bytes.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(sum_bytes.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(9u16).to_le_bytes());
            cd.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            cd.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(b"CHECKSUMS");
            let cd_off = out.len() as u32;
            out.extend_from_slice(&cd);
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&((files.len() + 1) as u16).to_le_bytes());
            out.extend_from_slice(&((files.len() + 1) as u16).to_le_bytes());
            out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            std::fs::create_dir_all(&prefix).unwrap();
            let p = prefix.join(format!("{name}.gzl"));
            std::fs::write(&p, out).unwrap();
            lib.install(&p).unwrap();
        };

        // Install 1 runtime (shared), 1 native game (omitted platform), 1 NES game, 1 PSP game.
        install_pkg("rt", serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.runtime-retro", "name": "Retro Core",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "rootfs": "rt.sqfs"
        }), &[("rt.sqfs", &[42u8; 4096], 0o100644)]);
        install_pkg("g_native", serde_json::json!({
            "schema": 2, "kind": "app", "id": "dev.example.native-game", "name": "Native",
            "category": "game", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);
        install_pkg("g_nes", serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.nes-game", "name": "NES",
            "category": "game", "platform": "nes", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "runtimes": ["io.gizlet.runtime-retro"], "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);
        install_pkg("g_port", serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.port-game", "name": "Port Game",
            "category": "game", "platform": "port", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);
        install_pkg("g_psp", serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.psp-game", "name": "PSP",
            "category": "game", "platform": "psp", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);
        install_pkg("a_native", serde_json::json!({
            "schema": 2, "kind": "app", "id": "dev.example.native-app", "name": "Native App",
            "category": "app", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);
        install_pkg("a_nes", serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.nes-app", "name": "NES Tracker",
            "category": "app", "platform": "nes", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "runtimes": ["io.gizlet.runtime-retro"], "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);
        install_pkg("a_gb", serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.gb-app", "name": "LSDJ Synth",
            "category": "app", "platform": "gb", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "entry": "bin/run"
        }), &[("bin/run", b"#!/bin/sh\n", 0o100755)]);

        let mut app = App::with_prefix(prefix.clone(), None);
        // Runtimes, emulator ROM apps, and port games never appear in Library or Services grids.
        for page in [Page::Library, Page::Services] {
            app.pages = vec![Page::Home, page];
            assert!(!app.grid_packages().any(|p| p.id() == "io.gizlet.runtime-retro"));
            assert!(!app.grid_packages().any(|p| p.id() == "dev.example.nes-game"));
            assert!(!app.grid_packages().any(|p| p.id() == "dev.example.port-game"));
            assert!(!app.grid_packages().any(|p| p.id() == "dev.example.gb-app"));
            assert!(!app.grid_packages().any(|p| p.id() == "dev.example.psp-game"));
        }

        // Unified Library merges native Games + Apps (only 1 visible platform, so platform bar hides).
        app.open_library();
        assert!(app.installed_library_platforms().is_empty());
        assert_eq!(app.library_platform, PlatformFilter::All);
        let native_ids: Vec<_> = app.grid_packages().map(|p| p.id()).collect();
        assert_eq!(native_ids.len(), 2);
        assert!(native_ids.contains(&"dev.example.native-game"));
        assert!(native_ids.contains(&"dev.example.native-app"));

        // ReturnPage preserves library_tag and redesigned Home navigation,
        // and accepts legacy JSON without them.
        app.apps.iter_mut().find(|a| a.id() == "dev.example.native-game").unwrap().manifest.tags = vec!["action".into()];
        app.library_tag = Some("action");
        let native_idx = app
            .home_installed_platform_indices()
            .iter()
            .position(|&pi| crate::assets::PLATFORMS[pi].key == "native")
            .unwrap();
        app.redesign.home_view = HomeView::Platforms;
        app.redesign.home_platform = Some("native");
        app.redesign.home_plat_sel = native_idx;
        app.redesign.home_filter = redesign::HomeFilter {
            kind: crate::storefront::StoreKind::Game,
            tags: 1,
            sort: 1,
            cols: 4,
        };
        app.redesign.home_grid_sel = 0;
        let saved = app.return_page();
        let saved_json = serde_json::to_string(&saved).unwrap();
        let mut restored = App::with_prefix(prefix.clone(), None);
        restored.apps.iter_mut().find(|a| a.id() == "dev.example.native-game").unwrap().manifest.tags = vec!["action".into()];
        assert!(restored.restore_page(serde_json::from_str(&saved_json).unwrap()));
        assert_eq!(restored.library_platform, PlatformFilter::All);
        assert_eq!(restored.library_tag, Some("action"));
        assert_eq!(restored.redesign.home_view, HomeView::Platforms);
        assert_eq!(restored.redesign.home_platform, Some("native"));
        assert_eq!(restored.redesign.home_filter.cols, 4);
        assert_eq!(restored.redesign.home_filter.sort, 1);
        assert_eq!(restored.redesign.home_filter.tags, 1);
        assert_eq!(restored.redesign.home_filter.kind, crate::storefront::StoreKind::Game);

        let mut legacy_val: serde_json::Value = serde_json::from_str(&saved_json).unwrap();
        legacy_val.as_object_mut().unwrap().remove("library_platform");
        legacy_val.as_object_mut().unwrap().remove("library_tag");
        legacy_val.as_object_mut().unwrap().remove("redesign");
        let legacy_parsed: ReturnPage = serde_json::from_value(legacy_val).unwrap();
        let mut legacy_restored = App::with_prefix(prefix.clone(), None);
        assert!(legacy_restored.restore_page(legacy_parsed));
        assert_eq!(legacy_restored.library_platform, PlatformFilter::All);
        assert_eq!(legacy_restored.library_tag, None);
        assert_eq!(legacy_restored.redesign.home_view, HomeView::Shelf);

        // Settings -> Storage displays Runtimes summary + runtime row with dependent ID.
        let mut snap = crate::system::probe(std::env::temp_dir());
        snap.storage = Some(Storage { total: 10 << 30, used: 5 << 30, available: 5 << 30 });
        app.snapshot = Some(snap);
        let storage_items = app.settings_items(Category::Storage);
        assert!(storage_items.iter().any(|item| item.id == ItemId::OpenRuntimes && item.value == ItemValue::Button));
        let runtime_items = app.settings_items(Category::Runtimes);
        assert!(runtime_items.iter().any(|item| item.label.contains("Retro Core")));

        // Direct Store install of a runtime summary propagates Kind::Runtime (not Kind::App).
        let runtime_summary: gizlet_launcher::store::Summary = serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/runtime-new",
            "id": "io.gizlet.runtime-new",
            "name": "New Runtime",
            "kind": "runtime"
        }))
        .unwrap();
        app.store_offer_for("github.com/gizlet/runtime-new", &runtime_summary, Offer::Install(gizlet_launcher::store::Channel::Stable));
        assert!(app.dialog.is_none());
        assert_eq!(app.store.last_install_kind, Some(apps::Kind::Runtime));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn launchers_have_a_home_platform_card_of_their_own() {
        let prefix = test_prefix("launcher-card");
        let (game, shelf, sideloaded) = ("dev.example.game", "dev.example.shelf", "dev.example.sideloaded-home");
        for id in [game, shelf, sideloaded] {
            install_app(&prefix, id);
        }
        let mut app = App::with_prefix(prefix.clone(), None);
        let keys = |app: &App| -> Vec<&'static str> {
            app.home_installed_platform_indices().iter().map(|&pi| crate::assets::PLATFORMS[pi].key).collect()
        };
        let card = |app: &mut App, key: &'static str| -> Vec<String> {
            assert!(keys(app).contains(&key));
            app.redesign.home_view = HomeView::Platforms;
            app.redesign.home_platform = Some(key);
            let mut ids: Vec<String> = app.home_filtered_apps().iter().map(|pkg| pkg.id().to_string()).collect();
            ids.sort();
            ids
        };
        assert_eq!(keys(&app), ["native"], "no Launchers card without a launcher");

        // From the Store: its tags come with the install.
        app.store.origins.insert(shelf.into(), serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/shelf-launcher", "category": "app", "tags": ["launcher"],
            "version": "1.0.0", "tag": "v1.0.0", "sha256": "0"
        })).unwrap());
        assert_eq!(keys(&app), ["native", crate::assets::LAUNCHER_CARD]);
        assert_eq!(card(&mut app, crate::assets::LAUNCHER_CARD), [shelf]);
        assert_eq!(card(&mut app, "native"), [game, sideloaded], "Native leaves launchers out");

        // Sideloaded: the manifest's tags, legacy aliases too.
        app.apps.iter_mut().find(|a| a.id() == sideloaded).unwrap().manifest.tags = vec!["home-screen".into()];
        assert_eq!(card(&mut app, crate::assets::LAUNCHER_CARD), [shelf, sideloaded]);
        assert_eq!(app.home_platform_count(crate::assets::LAUNCHER_CARD), 2);
        assert_eq!(app.home_platform_count("native"), 1);
        app.store.origins.get_mut(shelf).unwrap().tags = Some(vec![]);
        app.apps.iter_mut().find(|a| a.id() == shelf).unwrap().manifest.tags = vec!["launcher".into()];
        assert_eq!(card(&mut app, crate::assets::LAUNCHER_CARD), [sideloaded], "cleared Store tags win");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_launcher_card_is_available_before_install_and_has_no_extra_tag_drawer() {
        let prefix = test_prefix("launcher-store-filter");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.pages = vec![Page::Store];
        app.store.section = storefront::StoreSection::Platforms;
        app.store.store_platform = crate::assets::PLATFORMS.iter().position(|p| p.key == "launcher");
        assert!(app.store.on_launcher_card());
        app.redesigned_store_input(&[Action::X]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.store.section = storefront::StoreSection::Platforms;
        app.store.store_platform = Some(0);
        app.redesigned_store_input(&[Action::X]);
        assert_eq!(app.redesign.drawer, Drawer::StoreFilter);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn a_launcher_alone_makes_the_platform_picker_reachable_and_restorable() {
        let prefix = test_prefix("only-launcher");
        install_app(&prefix, "dev.example.home");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps[0].manifest.permissions = vec!["apps.read".into()];
        assert!(!app.home_has_platforms(), "Home Shelf never appends a By Platform utility card");
        app.apps[0].manifest.tags = vec!["launcher".into()];
        assert!(!app.home_has_platforms(), "Home Shelf stays pure recent apps without By Platform card");
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);
        assert_eq!(app.home_shelf_len(), 1);
        // Saved legacy HomeView::Platforms state remains restorable without breaking older sessions.
        app.redesign.home_view = HomeView::Platforms;
        app.redesign.home_platform = Some(crate::assets::LAUNCHER_CARD);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some("dev.example.home"));
        let saved = app.return_redesign();
        app.redesign.home_view = HomeView::Shelf;
        app.restore_redesign(saved);
        assert_eq!(app.redesign.home_view, HomeView::Platforms);
        assert_eq!(app.redesign.home_platform, Some(crate::assets::LAUNCHER_CARD));
        install_app(&prefix, "dev.example.native");
        let native = app.library.scan().into_iter().find(|a| a.id() == "dev.example.native").unwrap();
        app.apps.push(native);
        app.apps_revision += 1;
        assert_eq!(app.home_installed_platform_indices().len(), 2);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some("dev.example.home"));
        let saved = app.return_redesign();
        app.redesigned_home_input(&[Action::Y]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.restore_redesign(saved);
        assert_eq!(app.redesign.home_plat_sel, 1);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some("dev.example.home"));
        app.apps.clear();
        assert!(!app.home_has_platforms());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn package_tag_mask_honors_explicitly_cleared_store_tags_over_manifest_tags() {
        let prefix = test_prefix("cleared-store-tags");
        install_app(&prefix, "dev.example.tagged");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps[0].manifest.tags = vec!["puzzle".into()];

        let puzzle_bit = 1u32 << tag_index("puzzle", apps::Kind::App).unwrap();
        let action_bit = 1u32 << tag_index("action", apps::Kind::App).unwrap();
        // 1. Sideloaded (no Origin): falls back to manifest.tags.
        assert_eq!(app.package_tag_mask(&app.apps[0]), puzzle_bit);

        // 2. Store origin without tag metadata (`tags: None`, e.g. pre-tags install): falls back to manifest.tags.
        app.store.origins.insert(
            "dev.example.tagged".into(),
            gizlet_launcher::store::Origin { repo: "github.com/gizlet/tagged".into(), tags: None, ..Default::default() },
        );
        assert_eq!(app.package_tag_mask(&app.apps[0]), puzzle_bit);

        // 3. Store origin with authoritative tags overrides manifest.tags.
        app.store.origins.get_mut("dev.example.tagged").unwrap().tags = Some(vec!["action".into()]);
        assert_eq!(app.package_tag_mask(&app.apps[0]), action_bit);

        // 4. Store origin with explicitly cleared tags (`Some([])`) does NOT fall back to manifest.tags.
        app.store.origins.get_mut("dev.example.tagged").unwrap().tags = Some(Vec::new());
        assert_eq!(app.package_tag_mask(&app.apps[0]), 0);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn origin_platform_backfill_enables_platform_bar_and_empty_tag_drawer_opens_cleanly() {
        let prefix = test_prefix("origin-platform-and-backfill");
        install_app(&prefix, "dev.example.native");
        install_app(&prefix, "dev.example.legacy-pm");
        let mut app = App::with_prefix(prefix.clone(), None);

        // Both manifests lack `platform` and `tags`; Store origin initially lacks both (pre-v0.12 install).
        app.store.origins.insert(
            "dev.example.legacy-pm".into(),
            gizlet_launcher::store::Origin { repo: "gizlet.io/idy/stardew".into(), ..Default::default() },
        );
        assert!(app.installed_library_platforms().is_empty());
        assert!(app.needs_origin_metadata_backfill());

        // Even when per-boot `updates-checked` is already true (OTA restart), backfill still wants a check when online.
        let mut online = crate::system::probe(prefix.clone());
        online.simulated = false;
        online.network = vec![gizlet_launcher::network::Link {
            name: "wlan0".into(),
            kind: gizlet_launcher::network::Kind::Wifi,
            addresses: vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 5))],
            connection: 1,
        }];
        app.snapshot = Some(online);
        app.needs_update.checked = true;
        assert!(app.should_auto_check_updates(60.0), "OTA restart with missing Origin metadata must still run backfill");

        // Pressing X on Library with 0 tags still opens the Tag drawer (showing All + syncing/empty state).
        app.open_library();
        app.grid_input(&press(Action::X));
        assert!(app.tag_drawer_open);
        assert_eq!(app.tag_drawer_focus, 0);

        // Once `/v1/updates` backfills `platform` and `tags`, the open drawer stays open & populates.
        let origin = app.store.origins.get_mut("dev.example.legacy-pm").unwrap();
        origin.platform = Some("native".into());
        origin.tags = Some(vec!["rpg".into(), "simulation".into()]);
        app.store.checked = true;
        app.update_needs_update();
        app.converge_library_filters();
        assert!(!app.needs_origin_metadata_backfill());
        assert!(!app.should_auto_check_updates(60.0), "no repeat backfill after store.checked completes");
        assert!(app.tag_drawer_open);
        assert_eq!(app.available_tags_on(Page::Library), vec![("rpg", 1), ("simulation", 1)]);

        // Selecting row 1 ("rpg") filters to the game and closes the drawer.
        app.grid_input(&press(Action::Down));
        app.grid_input(&press(Action::A));
        assert!(!app.tag_drawer_open);
        assert_eq!(app.library_tag, Some("rpg"));
        assert_eq!(app.grid_packages().map(|p| p.id()).collect::<Vec<_>>(), ["dev.example.legacy-pm"]);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn sound_settings_local_output_priority_chain() {
        let prefix = test_prefix("sound-local-priority");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut snap = crate::system::probe(prefix.clone());

        // Clear BT audio speaker so local output displays.
        snap.bluetooth = Ok(BtState {
            adapter: None,
            audio_ready: true,
            active_sink: None,
            devices: vec![],
        });
        snap.local_audio = Some(LocalAudioOutput::Speaker);
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Sound);
        assert!(items.contains(&Item::info(app.t(T::AudioOutput), app.t(T::AudioOutputSpeaker))));

        // Headphones take precedence over speaker when jack switch / mixer reports HP.
        snap.local_audio = Some(LocalAudioOutput::Headphones);
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Sound);
        assert!(items.contains(&Item::info(app.t(T::AudioOutput), app.t(T::AudioOutputHeadphones))));

        // Attached USB Audio headset takes precedence over onboard speaker/headphones
        // and triggers an audio_reset on snapshot transition.
        let mut usb_snap = snap.clone();
        usb_snap.usb_audio = Some(gizlet_launcher::usb_audio::UsbAudioCard {
            card: 1,
            id: "Audio".into(),
            usbid: "3302:29e3".into(),
            name: "Moondrop USB Audio".into(),
            playback_device: 0,
            capture_device: Some(0),
        });
        app.on_event(Event::Snapshot(Box::new(usb_snap.clone())));
        assert!(app.take_audio_reset(), "attaching USB audio triggers sound player reset");
        assert!(!app.take_audio_reset());
        let items = app.settings_items(Category::Sound);
        assert!(items.contains(&Item::info(app.t(T::AudioOutput), "USB · Moondrop USB Audio")));
        assert!(!items.contains(&Item::info(app.t(T::AudioOutput), app.t(T::AudioOutputHeadphones))));

        // Unplugging USB Audio also triggers audio_reset and falls back to local output.
        let mut unplugged_snap = usb_snap.clone();
        unplugged_snap.usb_audio = None;
        app.on_event(Event::Snapshot(Box::new(unplugged_snap)));
        assert!(app.take_audio_reset(), "unplugging USB audio triggers sound player reset");
        let items = app.settings_items(Category::Sound);
        assert!(items.contains(&Item::info(app.t(T::AudioOutput), app.t(T::AudioOutputHeadphones))));

        // Re-attach USB Audio, then connect Bluetooth A2DP speaker: BT wins over USB.
        app.on_event(Event::Snapshot(Box::new(usb_snap.clone())));
        let _ = app.take_audio_reset();

        // Active Bluetooth A2DP speaker takes precedence over USB Audio and built-in outputs.
        let mut bt_snap = usb_snap;
        bt_snap.bluetooth = Ok(BtState {
            adapter: None,
            audio_ready: true,
            active_sink: Some(crate::system::ActiveBtAudio {
                sink_name: "bluez_output.11_22_33_44_55_66.1".into(),
                mac: "11:22:33:44:55:66".into(),
                codec: None,
                sample_rate: None,
            }),
            devices: vec![BtDevice {
                address: "11:22:33:44:55:66".into(),
                name: "Soundcore 2".into(),
                kind: DeviceKind::Speaker,
                paired: true,
                trusted: true,
                connected: true,
                audio_output: true,
                has_name: true,
                ..BtDevice::default()
            }],
        });
        app.snapshot = Some(bt_snap.clone());
        let items = app.settings_items(Category::Sound);
        assert!(items.contains(&Item::info(app.t(T::AudioOutput), "Soundcore 2")));
        assert!(!items.contains(&Item::info(app.t(T::AudioOutput), "USB · Moondrop USB Audio")));
        assert!(!items.contains(&Item::info(app.t(T::AudioOutput), app.t(T::AudioOutputHeadphones))));

        // Missing PipeWire base system displays AudioNeedsReflash notice in Settings -> Sound.
        let mut legacy_snap = bt_snap;
        legacy_snap.audio_ready = false;
        app.snapshot = Some(legacy_snap);
        let items = app.settings_items(Category::Sound);
        assert!(items.contains(&Item::notice(app.t(T::AudioNeedsReflash), app.t(T::AudioNeedsReflashBody))));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ota_needs_reflash_renders_notice_without_download_button() {
        let prefix = test_prefix("ota-needs-reflash");
        let mut app = App::with_prefix(prefix.clone(), None);
        let snap = crate::system::probe(prefix.clone());
        app.snapshot = Some(snap);
        let (send, work) = mpsc::channel();
        app.updates = Some(Updates {
            installed: Some(installed()),
            work: Some(work),
            state: UpdateState::Checking,
            ..Updates::default()
        });
        send.send(UpdateEvent::Checked(Ok(ota::CheckOutcome::NeedsReflash {
            tag: "v0.24.0".into(),
            required_protocol: 4,
        })))
        .unwrap();
        assert!(app.updates.as_mut().unwrap().poll().changed);
        let items = app.settings_items(Category::System);
        let expected_title = T::OtaNeedsReflash.fmt(app.lang(), &["v0.24.0"]);
        assert!(items.contains(&Item::notice(expected_title, app.t(T::OtaNeedsReflashBody))));
        assert!(!items.iter().any(|i| i.id == ItemId::InstallUpdate));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn usb_settings_displays_route_and_vbus_rows() {
        use gizlet_launcher::diagnostics::{
            BoardModel,
            usb_route::{RegulatorStatus, UsbRouteReport, UsbRouteTarget},
        };

        let prefix = test_prefix("usb-route-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut snap = crate::system::probe(prefix.clone());
        snap.usb_route = Some(UsbRouteReport {
            board: BoardModel::R36Max2,
            has_usb_route_driver: true,
            has_wifi_power_driver: false,
            internal_wifi_forced: Some(true),
            route_target: UsbRouteTarget::InternalWifi,
            select_gpio: None,
            vbus: RegulatorStatus {
                found: true,
                name: "vcc_host".into(),
                state: Some("disabled".into()),
                enabled: Some(false),
                microvolts: Some(5_000_000),
                num_users: Some(0),
            },
            internal_wifi_usb: None,
            external_otg_devices: vec![],
            iwd_active: Some(true),
        });
        app.snapshot = Some(snap);
        let items = app.settings_items(Category::Usb);
        assert!(items.iter().any(|i| i.label == app.t(T::UsbRoute)));
        assert!(items.iter().any(|i| i.label == app.t(T::UsbVbus)));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn display_test_cycles_patterns_adjusts_brightness_toggles_hud_and_exits() {
        let prefix = test_prefix("display-test-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, _requests) = System::for_test();
        app.system = system;
        let mut snap = crate::system::probe(prefix.clone());
        snap.brightness = Ok(0.5);
        app.snapshot = Some(snap);

        app.push(Page::Settings);
        app.activate(&Item::new(ItemId::HardwareDiagnostics, "", ItemValue::Button));
        assert_eq!(app.page(), Page::Diagnostics);
        app.diagnostics.focus = app
            .diagnostics
            .rows()
            .iter()
            .position(|r| *r == DiagnosticsRow::QuickJump(DiagQuickJump::DisplayTest))
            .unwrap();
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::DisplayTest);
        assert_eq!(app.display_test.pattern, DisplayPattern::Red);
        assert!(app.display_test.show_hud);
        assert!(app.animating());

        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.display_test.pattern, DisplayPattern::Green);
        app.update(&press(Action::Left), 0.016);
        assert_eq!(app.display_test.pattern, DisplayPattern::Red);
        app.update(&press(Action::Left), 0.016);
        assert_eq!(app.display_test.pattern, DisplayPattern::PixelGrid);
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.display_test.pattern, DisplayPattern::Red);
        for expected in [
            DisplayPattern::Green,
            DisplayPattern::Blue,
            DisplayPattern::White,
            DisplayPattern::Black,
            DisplayPattern::DarkGray,
            DisplayPattern::MidGray,
            DisplayPattern::Grayscale16,
            DisplayPattern::ColorBars,
            DisplayPattern::PixelGrid,
        ] {
            app.update(&press(Action::Right), 0.016);
            assert_eq!(app.display_test.pattern, expected);
        }
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.display_test.pattern, DisplayPattern::Red);

        app.update(&press(Action::R), 0.016);
        assert!((app.snapshot.as_ref().unwrap().brightness.as_ref().unwrap() - 0.55).abs() < 1e-4);
        app.update(&press(Action::L), 0.016);
        assert!((app.snapshot.as_ref().unwrap().brightness.as_ref().unwrap() - 0.50).abs() < 1e-4);

        app.update(&press(Action::X), 0.016);
        assert!(!app.display_test.show_hud);
        assert!(!app.animating());

        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Diagnostics);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn button_test_feedback_cycling_trigger_rumble_and_cleanup_on_exit() {
        use crate::input::{Capabilities, LedPosition, LedZone};

        let prefix = test_prefix("button-test-feedback");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.push(Page::Settings);
        app.activate(&Item::new(ItemId::HardwareDiagnostics, "", ItemValue::Button));
        assert_eq!(app.page(), Page::Diagnostics);
        app.diagnostics.focus = app
            .diagnostics
            .rows()
            .iter()
            .position(|r| *r == DiagnosticsRow::QuickJump(DiagQuickJump::GamepadRumbleLed))
            .unwrap();
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::ButtonTest);

        let caps = Capabilities {
            rumble: true,
            rumble_devices: 1,
            leds: vec![
                LedZone { position: LedPosition::Left, rgb: true, max_levels: 255, writable: true },
                LedZone { position: LedPosition::Right, rgb: true, max_levels: 255, writable: true },
            ],
        };
        app.button_test.enter(caps);
        assert_eq!(app.button_test.rumble_mode, RumbleMode::Short);
        assert_eq!(app.button_test.led_pattern, LedTestPattern::Off);

        // Initial idle step clears LEDs once and leaves rumble idle.
        let init_cmd = app.step_button_test_feedback(0.0, 0.0, false, 0.016);
        assert_eq!(init_cmd.rumble, RumbleCommand::None);
        assert_eq!(init_cmd.led, LedCommand::Clear);

        // Pressing A triggers Short burst, then stops cleanly once expired.
        app.update(&press(Action::A), 0.016);
        let cmd1 = app.step_button_test_feedback(0.0, 0.0, true, 0.016);
        assert!(matches!(cmd1.rumble, RumbleCommand::Set { strong, weak, .. } if strong > 0.8 && weak > 0.5));
        let cmd2 = app.step_button_test_feedback(0.0, 0.0, false, 0.30);
        assert_eq!(cmd2.rumble, RumbleCommand::Stop);

        // Proportional L2 (weak) and R2 (strong) trigger rumble, stopping on release.
        let trig = app.step_button_test_feedback(0.4, 0.75, false, 0.016);
        assert!(matches!(trig.rumble, RumbleCommand::Set { strong, weak, .. } if (strong - 0.75).abs() < 1e-4 && (weak - 0.4).abs() < 1e-4));
        let release = app.step_button_test_feedback(0.0, 0.0, false, 0.016);
        assert_eq!(release.rumble, RumbleCommand::Stop);

        // Y cycles Short -> Pulse -> StrongWeak -> Off -> Short; Off suppresses triggers too.
        app.update(&press(Action::Y), 0.016);
        assert_eq!(app.button_test.rumble_mode, RumbleMode::Pulse);
        app.update(&press(Action::Y), 0.016);
        assert_eq!(app.button_test.rumble_mode, RumbleMode::StrongWeak);
        app.update(&press(Action::Y), 0.016);
        assert_eq!(app.button_test.rumble_mode, RumbleMode::Off);
        let suppressed = app.step_button_test_feedback(1.0, 1.0, true, 0.016);
        assert_eq!(suppressed.rumble, RumbleCommand::None);
        app.update(&press(Action::Y), 0.016);
        assert_eq!(app.button_test.rumble_mode, RumbleMode::Short);

        // X cycles all LED patterns across static colors, ZoneByZone, Marquee, and back to Off.
        let expected = [
            LedTestPattern::Red,
            LedTestPattern::Green,
            LedTestPattern::Blue,
            LedTestPattern::Yellow,
            LedTestPattern::Cyan,
            LedTestPattern::Magenta,
            LedTestPattern::White,
            LedTestPattern::ZoneByZone,
            LedTestPattern::Marquee,
            LedTestPattern::Off,
        ];
        for pat in expected {
            app.update(&press(Action::X), 0.016);
            assert_eq!(app.button_test.led_pattern, pat);
            let step = app.step_button_test_feedback(0.0, 0.0, false, 0.016);
            match pat {
                LedTestPattern::Off => assert_eq!(step.led, LedCommand::Clear),
                LedTestPattern::ZoneByZone | LedTestPattern::Marquee => {
                    assert!(matches!(step.led, LedCommand::SetZones(ref z) if z.len() == 2));
                }
                _ => {
                    let (r, g, b) = pat.static_rgb().unwrap();
                    assert_eq!(step.led, LedCommand::SetAll(r, g, b));
                }
            }
        }

        // Hold B exits ButtonTest cleanly without conflicting with A/X/Y/L2/R2.
        let hold_b = Input { held: vec![Action::B], ..Input::default() };
        app.update(&hold_b, TEST_EXIT_SECONDS + 0.05);
        assert_eq!(app.page(), Page::Diagnostics);
        app.button_test.leave();
        assert_eq!(app.button_test.active_strong, 0.0);
        assert_eq!(app.button_test.active_weak, 0.0);
        assert!(app.button_test.led_preview.is_empty());

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn audio_test_alsa_handoff_parameter_cycling_snapshot_and_restore() {
        use gizlet_launcher::diagnostics::audio::{AlsaDevice, AudioPaths, SampleRate, TestPattern};
        use std::time::{Duration, Instant};

        let prefix = test_prefix("audio-test-ui");
        let mock_root = prefix.join("mock-audio");
        let write_mock = |rel: &str, bytes: &[u8]| {
            let p = mock_root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        };
        write_mock("dt/compatible", b"gameconsole,r36max-1024\0rockchip,rk3326\0");
        write_mock("dt/model", b"R36MAX2 (1024x768)\0");
        write_mock("asound/cards", b" 0 [R36MAX2]: simple-card - R36MAX2\n");
        write_mock("asound/card0/pcm0p/sub0/status", b"closed\n");
        write_mock("asound/card0/pcm0p/sub0/hw_params", b"closed\n");
        write_mock("debug/gpio", b"gpiochip2: GPIOs 64-95, gpio2:\n gpio-86 (|Headphones) in lo IRQ\n");
        write_mock("debug/clk/clk_summary", b"clock enable_cnt prepare_cnt rate\n clk_i2s1_out 0 0 12288000\n");
        write_mock("debug/regmap/0-0020/registers", b"15: 0f\n30: 02\n3d: e0\n40: a5\n47: 40\n");
        write_mock(
            "sys/class/sound/card0/device/rk817-hifi/pmdown_time",
            b"5000\n",
        );
        write_mock("snd_soc_core/pmdown_time", b"5000\n");

        let link_pmdown = mock_root.join("sys/class/sound/card0/device/rk817-hifi/pmdown_time");
        let paths = AudioPaths {
            asound_dir: mock_root.join("asound"),
            sound_class_dir: mock_root.join("sys/class/sound"),
            platform_devices_dir: mock_root.join("sys/devices/platform"),
            debug_gpio: mock_root.join("debug/gpio"),
            clk_summary: mock_root.join("debug/clk/clk_summary"),
            regmap_dir: mock_root.join("debug/regmap"),
            pmdown_time: mock_root.join("snd_soc_core/pmdown_time"),
            compatible: mock_root.join("dt/compatible"),
            model: mock_root.join("dt/model"),
            sys_input: mock_root.join("sys/class/input"),
            proc_bus_input: mock_root.join("proc/bus/input/devices"),
            snapshot_log: prefix.join("device/diagnostics/audio-snapshots.log"),
            wav_temp_dir: mock_root.join("tmp"),
        };

        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.audio_test.set_paths_for_test(paths.clone());
        let mut player = rayui::platform::sound::Player::default();

        // Audio Diagnostics is unified under Settings -> System -> Hardware Diagnostics.
        app.push(Page::Settings);
        app.activate(&Item::new(ItemId::HardwareDiagnostics, "", ItemValue::Button));
        assert_eq!(app.page(), Page::Diagnostics);
        app.diagnostics.focus = app
            .diagnostics
            .rows()
            .iter()
            .position(|r| *r == DiagnosticsRow::QuickJump(DiagQuickJump::AudioRk817))
            .unwrap();
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::AudioTest);
        assert!(!app.return_page().pages.contains(&Page::AudioTest));

        // ALSA handoff pauses UI player BEFORE worker opens AudioDiagSession.
        assert_eq!(app.sync_audio_diag(&mut player), Some(true));
        assert!(app.audio_diag_player_paused());
        assert!(app.audio_test.has_worker());

        let wait_until = |app: &mut App, cond: &dyn Fn(&App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !cond(app) {
                assert!(Instant::now() < deadline, "timed out waiting for audio worker");
                app.update_audio_test();
                std::thread::sleep(Duration::from_millis(15));
            }
        };
        wait_until(&mut app, &|a| a.audio_test.report.is_some());
        assert_eq!(app.audio_test.pmdown_ms, 5000);

        // Parameter cycling across rows.
        let move_to = |app: &mut App, row: AudioTestRow| {
            while app.audio_test.focused_row() != row {
                app.update(&press(Action::Down), 0.016);
            }
        };
        move_to(&mut app, AudioTestRow::Gpio3Pa7);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.audio_test.gpio_override, Gpio3Pa7Override::ForceLo);

        move_to(&mut app, AudioTestRow::Master);
        let vol0 = app.audio_test.master_vol;
        app.update(&press(Action::Left), 0.016);
        assert_eq!(app.audio_test.master_vol, vol0.saturating_sub(5));

        move_to(&mut app, AudioTestRow::Pattern);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.audio_test.pattern, TestPattern::Sine440Hz);

        move_to(&mut app, AudioTestRow::SampleRate);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.audio_test.sample_rate, SampleRate::Hz44100);

        move_to(&mut app, AudioTestRow::AlsaDevice);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.audio_test.alsa_device, AlsaDevice::Hw0_0);

        move_to(&mut app, AudioTestRow::Prewarm);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.audio_test.prewarm_ms, 150);

        move_to(&mut app, AudioTestRow::PmdownTime);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.audio_test.pmdown_ms, 150);
        wait_until(&mut app, &|a| {
            a.audio_test.pmdown_ms == 150
                && std::fs::read_to_string(&link_pmdown).ok().as_deref() == Some("150")
                && std::fs::read_to_string(&paths.pmdown_time).ok().as_deref() == Some("150")
        });

        move_to(&mut app, AudioTestRow::RegmapView);
        app.update(&press(Action::A), 0.016);
        assert!(app.audio_test.regmap_expanded);
        app.update(&press(Action::R), 0.016);
        assert_eq!(app.audio_test.regmap_page, 1);

        // X writes full snapshot to snapshot log and emits toast.
        app.update(&press(Action::X), 0.016);
        wait_until(&mut app, &|a| a.audio_test.last_snapshot.is_some());
        let saved = std::fs::read_to_string(&paths.snapshot_log).unwrap();
        assert!(saved.contains("R36MAX2"));
        assert!(saved.contains("0x47 (APLL_CFG5       ) = 0x40"));
        assert!(!app.toasts.is_empty());

        // Y resets hardware params back to baseline.
        app.update(&press(Action::Y), 0.016);
        wait_until(&mut app, &|a| {
            a.audio_test.pmdown_ms == 5000
                && std::fs::read_to_string(&link_pmdown)
                    .ok()
                    .is_some_and(|s| s.trim() == "5000")
                && std::fs::read_to_string(&paths.pmdown_time)
                    .ok()
                    .is_some_and(|s| s.trim() == "5000")
        });

        // Modify pmdown_time again, verify B stops active playback first without exiting, then B exits and restores.
        app.update(&press(Action::Up), 0.016); // JackService
        app.update(&press(Action::Up), 0.016); // PmdownTime
        app.update(&press(Action::Right), 0.016);
        wait_until(&mut app, &|a| {
            a.audio_test.pmdown_ms == 150
                && std::fs::read_to_string(&link_pmdown).ok().as_deref() == Some("150")
                && std::fs::read_to_string(&paths.pmdown_time).ok().as_deref() == Some("150")
        });

        app.audio_test.set_playing_for_test(true);
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::AudioTest, "B cancels active playback before exiting");
        assert!(!app.audio_test.playing);

        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Diagnostics);
        let close_deadline = Instant::now() + Duration::from_secs(3);
        while app.sync_audio_diag(&mut player) != Some(false) {
            assert!(Instant::now() < close_deadline, "timed out waiting for async audio diag close");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.audio_diag_player_paused());
        assert!(!app.audio_test.has_worker());
        assert_eq!(
            std::fs::read_to_string(&link_pmdown).unwrap().trim(),
            "5000",
            "exiting AudioTest must restore link-level pmdown_time before unpausing player"
        );
        assert_eq!(
            std::fs::read_to_string(&paths.pmdown_time).unwrap().trim(),
            "5000",
            "exiting AudioTest must restore modified hardware before unpausing player"
        );

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn sound_settings_speaker_tuning_and_h700_audio_test_save() {
        use gizlet_launcher::audio_tuning::{
            audio_tuning_path, AudioTuning, AudioTuningCaps, AudioTuningState, LineOutCaps,
            DEFAULT_BOOST_DB, DEFAULT_DIRECT_SPK_HEADROOM_DB,
        };
        use gizlet_launcher::diagnostics::audio::{
            AlsaCard, AudioHardwareReport, MixerState, MixerVolume, PcmSubstreamInfo,
            SimpleMixerControl,
        };
        use gizlet_launcher::diagnostics::BoardModel;

        let prefix = test_prefix("audio-tuning-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        app.settings.language = Language::En;
        app.push(Page::Settings);
        app.focus.category = app.categories().iter().position(|c| *c == Category::Sound).unwrap();
        app.focus.in_content = true;

        // 1. H700 with +12 dB plugin: shows boost bar + Line Out bar, no headroom, no reset at default.
        let h700_board = gizlet_launcher::audio_tuning::BoardAudioConfig {
            line_out_default: Some(31),
            line_out_stock_max: Some(31),
            line_out_max: Some(31),
            line_out_headphone: Some(31),
            ..gizlet_launcher::audio_tuning::BoardAudioConfig::default()
        };
        let h700_caps = AudioTuningCaps {
            has_boost: true,
            max_boost_db: 12,
            stock_max_boost_db: DEFAULT_BOOST_DB,
            default_boost_db: DEFAULT_BOOST_DB,
            has_headroom: false,
            min_headroom_db: 0,
            stock_min_headroom_db: 0,
            default_headroom_db: 0,
            is_direct_speaker: false,
            line_out: LineOutCaps::from_hw_with_board(0, 31, Some((-46.5, 0.0)), Some(31), Some(&h700_board)),
        };
        let mut snap = crate::system::probe(prefix.clone());
        snap.volume = Ok(0.85);
        snap.local_audio = Some(LocalAudioOutput::Speaker);
        snap.audio_tuning = Some(AudioTuningState::new(h700_caps.clone(), AudioTuning::default()));
        app.on_event(Event::Snapshot(Box::new(snap.clone())));

        let items = app.settings_items(Category::Sound);
        assert!(items.iter().any(|i| i.id == ItemId::AudioBoostMax));
        assert!(items.iter().any(|i| i.id == ItemId::AudioLineOut));
        assert!(!items.iter().any(|i| i.id == ItemId::AudioHeadroom));
        assert!(!items.iter().any(|i| i.id == ItemId::AudioTuningReset));

        // Step boost +8 -> +10 dB: persists file, marks warning, shows reset button, sends SetAudioTuning.
        app.focus.item = items.iter().position(|i| i.id == ItemId::AudioBoostMax).unwrap();
        app.settings_input(&press(Action::Right));
        app.flush_writes();
        let expected_10 = AudioTuning { speaker_boost_max_db: Some(10), ..AudioTuning::default() };
        assert_eq!(AudioTuning::load(&prefix), expected_10);
        assert!(audio_tuning_path(&prefix).is_file());
        assert_eq!(requests.try_recv().ok(), Some(Request::SetAudioTuning(expected_10)));

        // Stale snapshot with default tuning must not clobber pending +10 dB.
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        let items_after = app.settings_items(Category::Sound);
        assert!(items_after.iter().any(|i| i.id == ItemId::AudioTuningReset));
        assert!(items_after.contains(&Item::notice(
            app.t(T::AudioTuningWarnTitle),
            app.t(T::AudioTuningWarnBody),
        )));

        // Step Line Out 31 -> 30.
        app.focus.item = items_after.iter().position(|i| i.id == ItemId::AudioLineOut).unwrap();
        app.settings_input(&press(Action::Left));
        app.flush_writes();
        let expected_lo = AudioTuning {
            speaker_boost_max_db: Some(10),
            line_out_level: Some(30),
            ..AudioTuning::default()
        };
        assert_eq!(AudioTuning::load(&prefix), expected_lo);
        assert_eq!(requests.try_recv().ok(), Some(Request::SetAudioTuning(expected_lo)));

        // Headphones inserted bypasses the gain bars visually.
        let mut hp_snap = snap.clone();
        hp_snap.local_audio = Some(LocalAudioOutput::Headphones);
        hp_snap.audio_tuning = Some(AudioTuningState::new(h700_caps.clone(), expected_lo));
        app.on_event(Event::Snapshot(Box::new(hp_snap)));
        let hp_items = app.settings_items(Category::Sound);
        assert!(hp_items.iter().any(|i| matches!(
            &i.value,
            ItemValue::AudioGainBar { bypassed: true, warn: false, fraction, .. } if *fraction == 0.0
        )));

        // Reset button removes audio-tuning.json and clears reset row.
        let reset = hp_items.iter().find(|i| i.id == ItemId::AudioTuningReset).cloned().unwrap();
        app.activate(&reset);
        app.flush_writes();
        assert!(!audio_tuning_path(&prefix).exists());
        assert_eq!(requests.try_recv().ok(), Some(Request::SetAudioTuning(AudioTuning::default())));
        assert!(!app.settings_items(Category::Sound).iter().any(|i| i.id == ItemId::AudioTuningReset));

        // 1b. RG40XX H board-declared Line Out safe ceiling (28/31): defaults clean, stepping to 29 warns red.
        let rg40xx_board = gizlet_launcher::audio_tuning::BoardAudioConfig {
            line_out_min: Some(16),
            line_out_default: Some(28),
            line_out_stock_max: Some(28),
            line_out_max: Some(31),
            line_out_headphone: Some(31),
            ..gizlet_launcher::audio_tuning::BoardAudioConfig::default()
        };
        let rg40xx_caps = AudioTuningCaps {
            line_out: LineOutCaps::from_hw_with_board(0, 31, Some((-46.5, 0.0)), Some(28), Some(&rg40xx_board)),
            ..h700_caps.clone()
        };
        let mut rg_snap = snap.clone();
        rg_snap.audio_tuning = Some(AudioTuningState::new(rg40xx_caps, AudioTuning::default()));
        app.on_event(Event::Snapshot(Box::new(rg_snap)));
        let rg_items = app.settings_items(Category::Sound);
        assert!(rg_items.iter().any(|i| matches!(
            &i.value,
            ItemValue::AudioGainBar { warn_from: Some(_), warn: false, summary, .. } if summary.starts_with("28/31")
        )));
        app.focus.item = rg_items.iter().position(|i| i.id == ItemId::AudioLineOut).unwrap();
        app.settings_input(&press(Action::Right)); // 28 -> 29 (above stock_max 28)
        let rg_warn_items = app.settings_items(Category::Sound);
        assert!(rg_warn_items.iter().any(|i| matches!(
            &i.value,
            ItemValue::AudioGainBar { warn_from: Some(_), warn: true, summary, .. } if summary.contains("29/31") && summary.contains("High")
        )));
        assert!(rg_warn_items.contains(&Item::notice(
            app.t(T::AudioTuningWarnTitle),
            app.t(T::AudioTuningWarnBody),
        )));
        let _ = requests.try_recv();
        let _ = std::fs::remove_file(audio_tuning_path(&prefix));

        // 2. RK3326 direct-SPK with legacy +8 dB plugin caps boost labels to +8 and warns at 0 dB headroom.
        let rk_caps = AudioTuningCaps {
            has_boost: true,
            max_boost_db: 8,
            stock_max_boost_db: 8,
            default_boost_db: 8,
            has_headroom: true,
            min_headroom_db: 0,
            stock_min_headroom_db: DEFAULT_DIRECT_SPK_HEADROOM_DB,
            default_headroom_db: DEFAULT_DIRECT_SPK_HEADROOM_DB,
            is_direct_speaker: true,
            line_out: None,
        };
        let mut rk_snap = snap.clone();
        rk_snap.audio_tuning = Some(AudioTuningState::new(rk_caps, AudioTuning::default()));
        app.on_event(Event::Snapshot(Box::new(rk_snap)));
        let rk_items = app.settings_items(Category::Sound);
        assert!(rk_items.iter().any(|i| matches!(
            &i.value,
            ItemValue::AudioGainBar { labels, warn_from: None, .. } if labels.last().map(String::as_str) == Some("+8")
        )));
        app.focus.item = rk_items.iter().position(|i| i.id == ItemId::AudioHeadroom).unwrap();
        app.settings_input(&press(Action::Right)); // -2 dB -> 0 dB
        assert!(app.settings_items(Category::Sound).contains(&Item::notice(
            app.t(T::AudioTuningWarnTitle),
            app.t(T::AudioTuningWarnBody),
        )));
        let _ = requests.try_recv();

        // 3. Multi-SoC Page::AudioTest on H700 hides RK817 rows, preserves untouched tuning
        //    (including headphone bypass), and reapplies saved tuning at the pre-diag volume on exit.
        snap.volume = Ok(0.50);
        snap.audio_tuning = Some(AudioTuningState::new(h700_caps, AudioTuning::default()));
        app.on_event(Event::Snapshot(Box::new(snap)));
        let mut h700_report = AudioHardwareReport {
            timestamp_utc: "2026-12-19T00:00:00Z".into(),
            board: BoardModel::Other("anbernic,rg40xx-h".into()),
            card: Some(AlsaCard {
                index: 0,
                id: "audiocodec".into(),
                driver: "sun4i-codec".into(),
                name: "audiocodec".into(),
            }),
            mixer: MixerState {
                dac: Some(MixerVolume { value: 63, min: 0, max: 63, db: Some(0.0), switch_on: None }),
                line_out: Some(MixerVolume { value: 28, min: 0, max: 31, db: Some(-4.5), switch_on: Some(true) }),
                speaker: Some(true),
                controls: vec![SimpleMixerControl {
                    name: "Line Out".into(),
                    items: Vec::new(),
                    item0: None,
                    volume: Some(MixerVolume { value: 28, min: 0, max: 31, db: Some(-4.5), switch_on: Some(true) }),
                    switch_on: Some(true),
                }],
                ..MixerState::default()
            },
            jack_inserted: Some(false),
            jack_transitions: 0,
            jack_service_active: Some(true),
            gpio_hp_det: None,
            gpio_ext_amp: None,
            clk_i2s1_out: None,
            audio_clock: None,
            pcm_status: PcmSubstreamInfo::default(),
            pmdown_time_ms: Some(5000),
            rk817: None,
            boost_gain_db: Some(6.0),
            boost_max_db: Some(12.0),
            pipewire_sink: Some("Gizlet Onboard Audio · 48 kHz".into()),
            pipewire_suspended: true,
        };
        app.audio_test.report = Some(h700_report.clone());
        app.audio_test.line_out_vol = 29;
        app.audio_test.boost_db = 0.0;
        let rows = app.audio_test.visible_rows();
        assert!(!rows.contains(&AudioTestRow::Route));
        assert!(!rows.contains(&AudioTestRow::Gpio3Pa7));
        assert!(!rows.contains(&AudioTestRow::Master));
        assert!(rows.contains(&AudioTestRow::Dac));
        assert!(rows.contains(&AudioTestRow::LineOut));
        assert!(rows.contains(&AudioTestRow::SpeakerSwitch));
        assert!(rows.contains(&AudioTestRow::Boost));

        app.open_audio_test();
        assert_eq!(app.audio_test.pre_diag_onboard_volume, Some(0.50));
        // Editing only Line Out at mid-volume (boost_db == 0) must keep boost ceiling untouched.
        app.audio_test.focus = rows.iter().position(|r| *r == AudioTestRow::LineOut).unwrap();
        app.audio_test_input(&press(Action::Left)); // 29 -> 28
        app.audio_test_input(&press(Action::Start));
        app.flush_writes();
        let expected_line_out_only = AudioTuning {
            line_out_level: Some(28),
            ..AudioTuning::default()
        };
        assert_eq!(AudioTuning::load(&prefix), expected_line_out_only);
        assert_eq!(requests.try_recv().ok(), Some(Request::SyncAudioTuning(expected_line_out_only)));

        // Pressing START without edits while headphones are active (live Line Out = 31)
        // must NOT overwrite saved speaker trim (28/31) with headphone bypass gain.
        h700_report.jack_inserted = Some(true);
        app.audio_test.report = Some(h700_report.clone());
        app.audio_test.line_out_vol = 31;
        app.audio_test_input(&press(Action::Start));
        assert_eq!(AudioTuning::load(&prefix), expected_line_out_only);
        assert_eq!(requests.try_recv().ok(), None);

        // Editing Boost too saves the snapped boost ceiling alongside preserved Line Out.
        h700_report.jack_inserted = Some(false);
        app.audio_test.report = Some(h700_report);
        app.audio_test.line_out_vol = 28;
        app.audio_test.boost_db = 5.0;
        app.audio_test.focus = rows.iter().position(|r| *r == AudioTestRow::Boost).unwrap();
        app.audio_test_input(&press(Action::Right)); // 5.0 -> 6.0
        app.audio_test_input(&press(Action::Start));
        app.flush_writes();
        let expected_saved = AudioTuning {
            speaker_boost_max_db: Some(6),
            line_out_level: Some(28),
            ..AudioTuning::default()
        };
        app.flush_writes();
        assert_eq!(AudioTuning::load(&prefix), expected_saved);
        assert_eq!(requests.try_recv().ok(), Some(Request::SyncAudioTuning(expected_saved)));

        // Exiting AudioTest reapplies saved tuning at the pre-diagnostics 50% volume.
        app.audio_diag_player_paused = true;
        app.audio_test_input(&press(Action::B));
        let mut player = rayui::platform::sound::Player::default();
        assert_eq!(app.sync_audio_diag(&mut player), Some(false));
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetAudioTuningAt { tuning: expected_saved, volume: Some(0.50) })
        );
        assert_eq!(requests.try_recv().ok(), Some(Request::RefreshAudioTuning));
        assert!(!T::DiagJumpAudio.get(Language::ZhCn).contains("RK817"));
        assert!(!T::DiagJumpAudio.get(Language::En).contains("RK817"));

        // 4. RK817 immediate START right after stepping Master waits for the worker's
        //    acknowledged dB reading instead of saving stale pre-step headroom.
        let rk_direct_caps = AudioTuningCaps {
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
        let mut rk_sim_snap = crate::system::probe(prefix.clone());
        rk_sim_snap.simulated = true;
        rk_sim_snap.volume = Ok(0.50);
        rk_sim_snap.audio_tuning = Some(AudioTuningState::new(rk_direct_caps, AudioTuning::default()));
        app.on_event(Event::Snapshot(Box::new(rk_sim_snap)));
        let _ = std::fs::remove_file(audio_tuning_path(&prefix));
        app.audio_test.report = None;
        app.open_audio_test();
        assert_eq!(app.sync_audio_diag(&mut player), Some(true));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.audio_test.report.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for simulated report");
            app.update_audio_test();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let rk_rows = app.audio_test.visible_rows();
        app.audio_test.focus = rk_rows.iter().position(|r| *r == AudioTestRow::Master).unwrap();
        // Step Master from 195 (-22.5 dB) all the way to 255 (0.0 dB), then press START immediately.
        for _ in 0..12 {
            app.audio_test_input(&press(Action::Right));
        }
        assert_eq!(app.audio_test.master_vol, 255);
        app.audio_test_input(&press(Action::Start));
        // Poll until worker acknowledges Master=255 (0.0 dB) and completes deferred save.
        let save_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while AudioTuning::load(&prefix).speaker_headroom_db != Some(0) {
            assert!(
                std::time::Instant::now() < save_deadline,
                "expected acknowledged 0 dB headroom save, got {:?}",
                AudioTuning::load(&prefix)
            );
            app.update_audio_test();
            app.flush_writes();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.audio_test_input(&press(Action::B));
        let close_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.sync_audio_diag(&mut player) != Some(false) {
            assert!(std::time::Instant::now() < close_deadline, "timed out waiting for async audio diag close");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn reentering_audio_diag_during_delayed_close_finishes_shutdown_and_restarts_worker() {
        let prefix = test_prefix("audio-diag-reenter");
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut snap = crate::system::probe(prefix.clone());
        snap.simulated = true;
        app.on_event(Event::Snapshot(Box::new(snap)));
        let mut player = rayui::platform::sound::Player::default();

        // Enter Audio Diagnostics and start the simulated worker.
        app.open_audio_test();
        assert_eq!(app.sync_audio_diag(&mut player), Some(true));
        assert!(app.audio_diag_player_paused());
        assert!(app.audio_test.has_worker());

        // Leave Audio Diagnostics and hold its async shutdown in flight.
        app.audio_test_input(&press(Action::B));
        assert_ne!(app.page(), Page::AudioTest);
        let finish_close = app.audio_test.inject_delayed_close_for_test();
        assert_eq!(app.sync_audio_diag(&mut player), None);
        assert!(app.audio_test.is_closing());
        assert!(!app.audio_test.has_worker());

        // Re-enter Audio Diagnostics BEFORE shutdown finishes.
        app.open_audio_test();
        assert_eq!(app.page(), Page::AudioTest);
        assert_eq!(app.sync_audio_diag(&mut player), None, "must wait for in-flight shutdown before restarting");
        assert!(app.audio_test.is_closing());

        // Once shutdown completes, sync_audio_diag must immediately restart a fresh worker.
        let _ = finish_close.send(());
        assert_eq!(app.sync_audio_diag(&mut player), Some(true));
        assert!(!app.audio_test.is_closing());
        assert!(app.audio_diag_player_paused());
        assert!(app.audio_test.has_worker());

        // Clean exit.
        app.audio_test_input(&press(Action::B));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.sync_audio_diag(&mut player) != Some(false) {
            assert!(std::time::Instant::now() < deadline, "timed out closing restarted audio diag worker");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn settings_direct_jump_settles_immediately_while_sidebar_scroll_and_l2_r2_debounce() {
        let prefix = test_prefix("settings-settle");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.time = 10.0;

        // Direct jump settles immediately even when entering content pane directly.
        app.open_settings_cat_focus(Category::Wifi, true);
        assert!(app.settings_category_settled(Category::Wifi));

        // Stepping with L2/R2 inside content debounces for 0.25s.
        app.switch_subview(1);
        let next_cat = app.focused_category();
        assert!(!app.settings_category_settled(next_cat));
        app.time = 10.15;
        assert!(!app.settings_category_settled(next_cat));
        app.time = 10.30;
        assert!(app.settings_category_settled(next_cat));

        // Sidebar Up/Down debounces; direct open_settings_category clears pending debounce.
        app.focus.in_content = false;
        app.settings_input(&press(Action::Down));
        let scrolled_cat = app.focused_category();
        assert!(!app.settings_category_settled(scrolled_cat));
        app.open_settings_category(Category::Storage);
        assert!(app.settings_category_settled(Category::Storage));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn audio_test_ignores_stale_worker_reports_across_tuning_edits_and_save() {
        use gizlet_launcher::audio_tuning::{
            AudioTuning, AudioTuningCaps, AudioTuningState, LineOutCaps, DEFAULT_BOOST_DB,
        };
        use gizlet_launcher::diagnostics::audio::{
            AlsaCard, AudioHardwareReport, MixerState, MixerVolume, PcmSubstreamInfo,
        };
        use gizlet_launcher::diagnostics::BoardModel;

        let prefix = test_prefix("audio-test-stale-seq");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, _requests) = System::for_test();
        app.system = system;
        let h700_board = gizlet_launcher::audio_tuning::BoardAudioConfig {
            line_out_default: Some(31),
            line_out_stock_max: Some(31),
            line_out_max: Some(31),
            line_out_headphone: Some(31),
            ..gizlet_launcher::audio_tuning::BoardAudioConfig::default()
        };
        let h700_caps = AudioTuningCaps {
            has_boost: true,
            max_boost_db: 12,
            stock_max_boost_db: DEFAULT_BOOST_DB,
            default_boost_db: DEFAULT_BOOST_DB,
            has_headroom: false,
            min_headroom_db: 0,
            stock_min_headroom_db: 0,
            default_headroom_db: 0,
            is_direct_speaker: false,
            line_out: LineOutCaps::from_hw_with_board(0, 31, Some((-46.5, 0.0)), Some(31), Some(&h700_board)),
        };
        let mut snap = crate::system::probe(prefix.clone());
        snap.volume = Ok(0.60);
        snap.audio_tuning = Some(AudioTuningState::new(h700_caps, AudioTuning::default()));
        app.on_event(Event::Snapshot(Box::new(snap)));

        let make_report = |line_out: i64, dac: i64, hp: i64, boost_db: f32| AudioHardwareReport {
            timestamp_utc: "2026-12-19T00:00:00Z".into(),
            board: BoardModel::Other("anbernic,rg40xx-h".into()),
            card: Some(AlsaCard {
                index: 0,
                id: "audiocodec".into(),
                driver: "sun4i-codec".into(),
                name: "audiocodec".into(),
            }),
            mixer: MixerState {
                dac: Some(MixerVolume { value: dac, min: 0, max: 63, db: Some(0.0), switch_on: None }),
                line_out: Some(MixerVolume {
                    value: line_out,
                    min: 0,
                    max: 31,
                    db: Some(-((31 - line_out) as f32) * 1.5),
                    switch_on: Some(true),
                }),
                headphone: Some(MixerVolume { value: hp, min: 0, max: 7, db: Some(0.0), switch_on: None }),
                speaker: Some(true),
                ..MixerState::default()
            },
            jack_inserted: Some(false),
            jack_transitions: 0,
            jack_service_active: Some(true),
            gpio_hp_det: None,
            gpio_ext_amp: None,
            clk_i2s1_out: None,
            audio_clock: None,
            pcm_status: PcmSubstreamInfo::default(),
            pmdown_time_ms: Some(5000),
            rk817: None,
            boost_gain_db: Some(boost_db),
            boost_max_db: Some(12.0),
            pipewire_sink: Some("Gizlet Onboard Audio · 48 kHz".into()),
            pipewire_suspended: true,
        };

        app.open_audio_test();
        let initial_report = make_report(31, 63, 7, 0.0);
        app.audio_test.inject_worker_update_for_test(initial_report.clone(), 0);
        app.update_audio_test();
        assert_eq!(app.audio_test.line_out_vol, 31);
        assert_eq!(app.audio_test.dac_vol, 63);
        assert_eq!(app.audio_test.headphone_vol, 7);
        assert_eq!(app.audio_test.boost_db, 0.0);

        let rows = app.audio_test.visible_rows();
        let focus_row = |app: &mut App, row: AudioTestRow| {
            app.audio_test.focus = rows.iter().position(|r| *r == row).unwrap();
        };

        // Rapidly adjust Line Out (31 -> 28), DAC (63 -> 62), Headphone (7 -> 6), Boost (0 -> +5).
        focus_row(&mut app, AudioTestRow::LineOut);
        for _ in 0..3 {
            app.audio_test_input(&press(Action::Left));
        }
        focus_row(&mut app, AudioTestRow::Dac);
        app.audio_test_input(&press(Action::Left));
        focus_row(&mut app, AudioTestRow::Headphone);
        app.audio_test_input(&press(Action::Left));
        focus_row(&mut app, AudioTestRow::Boost);
        for _ in 0..5 {
            app.audio_test_input(&press(Action::Right));
        }
        assert_eq!(app.audio_test.line_out_vol, 28);
        assert_eq!(app.audio_test.dac_vol, 62);
        assert_eq!(app.audio_test.headphone_vol, 6);
        assert_eq!(app.audio_test.boost_db, 5.0);
        let pre_save_seq = app.audio_test.mixer_seq_for_test();
        assert!(pre_save_seq >= 10);

        // A stale worker report captured before these edits arrives in flight:
        // it must not clobber any optimistic control value.
        app.audio_test.inject_worker_update_for_test(initial_report, 0);
        app.update_audio_test();
        assert_eq!(app.audio_test.line_out_vol, 28);
        assert_eq!(app.audio_test.dac_vol, 62);
        assert_eq!(app.audio_test.headphone_vol, 6);
        assert_eq!(app.audio_test.boost_db, 5.0);

        // Pressing START persists the user's edited Line Out (28) and snapped Boost (+4 dB),
        // never the stale report's values (31 / 0 dB).
        app.audio_test_input(&press(Action::Start));
        app.flush_writes();
        let expected_saved = AudioTuning {
            line_out_level: Some(28),
            speaker_boost_max_db: Some(4),
            ..AudioTuning::default()
        };
        assert_eq!(AudioTuning::load(&prefix), expected_saved);
        assert_eq!(app.audio_test.line_out_vol, 28);
        assert_eq!(app.audio_test.boost_db, 4.0);
        let commit_seq = app.audio_test.mixer_seq_for_test();
        assert!(commit_seq > pre_save_seq);

        // An intermediate pre-commit report (unsnapped boost = 5.0) must not revert the snapped value.
        app.audio_test
            .inject_worker_update_for_test(make_report(28, 62, 6, 5.0), pre_save_seq);
        app.update_audio_test();
        assert_eq!(app.audio_test.boost_db, 4.0);

        // Once the worker acknowledges CommitTuningBaseline, live reports resume syncing.
        app.audio_test
            .inject_worker_update_for_test(make_report(27, 61, 5, 2.0), commit_seq);
        app.update_audio_test();
        assert_eq!(app.audio_test.line_out_vol, 27);
        assert_eq!(app.audio_test.dac_vol, 61);
        assert_eq!(app.audio_test.headphone_vol, 5);
        assert_eq!(app.audio_test.boost_db, 2.0);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn diagnostics_led_lifecycle_restore_and_all_four_quick_jumps() {
        use gizlet_launcher::diagnostics::{read_trimmed, SystemTelemetryPaths};

        let prefix = test_prefix("hw-diagnostics-ui");
        let sys_root = prefix.join("mock-sys");
        let leds_root = sys_root.join("leds");
        let create_led = |name: &str, bright: &str, max_b: &str, trig: &str| {
            let d = leds_root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("brightness"), format!("{bright}\n")).unwrap();
            std::fs::write(d.join("max_brightness"), format!("{max_b}\n")).unwrap();
            std::fs::write(d.join("trigger"), format!("{trig}\n")).unwrap();
        };
        create_led("blue:status", "0", "255", "none timer [heartbeat] default-on");
        create_led("red:charging", "1", "1", "none [battery-charging]");
        create_led("green:gamepad", "0", "255", "[none] default-on");

        std::fs::create_dir_all(sys_root.join("dt")).unwrap();
        std::fs::create_dir_all(sys_root.join("cpufreq/policy0")).unwrap();
        std::fs::create_dir_all(sys_root.join("thermal/thermal_zone0")).unwrap();
        std::fs::create_dir_all(sys_root.join("power_supply/bat")).unwrap();
        std::fs::write(sys_root.join("dt/compatible"), b"gameconsole,r36s-v30\0rockchip,rk3326\0").unwrap();
        std::fs::write(sys_root.join("dt/model"), b"R36S V30\0").unwrap();
        std::fs::write(sys_root.join("cpufreq/policy0/scaling_cur_freq"), b"1296000\n").unwrap();
        std::fs::write(sys_root.join("thermal/thermal_zone0/type"), b"soc-thermal\n").unwrap();
        std::fs::write(sys_root.join("thermal/thermal_zone0/temp"), b"43000\n").unwrap();
        std::fs::write(sys_root.join("power_supply/bat/type"), b"Battery\n").unwrap();
        std::fs::write(sys_root.join("power_supply/bat/capacity"), b"77\n").unwrap();
        std::fs::write(sys_root.join("power_supply/bat/voltage_now"), b"3910000\n").unwrap();
        std::fs::write(sys_root.join("power_supply/bat/current_now"), b"-320000\n").unwrap();

        let tel_paths = SystemTelemetryPaths {
            compatible: sys_root.join("dt/compatible"),
            model: sys_root.join("dt/model"),
            cpufreq_dir: sys_root.join("cpufreq"),
            thermal_dir: sys_root.join("thermal"),
            power_supply_dir: sys_root.join("power_supply"),
        };

        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.diagnostics.set_test_roots(leds_root.clone(), tel_paths);

        // System category exposes HardwareDiagnostics button.
        assert!(app.settings_items(Category::System).iter().any(|it| it.id == ItemId::HardwareDiagnostics));

        app.push(Page::Settings);
        app.activate(&Item::new(ItemId::HardwareDiagnostics, "", ItemValue::Button));
        assert_eq!(app.page(), Page::Diagnostics);
        assert!(!app.return_page().pages.contains(&Page::Diagnostics));
        assert_eq!(app.diagnostics.leds.len(), 3);
        let tel = app.diagnostics.telemetry.as_ref().unwrap();
        assert_eq!(tel.cpu_freqs_mhz, vec![1296]);
        assert_eq!(tel.battery.as_ref().unwrap().voltage_mv, Some(3910));

        // Focus blue:status after the two compatibility choices, one report row, and four quick jumps.
        for _ in 0..7 {
            app.update(&press(Action::Down), 0.016);
        }
        assert_eq!(app.diagnostics.rows()[app.diagnostics.focus], DiagnosticsRow::Led("blue:status".into()));
        app.update(&press(Action::A), 0.016);
        assert_eq!(read_trimmed(&leds_root.join("blue:status/trigger")).unwrap(), "none");
        assert_eq!(read_trimmed(&leds_root.join("blue:status/brightness")).unwrap(), "255");

        // X tests all LEDs, Y restores all original triggers and brightness.
        app.update(&press(Action::X), 0.016);
        assert_eq!(read_trimmed(&leds_root.join("red:charging/trigger")).unwrap(), "none");
        assert_eq!(read_trimmed(&leds_root.join("green:gamepad/brightness")).unwrap(), "255");
        app.update(&press(Action::Y), 0.016);
        assert_eq!(read_trimmed(&leds_root.join("blue:status/trigger")).unwrap(), "heartbeat");
        assert_eq!(read_trimmed(&leds_root.join("blue:status/brightness")).unwrap(), "0");
        assert_eq!(read_trimmed(&leds_root.join("red:charging/trigger")).unwrap(), "battery-charging");
        assert_eq!(read_trimmed(&leds_root.join("red:charging/brightness")).unwrap(), "1");
        assert_eq!(read_trimmed(&leds_root.join("green:gamepad/brightness")).unwrap(), "0");

        // Modifying an LED and exiting with B restores original state too.
        app.update(&press(Action::A), 0.016);
        assert_eq!(read_trimmed(&leds_root.join("blue:status/brightness")).unwrap(), "255");
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(read_trimmed(&leds_root.join("blue:status/trigger")).unwrap(), "heartbeat");
        assert_eq!(read_trimmed(&leds_root.join("blue:status/brightness")).unwrap(), "0");

        // Test hardware/sleep report viewer and snapshot export.
        let boot_mock = prefix.join("mock-boot");
        std::fs::create_dir_all(&boot_mock).unwrap();
        std::fs::write(boot_mock.join("uboot.log"), "# GIZLET UBOOT LOG v2\nhwrev=r33s\ngizlet_dtb=dtbs/r36s-v30.dtb\n").unwrap();
        let report_paths = gizlet_launcher::diagnostics::report::ReportPaths {
            compatible: sys_root.join("dt/compatible"),
            model: sys_root.join("dt/model"),
            cpufreq_dir: sys_root.join("cpufreq"),
            thermal_dir: sys_root.join("thermal"),
            power_supply_dir: sys_root.join("power_supply"),
            boot_dir_override: Some(boot_mock.clone()),
            run_commands: false,
            ..gizlet_launcher::diagnostics::report::ReportPaths::for_prefix(&prefix)
        };
        app.diagnostics.set_test_report_roots(report_paths, boot_mock.clone());

        app.activate(&Item::new(ItemId::HardwareDiagnostics, "", ItemValue::Button));
        assert_eq!(app.page(), Page::Diagnostics);
        assert_eq!(app.diagnostics.rows()[0], DiagnosticsRow::CompatibilityAuto);
        assert_eq!(app.diagnostics.rows()[1], DiagnosticsRow::CompatibilityManual);
        assert_eq!(app.diagnostics.rows()[2], DiagnosticsRow::ViewReport);
        app.diagnostics.focus = 2;
        app.update(&press(Action::A), 0.016);
        assert!(app.diagnostics.report_viewer_open);
        assert!(app.diagnostics.report.is_some());
        assert_eq!(app.diagnostics.report_tab, gizlet_launcher::diagnostics::report::ReportTab::Overview);
        // Viewing the report automatically overwrites the single snapshot on data & GIZLETBOOT.
        assert!(prefix.join("device/diagnostics/hw-report-latest.txt").is_file());
        assert!(boot_mock.join("diagnostics/hw-report.txt").is_file());
        app.update(&press(Action::R), 0.016);
        assert_eq!(app.diagnostics.report_tab, gizlet_launcher::diagnostics::report::ReportTab::Sleep);
        app.update(&press(Action::B), 0.016);
        assert!(!app.diagnostics.report_viewer_open);
        assert_eq!(app.page(), Page::Diagnostics);

        // Test all 4 quick-jump destinations (and LED restoration when jumping).
        app.diagnostics.focus = 7;
        app.update(&press(Action::A), 0.016);
        assert_eq!(read_trimmed(&leds_root.join("blue:status/brightness")).unwrap(), "255");

        // 1. Gamepad / Rumble / LED Test -> Page::ButtonTest
        app.diagnostics.focus = 3;
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::ButtonTest);
        assert_eq!(read_trimmed(&leds_root.join("blue:status/trigger")).unwrap(), "heartbeat");
        app.update(&Input { held: vec![Action::B], ..Input::default() }, TEST_EXIT_SECONDS + 0.05);
        assert_eq!(app.page(), Page::Diagnostics);

        // 2. Audio / RK817 / POP Diagnostics -> Page::AudioTest
        app.diagnostics.focus = 4;
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::AudioTest);
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Diagnostics);

        // 3. Display Pixel & Grid Test -> Page::DisplayTest
        app.diagnostics.focus = 5;
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::DisplayTest);
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Diagnostics);

        // 4. USB Devices & VBUS Route -> Settings Category::Usb (in_content = true)
        app.diagnostics.focus = 6;
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.focused_category(), Category::Usb);
        assert!(app.focus.in_content);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn usb_port_modes_ui_supports_direct_switching_errors_wifi_decoupling_and_dual_port() {
        use crate::system::{UsbDevice, UsbModeError, UsbPortMode, UsbPortState, WifiState};

        let prefix = test_prefix("usb-port-modes-ui");
        let (system, requests) = System::for_test();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.system = system;
        app.settings.language = Language::En;

        // 1. R36S V30 (single port sharing Wi-Fi; explicit 3-mode switching is direct).
        let mut snap = crate::system::probe(prefix.clone());
        snap.usb_route = None;
        snap.usb.clear();
        snap.usb_ports = Ok(vec![UsbPortState {
            id: "port-otg".into(),
            label: "otg".into(),
            supported_modes: vec![UsbPortMode::Disabled, UsbPortMode::Host, UsbPortMode::Device],
            default_mode: UsbPortMode::Disabled,
            mode: UsbPortMode::Disabled,
            configured_mode: UsbPortMode::Disabled,
            internal_role: Some("wifi".into()),
            quiesce_wifi: true,
            controllers: vec!["ff300000.usb".into()],
            ..Default::default()
        }]);
        app.snapshot = Some(snap.clone());

        // Remote Connection shows status + Open USB Settings jump button (no direct toggle).
        let ssh_items = app.settings_items(Category::Ssh);
        assert_eq!(ssh_items[0], Item::section(app.t(T::UsbDeviceSection)));
        let open_usb = Item::new(ItemId::OpenUsbSettings, app.t(T::UsbOpenSettings), ItemValue::Button);
        assert!(ssh_items.contains(&open_usb));
        app.activate(&open_usb);
        assert_eq!(app.focused_category(), Category::Usb);

        // Settings → USB renders all three explicit modes with Disabled active.
        let usb_items = app.settings_items(Category::Usb);
        assert!(usb_items.contains(&Item::new(
            ItemId::UsbPortMode("port-otg".into(), UsbPortMode::Disabled),
            app.t(T::UsbModeDisabledWifi),
            ItemValue::Radio(true),
        )));
        let device_radio = Item::new(
            ItemId::UsbPortMode("port-otg".into(), UsbPortMode::Device),
            app.t(T::UsbModeDevice),
            ItemValue::Radio(false),
        );
        assert!(usb_items.contains(&device_radio));

        // Selecting Device switches directly without a confirmation dialog.
        app.activate(&device_radio);
        assert!(app.dialog.is_none(), "explicit mode switch must not open a confirmation dialog");
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetUsbPortMode { port_id: "port-otg".into(), mode: UsbPortMode::Device }),
        );

        // Quiesce failure opens explicit error modal and clears switching state.
        app.on_event(Event::UsbPortError {
            port_id: "port-otg".into(),
            error: UsbModeError::WifiQuiesceFailed,
        });
        assert_eq!(app.usb_port_switching, None);
        let err_dlg = app.dialog.take().expect("quiesce failure dialog");
        assert_eq!(err_dlg.title, app.t(T::UsbErrQuiesceFailed));

        // A mounted drive keeps the port in Host mode and explains how to proceed.
        let mut busy_snap = snap.clone();
        let port = &mut busy_snap.usb_ports.as_mut().unwrap()[0];
        port.mode = UsbPortMode::Host;
        port.error = Some("storage_busy".into());
        app.snapshot = Some(busy_snap);
        app.on_event(Event::UsbPortError {
            port_id: "port-otg".into(),
            error: UsbModeError::StorageBusy,
        });
        assert_eq!(app.usb_port_switching, None);
        assert!(app.settings_items(Category::Usb).contains(&Item::notice(app.t(T::UsbErrStorageBusy), "")));

        // Active Device mode with desktop relay sharing internet.
        let mut dev_snap = snap.clone();
        dev_snap.usb_ports = Ok(vec![UsbPortState {
            id: "port-otg".into(),
            label: "otg".into(),
            supported_modes: vec![UsbPortMode::Disabled, UsbPortMode::Host, UsbPortMode::Device],
            default_mode: UsbPortMode::Disabled,
            mode: UsbPortMode::Device,
            configured_mode: UsbPortMode::Device,
            internal_role: Some("wifi".into()),
            quiesce_wifi: true,
            controllers: vec!["ff300000.usb".into()],
            iface: Some("usb0".into()),
            udc_state: Some("configured".into()),
            cable_connected: true,
            ipv4: Some("169.254.42.10".into()),
            ipv6_ll: Some("fe80::2".into()),
            relay_host: Some("Yan's MacBook".into()),
            relay_sharing: true,
            ..Default::default()
        }]);
        dev_snap.network = vec![crate::system::Link {
            name: "usb0".into(),
            kind: LinkKind::Ethernet,
            addresses: vec!["169.254.42.10".parse().unwrap()],
            connection: 1,
        }];
        dev_snap.wifi = Ok(WifiState { on: true, adapter: false, ..Default::default() });
        app.snapshot = Some(dev_snap.clone());

        // Remote Connection displays active USB Computer Mode connection details.
        let ssh_items = app.settings_items(Category::Ssh);
        assert!(ssh_items.contains(&Item::info(app.t(T::BatteryState), "Connected · Yan's MacBook")));
        assert!(ssh_items.contains(&Item::info(app.t(T::UsbDeviceSharingLabel), app.t(T::UsbDeviceSharingActive))));

        // Network displays USB Internet Sharing without duplicating usb0 as Ethernet.
        let net_items = app.settings_items(Category::Network);
        assert!(net_items.contains(&Item::info(app.t(T::BatteryState), app.t(T::WifiConnected))));
        assert!(net_items.contains(&Item::new(
            ItemId::None,
            app.t(T::LinkUsbSharing),
            ItemValue::WideInfo("Yan's MacBook · 169.254.42.10".into()),
        )));
        assert!(!net_items.iter().any(|i| i.label == app.t(T::LinkEthernet)));

        // Wi-Fi toggle is decoupled (never blocked!), and missing adapter shows USB jump guidance.
        let wifi_items = app.settings_items(Category::Wifi);
        assert!(wifi_items.contains(&open_usb));
        app.activate(&Item::new(ItemId::WifiPower, app.t(T::Wifi), ItemValue::Toggle(false)));
        assert_eq!(requests.try_recv().ok(), Some(Request::WifiPower(true)));

        // Switching Device (actively connected to a computer) -> Host is rejected
        // immediately by the protocol check without offering hold-A confirmation.
        let host_radio = Item::new(
            ItemId::UsbPortMode("port-otg".into(), UsbPortMode::Host),
            app.t(T::UsbModeHost),
            ItemValue::Radio(false),
        );
        app.activate(&host_radio);
        assert!(requests.try_recv().is_err(), "active computer connection must block Host before hold-A");
        let cable_dlg = app.dialog.take().expect("cable_attached error dialog");
        assert_eq!(cable_dlg.title, app.t(T::UsbErrCableAttached));

        // Once unplugged (cable_connected = false), selecting Host opens a 2-second hold-A
        // secondary confirmation dialog. Holding stale A from opening does not advance it,
        // releasing early resets progress, and holding A for 2.0s sends the Host request.
        let mut unplugged_dev = dev_snap.clone();
        if let Ok(ports) = unplugged_dev.usb_ports.as_mut() {
            ports[0].cable_connected = false;
            ports[0].udc_state = Some("suspended".into());
        }
        app.snapshot = Some(unplugged_dev);
        app.activate(&host_radio);
        assert!(app.dialog.is_some(), "Host transition must open hold-A confirmation dialog");
        assert!(requests.try_recv().is_err());

        // Stale held A (without a release or fresh press) must not advance hold progress.
        let hold_only = Input { held: vec![Action::A], ..Input::default() };
        app.update(&hold_only, 1.0);
        assert_eq!(app.dialog_hold.elapsed, 0.0);
        assert!(app.dialog.is_some());

        // Releasing A arms the dialog; holding for 1.0s reaches 50% without firing; releasing resets.
        app.update(&Input::default(), 0.016);
        app.update(&hold_only, 1.0);
        assert!((app.dialog_hold_progress() - 0.5).abs() < 0.01);
        assert!(requests.try_recv().is_err());
        app.update(&Input::default(), 0.016);
        assert_eq!(app.dialog_hold.elapsed, 0.0);

        // Fresh hold of A for 2.0s confirms and sends SetUsbPortMode(Host).
        let press_and_hold = Input { pressed: vec![Action::A], held: vec![Action::A], ..Input::default() };
        app.update(&press_and_hold, 0.5);
        assert!(app.dialog.is_some());
        app.update(&hold_only, 1.5);
        assert!(app.dialog.is_none());
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetUsbPortMode { port_id: "port-otg".into(), mode: UsbPortMode::Host }),
        );
        app.on_event(Event::UsbPortError {
            port_id: "port-otg".into(),
            error: UsbModeError::CableAttached,
        });
        assert_eq!(app.usb_port_switching, None);
        let backend_cable_dlg = app.dialog.take().expect("backend cable_attached dialog");
        assert_eq!(backend_cable_dlg.title, app.t(T::UsbErrCableAttached));

        // Switching Device -> Disabled sends request directly without confirmation modal.
        let disabled_radio = Item::new(
            ItemId::UsbPortMode("port-otg".into(), UsbPortMode::Disabled),
            app.t(T::UsbModeDisabledWifi),
            ItemValue::Radio(false),
        );
        app.activate(&disabled_radio);
        assert!(app.dialog.is_none());
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetUsbPortMode { port_id: "port-otg".into(), mode: UsbPortMode::Disabled }),
        );
        app.on_event(Event::UsbPortSettled);

        // 2. Dual-port board (Brick Pro): bottom Device + top fixed Host with peripheral.
        let mut dual_snap = snap;
        dual_snap.usb_ports = Ok(vec![
            UsbPortState {
                id: "port-bottom".into(),
                label: "bottom".into(),
                supported_modes: vec![UsbPortMode::Disabled, UsbPortMode::Host, UsbPortMode::Device],
                default_mode: UsbPortMode::Host,
                mode: UsbPortMode::Device,
                configured_mode: UsbPortMode::Device,
                controllers: vec!["5100000.usb".into(), "5101000.usb".into(), "5101400.usb".into()],
                ..Default::default()
            },
            UsbPortState {
                id: "port-top".into(),
                label: "top".into(),
                supported_modes: vec![UsbPortMode::Host],
                default_mode: UsbPortMode::Host,
                mode: UsbPortMode::Host,
                configured_mode: UsbPortMode::Host,
                controllers: vec!["5200000.usb".into(), "5200400.usb".into()],
                ..Default::default()
            },
        ]);
        dual_snap.usb = vec![UsbDevice {
            bus_path: "2-1".into(),
            vendor_id: "046d".into(),
            product_id: "c52b".into(),
            manufacturer: Some("Logitech".into()),
            product: Some("Top Dongle".into()),
            speed_mbps: Some("12".into()),
            drivers: vec!["usbhid".into()],
            interfaces: Vec::new(),
            sysfs_path: Some("/sys/devices/platform/soc/5200000.usb/usb2/2-1".into()),
        }];
        app.snapshot = Some(dual_snap);
        let dual_usb = app.settings_items(Category::Usb);
        assert!(dual_usb.contains(&Item::section(app.t(T::UsbPortBottom))));
        assert!(dual_usb.contains(&Item::section(app.t(T::UsbPortTop))));
        assert!(dual_usb.contains(&Item::info(app.t(T::UsbPortModeLabel), app.t(T::UsbModeHostFixed))));
        assert!(dual_usb.iter().any(|i| i.label.contains("Top Dongle")), "top host peripherals stay listed");

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn usb_port_switch_guards_reentrancy_shows_busy_and_settles() {
        use crate::system::{Missing, UsbPortMode, UsbPortState};

        let prefix = test_prefix("usb-port-switch");
        let (system, requests) = System::for_test();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.system = system;
        app.settings.language = Language::En;

        let mut snap = crate::system::probe(prefix.clone());
        snap.usb_ports = Ok(vec![UsbPortState {
            id: "port-otg".into(),
            label: "otg".into(),
            mode: UsbPortMode::Host,
            ..Default::default()
        }]);
        app.snapshot = Some(snap.clone());

        // Plain board Host -> Device switches immediately and shows Busy.
        let dev_radio = Item::new(
            ItemId::UsbPortMode("port-otg".into(), UsbPortMode::Device),
            app.t(T::UsbModeDevice),
            ItemValue::Radio(false),
        );
        app.activate(&dev_radio);
        assert_eq!(app.usb_port_switching, Some(("port-otg".into(), UsbPortMode::Device)));
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetUsbPortMode { port_id: "port-otg".into(), mode: UsbPortMode::Device }),
        );
        let busy_items = app.settings_items(Category::Usb);
        assert!(busy_items.contains(&Item::new(ItemId::None, app.t(T::UsbModeSwitching), ItemValue::Busy)));

        // Duplicate press while in flight is ignored.
        let dis_radio = Item::new(
            ItemId::UsbPortMode("port-otg".into(), UsbPortMode::Disabled),
            app.t(T::UsbModeDisabled),
            ItemValue::Radio(false),
        );
        app.activate(&dis_radio);
        assert!(requests.try_recv().is_err(), "duplicate press while switching must be ignored");

        // Snapshot still in old mode keeps switching flag; UsbPortSettled clears it.
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        assert_eq!(app.usb_port_switching, Some(("port-otg".into(), UsbPortMode::Device)));
        app.on_event(Event::UsbPortSettled);
        assert_eq!(app.usb_port_switching, None);

        // Error snapshot also clears switching state.
        app.activate(&dis_radio);
        assert_eq!(app.usb_port_switching, Some(("port-otg".into(), UsbPortMode::Disabled)));
        let mut err_snap = snap;
        err_snap.usb_ports = Err(Missing::NoHardware);
        app.on_event(Event::Snapshot(Box::new(err_snap)));
        assert_eq!(app.usb_port_switching, None);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn usb_gamepad_mode_enters_via_ui_or_request_and_exits_on_hold_or_mode_change() {
        use crate::system::{UsbPortMode, UsbPortState};

        let prefix = std::env::temp_dir().join(format!("gizlet-usb-gp-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let (system, _requests) = System::for_test();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.system = system;
        app.settings.language = Language::En;

        let mut dev_snap = crate::system::probe(prefix.clone());
        dev_snap.usb_ports = Ok(vec![UsbPortState {
            id: "port-otg".into(),
            label: "otg".into(),
            mode: UsbPortMode::Device,
            configured_mode: UsbPortMode::Device,
            cable_connected: true,
            relay_host: Some("Test Mac".into()),
            relay_sharing: true,
            gamepad_available: true,
            ..Default::default()
        }]);
        app.snapshot = Some(dev_snap.clone());

        let usb_items = app.settings_items(Category::Usb);
        let btn = Item::new(ItemId::StartUsbGamepad, app.t(T::UsbGamepadButton), ItemValue::Button);
        assert!(usb_items.contains(&btn));

        // Activate from USB settings enters Page::UsbGamepad.
        app.pages.push(Page::Settings);
        app.activate(&btn);
        assert_eq!(app.page(), Page::UsbGamepad);
        assert_eq!(app.active_usb_gamepad_host(), Some("Test Mac"));
        assert!(app.active_usb_gamepad_sharing());

        // Single Select or Home does not open drawers while in UsbGamepad mode.
        app.update(&Input { pressed: vec![Action::Select, Action::Home], ..Input::default() }, 0.016);
        assert_eq!(app.page(), Page::UsbGamepad);
        assert_eq!(app.redesign.drawer, Drawer::None);

        // Holding Select + Start for USB_GAMEPAD_EXIT_SECONDS exits cleanly.
        let hold_combo = Input { held: vec![Action::Select, Action::Start], ..Input::default() };
        app.update(&hold_combo, USB_GAMEPAD_EXIT_SECONDS / 2.0);
        assert_eq!(app.page(), Page::UsbGamepad);
        app.update(&hold_combo, USB_GAMEPAD_EXIT_SECONDS);
        assert_eq!(app.page(), Page::Settings);

        // Remote desktop request enters and exits Page::UsbGamepad cleanly.
        let req_path = prefix.join("usb-gamepad-request.json");
        gizlet_launcher::usb_gamepad::write_request_to(&req_path, true).unwrap();
        app.poll_usb_gamepad_request_from(&req_path, true);
        assert_eq!(app.page(), Page::UsbGamepad);

        gizlet_launcher::usb_gamepad::write_request_to(&req_path, false).unwrap();
        app.poll_usb_gamepad_request_from(&req_path, true);
        assert_eq!(app.page(), Page::Settings);

        // Leaving USB Device mode while in UsbGamepad exits automatically.
        app.enter_usb_gamepad();
        assert_eq!(app.page(), Page::UsbGamepad);
        let mut disabled_snap = dev_snap;
        disabled_snap.usb_ports = Ok(vec![UsbPortState {
            id: "port-otg".into(),
            label: "otg".into(),
            mode: UsbPortMode::Disabled,
            configured_mode: UsbPortMode::Disabled,
            ..Default::default()
        }]);
        app.on_event(Event::Snapshot(Box::new(disabled_snap)));
        assert_eq!(app.page(), Page::Settings);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_platform_submenu_handles_l2_r2_bar_focus_and_platform_helpers() {
        // Verify PlatformFilter helper mapping and clamping across all 14 platforms.
        assert_eq!(PlatformFilter::All.api_slug(), None);
        assert_eq!(PlatformFilter::Native.api_slug(), Some("native"));
        assert_eq!(PlatformFilter::Port.api_slug(), Some("port"));
        assert_eq!(PlatformFilter::PortMaster.api_slug(), Some("portmaster"));
        assert_eq!(PlatformFilter::WSwan.api_slug(), Some("wswan"));
        assert_eq!(PlatformFilter::Psp.api_slug(), Some("psp"));
        assert_eq!(PlatformFilter::Dc.api_slug(), Some("dc"));
        assert_eq!(PlatformFilter::Naomi.api_slug(), Some("naomi"));
        assert_eq!(PlatformFilter::Atomiswave.api_slug(), Some("atomiswave"));
        assert_eq!(PlatformFilter::from_platform(Some("port")), Some(PlatformFilter::Port));
        assert_eq!(PlatformFilter::from_platform(Some("Port")), Some(PlatformFilter::Port));
        assert_eq!(PlatformFilter::from_platform(Some("port_master")), Some(PlatformFilter::PortMaster));
        assert_eq!(PlatformFilter::from_platform(Some("pc-engine")), Some(PlatformFilter::Pce));
        assert_eq!(PlatformFilter::from_platform(Some("WonderSwan")), Some(PlatformFilter::WSwan));
        assert_eq!(PlatformFilter::from_platform(Some("dreamcast")), Some(PlatformFilter::Dc));
        assert_eq!(PlatformFilter::from_platform(Some("naomi2")), Some(PlatformFilter::Naomi));
        assert_eq!(PlatformFilter::from_platform(Some("Atomiswave")), Some(PlatformFilter::Atomiswave));
        assert_eq!(PlatformFilter::non_native(Some("native")), None);
        assert_eq!(PlatformFilter::non_native(None), None);
        assert_eq!(PlatformFilter::non_native(Some("port")), Some(PlatformFilter::Port));
        assert_eq!(PlatformFilter::non_native(Some("nes")), Some(PlatformFilter::Nes));
        assert_eq!(PlatformFilter::non_native(Some("dc")), Some(PlatformFilter::Dc));
        assert_eq!(PlatformFilter::All.step(-1), PlatformFilter::All);
        assert_eq!(PlatformFilter::Psp.step(1), PlatformFilter::Dc);
        assert_eq!(PlatformFilter::Atomiswave.step(1), PlatformFilter::Atomiswave);
        assert_eq!(PlatformFilter::All.step(1), PlatformFilter::Native);
        assert_eq!(PlatformFilter::Native.step(1), PlatformFilter::Port);
        assert_eq!(PlatformFilter::Port.step(1), PlatformFilter::Nes);
        assert!(!PlatformFilter::ALL.contains(&PlatformFilter::PortMaster));
        assert_eq!(PlatformFilter::non_native(Some("portmaster")), None);

        let prefix = test_prefix("store-platform-submenu");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.store.home = storefront::Load::Ready(serde_json::from_value(serde_json::json!([
            { "repo": "github.com/gizlet/overeaten", "id": "io.gizlet.overeaten", "name": "Overeaten", "category": "game", "platform": "native" },
            { "repo": "gizlet.io/nes/mages", "id": "io.gizlet.nes.mages", "name": "Micro Mages", "category": "game", "platform": "nes" },
            { "repo": "github.com/gizlet/browser", "id": "io.gizlet.browser", "name": "Browser", "category": "app", "platform": "native" }
        ])).unwrap());
        app.store.restore_state(app.store.return_state());
        app.push(Page::Store);

        // R enters Games; Up from first row focuses secondary platform bar.
        app.store_input(&press(Action::R));
        assert_eq!(app.store.shown().unwrap().kind, storefront::RowKind::Games);
        app.store_input(&press(Action::Up));
        assert!(app.store.bar_focused);

        // Pressing A while bar_focused drops into grid instead of opening StoreDetail.
        app.store_input(&press(Action::A));
        assert!(!app.store.bar_focused);
        assert_eq!(app.page(), Page::Store);

        // Pressing A while focused on a grid card opens StoreDetail.
        app.store_input(&press(Action::A));
        assert_eq!(app.page(), Page::StoreDetail);
        app.store_detail_input(&press(Action::B));
        assert_eq!(app.page(), Page::Store);

        // L2 / R2 switch Games platform directly from the grid (skipping removed PortMaster).
        app.store_input(&press(Action::R2));
        assert_eq!(app.store.games_platform, PlatformFilter::Native);
        app.store_input(&press(Action::R2));
        assert_eq!(app.store.games_platform, PlatformFilter::Port);
        app.store_input(&press(Action::R2));
        assert_eq!(app.store.games_platform, PlatformFilter::Nes);
        app.store_input(&press(Action::L2));
        assert_eq!(app.store.games_platform, PlatformFilter::Port);
        app.store_input(&press(Action::L2));
        assert_eq!(app.store.games_platform, PlatformFilter::Native);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn first_boot_welcome_persists_language_and_never_retriggers_on_existing_cards() {
        let prefix = test_prefix("first-boot-welcome");

        // 1. Existing card without welcome-pending goes straight to Store when My Pocket is empty (OTA-upgrade safe).
        let existing = App::with_prefix(prefix.clone(), None);
        assert_eq!(existing.page(), Page::Store);
        assert!(existing.welcome.is_none());
        drop(existing);

        // 2. Fresh card with welcome-pending opens Page::Welcome directly.
        let marker = crate::settings::welcome_pending_path(&prefix);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, b"").unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.page(), Page::Welcome);
        assert!(app.welcome.is_some());
        assert!(app.animating());

        // Power cut before pressing A leaves welcome-pending intact and resumes OOBE.
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.page(), Page::Welcome);
        assert!(marker.is_file());
        assert_eq!(app.take_welcome_cues(), vec![WelcomeCue::Focus(1)]);
        drop(app);

        // 3. Reboot resumes OOBE, switch to English and confirm with A.
        let mut app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.page(), Page::Welcome);
        app.update(&press(Action::Right), 0.016);
        let _ = app.take_welcome_cues();
        app.update(&press(Action::A), 0.016);
        app.flush_saves();

        // Language + device default-language persisted immediately; welcome-pending remains until
        // the Setup Wizard finishes or is skipped so power loss mid-setup resumes cleanly.
        assert_eq!(app.settings.language, Language::En);
        assert_eq!(app.lang(), Language::En);
        assert_eq!(app.lang_code(), "en");
        assert!(marker.is_file(), "welcome-pending stays until setup finishes or skips");
        assert_eq!(crate::settings::load_default_language(&prefix), Some(Language::En));
        assert_eq!(Settings::load(&app.settings_path).language, Language::En);
        assert_eq!(app.take_welcome_cues(), vec![WelcomeCue::ConfirmSpark]);
        assert!(app.take_welcome_rumble());
        assert_eq!(app.page(), Page::Welcome, "still playing localized welcome ceremony");

        // Welcome chime triggers after delay; animation transitions into SetupStep::Network.
        app.update(&Input::default(), (crate::welcome::WELCOME_CHIME_DELAY + 0.05) as f32);
        assert_eq!(app.take_welcome_cues(), vec![WelcomeCue::WelcomeChime]);
        app.update(&Input::default(), crate::welcome::WELCOME_ANIM_SECONDS as f32);
        assert_eq!(app.page(), Page::Welcome, "now in guided first-boot Setup Wizard");
        assert!(matches!(
            app.welcome.as_ref().map(|w| w.stage),
            Some(WelcomeStage::Setup { step: SetupStep::Network, chosen: Language::En, .. })
        ));

        // Pressing X skips the remaining Setup Wizard, clears welcome-pending, and lands on Store.
        app.update(&press(Action::X), 0.016);
        app.flush_saves();
        assert!(!marker.exists(), "welcome-pending cleared once setup completes or skips");
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.pages, [Page::Home, Page::Store]);
        assert!(app.welcome.is_none());
        drop(app);

        // 4. Subsequent boot starts on Store while empty, then on My Pocket (Home) once an app is installed.
        let after = App::with_prefix(prefix.clone(), None);
        assert_eq!(after.page(), Page::Store);
        assert_eq!(after.lang(), Language::En);
        drop(after);

        install_app(&prefix, "dev.example.pocket");
        let with_app = App::with_prefix(prefix.clone(), None);
        assert_eq!(with_app.page(), Page::Home);
        assert_eq!(with_app.pages, [Page::Home]);
        assert_eq!(with_app.lang(), Language::En);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn oobe_setup_wizard_handles_wifi_connect_and_no_wifi_hardware_paths() {
        use crate::system::{WifiLink, WifiState};

        let prefix = test_prefix("oobe-setup-paths");
        let marker = crate::settings::welcome_pending_path(&prefix);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, b"").unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.page(), Page::Welcome);
        // Confirm language -> finish welcome ceremony -> SetupStep::Network.
        app.handle_input(&press(Action::A), 0.016);
        app.time += crate::welcome::WELCOME_ANIM_SECONDS + 0.1;
        app.handle_input(&Input::default(), 0.016);
        assert!(matches!(
            app.welcome.as_ref().map(|w| w.stage),
            Some(WelcomeStage::Setup { step: SetupStep::Network, .. })
        ));

        // 1. No Wi-Fi hardware -> shows USB / TF-card offline guide with single Continue button.
        let mut snap = crate::system::probe(prefix.clone());
        snap.wifi = Ok(WifiState { on: false, adapter: false, link: WifiLink::default() });
        snap.network.clear();
        app.snapshot = Some(snap);
        assert_eq!(app.welcome_network_mode(), SetupNetworkMode::NoHardware);
        assert_eq!(app.welcome_network_rows(), vec![SetupNetworkRow::Continue]);

        // Pressing A advances to SetupStep::Ready; pressing B returns to SetupStep::Network.
        app.handle_input(&press(Action::A), 0.016);
        assert!(matches!(
            app.welcome.as_ref().map(|w| w.stage),
            Some(WelcomeStage::Setup { step: SetupStep::Ready, .. })
        ));
        app.handle_input(&press(Action::B), 0.016);
        assert!(matches!(
            app.welcome.as_ref().map(|w| w.stage),
            Some(WelcomeStage::Setup { step: SetupStep::Network, .. })
        ));

        // 2. Wi-Fi adapter present and ON -> lists scanned networks, opens keyboard for secured SSID.
        let mut snap_wifi = crate::system::probe(prefix.clone());
        snap_wifi.wifi = Ok(WifiState { on: true, adapter: true, link: WifiLink::default() });
        snap_wifi.network.clear();
        app.snapshot = Some(snap_wifi);
        app.wifi.networks = Some(vec![
            WifiNetwork { ssid: "Home-5G".into(), signal: 92, secured: true, known: false },
            WifiNetwork { ssid: "Cafe-Free".into(), signal: 60, secured: false, known: false },
        ]);
        assert_eq!(app.welcome_network_mode(), SetupNetworkMode::WifiReady);
        let rows = app.welcome_network_rows();
        assert!(matches!(rows.first(), Some(SetupNetworkRow::Wifi { ssid, .. }) if ssid == "Home-5G"));
        assert!(rows.contains(&SetupNetworkRow::Rescan));
        assert!(rows.contains(&SetupNetworkRow::Skip));

        // Pressing A on secured unknown Wi-Fi opens the on-screen passphrase keyboard.
        app.handle_input(&press(Action::A), 0.016);
        assert!(app.keyboard.is_some());
        // Pressing B closes the keyboard back to the Wi-Fi list.
        app.handle_input(&press(Action::B), 0.016);
        assert!(app.keyboard.is_none());

        // Once Wi-Fi connects, Continue appears at Row 0 and auto-focuses.
        if let Some(s) = app.snapshot.as_mut() {
            s.wifi = Ok(WifiState {
                on: true,
                adapter: true,
                link: WifiLink { ssid: Some("Home-5G".into()), ip: None, signal: Some(92) },
            });
        }
        app.handle_input(&Input::default(), 0.016);
        let rows_conn = app.welcome_network_rows();
        assert_eq!(rows_conn.first(), Some(&SetupNetworkRow::Continue));
        assert!(matches!(
            app.welcome.as_ref().map(|w| w.stage),
            Some(WelcomeStage::Setup { step: SetupStep::Network, selected: 0, connected_autofocused: true, .. })
        ));

        // A -> Ready, A -> finishes OOBE, clears welcome-pending, enters Store.
        app.handle_input(&press(Action::A), 0.016);
        assert!(matches!(
            app.welcome.as_ref().map(|w| w.stage),
            Some(WelcomeStage::Setup { step: SetupStep::Ready, .. })
        ));
        app.handle_input(&press(Action::A), 0.016);
        app.flush_saves();
        assert!(app.welcome.is_none());
        assert!(!marker.exists());
        assert_eq!(app.page(), Page::Store);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn lan_category_shows_sign_in_gateways_peers_and_network_summary() {
        let prefix = std::env::temp_dir().join(format!("gizlet-lan-ui-cat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.settings.language = Language::En;

        // 1. Signed out prompts sign-in.
        let items = app.settings_items(Category::Nets);
        assert!(items.iter().any(|i| i.id == ItemId::LanOpenAccount));

        // 2. Signed in, binary missing shows system update notice.
        app.store.account = Some(gizlet_launcher::store::Account {
            origin: "https://gizlet.io".into(),
            name: "Alice".into(),
            email: "alice@example.com".into(),
            user_id: "u_alice".into(),
            expires_at: None,
        });
        app.lan.binary_available = false;
        let items = app.settings_items(Category::Nets);
        assert!(items.iter().any(|i| i.label == app.t(T::LanBinaryMissing)));

        // 3. Binary available + active & invited gateways + connected peers toggle.
        app.lan.binary_available = true;
        app.lan.gateways = Some(vec![
            gizlet_launcher::store::LanGateway {
                id: "gw_1".into(),
                name: "Weekend".into(),
                owner_user_id: "u_alice".into(),
                owner_handle: Some("alice".into()),
                owner_name: Some("Alice".into()),
                role: "admin".into(),
                status: "active".into(),
                host_online: true,
                shared: true,
                online_count: 2,
                max_devices: 32,
                rev: 1,
            },
            gizlet_launcher::store::LanGateway {
                id: "gw_2".into(),
                name: "Friends".into(),
                owner_user_id: "u_bob".into(),
                owner_handle: Some("bob".into()),
                owner_name: Some("Bob".into()),
                role: "member".into(),
                status: "invited".into(),
                host_online: false,
                shared: true,
                online_count: 0,
                max_devices: 32,
                rev: 1,
            },
        ]);
        app.lan.status = gizlet_launcher::lan::DaemonStatus {
            mode: "client".into(),
            state: "connected".into(),
            gateway_id: Some("gw_1".into()),
            gateway_name: Some("Weekend".into()),
            ipv4: Some("10.199.0.4".into()),
            gw_ipv4: Some("10.199.0.1".into()),
            shared: true,
            path: Some("p2p".into()),
            rtt_ms: Some(14),
            peers: vec![gizlet_launcher::lan::LanPeer {
                ip: "10.199.0.1".into(),
                hostname: "mac-mini".into(),
                is_host: true,
                ..Default::default()
            }],
            ..Default::default()
        };

        let items = app.settings_items(Category::Nets);
        assert!(items.iter().any(|i| i.id == ItemId::LanDisconnect));
        assert!(items.iter().any(|i| i.id == ItemId::LanTogglePeers));
        assert!(items.iter().any(|i| i.id == ItemId::LanConnect("gw_1".into(), "Weekend".into())));
        assert!(items.iter().any(|i| i.id == ItemId::LanAcceptInvite("gw_2".into(), "Friends".into())));

        // Toggle peers sub-view
        app.lan.show_peers = true;
        let peer_items = app.settings_items(Category::Nets);
        assert!(peer_items.iter().any(|i| i.label == "mac-mini"));
        assert!(peer_items.iter().any(|i| i.id == ItemId::LanTogglePeers));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn performance_freq_ranges_persist_and_prompt_reboot() {
        use crate::system::{FreqDomain, FreqDomainState, FreqRange, FreqState};

        // Category::Performance sits immediately after Category::Battery with key "performance".
        let bat_pos = Category::ALL.iter().position(|&c| c == Category::Battery).unwrap();
        assert_eq!(Category::ALL.get(bat_pos + 1), Some(&Category::Performance));
        assert_eq!(Category::Performance.key(), "performance");
        assert_eq!(Category::Performance.title().get(Language::ZhCn), "性能");
        assert_eq!(Category::Performance.title().get(Language::En), "Performance");

        let prefix = test_prefix("freq-ui");
        let (system, requests) = System::for_test();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.system = system;
        app.settings.language = Language::En;
        app.zram = gizlet_launcher::zram::ZramState { supported: true, configured: false, active: false };

        // Hidden when the board / image does not advertise /gizlet-freq, and Battery stays pure.
        let mut snap = crate::system::probe(prefix.clone());
        snap.freq = None;
        snap.power = vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff];
        app.snapshot = Some(snap.clone());
        let items = app.settings_items(Category::Performance);
        assert!(!items.iter().any(|i| matches!(
            i.id,
            ItemId::FreqCpuMin
                | ItemId::FreqCpuMax
                | ItemId::FreqGpuMin
                | ItemId::FreqGpuMax
                | ItemId::FreqRamMin
                | ItemId::FreqRamMax
                | ItemId::FreqReset
                | ItemId::RestartPerf
        )));
        assert!(items.iter().any(|i| i.id == ItemId::Zram && i.value == ItemValue::Toggle(false)));

        // Present and default Fixed (safest baseline) on RK3326 boards.
        let default_cpu = FreqRange { min_mhz: 1008, max_mhz: 1008 };
        let default_gpu = FreqRange { min_mhz: 480, max_mhz: 480 };
        let default_ram = FreqRange { min_mhz: 328, max_mhz: 328 };
        snap.freq = Some(FreqState {
            cpu: Some(FreqDomainState {
                opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                default_range: default_cpu,
                stock_max_mhz: 1296,
                configured: default_cpu,
                active: default_cpu,
            }),
            gpu: Some(FreqDomainState {
                opps_mhz: vec![200, 300, 400, 480, 560, 600],
                default_range: default_gpu,
                stock_max_mhz: 480,
                configured: default_gpu,
                active: default_gpu,
            }),
            ram: Some(FreqDomainState {
                opps_mhz: vec![328, 450, 528, 666, 768],
                default_range: default_ram,
                stock_max_mhz: 666,
                configured: default_ram,
                active: default_ram,
            }),
        });
        app.snapshot = Some(snap.clone());
        let battery_items = app.settings_items(Category::Battery);
        assert!(!battery_items.iter().any(|i| matches!(
            i.id,
            ItemId::FreqCpuMin
                | ItemId::FreqCpuMax
                | ItemId::FreqGpuMin
                | ItemId::FreqGpuMax
                | ItemId::FreqRamMin
                | ItemId::FreqRamMax
                | ItemId::FreqReset
                | ItemId::Zram
                | ItemId::RestartPerf
        )));
        assert!(!battery_items.iter().any(|i| i.label == app.t(T::CpuClock) || i.label == app.t(T::GpuClock) || i.label == app.t(T::RamClock)));

        let items = app.settings_items(Category::Performance);
        assert!(items.iter().any(|i| i.label == app.t(T::FreqSectionWithRam)));
        let cpu_bar = items
            .iter()
            .find(|i| i.label == app.t(T::FreqCpuRange))
            .expect("CPU range bar");
        assert!(!cpu_bar.focusable());
        assert_eq!(
            cpu_bar.value,
            ItemValue::FreqRange {
                summary: "Fixed 1008 MHz".into(),
                opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                min_idx: 2,
                max_idx: 2,
                stock_max_idx: 4,
                warn: false,
            }
        );
        let cpu_min = items.iter().find(|i| i.id == ItemId::FreqCpuMin).cloned().unwrap();
        let cpu_max = items.iter().find(|i| i.id == ItemId::FreqCpuMax).cloned().unwrap();
        let gpu_min = items.iter().find(|i| i.id == ItemId::FreqGpuMin).cloned().unwrap();
        assert_eq!(cpu_min.value, ItemValue::Choice("1008 MHz".into()));
        assert_eq!(cpu_max.value, ItemValue::Choice("1008 MHz".into()));
        assert_eq!(gpu_min.value, ItemValue::Choice("480 MHz".into()));
        assert!(items.contains(&Item::notice(app.t(T::FreqAbout), "")));
        assert!(!items.iter().any(|i| matches!(i.id, ItemId::FreqReset | ItemId::RestartPerf)));

        // Lowering CPU min via Left (1008 -> 816) queues SetFreqRange, shows Busy, and blocks leaving/reboot.
        app.pages = vec![Page::Home, Page::Settings];
        app.focus.category = app.categories().iter().position(|&c| c == Category::Performance).unwrap();
        app.focus.in_content = true;
        app.focus.item = items.iter().position(|i| i.id == ItemId::FreqCpuMin).unwrap();
        app.settings_input(&Input { pressed: vec![Action::Left], ..Input::default() });
        let r_dyn = FreqRange { min_mhz: 816, max_mhz: 1008 };
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetFreqRange { domain: FreqDomain::Cpu, range: r_dyn })
        );
        assert!(app.freq_saving());
        assert!(!app.can_leave(), "launcher must not leave while frequency save is in flight");
        let saving_items = app.settings_items(Category::Performance);
        assert!(saving_items.contains(&Item::new(ItemId::None, app.t(T::FreqSaving), ItemValue::Busy)));
        app.activate(&cpu_max);
        assert_eq!(requests.try_recv().ok(), None, "duplicate change ignored while saving");

        app.hand_screen("io.gizlet.demo", "Demo");
        assert!(app.launching.is_none(), "app handoff blocked while frequency write is in flight");
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::FreqWait)));

        app.switch_profile("other".into(), None);
        assert!(app.profiles.switching.is_none(), "profile switch blocked while frequency write is in flight");
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::FreqWait)));

        app.dialog_action(DialogAction::Power(PowerAction::Reboot));
        assert_eq!(requests.try_recv().ok(), None, "reboot blocked while frequency write is in flight");
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::FreqWait)));

        // Snapshot arrives before FreqSettled: clears Busy, shows Dynamic summary, Reset button, and Restart and Apply.
        snap.freq.as_mut().unwrap().cpu.as_mut().unwrap().configured = r_dyn;
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        app.on_event(Event::FreqSettled { result: Ok(()) });
        assert!(!app.freq_saving());
        assert!(app.can_leave());
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::FreqSavedRestart)));

        let pending_items = app.settings_items(Category::Performance);
        let dyn_bar = pending_items.iter().find(|i| i.label == app.t(T::FreqCpuRange)).unwrap();
        assert_eq!(
            dyn_bar.value,
            ItemValue::FreqRange {
                summary: "Dynamic 816–1008 MHz".into(),
                opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                min_idx: 1,
                max_idx: 2,
                stock_max_idx: 4,
                warn: false,
            }
        );
        assert!(pending_items.contains(&Item::notice(app.t(T::FreqRestartTitle), app.t(T::FreqRestartBody))));
        let restart_btn = pending_items
            .last()
            .filter(|i| i.id == ItemId::RestartPerf)
            .cloned()
            .expect("Restart and Apply button at the bottom of the Performance page");
        assert_eq!(restart_btn.label, "Restart and Apply");
        assert_eq!(T::FreqRestartButton.get(Language::ZhCn), "重启并应用");
        app.activate(&restart_btn);
        assert_eq!(app.dialog.as_ref().map(|d| d.title.as_str()), Some(app.t(T::FreqRestartConfirm)));
        assert!(
            app.dialog
                .as_ref()
                .expect("reboot confirm dialog")
                .buttons
                .iter()
                .any(|(_, a)| *a == DialogAction::Power(PowerAction::Reboot))
        );
        app.dialog_action(DialogAction::Power(PowerAction::Reboot));
        assert_eq!(requests.try_recv().ok(), Some(Request::Power(PowerAction::Reboot)));
        app.dialog = None;

        // Raising GPU max to 600 MHz (two steps: 480 -> 560 -> 600) marks overclock warn=true on the GPU bar.
        app.focus.item = pending_items.iter().position(|i| i.id == ItemId::FreqGpuMax).unwrap();
        app.settings_input(&Input { pressed: vec![Action::Right], ..Input::default() });
        let r_gpu_560 = FreqRange { min_mhz: 480, max_mhz: 560 };
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetFreqRange { domain: FreqDomain::Gpu, range: r_gpu_560 })
        );
        snap.freq.as_mut().unwrap().gpu.as_mut().unwrap().configured = r_gpu_560;
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        app.on_event(Event::FreqSettled { result: Ok(()) });
        app.settings_input(&Input { pressed: vec![Action::Right], ..Input::default() });
        let r_gpu_oc = FreqRange { min_mhz: 480, max_mhz: 600 };
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetFreqRange { domain: FreqDomain::Gpu, range: r_gpu_oc })
        );
        snap.freq.as_mut().unwrap().gpu.as_mut().unwrap().configured = r_gpu_oc;
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        app.on_event(Event::FreqSettled { result: Ok(()) });
        let oc_items = app.settings_items(Category::Performance);
        let gpu_bar = oc_items.iter().find(|i| i.label == app.t(T::FreqGpuRange)).unwrap();
        assert_eq!(
            gpu_bar.value,
            ItemValue::FreqRange {
                summary: "Overclock 480–600 MHz".into(),
                opps_mhz: vec![200, 300, 400, 480, 560, 600],
                min_idx: 3,
                max_idx: 5,
                stock_max_idx: 3,
                warn: true,
            }
        );

        // Raising RAM max to 768 MHz marks overclock warn=true on the RAM bar.
        let r_ram_oc = FreqRange { min_mhz: 328, max_mhz: 768 };
        snap.freq.as_mut().unwrap().ram.as_mut().unwrap().configured = FreqRange { min_mhz: 328, max_mhz: 666 };
        app.snapshot = Some(snap.clone());
        let ram_items = app.settings_items(Category::Performance);
        app.focus.item = ram_items.iter().position(|i| i.id == ItemId::FreqRamMax).unwrap();
        app.settings_input(&Input { pressed: vec![Action::Right], ..Input::default() });
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetFreqRange { domain: FreqDomain::Ram, range: r_ram_oc })
        );
        snap.freq.as_mut().unwrap().ram.as_mut().unwrap().configured = r_ram_oc;
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        app.on_event(Event::FreqSettled { result: Ok(()) });
        let oc_items = app.settings_items(Category::Performance);
        let ram_bar = oc_items.iter().find(|i| i.label == app.t(T::FreqRamRange)).unwrap();
        assert_eq!(
            ram_bar.value,
            ItemValue::FreqRange {
                summary: "Overclock 328–768 MHz".into(),
                opps_mhz: vec![328, 450, 528, 666, 768],
                min_idx: 0,
                max_idx: 4,
                stock_max_idx: 3,
                warn: true,
            }
        );

        // Restore Default Clocks sends ResetFreq and clears needs_reboot when returning to active defaults.
        let reset_btn = oc_items
            .iter()
            .find(|i| i.id == ItemId::FreqReset)
            .cloned()
            .expect("Restore Default Clocks button");
        app.toasts.clear();
        app.activate(&reset_btn);
        assert_eq!(requests.try_recv().ok(), Some(Request::ResetFreq));
        snap.freq.as_mut().unwrap().reset_to_default();
        app.on_event(Event::Snapshot(Box::new(snap.clone())));
        app.on_event(Event::FreqSettled { result: Ok(()) });
        assert!(app.toasts.is_empty(), "no restart toast when returning to active boot defaults");
        let reverted_items = app.settings_items(Category::Performance);
        assert!(!reverted_items.iter().any(|i| matches!(i.id, ItemId::FreqReset | ItemId::RestartPerf)));

        // Write failure clears switching state and reports the error.
        app.activate(&gpu_min);
        assert_eq!(
            requests.try_recv().ok(),
            Some(Request::SetFreqRange {
                domain: FreqDomain::Gpu,
                range: FreqRange { min_mhz: 560, max_mhz: 560 },
            })
        );
        app.on_event(Event::FreqSettled { result: Err("read-only bootfs".into()) });
        assert!(!app.freq_saving());
        assert!(app.toasts.last().is_some_and(|t| t.text.contains("read-only bootfs")));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn performance_zram_toggle_persists_and_prompts_reboot() {
        use crate::system::{FreqDomainState, FreqRange, FreqState};

        let prefix = test_prefix("zram-ui");
        let (system, requests) = System::for_test();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.system = system;
        app.settings.language = Language::En;
        app.zram = gizlet_launcher::zram::ZramState { supported: true, configured: false, active: false };

        let default_cpu = FreqRange { min_mhz: 1008, max_mhz: 1008 };
        let mut snap = crate::system::probe(prefix.clone());
        snap.power = vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff];
        snap.freq = Some(FreqState {
            cpu: Some(FreqDomainState {
                opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                default_range: default_cpu,
                stock_max_mhz: 1296,
                configured: default_cpu,
                active: default_cpu,
            }),
            gpu: None,
            ram: None,
        });
        app.snapshot = Some(snap.clone());

        let items = app.settings_items(Category::Performance);
        let zram_item = items.iter().find(|i| i.id == ItemId::Zram).cloned().unwrap();
        assert_eq!(zram_item.value, ItemValue::Toggle(false));
        assert!(!items.iter().any(|i| i.id == ItemId::RestartPerf));

        // Toggling ON persists zram.ini and shows ZRAM restart prompt + Restart and Apply CTA.
        app.activate(&zram_item);
        app.flush_saves();
        assert!(gizlet_launcher::zram::load(&prefix));
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::ZramSavedRestart)));
        let pending = app.settings_items(Category::Performance);
        assert!(pending.contains(&Item::notice(app.t(T::FreqRestartTitle), app.t(T::ZramRestartBody))));
        let restart_btn = pending.last().filter(|i| i.id == ItemId::RestartPerf).cloned().unwrap();
        app.activate(&restart_btn);
        assert_eq!(app.dialog.as_ref().map(|d| d.title.as_str()), Some(app.t(T::ZramRestartConfirm)));
        app.dialog_action(DialogAction::Power(PowerAction::Reboot));
        assert_eq!(requests.try_recv().ok(), Some(Request::Power(PowerAction::Reboot)));
        app.dialog = None;

        // When both freq and ZRAM have pending changes, combined copy is shown.
        snap.freq.as_mut().unwrap().cpu.as_mut().unwrap().configured = FreqRange { min_mhz: 816, max_mhz: 1296 };
        app.snapshot = Some(snap.clone());
        let both = app.settings_items(Category::Performance);
        assert!(both.contains(&Item::notice(app.t(T::FreqRestartTitle), app.t(T::PerfRestartBody))));
        let restart_btn = both.last().filter(|i| i.id == ItemId::RestartPerf).cloned().unwrap();
        app.activate(&restart_btn);
        assert_eq!(app.dialog.as_ref().map(|d| d.title.as_str()), Some(app.t(T::PerfRestartConfirm)));
        app.dialog = None;

        // Returning ZRAM to match boot-time active=false clears ZRAM pending state cleanly.
        snap.freq.as_mut().unwrap().cpu.as_mut().unwrap().configured = default_cpu;
        app.snapshot = Some(snap);
        app.toasts.clear();
        app.activate(&zram_item);
        app.flush_saves();
        assert!(!gizlet_launcher::zram::load(&prefix));
        assert!(app.toasts.is_empty());
        assert!(!app.settings_items(Category::Performance).iter().any(|i| i.id == ItemId::RestartPerf));

        // When ZRAM was active at boot, turning it OFF also uses restart-to-apply (no runtime swapoff).
        app.zram = gizlet_launcher::zram::ZramState { supported: true, configured: true, active: true };
        app.activate(&zram_item);
        app.flush_saves();
        assert!(!gizlet_launcher::zram::load(&prefix));
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::ZramSavedRestart)));
        assert!(app.settings_items(Category::Performance).iter().any(|i| i.id == ItemId::RestartPerf));

        // On older base systems without /usr/lib/gizlet/gizlet-zram (OTA-only), show reflash notice instead of toggle.
        app.zram = gizlet_launcher::zram::ZramState { supported: false, configured: true, active: false };
        let unsupported_items = app.settings_items(Category::Performance);
        assert!(!unsupported_items.iter().any(|i| matches!(i.id, ItemId::Zram | ItemId::RestartPerf)));
        assert!(unsupported_items.contains(&Item::notice(app.t(T::ZramToggle), app.t(T::ZramNeedsReflash))));
        app.toasts.clear();
        app.activate(&zram_item);
        assert!(app.toasts.is_empty());

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn assets_scan_category_playability_badges_and_library_sorting() {
        use gizlet_launcher::local_assets::{
            self, AppPlayability, AssetIndex, AssetRuleEntry, AssetRuleSource, AssetRulesFile,
            BindingMode,
            IndexMatch, MountedVolumes, SlotBinding, VolumeIndex, VolumeInfo,
        };
        use std::collections::BTreeMap;

        let prefix = test_prefix("assets-scan-ui-and-badges");
        let tf2 = prefix.join("mock-tf2");
        std::fs::create_dir_all(&tf2).unwrap();
        let rom_file = tf2.join("ready.gb");
        std::fs::write(&rom_file, b"READY-ROM").unwrap();

        // Install 3 apps: missing (installed first), offline (installed second), ready (installed third).
        for (id, name, has_asset) in [
            ("dev.example.a-missing", "A Missing", true),
            ("dev.example.b-offline", "B Offline", true),
            ("dev.example.c-ready", "C Ready", true),
        ] {
            let dir = prefix.join("device/packages/apps").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = serde_json::json!({
                "schema": 5, "kind": "app", "id": id, "name": name,
                "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
                "entry": "rom/game.gb",
                "assets": if has_asset {
                    serde_json::json!([{
                        "name": "rom", "title": "ROM", "kind": "file",
                        "mount": "rom/game.gb", "download": false, "required": true
                    }])
                } else {
                    serde_json::json!([])
                }
            });
            std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
        }

        // Write index (online TF2 + offline OLD_CARD + discovered uninstalled game) and bindings.
        let mut index = AssetIndex::default();
        let mut online_matches: BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>> = BTreeMap::new();
        online_matches.entry("dev.example.c-ready".into()).or_default().insert(
            "rom".into(),
            vec![IndexMatch {
                path: rom_file.to_string_lossy().into_owned(),
                root: String::new(),
                zip_entry: None,
                zip_entry_b64: None,
                rule_index: 0,
            }],
        );
        online_matches.entry("io.gizlet.s.uninstalled".into()).or_default().insert(
            "rom".into(),
            vec![IndexMatch {
                path: tf2.join("found.gb").to_string_lossy().into_owned(),
                root: String::new(),
                zip_entry: None,
                zip_entry_b64: None,
                rule_index: 0,
            }],
        );
        index.volumes.insert(
            "uuid:ONLINE".into(),
            VolumeIndex {
                label: "TB_CN_64G".into(),
                root: tf2.to_string_lossy().into_owned(),
                scanned_at: "2026-12-17T00:00:00Z".into(),
                indexed_files: 43_092,
                indexed_zips: 11_536,
                indexed_dirs: 934,
                file_index_bytes: 720_000,
                scan_mode: local_assets::ScanMode::Fast,
                matches: online_matches,
            },
        );
        index.volumes.insert(
            "uuid:OFFLINE".into(),
            VolumeIndex {
                label: "OLD_CARD".into(),
                root: "/media/tf2".into(),
                scanned_at: "2026-12-17T00:00:00Z".into(),
                indexed_files: 1_200,
                indexed_zips: 300,
                indexed_dirs: 20,
                file_index_bytes: 40_000,
                scan_mode: local_assets::ScanMode::Fast,
                matches: BTreeMap::new(),
            },
        );
        let store_dir = prefix.join("device/store");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::write(store_dir.join("asset-index.json"), serde_json::to_vec(&index).unwrap()).unwrap();

        let mut bindings = local_assets::AssetBindings::default();
        bindings.apps.entry("dev.example.c-ready".into()).or_default().insert(
            "rom".into(),
            SlotBinding {
                mode: BindingMode::Auto,
                kind: apps::AssetKind::File,
                volume: Some("uuid:ONLINE".into()),
                volume_root: Some(tf2.to_string_lossy().into_owned()),
                path: rom_file.to_string_lossy().into_owned(),
                zip_entry: None,
                zip_entry_b64: None,
            },
        );
        bindings.apps.entry("dev.example.b-offline".into()).or_default().insert(
            "rom".into(),
            SlotBinding {
                mode: BindingMode::Auto,
                kind: apps::AssetKind::File,
                volume: Some("uuid:OFFLINE".into()),
                volume_root: Some("/media/tf2".into()),
                path: "/media/tf2/game.gb".into(),
                zip_entry: None,
                zip_entry_b64: None,
            },
        );
        std::fs::write(store_dir.join("asset-bindings.json"), serde_json::to_vec(&bindings).unwrap()).unwrap();

        let rules = AssetRulesFile {
            schema: local_assets::RULES_SCHEMA_VERSION,
            updated_at: "2026-12-17T00:00:00Z".into(),
            entries: vec![AssetRuleEntry {
                source: AssetRuleSource::External,
                repo: "gizlet.io/idy/uninstalled".into(),
                id: "io.gizlet.s.uninstalled".into(),
                name: "Discovered Game".into(),
                names: BTreeMap::new(),
                asset: "rom".into(),
                kind: apps::AssetKind::File,
                mount: "rom/found.gb".into(),
                required: true,
                download: false,
                detect: Vec::new(),
            }],
        };
        std::fs::write(store_dir.join("asset-rules.json"), serde_json::to_vec(&rules).unwrap()).unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.mounted_volumes = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: "uuid:ONLINE".into(),
            label: "TB_CN_64G".into(),
            mount_root: std::fs::canonicalize(&tf2).unwrap(),
        }]);
        app.refresh_asset_state();

        // 1) Playability cache distinguishes Ready, Offline(volume_label), and Missing.
        assert_eq!(app.app_playability("dev.example.c-ready"), &AppPlayability::Ready);
        assert_eq!(
            app.app_playability("dev.example.b-offline"),
            &AppPlayability::Offline { slot_title: "ROM".into(), volume_label: "OLD_CARD".into() }
        );
        assert_eq!(
            app.app_playability("dev.example.a-missing"),
            &AppPlayability::Missing { slot_title: "ROM".into() }
        );

        // 2) Library orders Ready -> Offline -> Missing.
        let ordered: Vec<&str> = app.grid_packages_on(Page::Library).map(|p| p.id()).collect();
        assert_eq!(
            ordered,
            vec!["dev.example.c-ready", "dev.example.b-offline", "dev.example.a-missing"]
        );

        // 2b) Every Home view (Shelf, All grid, List — default and A–Z) sinks unplayable apps to the end,
        //     even when name order (A Missing < B Offline < C Ready) would put them first.
        let want = vec!["dev.example.c-ready", "dev.example.b-offline", "dev.example.a-missing"];
        let shelf: Vec<String> = app.home_shelf_items().iter().map(|i| i.id().to_owned()).collect();
        assert_eq!(shelf, want, "Home shelf must order Ready -> Offline -> Missing");
        app.redesign.home_view = HomeView::All;
        for sort in [0u8, 1, 2] {
            app.redesign.home_filter.sort = sort;
            let grid: Vec<String> = app.home_grid_items().iter().map(|i| i.id().to_owned()).collect();
            assert_eq!(grid, want, "Home grid (sort {sort}) must order Ready -> Offline -> Missing");
        }
        app.redesign.home_filter.sort = 0;
        app.redesign.home_view = HomeView::List;
        app.sync_search_indices();
        for az in [false, true] {
            app.redesign.search.home_az_sort = az;
            let list: Vec<String> = app.home_list_rows().iter().map(|r| r.item.id().to_owned()).collect();
            assert_eq!(list, want, "Home list (A–Z {az}) must order Ready -> Offline -> Missing");
        }
        app.redesign.search.home_az_sort = false;
        app.redesign.home_view = HomeView::Shelf;
        assert_eq!(app.package_playability_tier("dev.example.c-ready"), 0);
        assert_eq!(app.package_playability_tier("dev.example.b-offline"), 1);
        assert_eq!(app.package_playability_tier("dev.example.a-missing"), 2);

        // 3) Dedicated Settings -> AssetsScan shows file & game counts, triggers, volumes, and discovered games.
        assert_eq!(app.asset_index_summary(), (2, 44_292, 2));
        let items = app.settings_items(Category::AssetsScan);
        assert!(items.iter().any(|i| i.id == ItemId::AssetsScan));
        assert!(items.iter().any(|i| i.id == ItemId::AssetsDeepScan));
        assert!(items.iter().any(|i| i.id == ItemId::AssetVolume("uuid:ONLINE".into())));
        assert!(items.iter().any(|i| i.id == ItemId::AssetVolume("uuid:OFFLINE".into())));
        assert!(items.iter().any(|i| i.id == ItemId::AssetDiscovered("gizlet.io/idy/uninstalled".into())));
        let vol_row = items
            .iter()
            .find(|i| i.id == ItemId::AssetVolume("uuid:ONLINE".into()))
            .expect("online volume row");
        if let ItemValue::WideInfo(detail) = &vol_row.value {
            assert!(detail.contains("43,092"), "volume row should display formatted indexed file count: {detail}");
        } else {
            panic!("expected WideInfo on volume row");
        }

        // 4) Clicking an indexed volume opens the volume detail dialog with file count, update/deep/remove actions.
        app.open_asset_volume_dialog("uuid:ONLINE");
        let dlg = app.dialog.as_ref().expect("volume dialog opened");
        assert!(dlg.title.contains("43,092"), "dialog title should show indexed files: {}", dlg.title);
        assert!(dlg.buttons.iter().any(|(_, a)| *a == DialogAction::AssetOpenDetails("dev.example.c-ready".into())));
        assert!(dlg.buttons.iter().any(|(_, a)| *a == DialogAction::AssetOpenStore("gizlet.io/idy/uninstalled".into())));
        assert!(dlg.buttons.iter().any(|(_, a)| matches!(a, DialogAction::AssetScanRoot { mode: local_assets::ScanMode::Fast, .. })));
        assert!(dlg.buttons.iter().any(|(_, a)| matches!(a, DialogAction::AssetScanRoot { mode: local_assets::ScanMode::Rematch, .. })));
        assert!(dlg.buttons.iter().any(|(_, a)| *a == DialogAction::AssetRemoveVolume("uuid:ONLINE".into())));

        // The public mount is available even when a private mount has the same UUID.
        let original_mounts = app.mounted_volumes.clone();
        let private_mount = VolumeInfo {
            key: "uuid:ONLINE".into(),
            label: "GIZLETDATA".into(),
            mount_root: PathBuf::from(gizlet_launcher::storage_v2::TF1_RW_ROOT),
        };
        app.mounted_volumes.volumes.insert(0, private_mount.clone());
        app.dialog = None;
        app.open_asset_volume_dialog("uuid:ONLINE");
        let dlg = app.dialog.as_ref().expect("volume dialog reopened");
        let scan_roots: Vec<PathBuf> = dlg
            .buttons
            .iter()
            .filter_map(|(_, a)| match a {
                DialogAction::AssetScanRoot { root, .. } => Some(root.clone()),
                _ => None,
            })
            .collect();
        assert!(!scan_roots.is_empty());
        assert!(
            scan_roots
                .iter()
                .all(|r| r != Path::new(gizlet_launcher::storage_v2::TF1_RW_ROOT)),
            "volume dialog must never target protected private mount: {scan_roots:?}"
        );

        app.mounted_volumes = MountedVolumes::from_volumes(vec![private_mount]);
        app.open_asset_volume_dialog("uuid:ONLINE");
        let dlg = app.dialog.as_ref().expect("offline volume dialog opened");
        assert!(dlg.title.contains(T::AssetsVolumeStatusOffline.get(app.lang())));
        assert!(dlg.buttons.iter().all(|(_, action)| !matches!(action, DialogAction::AssetScanRoot { .. })));
        app.mounted_volumes = original_mounts;

        // 5) Refreshing playability while on Page::Library preserves focus on the selected game even when it reorders.
        app.dialog = None;
        app.open_library();
        app.refocus_grid(Some("dev.example.a-missing"));
        assert_eq!(app.grid_tile, 2);
        assert_eq!(app.grid_package().map(|p| p.id()), Some("dev.example.a-missing"));
        bindings.apps.entry("dev.example.a-missing".into()).or_default().insert(
            "rom".into(),
            SlotBinding {
                mode: BindingMode::Auto,
                kind: apps::AssetKind::File,
                volume: Some("uuid:ONLINE".into()),
                volume_root: Some(tf2.to_string_lossy().into_owned()),
                path: rom_file.to_string_lossy().into_owned(),
                zip_entry: None,
                zip_entry_b64: None,
            },
        );
        std::fs::write(store_dir.join("asset-bindings.json"), serde_json::to_vec(&bindings).unwrap()).unwrap();
        app.refresh_asset_state();
        assert_eq!(
            app.grid_package().map(|p| p.id()),
            Some("dev.example.a-missing"),
            "focus must track the selected Library game after playability reorders tiles"
        );
        assert_ne!(app.grid_tile, 2, "newly Ready game should have moved up out of Missing tier");

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn new_card_first_insert_prompt_respects_indexed_and_ignored_volumes() {
        use gizlet_launcher::local_assets::{self, MountedVolumes, VolumeIndex, VolumeInfo};

        let prefix = test_prefix("new-card-prompt");
        let tf2 = prefix.join("mock-tf2");
        std::fs::create_dir_all(&tf2).unwrap();
        let canonical_tf2 = std::fs::canonicalize(&tf2).unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];
        let card = VolumeInfo {
            key: "uuid:NEW-CARD-1".into(),
            label: "TB_CN_64G".into(),
            mount_root: canonical_tf2.clone(),
        };
        app.mounted_volumes = MountedVolumes::from_volumes(vec![card.clone()]);

        // 0) While Welcome or another dialog is active, the pending prompt stays deferred
        //    and retries automatically once the temporary blocker clears (including when
        //    finishing Welcome lands on Store on an empty pocket).
        app.pages = vec![Page::Welcome];
        app.welcome = Some(WelcomeState::new(app.time));
        app.asset_new_card_prompt_pending = true;
        app.maybe_prompt_new_card_in(vec![card.clone()]);
        assert!(app.dialog.is_none(), "must not pop over Welcome screen");
        assert!(app.asset_new_card_prompt_pending, "pending flag must remain armed while Welcome is open");

        app.finish_welcome();
        assert_eq!(app.page(), Page::Store, "empty pocket lands on Store after Welcome");
        app.dialog = Some(Dialog {
            title: "Temporary dialog".into(),
            buttons: vec![("Close".into(), DialogAction::Close)],
            focus: 0,
            opened: app.time,
        });
        app.maybe_prompt_new_card_in(vec![card.clone()]);
        assert_eq!(app.dialog.as_ref().unwrap().title, "Temporary dialog");
        assert!(app.asset_new_card_prompt_pending, "pending flag must remain armed while another dialog is open");

        // 1) Once temporary blockers clear on Store, the deferred prompt opens with Index / Later / Ignore.
        app.dialog = None;
        app.maybe_prompt_new_card_in(vec![card.clone()]);
        assert!(!app.asset_new_card_prompt_pending, "pending flag clears once evaluated on eligible UI");
        let dlg = app.dialog.as_ref().expect("unindexed card must open prompt");
        assert!(dlg.title.contains("TB_CN_64G"));
        assert!(dlg.buttons.iter().any(|(_, a)| matches!(
            a,
            DialogAction::AssetScanRoot { mode: local_assets::ScanMode::Fast, .. }
        )));
        assert!(dlg.buttons.iter().any(|(_, a)| *a == DialogAction::Close));
        assert!(dlg
            .buttons
            .iter()
            .any(|(_, a)| *a == DialogAction::AssetIgnoreVolume("uuid:NEW-CARD-1".into())));

        // 2) Dismissing ("Not now") suppresses duplicate prompts during the same mount session.
        app.dialog = None;
        app.maybe_prompt_new_card_in(vec![card.clone()]);
        assert!(app.dialog.is_none(), "must not re-prompt during the same mount session");

        // 3) Persisting Ignore suppresses prompts even across remounts/restarts.
        local_assets::ignore_volume(&prefix, "uuid:NEW-CARD-1").unwrap();
        app.asset_prompt_dismissed.clear();
        app.refresh_asset_state();
        app.maybe_prompt_new_card_in(vec![card.clone()]);
        assert!(app.dialog.is_none(), "ignored UUID card must never auto-prompt");
        let scan_items = app.settings_items(Category::AssetsScan);
        assert!(scan_items
            .iter()
            .any(|i| i.id == ItemId::AssetUnignoreVolume("uuid:NEW-CARD-1".into())));

        // 4) Once a card is indexed in `asset-index.json`, it NEVER prompts automatically.
        local_assets::unignore_volume(&prefix, "uuid:NEW-CARD-1").unwrap();
        local_assets::update_index(&prefix, |idx| {
            idx.volumes.insert(
                "uuid:NEW-CARD-1".into(),
                VolumeIndex {
                    label: "TB_CN_64G".into(),
                    root: canonical_tf2.to_string_lossy().into_owned(),
                    indexed_files: 100,
                    ..VolumeIndex::default()
                },
            );
            Ok((true, ()))
        })
        .unwrap();
        app.asset_prompt_dismissed.clear();
        app.refresh_asset_state();
        app.maybe_prompt_new_card_in(vec![card]);
        assert!(app.dialog.is_none(), "already-indexed UUID card must NEVER auto-prompt");

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn controls_settings_hides_rgb_leds_without_hardware_and_persists_changes_when_available() {
        let prefix = std::env::temp_dir().join(format!("gizlet-rgb-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.rgb_leds_available = false;
        let hidden = app.settings_items(Category::Controls);
        assert!(!hidden.iter().any(|i| matches!(i.id, ItemId::RgbLedMode | ItemId::RgbLedColor | ItemId::RgbLedBrightness)));

        app.rgb_leds_available = true;
        // Default mode is Rainbow: shows Mode + Brightness, hides Color.
        let rainbow_items = app.settings_items(Category::Controls);
        assert!(rainbow_items.iter().any(|i| i.id == ItemId::RgbLedMode));
        assert!(!rainbow_items.iter().any(|i| i.id == ItemId::RgbLedColor));
        assert!(rainbow_items.iter().any(|i| i.id == ItemId::RgbLedBrightness));

        // Switch to Solid: shows Mode + Color + Brightness.
        app.rgb_leds.mode = RgbLedMode::Off;
        app.activate(&Item::new(ItemId::RgbLedMode, "", ItemValue::Choice(String::new())));
        assert_eq!(app.rgb_leds.mode, RgbLedMode::Solid);
        let solid_items = app.settings_items(Category::Controls);
        assert!(solid_items.iter().any(|i| i.id == ItemId::RgbLedColor));
        assert!(solid_items.iter().any(|i| i.id == ItemId::RgbLedBrightness));

        // Cycle color and slide brightness, then verify persistence on disk.
        app.activate(&Item::new(ItemId::RgbLedColor, "", ItemValue::Choice(String::new())));
        assert_eq!(app.rgb_leds.color, RgbLedColor::White);
        app.slide(&ItemId::RgbLedBrightness, 0.85);
        assert_eq!(app.rgb_leds.brightness, 85);
        app.bg_writer.flush();

        let reloaded = RgbLedConfig::load(&prefix.join("device/settings/rgb-leds.ini"));
        assert_eq!(
            reloaded,
            RgbLedConfig { mode: RgbLedMode::Solid, color: RgbLedColor::White, brightness: 85 }
        );

        #[cfg(unix)]
        assert_eq!(
            app.now_playing.watch.sent().last(),
            Some(&gizlet_launcher::system_ui::proto::ControlLine::RgbLeds(reloaded))
        );

        // Off mode hides both Color and Brightness.
        app.rgb_leds.mode = RgbLedMode::Off;
        let off_items = app.settings_items(Category::Controls);
        assert!(off_items.iter().any(|i| i.id == ItemId::RgbLedMode));
        assert!(!off_items.iter().any(|i| i.id == ItemId::RgbLedColor));
        assert!(!off_items.iter().any(|i| i.id == ItemId::RgbLedBrightness));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn home_all_defaults_to_install_order_desc_and_supports_recent_and_name_sort() {
        use std::time::{Duration, SystemTime};

        let prefix = test_prefix("home-all-install-sort");
        install_app(&prefix, "dev.example.alpha");
        install_app(&prefix, "dev.example.gamma");
        install_app(&prefix, "dev.example.beta");
        let mut app = App::with_prefix(prefix.clone(), None);

        // Give distinct names & install timestamps, and make `alpha` the most recently played
        // (index 0 in `self.apps`) even though `beta` was installed most recently.
        let t = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        for pkg in &mut app.apps {
            match pkg.id() {
                "dev.example.alpha" => {
                    pkg.manifest.name = "Alpha".into();
                    pkg.installed = t(1_000);
                }
                "dev.example.gamma" => {
                    pkg.manifest.name = "Gamma".into();
                    pkg.installed = t(2_000);
                }
                "dev.example.beta" => {
                    pkg.manifest.name = "Beta".into();
                    pkg.installed = t(3_000);
                }
                _ => {}
            }
        }
        // Shelf order (`self.apps`): most recently played `alpha` first, then `beta`, then `gamma`.
        app.apps.sort_by_key(|p| match p.id() {
            "dev.example.alpha" => 0,
            "dev.example.beta" => 1,
            _ => 2,
        });

        let shelf_ids: Vec<&str> = app.home_shelf_items().into_iter().map(HomeItem::id).collect();
        assert_eq!(shelf_ids, ["dev.example.alpha", "dev.example.beta", "dev.example.gamma"]);

        // Default `HomeFilter::sort == 0` (Installed DESC): newly installed `beta` is FIRST!
        assert_eq!(app.redesign.home_filter.sort, 0);
        let all_ids: Vec<&str> = app.home_filtered_apps().into_iter().map(|p| p.id()).collect();
        assert_eq!(all_ids, ["dev.example.beta", "dev.example.gamma", "dev.example.alpha"]);

        // `sort == 1` (Recent activity): matches `self.apps` order.
        app.redesign.home_filter.sort = 1;
        let recent_ids: Vec<&str> = app.home_filtered_apps().into_iter().map(|p| p.id()).collect();
        assert_eq!(recent_ids, ["dev.example.alpha", "dev.example.beta", "dev.example.gamma"]);

        // `sort == 2` (Name ASC): alphabetical.
        app.redesign.home_filter.sort = 2;
        let name_ids: Vec<&str> = app.home_filtered_apps().into_iter().map(|p| p.id()).collect();
        assert_eq!(name_ids, ["dev.example.alpha", "dev.example.beta", "dev.example.gamma"]);

        // Drawer::HomeFilter steps across all 3 sort options (`0`, `1`, `2`), and restore clamps.
        let sort_row = 1 + redesign::home_tag_rows_for(crate::storefront::StoreKind::All, app.lang()).len();
        app.open_drawer(Drawer::HomeFilter);
        app.redesign.home_filter_sel = (sort_row, 0);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.redesign.home_filter.sort, 0);
        app.drawer_input(&[Action::Right]);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.redesign.home_filter.sort, 1);
        app.drawer_input(&[Action::Right]);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.redesign.home_filter.sort, 2);

        let mut saved = app.return_redesign();
        assert_eq!(saved.home_filter.sort, 2);
        saved.home_filter.sort = 99;
        app.restore_redesign(saved);
        assert_eq!(app.redesign.home_filter.sort, 2);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn downloading_app_shows_in_top_bar_shelf_and_all_apps_and_locks_focus_on_install() {
        use gizlet_launcher::apps::Kind;
        use gizlet_launcher::store::Progress;
        use gizlet_launcher::store_jobs::Job;

        let prefix = test_prefix("home-downloading-tile");
        install_app(&prefix, "dev.example.old1");
        install_app(&prefix, "dev.example.old2");
        let mut app = App::with_prefix(prefix.clone(), None);
        assert_eq!(app.active_download_badge(), None);
        assert!(app.home_downloading_jobs().is_empty());

        // Inject an active App install (Audiofilus, 42%), a queued Runtime install, a queued
        // Service install, and a queued Update for already-installed `dev.example.old1`.
        app.store.job = Some(Job {
            repo: "github.com/gizlet/audiofilus".into(),
            id: "io.gizlet.audiofilus".into(),
            name: "Audiofilus".into(),
            removing: false,
            can_cancel: true,
            cancelling: false,
            progress: Some(Progress::Downloading(42, 100)),
            switching: None,
            kind: Some(Kind::App),
            unpacking: false,
        });
        app.store.queue = vec![
            Job {
                repo: "github.com/gizlet/runtime-retroarch".into(),
                id: "io.gizlet.runtime-retroarch".into(),
                name: "RetroArch".into(),
                removing: false,
                can_cancel: true,
                cancelling: false,
                progress: None,
                switching: None,
                kind: Some(Kind::Runtime),
                unpacking: false,
            },
            Job {
                repo: "github.com/gizlet/syncthing".into(),
                id: "io.gizlet.syncthing".into(),
                name: "Syncthing".into(),
                removing: false,
                can_cancel: true,
                cancelling: false,
                progress: None,
                switching: None,
                kind: Some(Kind::Service),
                unpacking: false,
            },
            Job {
                repo: "github.com/gizlet/old1".into(),
                id: "dev.example.old1".into(),
                name: "Old 1".into(),
                removing: false,
                can_cancel: true,
                cancelling: false,
                progress: None,
                switching: None,
                kind: Some(Kind::App),
                unpacking: false,
            },
        ];

        // Top bar badge shows 42% and counts all 4 download/install jobs.
        assert_eq!(app.active_download_badge(), Some((Some(42), 4)));
        assert_eq!(app.store.active_jobs_count(), 4);

        // Home downloading placeholders include ONLY uninstalled `Kind::App` (`io.gizlet.audiofilus`):
        // runtimes, services, and updates of already-installed apps are never duplicated.
        let dl_ids: Vec<&str> = app.home_downloading_jobs().into_iter().map(|(j, _)| j.id.as_str()).collect();
        assert_eq!(dl_ids, ["io.gizlet.audiofilus"]);

        // Both Shelf and All Apps pin the downloading Audiofilus at index 0.
        let shelf = app.home_shelf_items();
        assert!(matches!(shelf[0], HomeItem::Downloading(j, crate::storefront::JobStatus::Downloading(42, 100)) if j.id == "io.gizlet.audiofilus"));
        let grid = app.home_grid_items();
        assert!(matches!(grid[0], HomeItem::Downloading(j, crate::storefront::JobStatus::Downloading(42, 100)) if j.id == "io.gizlet.audiofilus"));
        assert_eq!(grid.len(), 3);

        // Store grid/hero lookup sees the active download job too.
        assert!(matches!(
            app.store.download_job_for("github.com/gizlet/audiofilus", "io.gizlet.audiofilus"),
            Some((_, crate::storefront::JobStatus::Downloading(42, 100)))
        ));

        // Pressing A on the downloading tile in All Apps opens its StoreDetail page.
        app.redesign.home_view = HomeView::All;
        app.redesign.home_grid_sel = 0;
        app.redesigned_home_input(&[Action::A]);
        assert_eq!(app.page(), Page::StoreDetail);
        assert_eq!(app.store.detail.as_ref().map(|d| d.repo.as_str()), Some("github.com/gizlet/audiofilus"));
        app.pages.pop();

        // Forced post-install refresh applies even when directory stamp equals `apps_stamp`
        // (exFAT coarse mtime collision), and `pending_install_focus` keeps focus on Audiofilus.
        install_app(&prefix, "io.gizlet.audiofilus");
        let fresh_apps = app.library.scan();
        let same_stamp = app.apps_stamp;
        app.store.job = None;
        app.store.queue.clear();
        app.pending_install_focus = Some("io.gizlet.audiofilus".into());
        app.apply_apps_refresh(crate::fs_watch::AppsRefresh {
            stamp: same_stamp,
            runtimes_stamp: app.runtimes_stamp,
            apps: fresh_apps,
            runtimes: Vec::new(),
            origins: app.store.origins.clone(),
            forced: true,
        });
        assert!(app.apps.iter().any(|a| a.id() == "io.gizlet.audiofilus"));
        assert_eq!(app.home_grid_focused_id().as_deref(), Some("io.gizlet.audiofilus"));
        assert_eq!(app.home_at_focus().as_deref(), Some("io.gizlet.audiofilus"));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn settings_l2_r2_cycles_sidebar_categories_and_preserves_pane_focus() {
        let prefix = test_prefix("settings-l2-r2-sidebar");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];
        app.push(Page::Settings);

        let cats = app.categories();
        assert_eq!(cats[0], Category::Account);
        assert_eq!(cats[1], Category::Profiles);
        assert_eq!(cats[2], Category::Wifi);
        assert_eq!(*cats.last().unwrap(), Category::System);

        // Sidebar focus: R2 / L2 step one sidebar item at a time with wrap-around (not by group).
        assert_eq!(app.focused_category(), Category::Account);
        assert!(!app.focus.in_content);

        app.update(&press(Action::R2), 0.01);
        assert_eq!(app.focused_category(), Category::Profiles);
        assert!(!app.focus.in_content);
        assert_eq!(app.focus.item, 0);

        app.update(&press(Action::R2), 0.01);
        assert_eq!(app.focused_category(), Category::Wifi);
        assert!(!app.focus.in_content);

        app.update(&press(Action::L2), 0.01);
        assert_eq!(app.focused_category(), Category::Profiles);
        app.update(&press(Action::L2), 0.01);
        assert_eq!(app.focused_category(), Category::Account);
        app.update(&press(Action::L2), 0.01);
        assert_eq!(app.focused_category(), Category::System);
        app.update(&press(Action::R2), 0.01);
        assert_eq!(app.focused_category(), Category::Account);

        // Right-pane focus: L2 / R2 switch the adjacent sidebar category while keeping pane focus
        // on the new category's first focusable row, and exit inline sub-views cleanly.
        let disp_idx = cats.iter().position(|&c| c == Category::Display).unwrap();
        let snd_idx = cats.iter().position(|&c| c == Category::Sound).unwrap();
        assert_eq!(snd_idx, disp_idx + 1);

        app.focus.category = disp_idx;
        app.focus.in_content = true;
        app.focus.item = 3;
        app.update(&press(Action::R2), 0.01);
        assert_eq!(app.focused_category(), Category::Sound);
        assert!(app.focus.in_content);
        let expected_snd_item = app.settings_items(Category::Sound).iter().position(Item::focusable).unwrap_or(0);
        assert_eq!(app.focus.item, expected_snd_item);

        app.update(&press(Action::L2), 0.01);
        assert_eq!(app.focused_category(), Category::Display);
        assert!(app.focus.in_content);
        let expected_disp_item = app.settings_items(Category::Display).iter().position(Item::focusable).unwrap_or(0);
        assert_eq!(app.focus.item, expected_disp_item);

        // Leaving Runtimes inline detail or Page::RuntimeDetails via R2 clears detail state.
        let rt_idx = cats.iter().position(|&c| c == Category::Runtimes).unwrap();
        app.focus.category = rt_idx;
        app.focus.in_content = true;
        app.redesign.runtime_detail_id = Some("io.gizlet.runtime-retroarch".into());
        app.pages.push(Page::RuntimeDetails);
        app.update(&press(Action::R2), 0.01);
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.focused_category(), cats[rt_idx + 1]);
        assert!(app.redesign.runtime_detail_id.is_none());
        assert!(app.focus.in_content);

        // Leaving Nets peers sub-view via L2 clears show_peers.
        let nets_idx = cats.iter().position(|&c| c == Category::Nets).unwrap();
        app.focus.category = nets_idx;
        app.focus.in_content = true;
        app.lan.show_peers = true;
        app.update(&press(Action::L2), 0.01);
        assert_eq!(app.focused_category(), cats[nets_idx - 1]);
        assert!(!app.lan.show_peers);

        // Kids mode keeps only Profiles and ignores L2 / R2.
        app.kids = true;
        app.focus.category = 0;
        app.focus.in_content = true;
        app.update(&press(Action::R2), 0.01);
        assert_eq!(app.focused_category(), Category::Profiles);
        app.update(&press(Action::L2), 0.01);
        assert_eq!(app.focused_category(), Category::Profiles);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn settings_sidebar_dwell_debounces_until_settled_and_drawer_nav_preserves_underlying_rev() {
        let prefix = test_prefix("settings-dwell-drawer-rev");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.time = 10.0;
        app.push(Page::Settings);
        app.focus.category = 0;
        app.focus.in_content = false;

        // Moving on the left sidebar arms a 0.25 s dwell before auto-fetches fire.
        app.settings_input(&press(Action::Down));
        let cat = app.focused_category();
        assert!(!app.settings_category_settled(cat), "sidebar step should wait briefly before triggering auto-fetch");

        app.time = 10.26;
        assert!(app.settings_category_settled(cat), "auto-fetch unlocks once dwell expires");

        // Stepping again re-arms dwell, while pressing Right into content settles immediately.
        app.settings_input(&press(Action::Down));
        let cat2 = app.focused_category();
        assert!(!app.settings_category_settled(cat2));
        app.settings_input(&press(Action::Right));
        assert!(app.focus.in_content);
        assert!(app.settings_category_settled(cat2));

        // Opening and navigating inside a drawer keeps underlying revision constant for backdrop caching.
        let underlying_before = app.revision.wrapping_sub(app.redesign.drawer_nav_revisions);
        app.open_drawer(Drawer::Nav);
        assert_eq!(app.revision.wrapping_sub(app.redesign.drawer_nav_revisions), underlying_before);
        app.drawer_input(&[Action::Down]);
        app.drawer_input(&[Action::Up]);
        assert_eq!(app.revision.wrapping_sub(app.redesign.drawer_nav_revisions), underlying_before);
        app.close_drawer();
        assert_eq!(app.revision.wrapping_sub(app.redesign.drawer_nav_revisions), underlying_before);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn nav_modules_cycle_my_pocket_store_services_settings_and_strip_legacy_power_page() {
        let prefix = test_prefix("nav-order");
        install_app(&prefix, "dev.example.one");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.settings.language = Language::ZhCn;

        assert_eq!(app.page(), Page::Home);
        assert_eq!(app.top_bar_title(), "我的口袋");
        app.redesign.home_view = HomeView::All;
        assert_eq!(app.top_bar_title(), "我的口袋 · 全部");
        app.redesign.home_view = HomeView::Platforms;
        assert_eq!(app.top_bar_title(), "我的口袋 · 按平台");
        app.settings.language = Language::En;
        app.redesign.home_view = HomeView::Shelf;
        assert_eq!(app.top_bar_title(), "My Pocket");
        app.redesign.home_view = HomeView::All;
        assert_eq!(app.top_bar_title(), "My Pocket · All");
        app.redesign.home_view = HomeView::Platforms;
        assert_eq!(app.top_bar_title(), "My Pocket · Platforms");
        app.redesign.home_view = HomeView::Shelf;

        // R cycles My Pocket -> Store -> My ROMs -> Settings -> My Pocket (Services lives in My Pocket & Settings).
        app.switch_module(1);
        assert_eq!(app.page(), Page::Store);
        app.switch_module(1);
        assert_eq!(app.page(), Page::Roms);
        app.switch_module(1);
        assert_eq!(app.page(), Page::Settings);
        app.switch_module(1);
        assert_eq!(app.page(), Page::Home);

        // L cycles in reverse: My Pocket -> Settings -> My ROMs -> Store -> My Pocket.
        app.switch_module(-1);
        assert_eq!(app.page(), Page::Settings);
        app.switch_module(-1);
        assert_eq!(app.page(), Page::Roms);
        app.switch_module(-1);
        assert_eq!(app.page(), Page::Store);
        app.switch_module(-1);
        assert_eq!(app.page(), Page::Home);

        // Services category is exposed inside Settings with system service rows.
        assert!(Category::ALL.contains(&Category::Services));
        let svc_items = app.settings_items(Category::Services);
        assert!(svc_items.iter().any(|i| matches!(i.id, ItemId::OpenSystemService(_))));

        // Restoring a legacy ReturnPage containing Page::Power drops it cleanly.
        let mut saved = app.return_page();
        saved.pages = vec![Page::Home, Page::Power];
        let mut restored = App::with_prefix(prefix.clone(), None);
        assert!(restored.restore_page(saved));
        assert_eq!(restored.pages, [Page::Home]);
        assert_eq!(restored.page(), Page::Home);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn system_settings_includes_power_actions_and_guards_unsafe_reboot() {
        let prefix = test_prefix("sys-power");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        app.settings.language = Language::En;

        // Without advertised power actions, no Power rows appear in Settings -> System.
        let mut snap = crate::system::probe(prefix.clone());
        snap.power.clear();
        app.snapshot = Some(snap.clone());
        assert!(!app.settings_items(Category::System).iter().any(|i| matches!(i.id, ItemId::SystemPower(_))));

        // With Sleep / Reboot / PowerOff advertised, Settings -> System lists all three.
        snap.power = vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff];
        app.snapshot = Some(snap);
        let items = app.settings_items(Category::System);
        assert!(items.contains(&Item::section(app.t(T::Power))));
        for action in [PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff] {
            assert!(items.iter().any(|i| i.id == ItemId::SystemPower(action)), "missing {action:?}");
        }

        // Activating Sleep dispatches immediately.
        app.activate(&Item::new(ItemId::SystemPower(PowerAction::Sleep), "", ItemValue::Button));
        assert_eq!(requests.try_recv().ok(), Some(Request::Power(PowerAction::Sleep)));

        // Active frequency save blocks Reboot/PowerOff safely.
        app.freq_cpu_switching = Some(gizlet_launcher::freq::FreqRange { min_mhz: 408, max_mhz: 1296 });
        app.activate(&Item::new(ItemId::SystemPower(PowerAction::Reboot), "", ItemValue::Button));
        assert!(requests.try_recv().is_err(), "freq_saving must block reboot");
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::FreqWait)));
        app.freq_cpu_switching = None;

        // Reboot and PowerOff open a confirmation dialog focused on Cancel (1), then dispatch on confirm.
        app.activate(&Item::new(ItemId::SystemPower(PowerAction::PowerOff), "", ItemValue::Button));
        assert!(requests.try_recv().is_err(), "power off must require confirmation");
        let dlg = app.dialog.as_ref().expect("confirmation dialog must open");
        assert_eq!(dlg.focus, 1, "confirmation dialog defaults focus to Cancel");
        assert_eq!(dlg.buttons[0].1, DialogAction::Power(PowerAction::PowerOff));
        app.dialog_action(DialogAction::Power(PowerAction::PowerOff));
        app.dialog = None;
        assert_eq!(requests.try_recv().ok(), Some(Request::Power(PowerAction::PowerOff)));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn gzl_unpacking_indicators_pin_on_home_top_bar_and_never_block_launch() {
        use gizlet_launcher::apps::Kind;
        use gizlet_launcher::inbox::{LiveProgress, Pending, PendingItem, Plan, ProgressPhase, State};
        use gizlet_launcher::store::Progress;
        use gizlet_launcher::store_jobs::Job;

        let prefix = test_prefix("gzl-unpack-indicators");
        install_app(&prefix, "dev.example.old1");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];
        assert_eq!(app.active_unpack_badge(), None);
        assert!(app.home_inbox_unpacking_items().is_empty());

        // 1. Active card-inbox `.gzl` unpack pins at index 0 on Home Shelf & Grid and updates top bar.
        let plan = Plan {
            id: "p-unpack".into(),
            from: "Gizlet for macOS".into(),
            created: None,
            changes: vec![],
        };
        let live = LiveProgress {
            plan: "p-unpack".into(),
            total: 2,
            done: 0,
            active_id: Some("io.gizlet.fresh".into()),
            active_kind: Some(Kind::App),
            phase: ProgressPhase::Unpacking,
            bytes_done: 640,
            bytes_total: 1000,
            pending: vec![
                PendingItem {
                    id: "io.gizlet.fresh".into(),
                    kind: Kind::App,
                    name: "Fresh Game".into(),
                    names: std::collections::BTreeMap::from([("zh-CN".into(), "新游戏".into())]),
                    version: "1.0.0".into(),
                    color: Some("#1fb8a6".into()),
                    platform: Some("native".into()),
                    category: Some("game".into()),
                    tags: vec![],
                    icon_path: None,
                },
                PendingItem {
                    id: "dev.example.old1".into(),
                    kind: Kind::App,
                    name: "Old 1".into(),
                    names: std::collections::BTreeMap::new(),
                    version: "2.0.0".into(),
                    color: None,
                    platform: None,
                    category: None,
                    tags: vec![],
                    icon_path: None,
                },
            ],
        };
        app.apply_inbox_poll(InboxPoll {
            state: State {
                pending: Pending::Plan(plan),
                results: None,
                applying: true,
                this_boot: true,
                names: std::collections::BTreeMap::new(),
                live: Some(live),
            },
            seen: None,
        });

        assert_eq!(app.active_unpack_badge(), Some((Some(64), 2)));
        assert_eq!(app.active_download_badge(), None);
        let shelf = app.home_shelf_items();
        assert!(matches!(
            shelf[0],
            HomeItem::Unpacking(p, crate::storefront::JobStatus::Unpacking(640, 1000)) if p.id == "io.gizlet.fresh"
        ));
        // Updating an already-installed app (`dev.example.old1`) overlays its existing tile without duplication.
        assert_eq!(app.home_inbox_unpacking_items().len(), 1);
        assert_eq!(
            app.package_activity_status("dev.example.old1"),
            Some(crate::storefront::JobStatus::UnpackQueued)
        );
        let grid = app.home_grid_items();
        assert!(matches!(
            grid[0],
            HomeItem::Unpacking(p, crate::storefront::JobStatus::Unpacking(640, 1000)) if p.id == "io.gizlet.fresh"
        ));

        // The pinned preview moved the installed app to slot 1. Reclassifying
        // the preview must keep the remaining native app focused in slot 0.
        app.redesign.home_view = HomeView::Platforms;
        app.redesign.home_platform = Some("native");
        assert_eq!(app.home_grid_focused_id().as_deref(), Some("dev.example.old1"));
        app.inbox.state.as_mut().unwrap().live.as_mut().unwrap().pending[0].tags = vec!["launcher".into()];
        assert_eq!(app.home_grid_items().len(), 1);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some("dev.example.old1"));
        assert_eq!(app.return_redesign().home_grid_id.as_deref(), Some("dev.example.old1"));
        app.redesign.home_view = HomeView::Shelf;
        app.redesign.home_platform = None;

        // Pressing Start on an inbox-unpacking tile shows a non-blocking wait toast.
        app.home_tile = 0;
        app.redesigned_home_input(&[Action::Start]);
        assert!(!app.toasts.is_empty());
        assert_eq!(app.page(), Page::Home);

        // Pressing A opens Settings -> Store to inspect inbox progress.
        app.redesigned_home_input(&[Action::A]);
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.focused_category(), Category::Store);
        app.pages.pop();

        // Pressing Y no longer opens HomeNav; R2 switches subview directly; Select enters/exits All Search.
        app.redesigned_home_input(&[Action::Y]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.handle_input(&press(Action::Select), 0.016);
        assert!(app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.home_view_mode(), ViewMode::List);
        app.handle_input(&press(Action::Select), 0.016);
        assert!(!app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);

        // 2. Dropped `.gzl` background unpack job in `store_jobs` reports separately from Store downloads
        //    and overlays its tile cleanly.
        app.inbox.state = None;
        app.store.job = Some(Job {
            repo: String::new(),
            id: "dev.example.old1".into(),
            name: "Old 1".into(),
            removing: false,
            can_cancel: false,
            cancelling: false,
            progress: Some(Progress::Unpacking(35, 100)),
            switching: None,
            kind: Some(Kind::App),
            unpacking: true,
        });
        assert_eq!(app.active_download_badge(), None);
        assert_eq!(app.active_unpack_badge(), Some((Some(35), 1)));
        assert_eq!(
            app.package_activity_status("dev.example.old1"),
            Some(crate::storefront::JobStatus::Unpacking(35, 100))
        );
        assert!(!app.has_spinning_unpack());
        // Finalizing (`Installing` / `Unpacking(0, 0)`) spins.
        app.store.job.as_mut().unwrap().progress = Some(Progress::Installing);
        assert!(app.has_spinning_unpack());
        assert_eq!(
            app.package_activity_status("dev.example.old1"),
            Some(crate::storefront::JobStatus::Unpacking(0, 0))
        );

        // 3. Reconnecting while an offline unpack attempt is still in flight retries automatically
        //    when `UnpackMissingRuntime` arrives later, instead of stranding the app paused.
        app.store.job = None;
        let gzl_path = prefix.join("device/packages/apps/pending-retry.gzl");
        std::fs::write(&gzl_path, b"stub").unwrap();
        let stamp = {
            let m = std::fs::symlink_metadata(&gzl_path).unwrap();
            (m.modified().unwrap(), m.len())
        };
        app.apps[0].pending_gzl = Some(gzl_path);
        app.was_online = false;
        app.online_epoch = 0;
        app.dropped_gzl_attempted.insert("dev.example.old1".into(), stamp);
        app.dropped_gzl_attempt_epoch.insert("dev.example.old1".into(), 0);
        // Connectivity transitions offline -> online before the offline failure arrives.
        app.was_online = true;
        app.online_epoch = 1;
        app.handle_unpack_missing_runtime(
            "dev.example.old1".into(),
            "Old 1".into(),
            vec!["runtime-godot4".into()],
        );
        assert!(
            !app.dropped_gzl_missing_runtime.contains_key("dev.example.old1"),
            "late missing-runtime failure after reconnect should retry rather than stay paused"
        );
        assert_eq!(app.dropped_gzl_attempt_epoch.get("dev.example.old1"), Some(&1));

        // A second missing-runtime failure at the SAME online_epoch pauses normally (no retry loop).
        app.store.job = None;
        app.store.queue.clear();
        app.handle_unpack_missing_runtime(
            "dev.example.old1".into(),
            "Old 1".into(),
            vec!["runtime-godot4".into()],
        );
        assert_eq!(
            app.dropped_gzl_missing_runtime.get("dev.example.old1").map(Vec::as_slice),
            Some(&["runtime-godot4".to_string()][..])
        );

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn phase2_store_direct_lookup_power_guards_fullscreen_drawer_and_inbox_safety() {
        use gizlet_launcher::inbox::{LiveProgress, Pending, PendingItem, Plan, ProgressPhase, State};

        let prefix = test_prefix("phase2-interactions");
        install_app(&prefix, "dev.example.a");
        install_app(&prefix, "dev.example.b");
        let (system, requests) = System::for_test();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.system = system;
        app.welcome = None;
        app.pages = vec![Page::Home];
        app.settings.language = Language::En;

        // 1. StoreNav has exact 6 items (Featured + 4 awesome primary categories + Updates); Select opens Store All Search.
        assert_eq!(
            redesign::STORE_MENU.as_slice(),
            &[
                redesign::StoreNavItem::Featured,
                redesign::StoreNavItem::Games,
                redesign::StoreNavItem::Apps,
                redesign::StoreNavItem::Services,
                redesign::StoreNavItem::Launchers,
                redesign::StoreNavItem::Updates,
            ]
        );
        app.go_module(NavModule::Store, 1.0);
        app.handle_input(&press(Action::Select), 0.016);
        assert_eq!(app.store.section, storefront::StoreSection::All);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);
        assert_eq!(app.redesign.search.store_input_mode, SearchInputMode::Qwerty);

        app.handle_input(&press(Action::Select), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.store.section, storefront::StoreSection::Featured);
        app.store.select_section(storefront::StoreSection::Games, false);
        app.open_drawer(Drawer::StoreFilter);
        assert_eq!(app.redesign.store_filter_sel, (0, 0));
        // StoreFilter row 0 selects primary Store category or resets filter without leaving drawer.
        app.drawer_input(&[Action::Right, Action::Right, Action::A]);
        assert_eq!(app.store.section, storefront::StoreSection::Apps);
        assert_eq!(app.redesign.drawer, Drawer::StoreFilter);
        app.close_drawer();
        app.store.select_section(storefront::StoreSection::Games, false);

        // 2. ReturnStore preserves redesigned browse state (section, platform, filters, sel, carousel).
        app.store.select_section(storefront::StoreSection::Platforms, false);
        app.store.plat_sel = 4;
        app.store.select_platform(Some(4));
        app.store.set_store_kind(storefront::StoreKind::Game);
        app.store.toggle_store_tag(1 << 2);
        app.store.store_sel = 7;
        app.store.carousel = 2;
        let saved = serde_json::to_vec(&app.store.return_state()).unwrap();
        let mut restored_app = App::with_prefix(prefix.clone(), None);
        restored_app.store.restore_state(serde_json::from_slice(&saved).unwrap());
        assert_eq!(restored_app.store.section, storefront::StoreSection::Platforms);
        assert_eq!(restored_app.store.store_platform, Some(4));
        assert_eq!(restored_app.store.plat_sel, 4);
        assert_eq!(restored_app.store.store_kind, storefront::StoreKind::Game);
        assert_eq!(restored_app.store.store_tags, 1 << 2);
        assert_eq!(restored_app.store.store_sel, 7);
        assert_eq!(restored_app.store.carousel, 2);

        // 3. Fullscreen screenshot/QR viewer in StoreDetail blocks Fn/Select drawers.
        app.store.open("github.com/gizlet/overeaten", None);
        app.push(Page::StoreDetail);
        app.store.detail.as_mut().unwrap().viewer = Some(0);
        assert!(app.store_fullscreen_viewer_open());
        app.handle_input(&press(Action::Home), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.handle_input(&press(Action::Select), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.pages.pop();

        // 4. Power guards: unsupported Sleep in Quick is blocked; inbox.applying blocks Reboot/PowerOff.
        let mut snap = crate::system::probe(prefix.clone());
        snap.power = vec![PowerAction::Reboot, PowerAction::PowerOff];
        app.snapshot = Some(snap);
        assert!(!app.power_action_supported(PowerAction::Sleep));
        app.trigger_power_action(PowerAction::Sleep);
        assert!(requests.try_recv().is_err());

        // 5. #298 inbox updating an installed app blocks launch, hides Open/Uninstall, redirects Y,
        //    refocuses Home, blocks Reboot/PowerOff, and hides unpack badge in Kids mode.
        app.go_module(NavModule::Home, -1.0);
        app.home_tile = 0;
        let focused_before = app.home_at_focus();
        app.apply_inbox_poll(InboxPoll {
            state: State {
                pending: Pending::Plan(Plan {
                    id: "p2".into(),
                    from: "Host".into(),
                    created: None,
                    changes: vec![],
                }),
                results: None,
                applying: true,
                this_boot: true,
                names: std::collections::BTreeMap::new(),
                live: Some(LiveProgress {
                    plan: "p2".into(),
                    total: 2,
                    done: 0,
                    active_id: Some("io.gizlet.brandnew".into()),
                    active_kind: Some(apps::Kind::App),
                    phase: ProgressPhase::Unpacking,
                    bytes_done: 500,
                    bytes_total: 1000,
                    pending: vec![
                        PendingItem {
                            id: "io.gizlet.brandnew".into(),
                            kind: apps::Kind::App,
                            name: "Brand New".into(),
                            names: std::collections::BTreeMap::new(),
                            version: "1.0".into(),
                            color: None,
                            platform: None,
                            category: None,
                            tags: Vec::new(),
                            icon_path: None,
                        },
                        PendingItem {
                            id: "dev.example.a".into(),
                            kind: apps::Kind::App,
                            name: "App A".into(),
                            names: std::collections::BTreeMap::new(),
                            version: "2.0".into(),
                            color: None,
                            platform: None,
                            category: None,
                            tags: Vec::new(),
                            icon_path: None,
                        },
                    ],
                }),
            },
            seen: None,
        });
        assert_eq!(app.home_at_focus(), focused_before, "apply_inbox_poll must refocus Home");
        app.trigger_power_action(PowerAction::Reboot);
        assert!(app.dialog.is_none(), "inbox.applying must block Reboot");
        assert!(requests.try_recv().is_err());

        // Launch blocked for installed app currently being updated by inbox.
        app.toasts.clear();
        app.launch("dev.example.a");
        assert!(app.launching.is_none());
        assert!(!app.toasts.is_empty());

        // AppDetails hides Open & Uninstall while inbox is updating that app.
        app.app_id = Some("dev.example.a".into());
        let items = app.app_items();
        assert!(!items.iter().any(|i| matches!(i.id, ItemId::PackageOpen(_) | ItemId::PackageUninstall(_))));

        // Kids mode hides top-bar unpack badge.
        assert_eq!(app.active_unpack_badge(), Some((Some(50), 2)));
        app.kids = true;
        assert_eq!(app.active_unpack_badge(), None);
        app.kids = false;

        // Shelf linear non-wrapping when count < 6 (`home_shelf_len() == 4`: brandnew + a + b + ViewAll).
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);
        app.home_tile = 0;
        app.redesigned_home_input(&[Action::Left]);
        assert_eq!(app.home_tile, 0, "shelf with < 6 items must clamp at 0, not wrap");
        assert_eq!(app.redesign.shelf_motion[SHELF_HOME].edge_seq, 1);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn phase4_nav_launcher_entry_hints_choice_lr_and_non_cancellable_jobs() {
        let prefix = test_prefix("phase4-ux");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];
        app.time = 20.0;

        // 1. Settings hints stay hidden when focus is in the sidebar (!in_content),
        //    Storage has no Y hint, and signed-out Nets has no Y hint.
        assert!(!Category::ALL.contains(&Category::AssetsScan));
        app.open_settings_cat_focus(Category::Storage, false);
        assert_eq!(app.settings_hints(&[]), (None, None));
        app.focus.in_content = true;
        assert_eq!(app.settings_hints(&[]), (None, None), "Storage must not claim Y refresh");
        app.open_settings_cat_focus(Category::Nets, true);
        assert_eq!(app.settings_hints(&[]).1, None, "signed-out Nets must not claim Y refresh");

        // 2. RuntimeDetails blocks Action::Y and hides hints.
        app.open_settings_cat_focus(Category::Runtimes, true);
        app.redesign.runtime_detail_id = Some("io.gizlet.rt".into());
        assert_eq!(app.settings_hints(&[]), (None, None));

        // 3. Store Updates pressing X does not open a filter drawer or hijack navigation.
        app.go_module(NavModule::Store, 1.0);
        app.store.select_section(crate::storefront::StoreSection::Updates, false);
        app.redesigned_store_input(&[Action::X]);
        assert_eq!(app.redesign.drawer, Drawer::None, "Store Updates X must stay closed");
        assert_eq!(app.store.section, crate::storefront::StoreSection::Updates);

        // 4. go_module leaving Store clears orphaned store.detail & store.search;
        //    B leaving StoreSearch clears store.search.
        app.store.open("github.com/gizlet/example", None);
        app.store.search = Some(crate::storefront::SearchView {
            query: "abc".into(),
            results: None,
            focus: 0,
        });
        app.go_module(NavModule::Home, -1.0);
        assert!(app.store.detail.is_none());
        assert!(app.store.search.is_none());

        app.store.search = Some(crate::storefront::SearchView {
            query: "xyz".into(),
            results: None,
            focus: 0,
        });
        app.push(Page::StoreSearch);
        app.store_search_input(&press(Action::B));
        assert_eq!(app.page(), Page::Home);
        assert!(app.store.search.is_none());

        // 5. Drawer::Nav "My Pocket" pops Page::AppDetails back to Home Shelf.
        app.redesign.home_view = HomeView::All;
        app.push(Page::AppDetails);
        app.open_drawer(Drawer::Nav);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.page(), Page::Home);
        assert_eq!(app.redesign.home_view, HomeView::Shelf);

        // 6. Kids open_settings_category must never double-push Page::Settings.
        app.kids = true;
        app.pages = vec![Page::Kids];
        app.open_settings_category(Category::Profiles);
        app.open_settings_category(Category::Profiles);
        assert_eq!(app.pages.iter().filter(|p| **p == Page::Settings).count(), 1);
        app.kids = false;

        // 7. Quick Wi-Fi refuses toggle when adapter is absent.
        let mut snap = crate::system::probe(prefix.clone());
        if let Ok(w) = &mut snap.wifi {
            w.adapter = false;
            w.on = false;
        }
        app.snapshot = Some(snap);
        assert!(!app.quick_wifi_available());
        assert!(!app.quick_toggle_state(redesign::QuickToggle::Wifi));
        app.open_drawer(Drawer::Quick);
        app.drawer_input(&[Action::A]);
        assert!(app.wifi.switching.is_none(), "missing Wi-Fi adapter must refuse Quick toggle");

        // 8. Downloads hides cancel button when !job.can_cancel.
        app.store.job = Some(gizlet_launcher::store_jobs::Job {
            id: "io.gizlet.drop".into(),
            repo: String::new(),
            name: "Dropped".into(),
            removing: false,
            unpacking: true,
            switching: None,
            can_cancel: false,
            cancelling: false,
            progress: Some(gizlet_launcher::store::Progress::Unpacking(10, 100)),
            kind: Some(apps::Kind::App),
        });
        let dl_items = app.downloads_settings_items();
        assert!(
            !dl_items.iter().any(|i| matches!(i.id, ItemId::StoreCancel(_))),
            "non-cancellable jobs must not render a StoreCancel button"
        );

        // 9. RuntimeCatalogChannel responds to Action::Left / Action::Right.
        app.open_settings_cat_focus(Category::Runtimes, true);
        let ch_idx = app
            .settings_items(Category::Runtimes)
            .iter()
            .position(|i| i.id == ItemId::RuntimeCatalogChannel)
            .unwrap();
        app.focus.item = ch_idx;
        assert_eq!(app.store.runtime_catalog_channel, gizlet_launcher::store::Channel::Stable);
        app.settings_input(&press(Action::Right));
        assert_eq!(app.store.runtime_catalog_channel, gizlet_launcher::store::Channel::Dev);
        app.settings_input(&press(Action::Left));
        assert_eq!(app.store.runtime_catalog_channel, gizlet_launcher::store::Channel::Stable);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn l2_r2_bar_can_browse_a_single_platform_and_restore_it_after_launch() {
        let prefix = test_prefix("single-platform-menu");
        let id = "dev.example.native";
        install_app(&prefix, id);
        let mut app = App::with_prefix(prefix.clone(), None);
        assert!(!app.home_has_platforms());
        // L2/R2 bar lists Recent, Games, Apps, Launchers, Updates.
        app.handle_input(&press(Action::R2), 0.01);
        assert_eq!(app.redesign.home_view, HomeView::Games);
        app.handle_input(&press(Action::R2), 0.01);
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        assert_eq!(app.redesign.home_platform, None);
        let saved = app.return_redesign();
        app.redesign.home_view = HomeView::Shelf;
        app.restore_redesign(saved);
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some(id));
        // Y no longer opens HomeNav on Home.
        app.handle_input(&press(Action::Y), 0.01);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.handle_input(&press(Action::Start), 0.01);
        assert_eq!(app.launching.take().unwrap().id, id);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn start_runs_the_focused_store_app_without_activating_the_selected_offer() {
        use crate::storefront::{Load, SearchView, StoreSection};
        use gizlet_launcher::store::Summary;

        let prefix = test_prefix("store-start");
        let id = "dev.example.ready";
        install_app(&prefix, id);
        let mut app = App::with_prefix(prefix.clone(), None);
        app.pages = vec![Page::Home, Page::Store];
        let card = |id: &str| -> Summary {
            serde_json::from_value(serde_json::json!({
                "id": id, "repo": format!("github.com/fixture/{id}"), "name": id,
                "kind": "app", "version": "1.0.0", "category": "game"
            })).unwrap()
        };
        let missing = "dev.example.missing";
        let cards = vec![card(missing), card(id)];
        let run = |app: &mut App| {
            let page = app.page();
            app.handle_input(&press(Action::Start), 0.01);
            assert_eq!(app.page(), page);
            assert_eq!(app.launching.take().unwrap().id, id);
            assert!(app.dialog.is_none());
            assert!(!app.store.busy());
        };
        app.store.section = StoreSection::Games;
        app.store.seed_browse_for_test(cards.clone());
        app.store.store_sel = 1;
        run(&mut app);
        app.store.store_sel = 0;
        app.handle_input(&press(Action::Start), 0.01);
        assert_eq!(app.toasts.last().unwrap().text, T::LaunchNotInstalled.fmt(app.lang(), &[missing]));
        assert!(!app.is_launching());
        assert_eq!(app.page(), Page::Store);
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.page(), Page::StoreDetail);
        app.handle_input(&press(Action::Start), 0.01);
        assert_eq!(app.toasts.last().unwrap().text, T::LaunchNotInstalled.fmt(app.lang(), &[missing]));
        assert!(!app.store.busy());
        app.handle_input(&press(Action::B), 0.01);

        app.enter_quick_list();
        app.store.seed_browse_for_test(cards.clone());
        app.store.store_sel = 0;
        app.redesign.search.store_query = id.into();
        app.redesign.search.focus_list = true;
        run(&mut app);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.active_search_query(), id);
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.page(), Page::StoreDetail);
        run(&mut app);
        app.handle_input(&press(Action::B), 0.01);
        assert_eq!(app.redesign.drawer, Drawer::Search, "returning from detail restores fixed search sidebar");
        app.exit_quick_list(false);

        app.store.section = StoreSection::Updates;
        app.store.app_update_cards = vec![card(id)];
        app.store.store_sel = 0;
        app.handle_input(&press(Action::Start), 0.01);
        assert!(!app.is_launching() && !app.store.busy());
        app.store.store_sel = 1;
        run(&mut app);
        app.store.search = Some(SearchView { query: "ready".into(), results: Some(Load::Ready(cards)), focus: 1 });
        app.push(Page::StoreSearch);
        run(&mut app);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn start_reports_pending_downloads_in_both_modules() {
        use gizlet_launcher::store::Progress;
        use gizlet_launcher::store_jobs::Job;

        let prefix = test_prefix("start-downloading");
        let installed = "dev.example.ready";
        install_app(&prefix, installed);
        let mut app = App::with_prefix(prefix.clone(), None);
        let id = "dev.example.download";
        let repo = "github.com/fixture/download";
        app.store.job = Some(Job {
            repo: repo.into(), id: id.into(), name: "Game".into(), kind: Some(apps::Kind::App),
            removing: false, can_cancel: true, cancelling: false, switching: None, unpacking: false,
            progress: Some(Progress::Downloading(20, 100)),
        });
        let check = |app: &mut App, name: &str| {
            let page = app.page();
            app.toasts.clear();
            app.handle_input(&press(Action::Start), 0.01);
            assert_eq!(app.page(), page);
            assert!(!app.is_launching());
            assert_eq!(app.toasts.last().unwrap().text, T::LaunchDownloadingWait.fmt(app.lang(), &[name]));
            assert!(!app.store.job.as_ref().unwrap().cancelling);
        };
        for view in [HomeView::Shelf, HomeView::All, HomeView::List] {
            app.redesign.home_view = view;
            check(&mut app, "Game");
        }
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.page(), Page::StoreDetail);
        assert!(app.store.detail.as_ref().unwrap().summary().is_none());
        check(&mut app, "Game");
        app.handle_input(&press(Action::B), 0.01);
        app.push(Page::Store);
        app.store.section = storefront::StoreSection::All;
        app.store.seed_browse_for_test(vec![serde_json::from_value(serde_json::json!({
            "repo": repo, "id": id, "name": "Game", "kind": "app", "version": "1.0.0"
        })).unwrap()]);
        check(&mut app, "Game");
        app.handle_input(&press(Action::A), 0.01);
        check(&mut app, "Game");
        app.store.job.as_mut().unwrap().id = installed.into();
        app.pages = vec![Page::Home];
        app.redesign.home_view = HomeView::Shelf;
        check(&mut app, installed);
        app.handle_input(&press(Action::A), 0.01);
        assert_eq!(app.page(), Page::AppDetails);
        check(&mut app, installed);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn home_a_opens_details_start_launches_and_y_opens_home_nav_drawer() {
        let prefix = test_prefix("home-nav-controls");
        install_app(&prefix, "dev.example.alpha");
        install_app(&prefix, "dev.example.beta");
        // Tag beta as Launcher so >= 2 Home-visible buckets (Gizlet + Launchers) unlock the Platforms item.
        let beta_manifest = prefix.join("device/packages/apps/dev.example.beta/manifest.json");
        let raw = std::fs::read_to_string(&beta_manifest).unwrap();
        let patched = raw.replacen("}", r#","tags":["launcher"]}"#, 1);
        std::fs::write(&beta_manifest, patched).unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];
        assert_eq!(app.redesign.home_view, HomeView::Shelf);
        assert!(!app.home_has_platforms());
        let first_id = app.home_shelf_items()[0].id().to_owned();

        let assert_launched = |app: &mut App, expected_id: &str| {
            let want = T::Starting.fmt(app.lang(), &[expected_id]);
            assert_eq!(app.launching.as_ref().map(|l| l.id.as_str()), Some(expected_id));
            assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(want.as_str()));
            app.toasts.clear();
            app.launching = None;
        };

        // 1. Shelf: A opens AppDetails, B returns cleanly; Start launches directly.
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.app_id.as_deref(), Some(first_id.as_str()));
        // Inside AppDetails, moving focus away from Open and pressing Start still launches directly.
        app.update(&press(Action::Down), 0.016);
        app.update(&press(Action::Start), 0.016);
        assert_launched(&mut app, &first_id);
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Home);
        assert_eq!(app.redesign.home_view, HomeView::Shelf);

        app.update(&press(Action::Start), 0.016);
        assert_launched(&mut app, &first_id);

        // 2. Shelf has pure recent items (no By Platform or View All utility cards); R2 steps to Games/Apps grid.
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);
        assert_eq!(app.home_shelf_len(), app.home_shelf_items().len());
        app.update(&press(Action::R2), 0.016);
        assert_eq!(app.redesign.home_view, HomeView::Games);
        app.update(&press(Action::R2), 0.016);
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        assert_eq!(app.home_view_mode(), ViewMode::Grid);

        // 3. Home Apps grid: A opens AppDetails (B returns and preserves focus), Start launches directly.
        let grid_id = app.home_grid_items()[0].id().to_owned();
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.app_id.as_deref(), Some(grid_id.as_str()));
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Home);
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some(grid_id.as_str()));

        app.update(&press(Action::Start), 0.016);
        assert_launched(&mut app, &grid_id);

        // 4. Y no longer opens HomeNav on Home; L2/R2 switches directly across [Recent, Games, Apps, Services, Launchers, Updates].
        app.update(&press(Action::Y), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        let nav_items = app.home_nav_items();
        assert_eq!(
            nav_items,
            vec![
                HomeNavItem::Shelf,
                HomeNavItem::Games,
                HomeNavItem::Apps,
                HomeNavItem::Services,
                HomeNavItem::Launchers,
                HomeNavItem::Updates,
            ]
        );
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        assert_eq!(app.home_grid_focused_id().as_deref(), Some(grid_id.as_str()));

        // X opens pure HomeFilter (row 0 = Kind, never hijacks navigation to Search); B does not close it; X closes it.
        app.update(&press(Action::X), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::HomeFilter);
        assert_eq!(app.redesign.home_filter_sel, (0, 0));
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::HomeFilter);
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::HomeFilter);
        app.update(&press(Action::X), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);

        // 5. Select enters All Search directly with fixed right QWERTY sidebar;
        //    with focus on left list: A opens AppDetails (B returns with Search sidebar restored), Start launches.
        app.update(&press(Action::Select), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert!(app.redesign.quick_list);
        assert_eq!(app.home_view_mode(), ViewMode::List);
        assert!(app.in_home_list());

        app.redesign.search.focus_list = true;
        let list_id = app.home_list_focused_id().unwrap();
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.app_id.as_deref(), Some(list_id.as_str()));
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::Home);
        assert!(app.in_home_list());
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.home_list_focused_id().as_deref(), Some(list_id.as_str()));

        app.update(&press(Action::Start), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_launched(&mut app, &list_id);

        // Pressing Select closes All Search cleanly; L2 steps back to Recent Shelf directly.
        app.update(&press(Action::Select), 0.016);
        assert!(!app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.home_view_mode(), ViewMode::Grid);
        while app.redesign.home_view != HomeView::Shelf {
            app.update(&press(Action::L2), 0.016);
        }
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.redesign.home_view, HomeView::Shelf);
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);

        // 5b. Pressing Up from top focuses Level-2 subview bar first, then Level-1 top-bar module strip;
        //     Right switches to Store Featured (3D Coverflow) then My ROMs keeping top-nav focused; Down steps cleanly
        //     from Level-1 -> Level-2 -> content; switching back resets My Pocket to Shelf and Store to Featured.
        app.update(&press(Action::Up), 0.016);
        assert!(app.redesign.sub_nav_focused);
        assert!(!app.redesign.top_nav_focused);
        app.update(&press(Action::Up), 0.016);
        assert!(app.redesign.top_nav_focused);
        assert!(!app.redesign.sub_nav_focused);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.store.section, storefront::StoreSection::Featured);
        assert!(app.redesign.top_nav_focused);
        app.update(&press(Action::Down), 0.016);
        assert!(!app.redesign.top_nav_focused);
        assert!(app.redesign.sub_nav_focused);
        app.update(&press(Action::Down), 0.016);
        assert!(!app.redesign.top_nav_focused);
        assert!(!app.redesign.sub_nav_focused);
        app.update(&press(Action::Up), 0.016);
        app.update(&press(Action::Up), 0.016);
        assert!(app.redesign.top_nav_focused);
        app.update(&press(Action::Right), 0.016);
        assert_eq!(app.page(), Page::Roms);
        assert!(app.redesign.top_nav_focused);
        // Leave Store on Updates, switch to Home (resets to Shelf), switch back to Store (resets to Featured!).
        app.go_module(NavModule::Store, -1.0);
        app.store.select_section(storefront::StoreSection::Updates, false);
        app.go_module(NavModule::Home, -1.0);
        assert_eq!(app.redesign.home_view, HomeView::Shelf);
        app.redesign.home_view = HomeView::Updates;
        app.go_module(NavModule::Store, 1.0);
        assert_eq!(app.store.section, storefront::StoreSection::Featured);
        app.go_module(NavModule::Home, -1.0);
        assert_eq!(app.redesign.home_view, HomeView::Shelf);

        // 6. Kids mode keeps both A and Start launching directly (no AppDetails or HomeNav).
        let profile = app.profiles.current.clone().unwrap();
        app.parental.set_pin("1234").unwrap();
        app.parental.set_child(&profile, true);
        app.parental.set_allowed(&profile, &first_id, true);
        app.kids = true;
        app.pages = vec![Page::Kids];
        app.home_tile = 0;
        app.update(&press(Action::Y), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.update(&press(Action::A), 0.016);
        assert_launched(&mut app, &first_id);
        app.update(&press(Action::Start), 0.016);
        assert_launched(&mut app, &first_id);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn y_quick_list_is_ephemeral_and_x_filter_adjusts_grid_columns() {
        let prefix = test_prefix("quick-list-ephemeral");
        install_app(&prefix, "dev.example.one");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];

        // Fixed native defaults: Home Recent = 3D Coverflow, Home All = Grid, Store Featured = 3D Coverflow, Store other tabs = Grid.
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);
        app.redesign.home_view = HomeView::All;
        assert_eq!(app.home_view_mode(), ViewMode::Grid);
        app.go_module(NavModule::Store, 1.0);
        assert_eq!(app.store_view_mode(), ViewMode::Coverflow);
        app.store.section = storefront::StoreSection::Games;
        assert_eq!(app.store_view_mode(), ViewMode::Grid);
        app.store.section = storefront::StoreSection::All;
        assert_eq!(app.store_view_mode(), ViewMode::Grid);

        // Seed Store All with an icon URL: default Grid loads icons; Y Quick List skips icon downloads.
        let card: gizlet_launcher::store::Summary = serde_json::from_value(serde_json::json!({
            "id": "dev.example.art", "repo": "github.com/fixture/art", "name": "Art",
            "kind": "app", "version": "1.0.0", "category": "game",
            "device_icon_url": "https://example.invalid/icon.png"
        })).unwrap();
        app.store.seed_browse_for_test(vec![card]);
        assert!(!app.store.visible_art_urls_for_test().is_empty(), "Grid default loads icons on Store All");

        // Select enters ephemeral All Search (skips icon downloads); Select again exits back to Grid (re-enables icons).
        app.update(&press(Action::Select), 0.016);
        assert!(app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.store_view_mode(), ViewMode::List);
        assert!(app.store.visible_art_urls_for_test().is_empty(), "All Search skips icon downloads");
        app.update(&press(Action::Select), 0.016);
        assert!(!app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert_eq!(app.store_view_mode(), ViewMode::Grid);
        assert!(!app.store.visible_art_urls_for_test().is_empty(), "Exiting All Search restores Grid icons");

        // B does NOT close Select; Y does NOT open StoreNav anymore; X switches directly to StoreFilter.
        app.update(&press(Action::Select), 0.016);
        assert!(app.redesign.quick_list);
        app.update(&press(Action::B), 0.016);
        assert!(app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        app.update(&press(Action::Y), 0.016);
        assert!(app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::Search);

        // X switches directly to StoreFilter where columns row switches 4/5/6 cols.
        app.update(&press(Action::X), 0.016);
        assert!(!app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::StoreFilter);
        let cols_row = 1 + redesign::store_genre_rows_for(app.store.store_kind, app.lang()).len();
        app.redesign.store_filter_sel = (cols_row, 2); // 6 cols
        app.drawer_input(&[Action::A]);
        assert_eq!(app.display_cols(), 6);
        app.update(&press(Action::X), 0.016);
        assert_eq!(app.redesign.drawer, Drawer::None);

        // Switching module while in Select Search exits it and resets Home to its 3D Coverflow home screen.
        app.update(&press(Action::Select), 0.016);
        assert!(app.redesign.quick_list);
        app.go_module(NavModule::Home, -1.0);
        assert!(!app.redesign.quick_list);
        assert_eq!(app.home_view_mode(), ViewMode::Coverflow);
        assert_eq!(app.display_cols(), 6);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn installed_installer_exposes_manage_in_store_detail_to_toggle_permissions() {
        use gizlet_launcher::permissions::Permission;
        let prefix = test_prefix("store-detail-installer-permissions");
        let id = "io.gizlet.installer.retro";
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(apps::MANIFEST),
            serde_json::json!({
                "schema": 3,
                "kind": "app",
                "id": id,
                "name": "Retro Installer",
                "version": "1.0.0",
                "target": apps::device_target(),
                "tier": "lite",
                "entry": "run.sh",
                "category": "app",
                "tags": ["installer"],
                "permissions": ["apps.read", "apps.launch", "assets.scan", "store.install"]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Home];
        assert_eq!(app.installed_kind(id), Some(apps::Kind::App));

        // Installers stay hidden from every Home shelf/grid view.
        assert!(app.home_filtered_apps().is_empty(), "installer must stay excluded from Home");

        // Opening the installed installer in the Store exposes Offer::Manage next to Open.
        let card: gizlet_launcher::store::Summary = serde_json::from_value(serde_json::json!({
            "id": id,
            "repo": "github.com/gizlet/installer-retro",
            "name": "Retro Installer",
            "kind": "app",
            "version": "1.0.0",
            "category": "app",
            "tags": ["installer"],
            "permissions": ["apps.read", "apps.launch", "assets.scan", "store.install"]
        }))
        .unwrap();
        app.go_module(NavModule::Store, 1.0);
        app.open_store_card(card);
        assert_eq!(app.page(), Page::StoreDetail);

        let offers = app.store_offers();
        let manage_idx = offers
            .iter()
            .position(|o| matches!(o, Offer::Manage))
            .expect("StoreDetail must offer Manage for installed installers");
        let open_idx = offers
            .iter()
            .position(|o| matches!(o, Offer::Open))
            .expect("StoreDetail must offer Open for installed installers");
        assert_eq!(manage_idx, open_idx + 1);

        // Kids mode hides Manage (permission switches are hidden and blocked in kids mode).
        app.kids = true;
        assert!(!app.store_offers().contains(&Offer::Manage));
        app.kids = false;

        // Focus Manage on StoreDetail and press A -> opens Page::AppDetails with permission switches.
        app.store.detail.as_mut().unwrap().focus = storefront::DetailFocus::Actions(manage_idx);
        app.update(&press(Action::A), 0.016);
        assert_eq!(app.page(), Page::AppDetails);

        let items = app.app_items();
        let scan_pos = items
            .iter()
            .position(|i| i.id == ItemId::Permission(id.into(), "assets.scan"))
            .expect("AppDetails must expose assets.scan toggle");
        let install_pos = items
            .iter()
            .position(|i| i.id == ItemId::Permission(id.into(), "store.install"))
            .expect("AppDetails must expose store.install toggle");
        assert!(app.grants.granted(id).is_empty(), "fresh installer starts with all permissions off");

        // Toggle assets.scan and store.install ON through AppDetails UI.
        app.focus.item = scan_pos;
        app.update(&press(Action::A), 0.016);
        app.focus.item = install_pos;
        app.update(&press(Action::A), 0.016);
        let granted = app.grants.granted(id);
        assert!(granted.contains(&Permission::AssetsScan));
        assert!(granted.contains(&Permission::StoreInstall));

        // Pressing B returns cleanly to StoreDetail.
        app.update(&press(Action::B), 0.016);
        assert_eq!(app.page(), Page::StoreDetail);

        let _ = std::fs::remove_dir_all(prefix);
    }
}
