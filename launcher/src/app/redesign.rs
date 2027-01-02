//! Redesign state & navigation for the 640×480 (ZOOM = 1.5) launcher:
//! orthogonal frosted drawers (`Fn` 4×4 quick settings, `Select` 4/5-module nav,
//! Home `Y` view menu, Home `X` filter, Store `Y` 3-section nav, Store `X`
//! kind+23-tag filter), 4-state Home (`Shelf` / `All` / `Platforms` / `List`),
//! `Services` + 4 system tiles, `Settings → Downloads`, `Settings → Runtimes`
//! (with inline `RuntimeDetails` drill-down), and `Settings → System` power actions.

use super::{
    App, Category, Dialog, DialogAction, Item, ItemId, ItemValue, Page, HOME_RECENT_LIMIT,
};
use crate::assets::{app_card_key, LAUNCHER_CARD, PLATFORMS};
use crate::i18n::{human_size, T};
use crate::input::Action;
use crate::storefront::{JobStatus, Load, StoreKind, StoreSection, Storefront};
use crate::system::{PowerAction, Request};
use gizlet_packages::apps::{self, Kind, Library};
use gizlet_packages::inbox;
use gizlet_packages::store::Channel;
use gizlet_packages::store_jobs::Job;
use rayui::platform::sound::Sfx;
use std::sync::mpsc::{self, Receiver};

pub const QUICK_COLS: usize = 4;
pub const QUICK_TILE_ROWS: usize = 4;
/// The 6 Store sidebar destinations (`Y` drawer):
/// `Featured` + 4 curated (`awesome = true`) primary categories + separator + `Updates`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreNavItem {
    Featured,
    Games,
    Apps,
    Services,
    Launchers,
    Updates,
}

pub static STORE_MENU: std::sync::LazyLock<Vec<StoreNavItem>> = std::sync::LazyLock::new(|| {
    use StoreNavItem::*;
    vec![Featured, Games, Apps, Services, Launchers, Updates]
});

impl StoreNavItem {
    pub fn index(self) -> usize {
        STORE_MENU.iter().position(|&item| item == self).unwrap_or(0)
    }

    pub fn current(store: &Storefront) -> Self {
        match store.section {
            StoreSection::Featured => Self::Featured,
            StoreSection::Games => Self::Games,
            StoreSection::Apps => Self::Apps,
            StoreSection::Services => Self::Services,
            StoreSection::Launchers => Self::Launchers,
            StoreSection::Updates => Self::Updates,
            _ => Self::Featured,
        }
    }
}

pub const HOME_COLUMNS: [usize; 3] = [4, 5, 6];
pub const ROMS_COLUMNS: [usize; 3] = [3, 4, 5];

pub const SHELF_HOME: usize = 0;
pub const SHELF_HOME_PLAT: usize = 1;
pub const SHELF_KIDS: usize = 2;
pub const SHELF_STORE: usize = 3;

/// Per-page display layout (`Recent` = Coverflow, other pages = Grid, `Select` = List).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ViewMode {
    Coverflow,
    #[default]
    Grid,
    List,
}

/// Cumulative directional step & edge-bounce events for one 3D coverflow shelf,
/// consumed read-only by `ui::scene::ShelfAnim` without unbounded history vectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShelfMotion {
    pub step_acc: i64,
    pub edge_seq: u64,
    pub edge_dir: i32,
}

/// Five iPhone-style Settings sidebar groups covering all 22 [`Category::ALL`] items.
pub const SETTINGS_GROUPS: [T; 5] = [
    T::SettingsGroupAccount,
    T::SettingsGroupConn,
    T::SettingsGroupDevice,
    T::SettingsGroupStorage,
    T::SettingsGroupSystem,
];

/// 23 canonical [`CANONICAL_TAGS`] indices grouped by `(kind_id, row)` (`1` game, `2` app, `3` service).
pub const STORE_GENRE_ROWS_ZH: [(usize, &[usize]); 7] = [
    (1, &[0, 1, 2, 3]),     // 动作, 冒险, 街机, 益智
    (1, &[4, 5, 6, 7]),     // 平台跳跃, 角色扮演, 竞速, 射击
    (1, &[8, 9, 10]),       // 策略, 体育, 模拟
    (1, &[11, 12]),         // 休闲, 模拟器
    (2, &[13, 14, 15, 16]), // 影音, 阅读, 效率, 学习
    (2, &[17, 18, 19]),     // 工具, 开发, 启动器
    (3, &[20, 21, 22]),     // 网络, 同步, 服务
];

/// Narrower English rows (`<= 3` chips) so long canonical labels fit inside the 408 px filter drawer.
pub const STORE_GENRE_ROWS_EN: [(usize, &[usize]); 9] = [
    (1, &[0, 1, 3]),        // Action, Adventure, Puzzle
    (1, &[2, 4, 6]),        // Arcade & retro, Platformer, Racing
    (1, &[5, 7]),           // RPG & roguelike, Shooter
    (1, &[8, 9, 10]),       // Strategy & cards, Sports, Simulation
    (1, &[11, 12]),         // Casual & family, Emulators
    (2, &[13, 14]),         // Music & media, Reading
    (2, &[15, 16, 17]),     // Productivity, Learning, Utilities
    (2, &[18, 19]),         // Developer tools, Launchers
    (3, &[20, 21, 22]),     // Network & remote, Sync & backup, Servers
];

pub fn store_genre_rows_for(kind: StoreKind, lang: gizlet_base::settings::Language) -> Vec<&'static [usize]> {
    let want = match kind {
        StoreKind::All => 0,
        StoreKind::Game => 1,
        StoreKind::App => 2,
        StoreKind::Service => 3,
    };
    let rows: &[(usize, &[usize])] = if lang == gizlet_base::settings::Language::En {
        &STORE_GENRE_ROWS_EN
    } else {
        &STORE_GENRE_ROWS_ZH
    };
    rows.iter()
        .filter(|(k, _)| want == 0 || *k == want)
        .map(|(_, r)| *r)
        .collect()
}

/// Tag rows shown in Store's `X` filter drawer for `section`: omits the `launcher` tag chip
/// inside `StoreSection::Apps`, since Launchers have their own Store category and `Apps` excludes them.
pub fn store_genre_rows_for_section(
    section: StoreSection,
    kind: StoreKind,
    lang: gizlet_base::settings::Language,
) -> Vec<Vec<usize>> {
    let omit_launcher = section == StoreSection::Apps;
    store_genre_rows_for(kind, lang)
        .into_iter()
        .filter_map(|row| {
            let filtered: Vec<usize> = row
                .iter()
                .copied()
                .filter(|&idx| !(omit_launcher && super::CANONICAL_TAGS[idx].id == LAUNCHER_CARD))
                .collect();
            (!filtered.is_empty()).then_some(filtered)
        })
        .collect()
}

/// Home's `X` filter reuses the 20 game+app canonical tags grouped by kind (`0` all, `1` game, `2` app).
pub fn home_tag_rows_for(kind: StoreKind, lang: gizlet_base::settings::Language) -> Vec<&'static [usize]> {
    let rows: &[(usize, &[usize])] = if lang == gizlet_base::settings::Language::En {
        &STORE_GENRE_ROWS_EN
    } else {
        &STORE_GENRE_ROWS_ZH
    };
    match kind {
        StoreKind::Game => rows.iter().filter(|(k, _)| *k == 1).map(|(_, r)| *r).collect(),
        StoreKind::App => rows.iter().filter(|(k, _)| *k == 2).map(|(_, r)| *r).collect(),
        _ => rows.iter().filter(|(k, _)| *k == 1 || *k == 2).map(|(_, r)| *r).collect(),
    }
}

/// Side drawer opened over the current page (orthogonal to [`Page`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Drawer {
    #[default]
    None,
    Quick,
    Nav,
    HomeNav,
    HomeFilter,
    StoreNav,
    StoreFilter,
    RomsFilter,
    /// Right-side live search drawer opened via `X` inside the temporary `Y` quick list.
    Search,
}

/// Items in My Pocket's `L2`/`R2` subview bar (`Recent`, `Games`, `Apps`, `Services`, `Launchers`, `Updates`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeNavItem {
    Shelf,
    Games,
    Apps,
    Services,
    Launchers,
    Screenshots,
    Updates,
    All,
    Platform(usize),
}

impl HomeNavItem {
    pub fn matches_state(self, view: HomeView, platform: Option<&str>) -> bool {
        match (self, view) {
            (Self::Shelf, HomeView::Shelf) => true,
            (Self::Games, HomeView::Games) => true,
            (Self::Apps, HomeView::Apps) => true,
            (Self::Services, HomeView::Services) => true,
            (Self::Launchers, HomeView::Launchers) => true,
            (Self::Screenshots, HomeView::Screenshots) => true,
            (Self::All, HomeView::All) => true,
            (Self::Updates, HomeView::Updates) => true,
            (Self::Platform(i), HomeView::Platforms) => {
                PLATFORMS.get(i).is_some_and(|p| platform == Some(p.key))
            }
            _ => false,
        }
    }
}

/// Top-level modules navigated via `Select` and `L`/`R` (cyclic).
/// Services live inside `Settings → Services`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavModule {
    Home,
    Store,
    Roms,
    NowPlaying,
    Settings,
}

impl NavModule {
    pub const ALL: [NavModule; 5] = [
        Self::Home,
        Self::Store,
        Self::Roms,
        Self::NowPlaying,
        Self::Settings,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub fn from_page(page: Page) -> Self {
        match page {
            Page::Home | Page::Library | Page::AppDetails | Page::Kids | Page::Welcome => Self::Home,
            Page::Roms | Page::RomMatchPicker => Self::Roms,
            Page::NowPlaying => Self::NowPlaying,
            Page::Store | Page::StoreDetail | Page::StoreComments | Page::StoreSearch => Self::Store,
            Page::Services
            | Page::ServiceDetails
            | Page::Settings
            | Page::RuntimeDetails
            | Page::ProfileDetails
            | Page::BtRemoteConfig
            | Page::GamepadConfig
            | Page::ButtonTest
            | Page::AppButtonMap
            | Page::UsbGamepad
            | Page::DisplayTest
            | Page::AudioTest
            | Page::Diagnostics
            | Page::Power => Self::Settings,
        }
    }

    pub fn title(self) -> T {
        match self {
            Self::Home => T::NavHome,
            Self::Roms => T::NavRoms,
            Self::NowPlaying => T::NowPlaying,
            Self::Store => T::Store,
            Self::Settings => T::Settings,
        }
    }

    pub fn blurb(self) -> T {
        match self {
            Self::Home => T::NavHomeBlurb,
            Self::Roms => T::NavRomsBlurb,
            Self::NowPlaying => T::NavNowPlayingBlurb,
            Self::Store => T::NavStoreBlurb,
            Self::Settings => T::NavSettingsBlurb,
        }
    }

    pub fn hue(self) -> u32 {
        match self {
            Self::Home => 0x2f9de8,
            Self::Roms => 0x16a2a0,
            Self::NowPlaying => 0x6f7bf7,
            Self::Store => 0xe5822b,
            Self::Settings => 0x5b6b85,
        }
    }

    pub fn visible(has_now_playing: bool) -> &'static [NavModule] {
        if has_now_playing {
            &Self::ALL
        } else {
            &[Self::Home, Self::Store, Self::Roms, Self::Settings]
        }
    }
}

/// Home views (`Shelf` 3D coverflow, `Games`/`Apps`/`Services`/`Launchers`/`Updates` grids;
/// `All`/`List`/`Platforms` retained for backward-compatible saved return state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HomeView {
    #[default]
    Shelf,
    Games,
    Apps,
    Services,
    Launchers,
    Screenshots,
    Updates,
    List,
    All,
    Platforms,
}

/// One tile in Home's Shelf or All/Platform grid: a Store app currently downloading,
/// a card-inbox `.gzl` currently unpacking (before it appears on disk), or an installed app
/// (including directly dropped `.gzl` files unpacking in the background).
#[derive(Clone, Copy)]
pub enum HomeItem<'a> {
    Downloading(&'a Job, JobStatus),
    Unpacking(&'a inbox::PendingItem, JobStatus),
    Installed(&'a apps::App),
}

impl<'a> HomeItem<'a> {
    pub fn id(self) -> &'a str {
        match self {
            Self::Downloading(job, _) => &job.id,
            Self::Unpacking(item, _) => &item.id,
            Self::Installed(pkg) => pkg.id(),
        }
    }
}

enum HomeItemAction {
    Installed(String, Kind),
    Downloading(String, String),
    Unpacking(String),
}

impl HomeItemAction {
    fn from_item(item: HomeItem<'_>, lc: &str) -> Self {
        match item {
            HomeItem::Installed(pkg) => Self::Installed(pkg.id().to_owned(), pkg.manifest.kind()),
            HomeItem::Downloading(job, _) => Self::Downloading(job.repo.clone(), job.id.clone()),
            HomeItem::Unpacking(item, _) => Self::Unpacking(item.name_for(lc).to_owned()),
        }
    }
}

/// One tile inside `HomeView::Services` (user-installed services + active downloads/unpacks).
#[derive(Clone, Copy)]
pub enum HomeServiceItem<'a> {
    Downloading(&'a Job, JobStatus),
    Unpacking(&'a inbox::PendingItem, JobStatus),
    Installed(&'a gizlet_packages::services::Service),
}

impl<'a> HomeServiceItem<'a> {
    pub fn id(self) -> &'a str {
        match self {
            Self::Downloading(job, _) => &job.id,
            Self::Unpacking(item, _) => &item.id,
            Self::Installed(svc) => svc.package.id(),
        }
    }
}

/// Home's `X` filter drawer state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HomeFilter {
    /// `All`, `Game`, or `App`.
    #[serde(default)]
    pub kind: StoreKind,
    /// Multi-select bitmask into [`CANONICAL_TAGS`] (OR semantics).
    #[serde(default)]
    pub tags: u32,
    /// `0` = installed (newest first), `1` = recent activity, `2` = name.
    #[serde(default)]
    pub sort: u8,
    /// `4`, `5`, or `6`.
    #[serde(default = "default_home_cols")]
    pub cols: usize,
}

fn default_home_cols() -> usize {
    5
}

/// Serializable redesigned navigation state persisted across app launches via `ReturnPage`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReturnRedesign {
    #[serde(default)]
    pub home_view: HomeView,
    #[serde(default)]
    pub home_platform_key: Option<String>,
    #[serde(default)]
    pub home_plat_key: Option<String>,
    #[serde(default)]
    pub home_filter: HomeFilter,
    #[serde(default)]
    pub home_grid_sel: usize,
    #[serde(default)]
    pub home_grid_id: Option<String>,
    #[serde(default)]
    pub services_sel: usize,
}

impl Default for HomeFilter {
    fn default() -> Self {
        Self { kind: StoreKind::All, tags: 0, sort: 0, cols: 5 }
    }
}

/// True boolean toggles inside `Fn` 4×4 quick settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickToggle {
    Wifi,
    Remote,
    Mute,
    Bgm,
    UiSfx,
    Dark,
    Ssh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickShortcut {
    Bluetooth,
    Cast,
    Lan,
    Downloads,
    Runtimes,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickTile {
    Toggle(QuickToggle),
    Shortcut(QuickShortcut),
    Power(PowerAction),
}

/// Unified 4×4 (16-tile, zero-orphan) quick-settings grid.
pub const QUICK_TILES: [QuickTile; 16] = [
    // Row 0
    QuickTile::Toggle(QuickToggle::Wifi),
    QuickTile::Shortcut(QuickShortcut::Bluetooth),
    QuickTile::Shortcut(QuickShortcut::Cast),
    QuickTile::Toggle(QuickToggle::Remote),
    // Row 1
    QuickTile::Toggle(QuickToggle::Mute),
    QuickTile::Toggle(QuickToggle::Bgm),
    QuickTile::Toggle(QuickToggle::UiSfx),
    QuickTile::Toggle(QuickToggle::Dark),
    // Row 2
    QuickTile::Toggle(QuickToggle::Ssh),
    QuickTile::Shortcut(QuickShortcut::Lan),
    QuickTile::Shortcut(QuickShortcut::Downloads),
    QuickTile::Shortcut(QuickShortcut::Runtimes),
    // Row 3
    QuickTile::Power(PowerAction::Sleep),
    QuickTile::Power(PowerAction::Reboot),
    QuickTile::Power(PowerAction::PowerOff),
    QuickTile::Shortcut(QuickShortcut::Settings),
];

/// Restricted 3-tile quick settings in `Page::Kids`.
pub const KIDS_QUICK_TILES: [QuickTile; 3] = [
    QuickTile::Toggle(QuickToggle::Mute),
    QuickTile::Power(PowerAction::Sleep),
    QuickTile::Shortcut(QuickShortcut::Settings),
];

pub const QUICK_BRIGHTNESS: usize = 16;
pub const QUICK_VOLUME: usize = 17;
pub const QUICK_MUSIC_VOLUME: usize = 18;

/// Four built-in system services shown below installed services on `Page::Services`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemServiceKind {
    Ssh,
    Remote,
    Lan,
    Cast,
}

impl SystemServiceKind {
    pub const ALL: [Self; 4] = [Self::Ssh, Self::Remote, Self::Lan, Self::Cast];

    pub fn title(self) -> T {
        match self {
            Self::Ssh => T::SysSvcSsh,
            Self::Remote => T::SysSvcRemote,
            Self::Lan => T::SysSvcLan,
            Self::Cast => T::SysSvcCast,
        }
    }

    pub fn hue(self) -> u32 {
        match self {
            Self::Ssh => 0x2e9e6e,
            Self::Remote => 0x2f8fe0,
            Self::Lan => 0x8a5ce0,
            Self::Cast => 0x16a2a0,
        }
    }

    pub fn category(self) -> Category {
        match self {
            Self::Ssh | Self::Remote => Category::Ssh,
            Self::Lan => Category::Nets,
            Self::Cast => Category::Display,
        }
    }
}

pub const POWER_TILES: [(PowerAction, T, T, u32); 3] = [
    (PowerAction::Sleep, T::Sleep, T::QuickSleepDesc, 0x6267d6),
    (PowerAction::Reboot, T::Reboot, T::QuickRebootDesc, 0xd48824),
    (PowerAction::PowerOff, T::PowerOff, T::QuickPowerOffDesc, 0xd64045),
];

#[derive(Default)]
pub struct RedesignState {
    pub drawer: Drawer,
    pub drawer_moved: f64,
    pub quick_sel: (usize, usize),
    pub quick_col: usize,
    pub nav_sel: usize,
    pub home_nav_sel: usize,
    pub home_filter: HomeFilter,
    pub home_filter_sel: (usize, usize),
    pub store_nav_sel: usize,
    pub store_filter_sel: (usize, usize),
    pub roms_filter_sel: (usize, usize),
    /// Ephemeral `Select` all-search overlay (left list + fixed right QWERTY sidebar).
    /// Exits on `Select`, `X`, `Y`, or module switch (never closed by `B`, never persisted).
    pub quick_list: bool,
    /// Saved Store browse state `(section, platform, kind, tags, store_sel)` while
    /// `Select` all-search is active, restored untouched on exit.
    pub pre_search_store: Option<(StoreSection, Option<usize>, StoreKind, u32, usize)>,
    /// Timestamp when `NavModule::Home` was entered (drives empty Pocket cover entrance).
    pub home_welcome_entered_at: Option<f64>,
    /// True when D-pad Up from the top of a top-level page has focused the center
    /// top-bar module strip (`Left`/`Right` switch modules, `Down`/`A` step down, `B` returns).
    pub top_nav_focused: bool,
    pub top_nav_moved: f64,
    /// True when D-pad Up from row 0 (or Down from `top_nav_focused`) has focused the
    /// horizontal Level-2 subview bar (`Home` tabs, `Store` kind/sort bar, or `My ROMs` platform bar).
    pub sub_nav_focused: bool,
    pub sub_nav_moved: f64,
    /// Set per frame from `input.repeated.contains(&Action::Up)` so holding `Up` stops
    /// cleanly at row 0 instead of overshooting into the top-bar module strip.
    pub up_repeated: bool,
    pub home_view: HomeView,
    /// Selected platform key from `PLATFORMS` (e.g. `"gba"`, `"nes"`); `None` shows 3D picker.
    pub home_platform: Option<&'static str>,
    pub home_plat_sel: usize,
    pub home_grid_sel: usize,
    pub services_sel: usize,
    pub power_sel: usize,
    /// Runtime `id` currently open inline in `Page::RuntimeDetails` (right pane of Settings).
    pub runtime_detail_id: Option<String>,
    /// Previous non-zero system volume before toggling mute via `Fn` or `Settings → Sound`.
    pub pre_mute_volume: Option<f32>,
    /// Last focused module index/direction for horizontal slide transition in `Ui`.
    pub module_dir: f32,
    /// Background `Library::gc_runtimes()` handle.
    pub runtime_gc_work: Option<Receiver<Vec<String>>>,
    /// Tracks whether `Category::Runtimes` was open on the previous frame (one-shot auto-fetch).
    pub runtimes_page_open: bool,
    /// Tracks whether `Category::Downloads` was open on the previous frame (one-shot auto-check).
    pub downloads_page_open: bool,
    /// Count of `App::revision` increments caused purely by drawer open/close or cursor movement
    /// (underlying page pixels unchanged), so frosted backdrop FBOs stay cached across drawer nav.
    pub drawer_nav_revisions: u64,
    /// Directional step & linear edge-bounce signals for `[Home, HomePlat, Kids, Store]` shelves.
    pub shelf_motion: [ShelfMotion; 4],
    /// Zero-icon dense list & right-side live search drawer state.
    pub search: super::DenseListSearchState,
}

impl App {
    pub(super) fn return_redesign(&self) -> ReturnRedesign {
        let plats = self.home_installed_platform_indices();
        let home_platform_key = self.redesign.home_platform.map(str::to_owned);
        let home_plat_key = plats
            .get(self.redesign.home_plat_sel)
            .and_then(|&pi| PLATFORMS.get(pi))
            .map(|p| p.key.to_owned());
        let home_grid_id = if self.home_view_mode() == ViewMode::List {
            self.home_list_focused_id()
        } else if self.redesign.home_view == HomeView::Services {
            self.home_service_focused_id()
        } else {
            (matches!(self.redesign.home_view, HomeView::All | HomeView::Games | HomeView::Apps | HomeView::Launchers)
                || (self.redesign.home_view == HomeView::Platforms && self.redesign.home_platform.is_some()))
                .then(|| self.home_grid_focused_id())
                .flatten()
        };
        ReturnRedesign {
            home_view: self.redesign.home_view,
            home_platform_key,
            home_plat_key,
            home_filter: self.redesign.home_filter,
            home_grid_sel: if self.home_view_mode() == ViewMode::List {
                self.redesign.search.home_list_sel
            } else {
                self.redesign.home_grid_sel
            },
            home_grid_id,
            services_sel: self.redesign.services_sel,
        }
    }

    pub(super) fn restore_redesign(&mut self, saved: ReturnRedesign) {
        let kind = match saved.home_filter.kind {
            StoreKind::Game => StoreKind::Game,
            StoreKind::App => StoreKind::App,
            StoreKind::All | StoreKind::Service => StoreKind::All,
        };
        let home_tag_mask = match kind {
            StoreKind::All => StoreKind::Game.tag_mask() | StoreKind::App.tag_mask(),
            other => other.tag_mask(),
        };
        self.redesign.home_filter = HomeFilter {
            kind,
            tags: saved.home_filter.tags & home_tag_mask,
            sort: saved.home_filter.sort.min(2),
            cols: saved.home_filter.cols.clamp(4, 6),
        };
        let plats = self.home_installed_platform_indices();
        self.redesign.home_plat_sel = saved
            .home_plat_key
            .as_deref()
            .and_then(|k| plats.iter().position(|&pi| PLATFORMS.get(pi).is_some_and(|p| p.key == k)))
            .unwrap_or(0)
            .min(plats.len().saturating_sub(1));
        match saved.home_view {
            HomeView::Shelf => {
                self.redesign.home_view = HomeView::Shelf;
                self.redesign.home_platform = None;
            }
            HomeView::Games => {
                self.redesign.home_view = HomeView::Games;
                self.redesign.home_platform = None;
            }
            HomeView::Apps => {
                self.redesign.home_view = HomeView::Apps;
                self.redesign.home_platform = None;
            }
            HomeView::Services => {
                self.redesign.home_view = HomeView::Services;
                self.redesign.home_platform = None;
                if self.services.list.is_none() {
                    self.services.asked = f64::NEG_INFINITY;
                }
            }
            HomeView::Launchers => {
                self.redesign.home_view = HomeView::Launchers;
                self.redesign.home_platform = None;
            }
            HomeView::Screenshots => {
                self.redesign.home_view = HomeView::Screenshots;
                self.redesign.home_platform = None;
                self.request_screenshots_scan(false);
            }
            HomeView::Updates => {
                self.redesign.home_view = HomeView::Updates;
                self.redesign.home_platform = None;
            }
            HomeView::List => {
                self.redesign.home_view = HomeView::List;
                self.redesign.home_platform = None;
            }
            HomeView::All => {
                self.redesign.home_view = HomeView::All;
                self.redesign.home_platform = None;
            }
            HomeView::Platforms => {
                // The view menu also exposes a single platform, even without a shelf shortcut.
                if plats.is_empty() {
                    self.redesign.home_view = if saved.home_platform_key.is_some() {
                        HomeView::All
                    } else {
                        HomeView::Shelf
                    };
                    self.redesign.home_platform = None;
                } else {
                    self.redesign.home_view = HomeView::Platforms;
                    self.redesign.home_platform = saved
                        .home_platform_key
                        .as_deref()
                        .and_then(|k| plats.iter().copied().find(|&pi| PLATFORMS.get(pi).is_some_and(|p| p.key == k)))
                        .map(|pi| PLATFORMS[pi].key);
                    if let Some(key) = self.redesign.home_platform {
                        if let Some(idx) = plats.iter().position(|&pi| PLATFORMS[pi].key == key) {
                            self.redesign.home_plat_sel = idx;
                        }
                    }
                }
            }
        }
        let filtered_ids: Vec<String> = if self.redesign.home_view == HomeView::Services {
            self.home_service_items().into_iter().map(|item| item.id().to_owned()).collect()
        } else {
            self.home_grid_items().into_iter().map(|item| item.id().to_owned()).collect()
        };
        self.redesign.home_grid_sel = saved
            .home_grid_id
            .as_deref()
            .and_then(|id| filtered_ids.iter().position(|cur| cur == id))
            .unwrap_or_else(|| saved.home_grid_sel.min(filtered_ids.len().saturating_sub(1)));
        self.redesign.services_sel = saved.services_sel;
        self.redesign.quick_list = false;
        self.redesign.top_nav_focused = false;
        self.redesign.sub_nav_focused = false;
        self.sync_store_view_mode();
    }

    pub fn display_cols(&self) -> usize {
        self.redesign.home_filter.cols.clamp(4, 6)
    }

    /// Fixed native layout per page: My Pocket · Recent uses 3D Coverflow; all other
    /// My Pocket pages use Grid; pressing `Y` temporarily overlays List mode.
    pub fn home_view_mode(&self) -> ViewMode {
        if self.redesign.quick_list {
            ViewMode::List
        } else if self.redesign.home_view == HomeView::Shelf {
            ViewMode::Coverflow
        } else {
            ViewMode::Grid
        }
    }

    /// Fixed native layout per page: Store · Featured uses 3D Coverflow; all other
    /// Store category tabs use Grid; pressing `Select` overlays List mode.
    pub fn store_view_mode(&self) -> ViewMode {
        if self.redesign.quick_list {
            ViewMode::List
        } else if self.store.section == StoreSection::Featured {
            ViewMode::Coverflow
        } else {
            ViewMode::Grid
        }
    }

    pub fn sync_store_view_mode(&mut self) {
        self.store.browse_list_mode = self.redesign.quick_list;
    }

    /// Enters the `Select` all-search overlay for My Pocket, My ROMs, or Store with the
    /// fixed right-side QWERTY search sidebar open (always searches all playable/visible items in the module).
    pub fn enter_quick_list(&mut self) {
        self.redesign.top_nav_focused = false;
        self.redesign.sub_nav_focused = false;
        self.redesign.quick_list = true;
        self.redesign.search.focus_list = false;
        self.redesign.search.zone = super::search::SearchFocusZone::Keypad;
        if self.page() == Page::Store {
            let cur_repo = self.store.browse_focused_summary().map(|s| s.repo.clone());
            if self.redesign.pre_search_store.is_none() {
                self.redesign.pre_search_store = Some((
                    self.store.section,
                    self.store.store_platform,
                    self.store.store_kind,
                    self.store.store_tags,
                    self.store.store_sel,
                ));
            }
            self.store.store_kind = StoreKind::All;
            self.store.store_tags = 0;
            if !self.store.section.is_list() {
                self.store.select_section(StoreSection::All, false);
            }
            self.redesign.search.store_input_mode = super::SearchInputMode::Qwerty;
            self.sync_store_view_mode();
            self.sync_search_indices();
            let rows = self.store_all_rows();
            self.store.store_sel = cur_repo
                .as_deref()
                .and_then(|repo| {
                    rows.iter().position(|r| matches!(r, super::StoreListRow::Item { summary, .. } if summary.repo == repo))
                })
                .unwrap_or(0);
        } else if self.page() == Page::Roms {
            if !self.roms.loaded {
                self.start_roms_disk_load(false);
            }
            // Zero-icon dense search list needs no cover downloads.
            self.store.want_external_art(Vec::new());
            let cur_id = self.roms.focused_game().map(|g| g.id.clone());
            self.redesign.search.roms_platform = None;
            self.redesign.search.roms_az_sort = false;
            self.redesign.search.roms_input_mode = super::SearchInputMode::Qwerty;
            self.sync_store_view_mode();
            self.sync_search_indices();
            let rows = self.roms_list_rows();
            self.redesign.search.roms_list_sel = cur_id
                .as_deref()
                .and_then(|id| rows.iter().position(|r| r.game.id == id))
                .unwrap_or(0);
        } else {
            let cur_id = if self.redesign.home_view == HomeView::Shelf {
                self.home_shelf_items().get(self.home_tile).map(|i| i.id().to_owned())
            } else {
                self.home_grid_focused_id()
            };
            self.redesign.search.home_input_mode = super::SearchInputMode::Qwerty;
            self.sync_store_view_mode();
            self.sync_search_indices();
            let rows = self.home_list_rows();
            self.redesign.search.home_list_sel = cur_id
                .as_deref()
                .and_then(|id| rows.iter().position(|r| r.item.id() == id))
                .unwrap_or(0);
        }
        self.redesign.drawer = Drawer::Search;
        self.redesign.drawer_moved = self.time;
        self.revision += 1;
        self.ui_sound(Sfx::Open);
    }

    /// Exits the `Select` all-search overlay back to the underlying page untouched.
    pub fn exit_quick_list(&mut self, play_sound: bool) {
        let was_active = self.redesign.quick_list
            || self.redesign.drawer == Drawer::Search
            || self.redesign.pre_search_store.is_some()
            || !self.redesign.search.home_query.is_empty()
            || !self.redesign.search.roms_query.is_empty()
            || !self.redesign.search.store_query.is_empty()
            || self.redesign.search.prefix_mode != super::SearchPrefixMode::Auto;
        self.redesign.quick_list = false;
        if self.redesign.drawer == Drawer::Search {
            self.redesign.drawer = Drawer::None;
        }
        self.redesign.search.home_query.clear();
        self.redesign.search.roms_query.clear();
        self.redesign.search.roms_platform = None;
        self.redesign.search.store_query.clear();
        self.redesign.search.ime = Default::default();
        self.redesign.search.prefix_mode = super::SearchPrefixMode::Auto;
        self.redesign.sub_nav_focused = false;
        self.redesign.search.focus_list = false;
        self.redesign.search.zone = super::search::SearchFocusZone::Keypad;
        if let Some((sec, plat, kind, tags, sel)) = self.redesign.pre_search_store.take() {
            if sec == StoreSection::Platforms {
                self.store.select_platform(plat);
            } else {
                self.store.select_section(sec, false);
            }
            self.store.store_kind = kind;
            self.store.store_tags = tags;
            self.store.store_sel = sel;
        }
        self.sync_store_view_mode();
        if self.page() == Page::Store {
            self.store.clamp_browse_sel();
            self.store.want_shown();
        } else if self.page() == Page::Roms {
            self.want_visible_rom_icons();
        }
        if was_active {
            self.revision += 1;
            if play_sound {
                self.ui_sound(Sfx::Close);
            }
        }
    }

    pub fn store_shows_hero(&self) -> bool {
        false
    }

    /// Items displayed on My Pocket for the active scope (`Recent`, `All`, or one installed platform).
    pub fn home_scope_items(&self) -> Vec<HomeItem<'_>> {
        if self.redesign.home_view == HomeView::Shelf {
            self.home_shelf_items()
        } else {
            self.home_grid_items()
        }
    }

    pub fn quick_row_count(&self) -> usize {
        if self.kids {
            1 + 2 // 1×3 tiles + brightness + volume
        } else {
            QUICK_TILE_ROWS + if self.now_playing_shown() { 3 } else { 2 }
        }
    }

    pub fn quick_row_len(&self, row: usize) -> usize {
        if self.kids {
            if row == 0 { KIDS_QUICK_TILES.len() } else { 1 }
        } else if row < QUICK_TILE_ROWS {
            QUICK_COLS
        } else {
            1
        }
    }

    pub fn quick_focus_id(&self) -> usize {
        let (r, c) = self.redesign.quick_sel;
        if self.kids {
            match r {
                0 => c.min(KIDS_QUICK_TILES.len() - 1),
                1 => QUICK_BRIGHTNESS,
                _ => QUICK_VOLUME,
            }
        } else if r < QUICK_TILE_ROWS {
            r * QUICK_COLS + c.min(QUICK_COLS - 1)
        } else if r == QUICK_TILE_ROWS {
            QUICK_BRIGHTNESS
        } else if r == QUICK_TILE_ROWS + 1 {
            QUICK_VOLUME
        } else {
            QUICK_MUSIC_VOLUME
        }
    }

    pub fn system_volume(&self) -> f32 {
        self.snapshot.as_ref().and_then(|s| s.volume.as_ref().ok()).copied().unwrap_or(0.5)
    }

    pub fn system_brightness(&self) -> f32 {
        self.snapshot.as_ref().and_then(|s| s.brightness.as_ref().ok()).copied().unwrap_or(0.7)
    }

    pub fn is_muted(&self) -> bool {
        self.system_volume() <= 0.001
    }

    pub fn toggle_mute(&mut self) {
        if self.is_muted() {
            let restore = self.redesign.pre_mute_volume.take().filter(|&v| v > 0.05).unwrap_or(0.5);
            self.slide(&ItemId::Volume, restore);
        } else {
            self.redesign.pre_mute_volume = Some(self.system_volume());
            self.slide(&ItemId::Volume, 0.0);
        }
        self.revision += 1;
    }

    pub fn toggle_bgm(&mut self) {
        self.settings.bgm_on = !self.settings.bgm_on;
        self.save();
        self.revision += 1;
        let on = self.settings.bgm_on;
        self.ui_sound_at(if on { Sfx::On } else { Sfx::Off }, 0.0);
    }

    pub fn quick_wifi_available(&self) -> bool {
        self.snapshot.as_ref().and_then(|s| s.wifi.as_ref().ok()).is_some_and(|w| w.adapter)
    }

    pub fn quick_toggle_state(&self, t: QuickToggle) -> bool {
        match t {
            QuickToggle::Wifi => {
                self.quick_wifi_available()
                    && self.wifi.switching.unwrap_or_else(|| {
                        self.snapshot.as_ref().and_then(|s| s.wifi.as_ref().ok()).is_some_and(|w| w.on)
                    })
            }
            QuickToggle::Remote => self.remote.on(),
            QuickToggle::Mute => self.is_muted(),
            QuickToggle::Bgm => self.settings.bgm_on,
            QuickToggle::UiSfx => self.settings.ui_sounds,
            QuickToggle::Dark => self.settings.theme == gizlet_base::settings::Theme::Dark,
            QuickToggle::Ssh => self.ssh_switching.unwrap_or_else(|| {
                self.snapshot.as_ref().and_then(|s| s.ssh.as_ref().ok()).is_some_and(|s| s.running)
            }),
        }
    }

    /// Classify each installed app once and keep the Store's card order.
    pub fn home_installed_platform_indices(&self) -> Vec<usize> {
        let mut present = [false; PLATFORMS.len()];
        for key in self.apps.iter().filter_map(|pkg| self.package_card_key(pkg)) {
            if let Some(i) = PLATFORMS.iter().position(|pl| pl.key == key) {
                present[i] = true;
            }
        }
        (0..present.len()).filter(|&i| present[i]).collect()
    }

    fn show_platform_picker(cards: &[usize]) -> bool {
        // Keep the Launchers entry reachable even on a fresh device with just one home screen.
        cards.len() >= 2 || cards.first().is_some_and(|&i| PLATFORMS[i].key == LAUNCHER_CARD)
    }

    pub fn home_has_platforms(&self) -> bool {
        false
    }

    fn home_card_key(&self) -> Option<&'static str> {
        if self.redesign.home_view != HomeView::Platforms {
            return None;
        }
        self.redesign.home_platform
    }

    /// True when `我的口袋` (`Page::Home`) is completely empty and should render the
    /// full-stage welcome cover with a focused `前往商店` CTA button instead of empty tabs.
    pub fn home_shows_welcome_cover(&self) -> bool {
        !self.kids
            && self.page() == Page::Home
            && !self.in_home_list()
            && self.redesign.home_view == HomeView::Shelf
            && self.home_shelf_items().is_empty()
            && self.home_service_items().is_empty()
            && self.inbox_banner().is_none()
            && !self.needs_update_banner()
    }

    /// Whether Home's `X` filter drawer applies to the current Home view.
    /// True when `Page::Store` has no items to show because loading failed (offline or server error)
    /// and should present the Plan B full-stage offline / retry cover.
    pub fn store_shows_offline_cover(&self) -> bool {
        self.page() == Page::Store
            && !self.in_store_all_list()
            && self.store.browse_display_items().is_empty()
            && matches!(self.store.browse_status(), crate::storefront::CatalogStatus::Failed(_))
    }

    /// True when the device currently has an active network connection according to the latest snapshot.
    pub fn has_network(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| s.has_network())
    }

    /// True when a Store error should be presented as "no network" (prompting
    /// Wi-Fi / offline guidance) rather than "connected, but the Store could not
    /// be reached" (prompting retry).
    pub fn store_error_is_no_network(&self, err: &gizlet_packages::store::Error) -> bool {
        matches!(err, gizlet_packages::store::Error::Offline) && !self.has_network()
    }

    /// Human-readable Store error copy aligned with current connectivity: when a
    /// network link is up, `Error::Offline` (DNS/timeout/5xx) reports that the
    /// Store could not be reached rather than claiming the device has no network.
    pub fn store_error_text(&self, err: &gizlet_packages::store::Error) -> String {
        let l = self.lang();
        if matches!(err, gizlet_packages::store::Error::Offline) && self.has_network() {
            T::StoreUnreachable.get(l).to_string()
        } else {
            super::store_error(l, err)
        }
    }

    /// True when `Page::Store` is showing the offline cover specifically because the device has no network.
    pub fn store_offline_no_network(&self) -> bool {
        !self.has_network()
    }

    /// Primary button action for `Page::Store` when `store_shows_offline_cover()` is true.
    fn activate_store_offline_action(&mut self) {
        if self.store_offline_no_network() {
            if self.quick_wifi_available() {
                self.ui_sound(Sfx::Confirm);
                self.open_settings_cat_focus(Category::Wifi, true);
            } else {
                self.ui_sound(Sfx::Confirm);
                self.go_module(NavModule::Roms, 1.0);
            }
        } else if self.store.trigger_manual_refresh() {
            self.revision += 1;
            self.ui_sound(Sfx::Confirm);
        } else {
            self.store.ensure_browse(true);
            self.revision += 1;
            self.ui_sound(Sfx::Confirm);
        }
    }

    pub fn home_can_filter(&self) -> bool {
        if self.home_shows_welcome_cover() {
            return false;
        }
        !matches!(
            self.redesign.home_view,
            HomeView::Updates | HomeView::Launchers | HomeView::Services | HomeView::Screenshots
        )
    }

    /// Kind scope shown in Home's `X` filter drawer.
    pub fn effective_home_filter_kind(&self) -> StoreKind {
        match self.redesign.home_view {
            HomeView::Games => StoreKind::Game,
            HomeView::Apps => StoreKind::App,
            _ => self.redesign.home_filter.kind,
        }
    }

    /// `Recent`, `Games`, `Apps`, `Services`, `Launchers`, `Screenshots`, and `Updates` (`L2`/`R2` subview bar).
    pub fn home_nav_items(&self) -> Vec<HomeNavItem> {
        use HomeNavItem::*;
        vec![Shelf, Games, Apps, Services, Launchers, Screenshots, Updates]
    }

    pub(super) fn select_home_nav_item(&mut self, chosen: HomeNavItem) {
        if self.page() == Page::Library {
            self.pages.pop();
        }
        match chosen {
            HomeNavItem::Platform(pi) => {
                let key = PLATFORMS.get(pi).map(|p| p.key);
                let plats = self.home_installed_platform_indices();
                let same = self.redesign.home_view == HomeView::Platforms && self.redesign.home_platform == key;
                self.exit_quick_list(false);
                self.redesign.drawer = Drawer::None;
                self.redesign.home_view = HomeView::Platforms;
                self.redesign.home_platform = key;
                self.redesign.home_plat_sel = plats.iter().position(|&idx| idx == pi).unwrap_or(0);
                if !same {
                    self.redesign.home_grid_sel = 0;
                    self.home_tile = 0;
                    self.redesign.search.home_list_sel = 0;
                }
                self.revision += 1;
            }
            HomeNavItem::Shelf
            | HomeNavItem::Games
            | HomeNavItem::Apps
            | HomeNavItem::Services
            | HomeNavItem::Launchers
            | HomeNavItem::Screenshots
            | HomeNavItem::All
            | HomeNavItem::Updates => {
                let target = match chosen {
                    HomeNavItem::Shelf => HomeView::Shelf,
                    HomeNavItem::Games => HomeView::Games,
                    HomeNavItem::Apps => HomeView::Apps,
                    HomeNavItem::Services => HomeView::Services,
                    HomeNavItem::Launchers => HomeView::Launchers,
                    HomeNavItem::Screenshots => HomeView::Screenshots,
                    HomeNavItem::All => HomeView::All,
                    HomeNavItem::Updates => HomeView::Updates,
                    HomeNavItem::Platform(_) => unreachable!(),
                };
                let prev = self.redesign.home_view;
                self.exit_quick_list(false);
                self.redesign.drawer = Drawer::None;
                self.redesign.home_view = target;
                self.redesign.home_platform = None;
                if prev != target {
                    self.screenshots.return_to_storage = false;
                    self.screenshots.fullscreen = false;
                    self.screenshots.action_sheet = false;
                    self.redesign.home_filter.kind = StoreKind::All;
                    self.redesign.home_filter.tags = 0;
                    self.redesign.home_grid_sel = 0;
                    self.home_tile = 0;
                    self.redesign.search.home_list_sel = 0;
                }
                if target == HomeView::Updates {
                    self.store.check_updates_if_stale();
                } else if target == HomeView::Services && self.services.list.is_none() {
                    self.services.asked = f64::NEG_INFINITY;
                } else if target == HomeView::Screenshots {
                    self.request_screenshots_scan(false);
                }
                self.revision += 1;
            }
        }
    }

    pub(super) fn switch_home_subview(&mut self, delta: i32) {
        if self.kids {
            return;
        }
        let items = self.home_nav_items();
        if items.len() <= 1 {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let cur = items
            .iter()
            .position(|item| item.matches_state(self.redesign.home_view, self.redesign.home_platform))
            .unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(items.len() as i32) as usize;
        self.select_home_nav_item(items[next]);
        self.redesign.drawer_moved = self.time;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    fn is_non_app_job_id(&self, id: &str) -> bool {
        self.runtimes.iter().any(|r| r.package.id() == id)
            || self.installed_services().iter().any(|s| s.package.id() == id)
            || self
                .store
                .runtime_catalog
                .ready()
                .is_some_and(|list| list.iter().any(|e| e.id == id))
            || self
                .store
                .summary_for_job_id(id, "")
                .is_some_and(|s| s.kind == "service" || s.kind == "runtime")
            || self
                .store
                .update_for(id)
                .is_some_and(|u| u.is_runtime() || u.kind.as_deref() == Some("service"))
    }

    /// Store app install jobs currently downloading/queued that are not yet installed on disk
    /// (excludes services, runtimes, removals, channel switches, and updates of installed apps).
    pub fn home_downloading_jobs(&self) -> Vec<(&Job, JobStatus)> {
        if self.kids {
            return Vec::new();
        }
        self.store
            .jobs()
            .filter(|(job, _)| {
                if !Storefront::is_download_job(job) {
                    return false;
                }
                let is_app = match job.kind {
                    Some(Kind::App) => true,
                    Some(Kind::Service | Kind::Runtime) => false,
                    None => !self.is_non_app_job_id(&job.id),
                };
                let hidden_by_summary = self
                    .store
                    .summary_for_job(job)
                    .is_some_and(|s| s.requires_local_assets);
                let hidden_by_rom_rule = self
                    .roms
                    .rules
                    .entries
                    .iter()
                    .any(|r| r.id == job.id && !r.download && r.required);
                is_app && !hidden_by_summary && !hidden_by_rom_rule && !self.apps.iter().any(|pkg| pkg.id() == job.id)
            })
            .collect()
    }

    /// Store service install jobs currently downloading/queued that are not yet installed on disk.
    pub fn home_service_downloading_jobs(&self) -> Vec<(&Job, JobStatus)> {
        if self.kids {
            return Vec::new();
        }
        self.store
            .jobs()
            .filter(|(job, _)| {
                if !Storefront::is_download_job(job) {
                    return false;
                }
                let is_service = match job.kind {
                    Some(Kind::Service) => true,
                    Some(Kind::App | Kind::Runtime) => false,
                    None => self
                        .store
                        .summary_for_job(job)
                        .is_some_and(|s| s.kind == "service"),
                };
                is_service && !self.installed_services().iter().any(|s| s.package.id() == job.id)
            })
            .collect()
    }

    /// Pending `Kind::Service` packages currently being unpacked by `gizlet-inbox.service`.
    pub fn home_service_inbox_unpacking_items(&self) -> Vec<(&inbox::PendingItem, JobStatus)> {
        if self.kids {
            return Vec::new();
        }
        let Some(live) = self.inbox.state.as_ref().filter(|s| s.applying).and_then(|s| s.live.as_ref()) else {
            return Vec::new();
        };
        live.pending
            .iter()
            .filter(|item| {
                item.kind == Kind::Service
                    && !self.installed_services().iter().any(|s| s.package.id() == item.id)
            })
            .map(|item| (item, Self::inbox_item_status(live, &item.id)))
            .collect()
    }

    /// Items shown in `HomeView::Services`: downloading/unpacking services followed by user-installed services.
    pub fn home_service_items(&self) -> Vec<HomeServiceItem<'_>> {
        let mut out: Vec<HomeServiceItem<'_>> = self
            .home_service_downloading_jobs()
            .into_iter()
            .map(|(job, st)| HomeServiceItem::Downloading(job, st))
            .collect();
        for (item, st) in self.home_service_inbox_unpacking_items() {
            out.push(HomeServiceItem::Unpacking(item, st));
        }
        for svc in self.installed_services() {
            out.push(HomeServiceItem::Installed(svc));
        }
        out
    }

    pub fn home_service_focused_id(&self) -> Option<String> {
        let items = self.home_service_items();
        let idx = self.redesign.home_grid_sel.min(items.len().saturating_sub(1));
        items.get(idx).map(|item| item.id().to_owned())
    }

    pub fn refocus_home_services(&mut self, id: Option<&str>) {
        let items = self.home_service_items();
        if items.is_empty() {
            self.redesign.home_grid_sel = 0;
            return;
        }
        self.redesign.home_grid_sel = id
            .and_then(|want| items.iter().position(|item| item.id() == want))
            .unwrap_or_else(|| self.redesign.home_grid_sel.min(items.len() - 1));
    }

    /// Pending `Kind::App` packages currently being unpacked by `gizlet-inbox.service`
    /// that are not yet installed on disk (excludes local-asset apps).
    pub fn home_inbox_unpacking_items(&self) -> Vec<(&inbox::PendingItem, JobStatus)> {
        if self.kids {
            return Vec::new();
        }
        let Some(live) = self.inbox.state.as_ref().filter(|s| s.applying).and_then(|s| s.live.as_ref()) else {
            return Vec::new();
        };
        live.pending
            .iter()
            .filter(|item| {
                item.kind == Kind::App
                    && !item.requires_local_assets
                    && !self.apps.iter().any(|pkg| pkg.id() == item.id)
            })
            .map(|item| (item, Self::inbox_item_status(live, &item.id)))
            .collect()
    }

    fn inbox_item_status(live: &inbox::LiveProgress, id: &str) -> JobStatus {
        if live.active_id.as_deref() == Some(id) {
            match live.phase {
                inbox::ProgressPhase::Verifying | inbox::ProgressPhase::Unpacking => {
                    JobStatus::Unpacking(live.bytes_done, live.bytes_total)
                }
                inbox::ProgressPhase::Installing | inbox::ProgressPhase::System | inbox::ProgressPhase::Other => {
                    JobStatus::Unpacking(0, 0)
                }
            }
        } else {
            JobStatus::UnpackQueued
        }
    }

    /// Unpacking status for `id` if `gizlet-inbox.service` is actively unpacking or queuing it.
    pub fn inbox_unpack_status(&self, id: &str) -> Option<JobStatus> {
        let live = self.inbox.state.as_ref().filter(|s| s.applying)?.live.as_ref()?;
        if live.active_id.as_deref() == Some(id) || live.pending.iter().any(|item| item.id == id) {
            Some(Self::inbox_item_status(live, id))
        } else {
            None
        }
    }

    /// Unified active background job overlay status for an installed app or service tile
    /// (Store download/update, dropped `.gzl` background unpack, or card-inbox unpack).
    pub fn package_activity_status(&self, id: &str) -> Option<JobStatus> {
        self.store
            .download_job_for("", id)
            .or_else(|| self.store.unpack_job_for(id))
            .map(|(_, st)| st)
            .or_else(|| self.inbox_unpack_status(id))
    }

    /// True while any visible unpacking indicator (dropped `.gzl` or card inbox) renders an animated spinner.
    pub fn has_spinning_unpack(&self) -> bool {
        let inbox_spin = self
            .inbox
            .state
            .as_ref()
            .filter(|s| s.applying)
            .and_then(|s| s.live.as_ref())
            .is_some_and(|live| {
                live.active_id
                    .as_deref()
                    .is_some_and(|id| Self::inbox_item_status(live, id).spinning())
            });
        inbox_spin || self.store.job_spinning()
    }

    /// Up to [`HOME_RECENT_LIMIT`] items on Home's 3D Shelf: newly downloading apps and
    /// inbox-unpacking apps pinned first, followed by actively unpacking dropped `.gzl` apps,
    /// then remaining installed apps ordered by playability (`Ready` -> `Offline` -> `Missing`)
    /// and most recent activity within each tier.
    pub fn home_shelf_items(&self) -> Vec<HomeItem<'_>> {
        let unpacking_apps = self
            .apps
            .iter()
            .filter(|pkg| !self.is_hidden_from_home(pkg) && self.store.unpack_job_for(pkg.id()).is_some())
            .map(HomeItem::Installed);
        let mut remaining_apps: Vec<&apps::App> = self
            .apps
            .iter()
            .filter(|pkg| !self.is_hidden_from_home(pkg) && self.store.unpack_job_for(pkg.id()).is_none())
            .collect();
        remaining_apps.sort_by_key(|pkg| self.package_playability_tier(pkg.id()));
        self.home_downloading_jobs()
            .into_iter()
            .map(|(job, status)| HomeItem::Downloading(job, status))
            .chain(
                self.home_inbox_unpacking_items()
                    .into_iter()
                    .map(|(item, status)| HomeItem::Unpacking(item, status)),
            )
            .chain(unpacking_apps)
            .chain(remaining_apps.into_iter().map(HomeItem::Installed))
            .take(HOME_RECENT_LIMIT)
            .collect()
    }

    pub fn home_shelf_len(&self) -> usize {
        let shown = self.home_shelf_items().len();
        if shown == 0 {
            return 0;
        }
        shown + usize::from(self.home_has_platforms())
    }

    pub fn home_shelf_on_all(&self) -> bool {
        false
    }

    pub fn home_shelf_on_platforms(&self) -> bool {
        let shown = self.home_shelf_items().len();
        shown > 0 && self.home_has_platforms() && self.home_tile == shown
    }

    pub fn home_on_shelf(&self) -> bool {
        self.page() == Page::Home && self.redesign.home_view == HomeView::Shelf
    }

    pub fn home_on_platform_picker(&self) -> bool {
        self.page() == Page::Home
            && self.redesign.home_view == HomeView::Platforms
            && self.redesign.home_platform.is_none()
    }

    /// Items shown in Home's `Games`, `Apps`, `Launchers`, `All`, or single-platform grid:
    /// matching downloading apps pinned at the very front, followed by [`Self::home_filtered_apps`].
    pub fn home_grid_items(&self) -> Vec<HomeItem<'_>> {
        let f = self.redesign.home_filter;
        let view = self.redesign.home_view;
        let scoped_key = self.home_card_key();
        let unfiltered = matches!(view, HomeView::All | HomeView::Shelf | HomeView::List | HomeView::Updates)
            && f.kind == StoreKind::All
            && f.tags == 0
            && scoped_key.is_none();
        let mut out: Vec<HomeItem<'_>> = self
            .home_downloading_jobs()
            .into_iter()
            .filter(|(job, _)| {
                if unfiltered {
                    return true;
                }
                let Some(summary) = self.store.summary_for_job(job) else {
                    return false;
                };
                let is_launcher = super::launcher_tagged(&summary.tags);
                let is_game = summary.category.as_deref() == Some("game");
                let view_ok = match view {
                    HomeView::Games => is_game && !is_launcher,
                    HomeView::Apps => !is_game && !is_launcher,
                    HomeView::Launchers => is_launcher,
                    _ => match f.kind {
                        StoreKind::Game => is_game,
                        StoreKind::App => !is_game,
                        _ => true,
                    },
                };
                if !view_ok {
                    return false;
                }
                if f.tags != 0 && view != HomeView::Launchers {
                    let mut mask = 0u32;
                    for tag in &summary.tags {
                        if let Some(bit) = super::tag_index(tag, Kind::App) {
                            mask |= 1u32 << bit;
                        }
                    }
                    if summary.category.as_deref() == Some("learning") {
                        if let Some(bit) = super::tag_index("learning", Kind::App) {
                            mask |= 1u32 << bit;
                        }
                    }
                    if (mask & f.tags) == 0 {
                        return false;
                    }
                }
                if let Some(key) = scoped_key {
                    if app_card_key(summary.platform.as_deref(), &summary.tags, summary.requires_local_assets) != Some(key) {
                        return false;
                    }
                }
                true
            })
            .map(|(job, status)| HomeItem::Downloading(job, status))
            .collect();
        for (item, status) in self.home_inbox_unpacking_items() {
            if !unfiltered {
                let is_launcher = super::launcher_tagged(&item.tags);
                let is_game = item.category.as_deref() == Some("game");
                let view_ok = match view {
                    HomeView::Games => is_game && !is_launcher,
                    HomeView::Apps => !is_game && !is_launcher,
                    HomeView::Launchers => is_launcher,
                    _ => match f.kind {
                        StoreKind::Game => is_game,
                        StoreKind::App => !is_game,
                        _ => true,
                    },
                };
                if !view_ok || (f.tags != 0 && view != HomeView::Launchers && !item.tags.iter().any(|tag| {
                    super::tag_index(tag, Kind::App).is_some_and(|i| f.tags & (1 << i) != 0)
                })) {
                    continue;
                }
                if let Some(key) = scoped_key {
                    if app_card_key(item.platform.as_deref(), &item.tags, item.requires_local_assets) != Some(key) {
                        continue;
                    }
                }
            }
            out.push(HomeItem::Unpacking(item, status));
        }
        let filtered = self.home_filtered_apps();
        out.extend(
            filtered
                .iter()
                .copied()
                .filter(|pkg| self.store.unpack_job_for(pkg.id()).is_some())
                .map(HomeItem::Installed),
        );
        out.extend(
            filtered
                .into_iter()
                .filter(|pkg| self.store.unpack_job_for(pkg.id()).is_none())
                .map(HomeItem::Installed),
        );
        out
    }

    /// Match the rendered selection if a download or tag change shortened the grid
    /// between the last input and the next focus update.
    pub fn home_grid_focused_item(&self) -> Option<HomeItem<'_>> {
        let items = self.home_grid_items();
        let index = self.redesign.home_grid_sel.min(items.len().saturating_sub(1));
        items.get(index).copied()
    }

    pub fn home_grid_focused_id(&self) -> Option<String> {
        self.home_grid_focused_item().map(|item| item.id().to_owned())
    }

    /// Stable focused application ID across My Pocket views.
    pub fn compatibility_home_focused_id(&self) -> Option<String> {
        let item = if self.in_home_list() {
            let rows = self.home_list_rows();
            rows.get(self.redesign.search.home_list_sel.min(rows.len().saturating_sub(1)))
                .map(|row| row.item)
        } else {
            match self.redesign.home_view {
                HomeView::List => {
                    let rows = self.home_list_rows();
                    rows.get(self.redesign.search.home_list_sel.min(rows.len().saturating_sub(1)))
                        .map(|row| row.item)
                }
                HomeView::Shelf if self.home_row == super::HomeRow::Banner => None,
                HomeView::Shelf => self.home_shelf_items().get(self.home_tile).copied(),
                HomeView::Updates | HomeView::Services | HomeView::Screenshots => None,
                HomeView::Platforms if self.home_on_platform_picker() => None,
                HomeView::All | HomeView::Games | HomeView::Apps | HomeView::Launchers | HomeView::Platforms => {
                    self.home_grid_focused_item()
                }
            }
        }?;
        match item {
            HomeItem::Installed(package) => Some(package.id().to_owned()),
            HomeItem::Downloading(..) | HomeItem::Unpacking(..) => None,
        }
    }

    /// Whether `id` is an installed app that can be launched immediately without
    /// hitting missing-ROM, unpacking, or parental-control blockers.
    pub fn compatibility_is_launch_ready(&self, id: &str) -> bool {
        let Some(pkg) = self.apps.iter().find(|app| app.id() == id) else {
            return false;
        };
        if pkg.is_pending_gzl()
            || self.inbox_unpack_status(id).is_some()
            || self.store.unpack_job_for(id).is_some()
            || self.store.job_for_id(id).is_some()
        {
            return false;
        }
        if self
            .profiles
            .current
            .as_deref()
            .is_some_and(|profile| !self.parental.allowed(profile, id))
        {
            return false;
        }
        gizlet_packages::local_assets::check_launch_readiness(
            &self.library,
            pkg,
            &self.mounted_volumes,
        )
        .is_ok()
    }

    /// Picks the best launch-ready installed app for the compatibility test:
    /// 1) a launch-ready app installed during this run;
    /// 2) the currently focused Home app if launch-ready;
    /// 3) any launch-ready app visible in the current Home view;
    /// 4) any launch-ready installed app in the library.
    pub fn compatibility_pick_launch_app(&self, preferred_ids: &[String]) -> Option<String> {
        for id in preferred_ids {
            if self.compatibility_is_launch_ready(id) {
                return Some(id.clone());
            }
        }
        if let Some(focused) = self.compatibility_home_focused_id() {
            if self.compatibility_is_launch_ready(&focused) {
                return Some(focused);
            }
        }
        let visible_ids: Vec<String> = if self.in_home_list() {
            self.home_list_rows()
                .into_iter()
                .filter_map(|row| match row.item {
                    HomeItem::Installed(pkg) => Some(pkg.id().to_owned()),
                    _ => None,
                })
                .collect()
        } else {
            match self.redesign.home_view {
                HomeView::List => self
                    .home_list_rows()
                    .into_iter()
                    .filter_map(|row| match row.item {
                        HomeItem::Installed(pkg) => Some(pkg.id().to_owned()),
                        _ => None,
                    })
                    .collect(),
                HomeView::Shelf => self
                    .home_shelf_items()
                    .into_iter()
                    .filter_map(|item| match item {
                        HomeItem::Installed(pkg) => Some(pkg.id().to_owned()),
                        _ => None,
                    })
                    .collect(),
                HomeView::Updates | HomeView::Services | HomeView::Screenshots => Vec::new(),
                HomeView::All | HomeView::Games | HomeView::Apps | HomeView::Launchers | HomeView::Platforms => self
                    .home_grid_items()
                    .into_iter()
                    .filter_map(|item| match item {
                        HomeItem::Installed(pkg) => Some(pkg.id().to_owned()),
                        _ => None,
                    })
                    .collect(),
            }
        };
        if let Some(id) = visible_ids
            .into_iter()
            .find(|id| self.compatibility_is_launch_ready(id))
        {
            return Some(id);
        }
        self.apps
            .iter()
            .find(|pkg| self.compatibility_is_launch_ready(pkg.id()))
            .map(|pkg| pkg.id().to_owned())
    }

    /// Returns the next controller action to focus `target_id` on `Page::Home`,
    /// or `None` once `target_id` is focused (or after clearing a hiding filter/view).
    pub fn compatibility_home_focus_step(&mut self, target_id: &str) -> Option<Action> {
        if self.redesign.drawer != Drawer::None {
            return Some(match self.redesign.drawer {
                Drawer::HomeNav | Drawer::StoreNav => Action::Y,
                Drawer::HomeFilter | Drawer::StoreFilter | Drawer::RomsFilter => Action::X,
                Drawer::Search => Action::Select,
                Drawer::Quick | Drawer::Nav => Action::B,
                Drawer::None => unreachable!(),
            });
        }
        if self.redesign.top_nav_focused || self.redesign.sub_nav_focused {
            return Some(Action::Down);
        }
        if self.home_on_platform_picker() {
            return Some(Action::B);
        }
        if self.redesign.home_view == HomeView::Shelf && self.home_row == super::HomeRow::Banner {
            return Some(Action::Down);
        }
        if self.compatibility_home_focused_id().as_deref() == Some(target_id) {
            return None;
        }
        match self.redesign.home_view {
            HomeView::List => {
                if !self.redesign.search.home_query.is_empty() {
                    self.redesign.search.home_query.clear();
                    self.revision += 1;
                    return None;
                }
                let (rows_len, target_idx) = {
                    let rows = self.home_list_rows();
                    (rows.len(), rows.iter().position(|r| r.item.id() == target_id))
                };
                if let Some(target_idx) = target_idx {
                    let cur = self.redesign.search.home_list_sel.min(rows_len.saturating_sub(1));
                    if cur.abs_diff(target_idx) > 25 {
                        self.redesign.search.home_list_sel = if cur < target_idx {
                            target_idx.saturating_sub(3)
                        } else {
                            (target_idx + 3).min(rows_len.saturating_sub(1))
                        };
                        self.revision += 1;
                    }
                    let cur = self.redesign.search.home_list_sel.min(rows_len.saturating_sub(1));
                    return match cur.cmp(&target_idx) {
                        std::cmp::Ordering::Less => Some(Action::Down),
                        std::cmp::Ordering::Greater => Some(Action::Up),
                        std::cmp::Ordering::Equal => None,
                    };
                }
                self.redesign.home_filter = HomeFilter::default();
                self.revision += 1;
                None
            }
            HomeView::Shelf => {
                let items = self.home_shelf_items();
                if let Some(target_idx) = items.iter().position(|item| item.id() == target_id) {
                    let cur = self.home_tile;
                    return match cur.cmp(&target_idx) {
                        std::cmp::Ordering::Less => Some(Action::Right),
                        std::cmp::Ordering::Greater => Some(Action::Left),
                        std::cmp::Ordering::Equal => None,
                    };
                }
                // App isn't in the capped recent Shelf; switch to List view where all apps appear.
                self.redesign.home_view = HomeView::List;
                self.redesign.home_platform = None;
                self.redesign.home_filter = HomeFilter::default();
                self.redesign.search.home_query.clear();
                self.redesign.search.home_list_sel = 0;
                self.revision += 1;
                None
            }
            HomeView::Updates | HomeView::Services | HomeView::Screenshots => {
                self.redesign.home_view = HomeView::List;
                self.redesign.home_platform = None;
                self.redesign.home_filter = HomeFilter::default();
                self.redesign.search.home_query.clear();
                self.redesign.search.home_list_sel = 0;
                self.revision += 1;
                None
            }
            HomeView::All | HomeView::Games | HomeView::Apps | HomeView::Launchers | HomeView::Platforms => {
                let (items_len, target_idx) = {
                    let items = self.home_grid_items();
                    (items.len(), items.iter().position(|item| item.id() == target_id))
                };
                if let Some(target_idx) = target_idx {
                    let cols = self.redesign.home_filter.cols.max(1);
                    let cur = self.redesign.home_grid_sel.min(items_len.saturating_sub(1));
                    let (cur_r, _) = (cur / cols, cur % cols);
                    let (tgt_r, _) = (target_idx / cols, target_idx % cols);
                    if cur_r.abs_diff(tgt_r) > 15 {
                        self.redesign.home_grid_sel = target_idx.saturating_sub(1);
                        self.revision += 1;
                    }
                    let cur = self.redesign.home_grid_sel.min(items_len.saturating_sub(1));
                    let (cur_r, cur_c) = (cur / cols, cur % cols);
                    let (tgt_r, tgt_c) = (target_idx / cols, target_idx % cols);
                    return if cur_r < tgt_r {
                        Some(Action::Down)
                    } else if cur_r > tgt_r {
                        Some(Action::Up)
                    } else if cur_c < tgt_c {
                        Some(Action::Right)
                    } else if cur_c > tgt_c {
                        Some(Action::Left)
                    } else {
                        None
                    };
                }
                self.redesign.home_platform = None;
                self.redesign.home_filter = HomeFilter::default();
                self.redesign.home_view = HomeView::List;
                self.redesign.search.home_query.clear();
                self.redesign.search.home_list_sel = 0;
                self.revision += 1;
                None
            }
        }
    }

    pub fn refocus_home_grid(&mut self, id: Option<&str>) {
        let items = self.home_grid_items();
        if items.is_empty() {
            self.redesign.home_grid_sel = 0;
            return;
        }
        self.redesign.home_grid_sel = id
            .and_then(|want| items.iter().position(|item| item.id() == want))
            .unwrap_or_else(|| self.redesign.home_grid_sel.min(items.len() - 1));
    }

    pub fn open_downloading_job(&mut self, repo: String, id: String) {
        if !repo.is_empty() {
            let preview = self.store.summary_for_job_id(&id, &repo).cloned();
            self.store.open(&repo, preview);
            self.push(Page::StoreDetail);
            self.revision += 1;
            self.ui_sound(Sfx::Confirm);
        } else {
            self.open_settings_cat_focus(Category::Downloads, true);
            self.ui_sound(Sfx::Confirm);
        }
    }

    pub fn home_filtered_apps(&self) -> Vec<&apps::App> {
        let f = self.redesign.home_filter;
        let view = self.redesign.home_view;
        let scoped_key = self.home_card_key();
        let mut out: Vec<&apps::App> = self
            .apps
            .iter()
            .filter(|pkg| {
                if pkg.manifest.kind() == Kind::Runtime || self.is_hidden_from_home(pkg) {
                    return false;
                }
                let is_launcher = super::launcher_tagged(self.package_tags(pkg));
                let view_ok = match view {
                    HomeView::Games => self.is_game(pkg) && !is_launcher,
                    HomeView::Apps => !self.is_game(pkg) && !is_launcher,
                    HomeView::Launchers => is_launcher,
                    _ => match f.kind {
                        StoreKind::Game => self.is_game(pkg),
                        StoreKind::App => !self.is_game(pkg),
                        _ => true,
                    },
                };
                if !view_ok {
                    return false;
                }
                if f.tags != 0 && view != HomeView::Launchers && (self.package_tag_mask(pkg) & f.tags) == 0 {
                    return false;
                }
                if let Some(key) = scoped_key {
                    if self.package_card_key(pkg) != Some(key) {
                        return false;
                    }
                }
                true
            })
            .collect();
        match f.sort {
            0 => out.sort_by(|a, b| {
                self.package_playability_tier(a.id())
                    .cmp(&self.package_playability_tier(b.id()))
                    .then_with(|| b.installed.cmp(&a.installed))
                    .then_with(|| a.id().cmp(b.id()))
            }),
            2 => {
                let lang = self.lang_code();
                out.sort_by(|a, b| {
                    self.package_playability_tier(a.id())
                        .cmp(&self.package_playability_tier(b.id()))
                        .then_with(|| {
                            a.manifest
                                .name_for(lang)
                                .to_ascii_lowercase()
                                .cmp(&b.manifest.name_for(lang).to_ascii_lowercase())
                        })
                        .then_with(|| a.id().cmp(b.id()))
                });
            }
            _ => out.sort_by_key(|pkg| self.package_playability_tier(pkg.id())),
        }
        out
    }

    pub fn home_platform_count(&self, key: &str) -> usize {
        self.apps
            .iter()
            .filter(|pkg| self.package_card_key(pkg) == Some(key))
            .count()
    }

    fn bump_drawer_nav(&mut self) {
        self.revision += 1;
        self.redesign.drawer_nav_revisions = self.redesign.drawer_nav_revisions.wrapping_add(1);
    }

    pub fn open_drawer(&mut self, drawer: Drawer) {
        self.redesign.top_nav_focused = false;
        self.redesign.sub_nav_focused = false;
        if self.redesign.drawer == drawer {
            self.close_drawer();
            return;
        }
        if drawer != Drawer::Search && self.redesign.quick_list {
            self.exit_quick_list(false);
        }
        self.redesign.drawer = drawer;
        self.redesign.drawer_moved = self.time;
        match drawer {
            Drawer::Quick => {
                self.redesign.quick_sel = (0, 0);
                self.redesign.quick_col = 0;
            }
            Drawer::Nav => {
                let (offset, mods) = self.nav_modules();
                let cur = NavModule::from_page(self.page());
                self.redesign.nav_sel = offset + mods.iter().position(|&m| m == cur).unwrap_or(0);
            }
            Drawer::HomeNav => {
                let items = self.home_nav_items();
                self.redesign.home_nav_sel = items
                    .iter()
                    .position(|item| item.matches_state(self.redesign.home_view, self.redesign.home_platform))
                    .unwrap_or(0);
            }
            Drawer::HomeFilter => {
                self.redesign.home_filter_sel = (0, 0);
            }
            Drawer::StoreNav => {
                self.redesign.store_nav_sel = StoreNavItem::current(&self.store).index();
            }
            Drawer::StoreFilter => {
                self.redesign.store_filter_sel = (0, 0);
            }
            Drawer::RomsFilter => {
                self.redesign.roms_filter_sel = (0, 0);
            }
            Drawer::Search => {
                self.redesign.sub_nav_focused = false;
                self.redesign.search.ime = Default::default();
                self.redesign.search.focus_list = false;
                self.redesign.search.zone = super::search::SearchFocusZone::Keypad;
                self.sync_search_indices();
            }
            Drawer::None => {}
        }
        self.bump_drawer_nav();
        self.ui_sound(Sfx::Open);
    }

    pub fn close_drawer(&mut self) {
        if self.redesign.drawer != Drawer::None {
            self.redesign.drawer = Drawer::None;
            self.bump_drawer_nav();
            self.ui_sound(Sfx::Close);
        }
    }

    /// The optional profile launcher occupies the first Select row, before the modules.
    pub fn nav_modules(&self) -> (usize, &'static [NavModule]) {
        let offset = usize::from(!self.kids && self.profile_launcher().is_some());
        (offset, NavModule::visible(self.now_playing_shown()))
    }

    pub fn go_module(&mut self, target: NavModule, dir: f32) {
        if self.kids && target != NavModule::Home {
            return;
        }
        let cur = NavModule::from_page(self.page());
        self.exit_quick_list(false);
        self.redesign.drawer = Drawer::None;
        self.redesign.top_nav_focused = false;
        self.redesign.sub_nav_focused = false;
        self.redesign.runtime_detail_id = None;
        self.redesign.module_dir = dir;
        if cur == target && matches!(self.page(), Page::Home | Page::Roms | Page::NowPlaying | Page::Store | Page::Settings) {
            return;
        }
        if self.pages.iter().any(|p| matches!(p, Page::Store | Page::StoreDetail | Page::StoreComments | Page::StoreSearch)) {
            self.store.leave();
        } else if self.pages.contains(&Page::Roms) && target != NavModule::Store {
            self.store.want_shown();
        }
        self.pages.truncate(1);
        match target {
            NavModule::Home => {
                if self.pages.is_empty() {
                    self.pages.push(Page::Home);
                }
                self.redesign.home_view = HomeView::Shelf;
                self.redesign.home_platform = None;
                self.home_tile = 0;
                self.home_row = super::HomeRow::Tiles;
                self.redesign.home_welcome_entered_at = Some(self.time);
            }
            NavModule::Roms => {
                self.push(Page::Roms);
                self.enter_roms();
            }
            NavModule::NowPlaying => {
                if self.now_playing_shown() {
                    self.open_now_playing();
                }
            }
            NavModule::Store => {
                self.store.store_kind = StoreKind::All;
                self.store.store_tags = 0;
                self.store.store_platform = None;
                self.store.section = StoreSection::Featured;
                self.store.store_sel = 0;
                self.store.carousel = 0;
                self.open_store();
                self.store.carousel_at = self.time;
            }
            NavModule::Settings => {
                self.focus.in_content = false;
                self.focus.category = 0;
                self.focus.item = 0;
                self.push(Page::Settings);
            }
        }
        self.revision += 1;
    }

    pub fn can_focus_top_nav(&self) -> bool {
        !self.kids
            && self.redesign.drawer == Drawer::None
            && !self.redesign.quick_list
            && matches!(self.page(), Page::Home | Page::Library | Page::Roms | Page::NowPlaying | Page::Store | Page::Settings)
    }

    /// True when the active page displays a horizontal Level-2 subview bar directly
    /// beneath the Level-1 top-bar module strip (`Home` tabs, `Store` kind/sort bar,
    /// or `My ROMs` right-pane platform bar when >1 platform).
    pub fn has_sub_nav(&self) -> bool {
        if self.kids || self.redesign.drawer != Drawer::None {
            return false;
        }
        match self.page() {
            Page::Home | Page::Library => {
                !self.home_shows_welcome_cover()
                    && !self.redesign.quick_list
                    && !self.in_home_list()
                    && !self.home_on_platform_picker()
                    && self.home_nav_items().len() > 1
            }
            Page::Store => {
                !(self.store_shows_offline_cover() && self.store_offline_no_network())
                    && (self.store.section.is_primary() || self.store.section.is_list())
            }
            Page::Roms => {
                !self.roms_in_welcome_cover()
                    && !self.redesign.quick_list
                    && !self.in_roms_list()
                    && self.roms.in_content
                    && !self.roms.showing_tools_pane()
                    && self.roms.platforms.len() > 1
            }
            _ => false,
        }
    }

    pub(super) fn enter_top_nav_focus(&mut self) {
        if self.redesign.up_repeated || !self.can_focus_top_nav() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        self.redesign.sub_nav_focused = false;
        self.focus.on_reboot = false;
        self.redesign.top_nav_focused = true;
        self.redesign.top_nav_moved = self.time;
        self.revision += 1;
        self.ui_sound(Sfx::Move);
    }

    pub(super) fn enter_sub_nav_focus(&mut self) {
        if self.redesign.up_repeated || !self.has_sub_nav() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        self.redesign.top_nav_focused = false;
        self.redesign.sub_nav_focused = true;
        self.redesign.sub_nav_moved = self.time;
        self.revision += 1;
        self.ui_sound(Sfx::Move);
    }

    /// Steps one vertical level up from row 0: into the Level-2 subview bar if the
    /// current screen has one, otherwise directly into the Level-1 top-bar module strip.
    pub(super) fn enter_sub_or_top_nav(&mut self) {
        if self.has_sub_nav() {
            self.enter_sub_nav_focus();
        } else {
            self.enter_top_nav_focus();
        }
    }

    pub(super) fn top_nav_input(&mut self, actions: &[Action]) {
        for &a in actions {
            match a {
                Action::Left | Action::Right => {
                    let delta = if a == Action::Left { -1 } else { 1 };
                    self.switch_module(delta);
                    self.redesign.top_nav_focused = true;
                    self.redesign.sub_nav_focused = false;
                    self.redesign.top_nav_moved = self.time;
                    return;
                }
                Action::L => {
                    self.redesign.top_nav_focused = false;
                    self.redesign.sub_nav_focused = false;
                    return self.switch_module(-1);
                }
                Action::R => {
                    self.redesign.top_nav_focused = false;
                    self.redesign.sub_nav_focused = false;
                    return self.switch_module(1);
                }
                Action::L2 | Action::R2 => {
                    let delta = if a == Action::L2 { -1 } else { 1 };
                    self.redesign.top_nav_focused = false;
                    self.step_active_sub_nav(delta);
                    return;
                }
                Action::Down | Action::A => {
                    self.redesign.top_nav_focused = false;
                    if self.has_sub_nav() {
                        self.redesign.sub_nav_focused = true;
                        self.redesign.sub_nav_moved = self.time;
                    }
                    self.revision += 1;
                    self.ui_sound(Sfx::Move);
                    return;
                }
                Action::B => {
                    self.redesign.top_nav_focused = false;
                    self.redesign.sub_nav_focused = false;
                    self.revision += 1;
                    self.ui_sound(Sfx::Back);
                    return;
                }
                Action::X => {
                    self.redesign.top_nav_focused = false;
                    self.redesign.sub_nav_focused = false;
                    match self.page() {
                        Page::Home | Page::Library if self.home_can_filter() => {
                            return self.open_drawer(Drawer::HomeFilter);
                        }
                        Page::Roms if self.roms_can_filter() => {
                            return self.open_drawer(Drawer::RomsFilter);
                        }
                        Page::Store if self.store.can_filter() => {
                            return self.open_drawer(Drawer::StoreFilter);
                        }
                        _ => {}
                    }
                }
                Action::Y => {
                    if self.page() == Page::Store && !self.redesign.quick_list {
                        self.store.set_clock(self.boot_time());
                        if self.store.trigger_manual_refresh() {
                            self.revision += 1;
                            self.ui_sound(Sfx::Move);
                        }
                        return;
                    }
                    self.redesign.top_nav_focused = false;
                    self.redesign.sub_nav_focused = false;
                }
                Action::Up => self.ui_sound(Sfx::Edge),
                _ => {}
            }
        }
    }

    fn step_active_sub_nav(&mut self, delta: i32) {
        match self.page() {
            Page::Home | Page::Library if !self.kids && !self.in_home_list() => {
                self.switch_home_subview(delta);
            }
            Page::Store if self.store.section.is_list() => {
                self.step_store_all_sort(delta);
                self.store.want_shown();
            }
            Page::Store if self.store.section.is_primary() => {
                self.store.step_primary_section(delta);
                self.revision += 1;
                self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.4);
            }
            Page::Roms if !self.roms.showing_tools_pane() => {
                self.switch_roms_platform(delta);
            }
            _ => self.switch_subview(delta),
        }
    }

    pub(super) fn sub_nav_input(&mut self, actions: &[Action]) {
        for &a in actions {
            match a {
                Action::Left | Action::Right | Action::L2 | Action::R2 => {
                    let delta = if matches!(a, Action::Left | Action::L2) { -1 } else { 1 };
                    self.step_active_sub_nav(delta);
                    self.redesign.sub_nav_focused = self.has_sub_nav();
                    self.redesign.sub_nav_moved = self.time;
                    return;
                }
                Action::Up => {
                    if self.can_focus_top_nav() {
                        self.enter_top_nav_focus();
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }
                Action::Down | Action::A | Action::B => {
                    if a == Action::A && self.in_store_all_list() && self.store_all_rows().is_empty() {
                        return self.activate_store_all_row();
                    }
                    if a == Action::Down && self.in_store_all_list() {
                        let n = self.store_all_rows().len();
                        if n == 0 {
                            self.store.ensure_browse(false);
                            self.ui_sound(Sfx::Edge);
                            return;
                        }
                        self.store.store_sel = self.store.store_sel.min(n - 1);
                    }
                    self.redesign.sub_nav_focused = false;
                    if a == Action::Down
                        && self.page() == Page::Home
                        && self.redesign.home_view == HomeView::Shelf
                        && (self.inbox_banner().is_some() || self.needs_update_banner())
                    {
                        self.home_row = super::HomeRow::Banner;
                    }
                    if self.page() == Page::Roms && self.roms.games.is_empty() {
                        self.roms.in_content = false;
                    }
                    self.revision += 1;
                    self.ui_sound(if a == Action::B { Sfx::Back } else { Sfx::Move });
                    return;
                }
                Action::L => {
                    self.redesign.sub_nav_focused = false;
                    return self.switch_module(-1);
                }
                Action::R => {
                    self.redesign.sub_nav_focused = false;
                    return self.switch_module(1);
                }
                Action::X => {
                    self.redesign.sub_nav_focused = false;
                    match self.page() {
                        Page::Home | Page::Library if self.home_can_filter() => {
                            return self.open_drawer(Drawer::HomeFilter);
                        }
                        Page::Roms if self.roms_can_filter() => {
                            return self.open_drawer(Drawer::RomsFilter);
                        }
                        Page::Store if self.store.can_filter() => {
                            return self.open_drawer(Drawer::StoreFilter);
                        }
                        _ => {}
                    }
                }
                Action::Y => {
                    if self.page() == Page::Store && !self.redesign.quick_list {
                        self.store.set_clock(self.boot_time());
                        if self.store.trigger_manual_refresh() {
                            self.revision += 1;
                            self.ui_sound(Sfx::Move);
                        }
                        return;
                    }
                    self.redesign.sub_nav_focused = false;
                }
                _ => {}
            }
        }
    }

    pub fn switch_module(&mut self, delta: i32) {
        if self.kids {
            return;
        }
        let mods = NavModule::visible(self.now_playing_shown());
        let cur = NavModule::from_page(self.page());
        let pos = mods.iter().position(|&m| m == cur).unwrap_or(0) as i32;
        let next = mods[(pos + delta).rem_euclid(mods.len() as i32) as usize];
        self.go_module(next, delta.signum() as f32);
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.6);
    }

    /// `L2`/`R2` switches subviews on screens with an on-screen indicator
    /// (`Home` subview bar, `Store · All` sort bar, `Now Playing` source strip, and `Settings` sidebar).
    pub fn switch_subview(&mut self, delta: i32) {
        match self.page() {
            Page::Home | Page::Library if !self.kids && !self.in_home_list() => {
                self.switch_home_subview(delta);
            }
            Page::Store if self.in_store_all_list() => {
                self.step_store_all_sort(delta);
            }
            Page::NowPlaying => {
                self.switch_now_playing_source(delta);
            }
            Page::Settings | Page::RuntimeDetails if !self.kids => {
                if self.focused_category() == Category::Performance
                    && self.focus.in_content
                    && self.perf_dirty()
                    && !self.freq_saving()
                {
                    self.open_perf_leave_dialog();
                    return;
                }
                self.focus.on_reboot = false;
                let n = self.categories().len();
                if n > 0 {
                    let cur = self.focus.category.min(n - 1) as i32;
                    self.focus.category = (cur + delta).rem_euclid(n as i32) as usize;
                }
                self.settings_cat_settled_at = Some(self.time + 0.25);
                self.redesign.runtime_detail_id = None;
                self.lan.show_peers = false;
                if self.page() == Page::RuntimeDetails && self.pages.len() > 1 {
                    self.pages.pop();
                }
                self.focus.item = if self.focus.in_content {
                    self.settings_items(self.focused_category())
                        .iter()
                        .position(Item::focusable)
                        .unwrap_or(0)
                } else {
                    0
                };
                self.revision += 1;
                self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
            }
            _ => {}
        }
    }

    pub fn open_settings_cat_focus(&mut self, cat: Category, enter_pane: bool) {
        self.redesign.drawer = Drawer::None;
        self.redesign.runtime_detail_id = None;
        if self.page() != Page::Settings {
            if self.pages.iter().any(|p| matches!(p, Page::Store | Page::StoreDetail | Page::StoreComments | Page::StoreSearch)) {
                self.store.leave();
            } else if self.pages.contains(&Page::Roms) {
                self.store.want_shown();
            }
            self.pages.truncate(1);
            self.push(Page::Settings);
        }
        if let Some(idx) = self.categories().iter().position(|&c| c == cat) {
            self.focus.category = idx;
        }
        self.focus.on_reboot = false;
        self.focus.in_content = enter_pane;
        self.settings_cat_settled_at = None;
        self.focus.item = if enter_pane {
            self.settings_items(self.focused_category())
                .iter()
                .position(Item::focusable)
                .unwrap_or(0)
        } else {
            0
        };
        if cat == Category::Runtimes {
            self.store.ensure_runtime_catalog(self.store.runtime_catalog_channel, false);
            self.store.check_updates_if_stale();
        } else if cat == Category::Downloads {
            self.store.check_updates_if_stale();
        } else if cat == Category::Services {
            self.services.asked = f64::NEG_INFINITY;
        }
        self.revision += 1;
    }

    pub fn top_bar_title(&self) -> String {
        let l = self.lang();
        match self.page() {
            Page::Home => match self.redesign.home_view {
                HomeView::Shelf => T::NavHome.get(l).into(),
                HomeView::Games => format!("{} · {}", T::NavHome.get(l), T::StoreKindGame.get(l)),
                HomeView::Apps => format!("{} · {}", T::NavHome.get(l), T::StoreKindApp.get(l)),
                HomeView::Services => format!("{} · {}", T::NavHome.get(l), T::StoreKindService.get(l)),
                HomeView::Launchers => format!("{} · {}", T::NavHome.get(l), T::TagLauncher.get(l)),
                HomeView::Screenshots => format!("{} · {}", T::NavHome.get(l), T::HomeTabScreenshots.get(l)),
                HomeView::Updates => format!("{} · {}", T::NavHome.get(l), T::StoreSecUpdates.get(l)),
                HomeView::List => T::NavHomeList.get(l).into(),
                HomeView::All => T::NavHomeAll.get(l).into(),
                HomeView::Platforms => {
                    match self.redesign.home_platform.and_then(|k| PLATFORMS.iter().find(|p| p.key == k)) {
                        Some(pl) => format!("{} · {}", T::NavHome.get(l), pl.display_name(l)),
                        None => T::NavHomeByPlatform.get(l).into(),
                    }
                }
            },
            Page::Kids => T::NavHome.get(l).into(),
            Page::Library => T::NavHomeAll.get(l).into(),
            Page::Roms => T::NavRoms.get(l).into(),
            Page::RomMatchPicker => {
                let plat = self
                    .roms
                    .picker
                    .as_ref()
                    .and_then(|p| self.rom_platform_label(Some(&p.platform)))
                    .unwrap_or_else(|| "ROM".into());
                T::RomsMatchPickerTitle.fmt(l, &[&plat])
            }
            Page::NowPlaying => T::NowPlaying.get(l).into(),
            Page::Services => T::Services.get(l).into(),
            Page::Power => T::Power.get(l).into(),
            Page::Store => {
                let sec = match self.store.section {
                    StoreSection::Featured => T::StoreSecFeatured.get(l),
                    StoreSection::Games => T::StoreKindGame.get(l),
                    StoreSection::Apps => T::StoreKindApp.get(l),
                    StoreSection::Services => T::StoreKindService.get(l),
                    StoreSection::Launchers => T::TagLauncher.get(l),
                    StoreSection::Downloads | StoreSection::Fame | StoreSection::Newest | StoreSection::Updated
                    | StoreSection::All => T::StoreSecAll.get(l),
                    StoreSection::Platforms => {
                        if let Some(pi) = self.store.store_platform.filter(|&i| i < PLATFORMS.len()) {
                            return format!("{} · {}", T::Store.get(l), PLATFORMS[pi].display_name(l));
                        }
                        return format!("{} · {}", T::Store.get(l), T::ByPlatform.get(l));
                    }
                    StoreSection::Updates => T::StoreSecUpdates.get(l),
                };
                format!("{} · {sec}", T::Store.get(l))
            }
            Page::StoreDetail => self
                .store
                .detail
                .as_ref()
                .and_then(|d| d.summary())
                .map(|s| s.name_for(self.lang_code()).to_string())
                .unwrap_or_else(|| T::Store.get(l).into()),
            Page::StoreComments => T::StoreCommentsTitle.get(l).into(),
            Page::StoreSearch => T::StoreSecSearch.get(l).into(),
            Page::Settings | Page::RuntimeDetails => {
                format!("{} · {}", T::Settings.get(l), self.focused_category().title().get(l))
            }
            Page::AppDetails => self
                .selected_app()
                .map(|a| self.app_display_name(a))
                .or_else(|| {
                    self.selected_pending_rom()
                        .map(|g| g.name_for(self.lang_code()).to_string())
                })
                .unwrap_or_else(|| T::Library.get(l).into()),
            Page::ServiceDetails => self
                .selected_service()
                .map(|s| s.package.manifest.name_for(self.lang_code()).to_string())
                .unwrap_or_else(|| T::Services.get(l).into()),
            Page::ProfileDetails => T::CatProfiles.get(l).into(),
            Page::BtRemoteConfig => T::CatBluetooth.get(l).into(),
            Page::GamepadConfig => self.gamepad_config_title(),
            Page::ButtonTest => T::ButtonTestOpen.get(l).into(),
            Page::AppButtonMap => T::ProfileButtonMap.get(l).into(),
            Page::UsbGamepad => T::UsbGamepadTitle.get(l).into(),
            Page::DisplayTest => T::DisplayTestOpen.get(l).into(),
            Page::AudioTest => T::AudioTestOpen.get(l).into(),
            Page::Diagnostics => T::CatSystem.get(l).into(),
            Page::Welcome => T::NavHome.get(l).into(),
        }
    }

    /// Both the top bar and the pane use the selected row from the same cached list.
    pub fn settings_hints(&self, items: &[Item]) -> (Option<T>, Option<T>) {
        if !self.focus.in_content
            || self.redesign.runtime_detail_id.is_some()
            || self.wifi.editor.is_some()
            || self.time_editor.is_some()
        {
            return (None, None);
        }
        match self.focused_category() {
            Category::Wifi => {
                let on = self.quick_toggle_state(QuickToggle::Wifi);
                let manage = on && matches!(items.get(self.focus.item).map(|i| &i.id),
                    Some(ItemId::WifiNetwork(ssid)) if self.can_manage_wifi_network(ssid));
                (manage.then_some(T::WifiManage), on.then_some(T::Refresh))
            }
            Category::Bluetooth => (None, self.bt_adapter_present().then_some(T::Search)),
            Category::Nets => (
                self.lan.is_connected().then_some(if self.lan.show_peers {
                    T::LanBackToGateways
                } else {
                    T::LanPeers
                }),
                self.store.account.is_some().then_some(T::Refresh),
            ),
            Category::Display => (
                (!self.cast.is_screen_casting() && !self.cast.is_connecting_screen() && !self.cast.scanning)
                    .then_some(T::CastScan),
                None,
            ),
            Category::Sound => (
                (!self.cast.is_audio_casting() && !self.cast.is_connecting_audio() && !self.cast.scanning)
                    .then_some(T::CastScan),
                None,
            ),
            Category::Performance => (None, None),
            Category::Usb | Category::Downloads | Category::Runtimes | Category::Services => (None, Some(T::Refresh)),
            _ => (None, None),
        }
    }

    // ------------------------------------------------------------ drawers

    #[cfg(test)]
    pub(super) fn drawer_input(&mut self, actions: &[Action]) {
        self.drawer_input_text(actions, &[], &[]);
    }

    pub(super) fn drawer_input_text(
        &mut self,
        actions: &[Action],
        repeated: &[Action],
        text_events: &[crate::input::TextInput],
    ) {
        if self.redesign.drawer == Drawer::Search {
            self.search_drawer_input(actions, repeated, text_events);
            return;
        }
        for &a in actions {
            match self.redesign.drawer {
                Drawer::Quick => self.quick_action(a),
                Drawer::Nav => self.nav_action(a),
                Drawer::HomeNav => self.home_nav_action(a),
                Drawer::HomeFilter => self.home_filter_action(a),
                Drawer::StoreNav => self.store_nav_action(a),
                Drawer::StoreFilter => self.store_filter_action(a),
                Drawer::RomsFilter => self.roms_filter_action(a),
                Drawer::Search | Drawer::None => return,
            }
        }
    }

    /// Opens `Select` Store All search pre-configured to `prefix`.
    pub fn open_store_search_drawer(&mut self, prefix: super::SearchPrefixMode) {
        self.enter_quick_list();
        self.redesign.search.prefix_mode = prefix;
        self.redesign.search.store_input_mode = super::SearchInputMode::Qwerty;
        self.redesign.search.ime = Default::default();
        self.revision += 1;
    }

    /// Whether the current device advertises support for `action` (or snapshot has not arrived yet).
    pub fn power_action_supported(&self, action: PowerAction) -> bool {
        self.snapshot.as_ref().is_none_or(|s| s.power.contains(&action))
    }

    /// Steps a 3D coverflow shelf (`SHELF_*`):
    /// - `count <= 1`: silent no-op (neither `Sfx::Move` nor `Sfx::Edge`)
    /// - `2 <= count < SHELF_WRAP_MIN`: linear non-wrapping with `Sfx::Edge` + bounce impulse at ends
    /// - `count >= SHELF_WRAP_MIN`: circular wrap with real directional `step` passed to `ShelfAnim`
    pub(crate) fn step_shelf(&mut self, shelf: usize, cur: usize, count: usize, by: i32) -> usize {
        if count <= 1 || by == 0 {
            return cur.min(count.saturating_sub(1));
        }
        let cur = cur.min(count - 1);
        let n = count as i32;
        if count >= super::SHELF_WRAP_MIN {
            let next = (cur as i32 + by).rem_euclid(n) as usize;
            self.redesign.shelf_motion[shelf].step_acc =
                self.redesign.shelf_motion[shelf].step_acc.wrapping_add(by as i64);
            self.revision += 1;
            self.ui_sound_at(Sfx::Move, by.signum() as f32 * 0.35);
            next
        } else {
            let to = (cur as i32 + by).clamp(0, n - 1) as usize;
            if to != cur {
                let delta = to as i64 - cur as i64;
                self.redesign.shelf_motion[shelf].step_acc =
                    self.redesign.shelf_motion[shelf].step_acc.wrapping_add(delta);
                self.revision += 1;
                self.ui_sound_at(Sfx::Move, by.signum() as f32 * 0.35);
                to
            } else {
                let m = &mut self.redesign.shelf_motion[shelf];
                m.edge_seq = m.edge_seq.wrapping_add(1);
                m.edge_dir = by.signum();
                self.revision += 1;
                self.ui_sound_at(Sfx::Edge, by.signum() as f32 * 0.55);
                cur
            }
        }
    }

    fn quick_action(&mut self, a: Action) {
        let (row, col) = self.redesign.quick_sel;
        let tile_rows = if self.kids { 1 } else { QUICK_TILE_ROWS };
        let rows = self.quick_row_count();
        match a {
            Action::B => self.close_drawer(),
            Action::Up | Action::Down => {
                let next = if a == Action::Up {
                    row.checked_sub(1)
                } else {
                    Some(row + 1).filter(|&r| r < rows)
                };
                if let Some(r) = next {
                    let c = self.redesign.quick_col.min(self.quick_row_len(r) - 1);
                    self.redesign.quick_sel = (r, c);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, -0.7 + c as f32 * 0.12);
                } else {
                    self.ui_sound_at(Sfx::Edge, -0.6);
                }
            }
            Action::Left | Action::Right => {
                let d = if a == Action::Left { -1 } else { 1 };
                match self.quick_focus_id() {
                    QUICK_BRIGHTNESS if row >= tile_rows => {
                        self.step_brightness(d as f32 * 0.1, 0.1);
                    }
                    QUICK_VOLUME if row >= tile_rows => {
                        let v = (self.system_volume() + d as f32 * 0.1).clamp(0.0, 1.0);
                        if v > 0.0 {
                            self.redesign.pre_mute_volume = None;
                        }
                        self.slide(&ItemId::Volume, v);
                    }
                    QUICK_MUSIC_VOLUME if !self.kids && row >= tile_rows => {
                        self.adjust_now_playing_volume(d * 10);
                    }
                    _ if row < tile_rows => {
                        let c = col as i32 + d;
                        if (0..self.quick_row_len(row) as i32).contains(&c) {
                            self.redesign.quick_col = c as usize;
                            self.redesign.quick_sel = (row, c as usize);
                            self.redesign.drawer_moved = self.time;
                            self.bump_drawer_nav();
                            self.ui_sound_at(Sfx::Move, -0.75 + c as f32 * 0.12);
                        } else {
                            self.ui_sound_at(Sfx::Edge, -0.6);
                        }
                    }
                    _ => {}
                }
            }
            Action::A => {
                let tile = if row < tile_rows {
                    if self.kids {
                        KIDS_QUICK_TILES.get(col).copied()
                    } else {
                        QUICK_TILES.get(row * QUICK_COLS + col).copied()
                    }
                } else {
                    None
                };
                if let Some(tile) = tile {
                    match tile {
                        QuickTile::Toggle(t) => match t {
                            QuickToggle::Wifi => {
                                if !self.quick_wifi_available() {
                                    self.toast(self.t(T::WifiNoHardware));
                                    self.ui_sound(Sfx::Edge);
                                } else if self.wifi.switching.is_none() {
                                    let next = !self.quick_toggle_state(QuickToggle::Wifi);
                                    self.wifi.switching = Some(next);
                                    self.system.send(Request::WifiPower(next));
                                    self.revision += 1;
                                    self.ui_sound_at(if next { Sfx::On } else { Sfx::Off }, -0.6);
                                }
                            }
                            QuickToggle::Remote => {
                                if self.store.account.is_none() {
                                    self.open_settings_cat_focus(Category::Account, true);
                                    self.toast(self.t(T::QuickSignInRequired));
                                    self.ui_sound(Sfx::Confirm);
                                } else {
                                    let next = !self.remote.on();
                                    self.remote.set(next);
                                    self.revision += 1;
                                    self.ui_sound_at(if next { Sfx::On } else { Sfx::Off }, -0.6);
                                }
                            }
                            QuickToggle::Mute => {
                                self.toggle_mute();
                                self.ui_sound_at(if self.is_muted() { Sfx::Off } else { Sfx::On }, -0.6);
                            }
                            QuickToggle::Bgm => self.toggle_bgm(),
                            QuickToggle::UiSfx => {
                                self.settings.ui_sounds = !self.settings.ui_sounds;
                                self.save();
                                self.revision += 1;
                                self.ui_sound_at(if self.settings.ui_sounds { Sfx::On } else { Sfx::Off }, -0.6);
                            }
                            QuickToggle::Dark => {
                                self.toggle_theme();
                                let dark = self.quick_toggle_state(QuickToggle::Dark);
                                self.ui_sound_at(if dark { Sfx::On } else { Sfx::Off }, -0.6);
                            }
                            QuickToggle::Ssh => {
                                let next = !self.quick_toggle_state(QuickToggle::Ssh);
                                self.ssh_switching = Some(next);
                                self.system.send(Request::Ssh(next));
                                self.revision += 1;
                                self.ui_sound_at(if next { Sfx::On } else { Sfx::Off }, -0.6);
                            }
                        },
                        QuickTile::Shortcut(sc) => {
                            if self.kids {
                                self.redesign.drawer = Drawer::None;
                                self.open_settings_category(Category::Profiles);
                                self.focus.in_content = true;
                            } else {
                                match sc {
                                    QuickShortcut::Bluetooth => self.open_settings_cat_focus(Category::Bluetooth, true),
                                    QuickShortcut::Cast => self.open_settings_cat_focus(Category::Display, true),
                                    QuickShortcut::Lan => self.open_settings_cat_focus(Category::Nets, true),
                                    QuickShortcut::Downloads => self.open_settings_cat_focus(Category::Downloads, true),
                                    QuickShortcut::Runtimes => self.open_settings_cat_focus(Category::Runtimes, true),
                                    QuickShortcut::Settings => {
                                        self.open_settings_cat_focus(self.focused_category(), false)
                                    }
                                }
                            }
                            self.ui_sound(Sfx::Confirm);
                        }
                        QuickTile::Power(action) => {
                            if !self.power_action_supported(action) {
                                self.toast(self.t(T::QuickPowerUnavailable));
                                self.ui_sound(Sfx::Edge);
                            } else {
                                self.redesign.drawer = Drawer::None;
                                self.trigger_power_action(action);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn nav_action(&mut self, a: Action) {
        let (offset, mods) = self.nav_modules();
        let total = offset + mods.len();
        match a {
            Action::B => self.close_drawer(),
            Action::Up | Action::Down => {
                let next = if a == Action::Up {
                    self.redesign.nav_sel.checked_sub(1)
                } else {
                    Some(self.redesign.nav_sel + 1).filter(|&n| n < total)
                };
                if let Some(n) = next {
                    self.redesign.nav_sel = n;
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.7);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.7);
                }
            }
            Action::A => {
                if self.redesign.nav_sel < offset {
                    self.redesign.drawer = Drawer::None;
                    self.revision += 1;
                    self.ui_sound(Sfx::Confirm);
                    self.enter_profile_launcher();
                    return;
                }
                let idx = self.redesign.nav_sel.saturating_sub(offset);
                let target = mods.get(idx).copied().unwrap_or(NavModule::Home);
                let cur = NavModule::from_page(self.page());
                if target == NavModule::Home && self.page() == Page::Home {
                    if self.redesign.home_view != HomeView::Shelf {
                        self.redesign.home_view = HomeView::Shelf;
                        self.redesign.home_platform = None;
                    }
                    self.redesign.drawer = Drawer::None;
                    self.revision += 1;
                    self.ui_sound(Sfx::Confirm);
                } else {
                    if target == NavModule::Home {
                        self.redesign.home_view = HomeView::Shelf;
                        self.redesign.home_platform = None;
                    }
                    let cur_pos = mods.iter().position(|&m| m == cur).unwrap_or(0);
                    let dir = if idx >= cur_pos { 1.0 } else { -1.0 };
                    self.go_module(target, dir);
                    self.ui_sound(Sfx::Confirm);
                }
            }
            _ => {}
        }
    }

    fn home_nav_action(&mut self, a: Action) {
        let items = self.home_nav_items();
        match a {
            Action::Y => self.close_drawer(),
            Action::X if self.home_can_filter() => self.open_drawer(Drawer::HomeFilter),
            Action::Up | Action::Down => {
                let cur = self.redesign.home_nav_sel.min(items.len() - 1);
                let next = if a == Action::Up {
                    cur.checked_sub(1)
                } else {
                    Some(cur + 1).filter(|&n| n < items.len())
                };
                if let Some(n) = next {
                    self.redesign.home_nav_sel = n;
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.7);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.7);
                }
            }
            Action::A => {
                let sel = self.redesign.home_nav_sel.min(items.len() - 1);
                self.select_home_nav_item(items[sel]);
                self.ui_sound(Sfx::Confirm);
            }
            _ => {}
        }
    }

    fn home_filter_action(&mut self, a: Action) {
        let tag_rows = home_tag_rows_for(self.effective_home_filter_kind(), self.lang());
        let total_rows = 1 + tag_rows.len() + 2; // kind + tags + sort + cols
        let row_len = |r: usize| -> usize {
            if r == 0 {
                3
            } else if r <= tag_rows.len() {
                tag_rows[r - 1].len()
            } else if r == 1 + tag_rows.len() {
                3
            } else {
                HOME_COLUMNS.len()
            }
        };
        let (row, col) = self.redesign.home_filter_sel;
        match a {
            Action::X => self.close_drawer(),
            Action::Up | Action::Down => {
                let next = if a == Action::Up {
                    row.checked_sub(1)
                } else {
                    Some(row + 1).filter(|&r| r < total_rows)
                };
                if let Some(r) = next {
                    let c = col.min(row_len(r) - 1);
                    self.redesign.home_filter_sel = (r, c);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.45);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.5);
                }
            }
            Action::Left | Action::Right => {
                let c = col as i32 + if a == Action::Left { -1 } else { 1 };
                if (0..row_len(row) as i32).contains(&c) {
                    self.redesign.home_filter_sel = (row, c as usize);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.35 + c as f32 * 0.08);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.5);
                }
            }
            Action::A => {
                let sfx = if row == 0 {
                    let k = match col {
                        1 => StoreKind::Game,
                        2 => StoreKind::App,
                        _ => StoreKind::All,
                    };
                    if matches!(self.redesign.home_view, HomeView::Shelf | HomeView::Games | HomeView::Apps) {
                        match k {
                            StoreKind::Game => {
                                self.redesign.home_view = HomeView::Games;
                                self.redesign.home_filter.kind = StoreKind::All;
                            }
                            StoreKind::App => {
                                self.redesign.home_view = HomeView::Apps;
                                self.redesign.home_filter.kind = StoreKind::All;
                            }
                            _ => {
                                if self.redesign.home_view == HomeView::Shelf {
                                    self.redesign.home_view = HomeView::Games;
                                }
                                self.redesign.home_filter.kind = StoreKind::All;
                            }
                        }
                    } else {
                        self.redesign.home_filter.kind = k;
                    }
                    self.redesign.home_filter.tags &= k.tag_mask() & !StoreKind::Service.tag_mask();
                    Sfx::Confirm
                } else if row <= tag_rows.len() {
                    let bit = 1u32 << tag_rows[row - 1][col];
                    self.redesign.home_filter.tags ^= bit;
                    if self.redesign.home_filter.tags & bit != 0 { Sfx::On } else { Sfx::Off }
                } else if row == 1 + tag_rows.len() {
                    self.redesign.home_filter.sort = col as u8;
                    Sfx::Confirm
                } else {
                    self.redesign.home_filter.cols = HOME_COLUMNS[col.min(HOME_COLUMNS.len() - 1)];
                    self.store.grid_cols = self.display_cols();
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Confirm, 0.5);
                    return;
                };
                if self.redesign.home_view == HomeView::Shelf || self.home_on_platform_picker() {
                    self.redesign.home_view = HomeView::All;
                    self.redesign.home_platform = None;
                }
                self.redesign.home_grid_sel = 0;
                self.revision += 1;
                self.ui_sound_at(sfx, 0.5);
            }
            _ => {}
        }
    }

    fn store_nav_action(&mut self, a: Action) {
        match a {
            Action::Y => self.close_drawer(),
            Action::X if self.store.can_filter() => self.open_drawer(Drawer::StoreFilter),
            Action::Up | Action::Down => {
                let next = if a == Action::Up {
                    self.redesign.store_nav_sel.checked_sub(1)
                } else {
                    Some(self.redesign.store_nav_sel + 1).filter(|&n| n < STORE_MENU.len())
                };
                if let Some(n) = next {
                    self.redesign.store_nav_sel = n;
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.7);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.7);
                }
            }
            Action::A => {
                let Some(&item) = STORE_MENU.get(self.redesign.store_nav_sel) else { return };
                self.redesign.drawer = Drawer::None;
                self.select_store_destination(item);
                self.revision += 1;
                self.ui_sound(Sfx::Confirm);
            }
            _ => {}
        }
    }

    fn select_store_destination(&mut self, item: StoreNavItem) {
        use StoreNavItem::*;
        self.exit_quick_list(false);
        self.redesign.sub_nav_focused = false;
        // A platform or tag filter from a different grid must not narrow a new destination.
        self.store.store_kind = StoreKind::All;
        self.store.store_tags = 0;
        match item {
            Featured => self.store.select_section(StoreSection::Featured, false),
            Games => self.store.select_section(StoreSection::Games, false),
            Apps => self.store.select_section(StoreSection::Apps, false),
            Services => self.store.select_section(StoreSection::Services, false),
            Launchers => self.store.select_section(StoreSection::Launchers, false),
            Updates => self.store.select_section(StoreSection::Updates, false),
        }
        self.sync_store_view_mode();
        self.store.want_shown();
    }

    fn store_filter_action(&mut self, a: Action) {
        let genre_rows = store_genre_rows_for_section(
            self.store.section,
            self.store.effective_filter_kind(),
            self.lang(),
        );
        let total_rows = 1 + genre_rows.len() + 2; // kind + tags + cols + reset
        let row_len = |r: usize| -> usize {
            if r == 0 {
                StoreKind::ALL.len()
            } else if r <= genre_rows.len() {
                genre_rows[r - 1].len()
            } else if r == 1 + genre_rows.len() {
                HOME_COLUMNS.len()
            } else {
                1
            }
        };
        let (row, col) = self.redesign.store_filter_sel;
        match a {
            Action::X => self.close_drawer(),
            Action::Up | Action::Down => {
                let next = if a == Action::Up {
                    row.checked_sub(1)
                } else {
                    Some(row + 1).filter(|&r| r < total_rows)
                };
                if let Some(r) = next {
                    let c = col.min(row_len(r) - 1);
                    self.redesign.store_filter_sel = (r, c);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.45);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.5);
                }
            }
            Action::Left | Action::Right => {
                let c = col as i32 + if a == Action::Left { -1 } else { 1 };
                if (0..row_len(row) as i32).contains(&c) {
                    self.redesign.store_filter_sel = (row, c as usize);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.35 + c as f32 * 0.08);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.5);
                }
            }
            Action::A => {
                let sfx = if row == 0 {
                    let chosen = StoreKind::ALL[col];
                    if self.store.section.is_primary() && self.store.section != StoreSection::Updates {
                        match chosen {
                            StoreKind::Game => self.store.select_section(StoreSection::Games, false),
                            StoreKind::App => self.store.select_section(StoreSection::Apps, false),
                            StoreKind::Service => self.store.select_section(StoreSection::Services, false),
                            StoreKind::All => self.store.reset_store_filter(),
                        }
                    } else {
                        self.store.set_store_kind(chosen);
                    }
                    Sfx::Confirm
                } else if row <= genre_rows.len() {
                    let bit = 1u32 << genre_rows[row - 1][col];
                    self.store.toggle_store_tag(bit);
                    if self.store.store_tags & bit != 0 { Sfx::On } else { Sfx::Off }
                } else if row == 1 + genre_rows.len() {
                    self.redesign.home_filter.cols = HOME_COLUMNS[col.min(HOME_COLUMNS.len() - 1)];
                    self.store.grid_cols = self.display_cols();
                    self.store.want_shown();
                    Sfx::Confirm
                } else {
                    self.store.reset_store_filter();
                    Sfx::Confirm
                };
                self.revision += 1;
                self.ui_sound_at(sfx, 0.5);
            }
            _ => {}
        }
    }

    fn roms_filter_action(&mut self, a: Action) {
        let genre_rows = store_genre_rows_for(StoreKind::Game, self.lang());
        let total_rows = genre_rows.len() + 2; // tags + cols + reset
        let row_len = |r: usize| -> usize {
            if r < genre_rows.len() {
                genre_rows[r].len()
            } else if r == genre_rows.len() {
                ROMS_COLUMNS.len()
            } else {
                1
            }
        };
        let (row, col) = self.redesign.roms_filter_sel;
        match a {
            Action::X => self.close_drawer(),
            Action::Up | Action::Down => {
                let next = if a == Action::Up {
                    row.checked_sub(1)
                } else {
                    Some(row + 1).filter(|&r| r < total_rows)
                };
                if let Some(r) = next {
                    let c = col.min(row_len(r) - 1);
                    self.redesign.roms_filter_sel = (r, c);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.45);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.5);
                }
            }
            Action::Left | Action::Right => {
                let c = col as i32 + if a == Action::Left { -1 } else { 1 };
                if (0..row_len(row) as i32).contains(&c) {
                    self.redesign.roms_filter_sel = (row, c as usize);
                    self.redesign.drawer_moved = self.time;
                    self.bump_drawer_nav();
                    self.ui_sound_at(Sfx::Move, 0.35 + c as f32 * 0.08);
                } else {
                    self.ui_sound_at(Sfx::Edge, 0.5);
                }
            }
            Action::A => {
                let sfx = if row < genre_rows.len() {
                    let bit = 1u32 << genre_rows[row][col];
                    self.roms.filter_tags ^= bit;
                    self.apply_roms_platform_filter(None);
                    self.roms.game_sel = 0;
                    self.roms.revision = self.roms.revision.wrapping_add(1);
                    self.want_visible_rom_icons();
                    if self.roms.filter_tags & bit != 0 { Sfx::On } else { Sfx::Off }
                } else if row == genre_rows.len() {
                    let cols = ROMS_COLUMNS[col.min(ROMS_COLUMNS.len() - 1)];
                    self.roms.cols_pref = cols;
                    self.roms.grid_cols.set(cols);
                    self.roms.revision = self.roms.revision.wrapping_add(1);
                    self.want_visible_rom_icons();
                    Sfx::Confirm
                } else {
                    self.roms.filter_tags = 0;
                    self.apply_roms_platform_filter(None);
                    self.roms.game_sel = 0;
                    self.roms.revision = self.roms.revision.wrapping_add(1);
                    self.want_visible_rom_icons();
                    Sfx::Confirm
                };
                self.revision += 1;
                self.ui_sound_at(sfx, 0.5);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ pages

    pub fn can_start_app(&self, id: &str) -> bool {
        self.apps
            .iter()
            .any(|app| app.id() == id && !app.is_pending_gzl() && !app.manifest.is_generic_rom_descriptor())
            && self.store.job_for_id(id).is_none()
            && self.inbox_unpack_status(id).is_none()
    }

    pub(super) fn launch_installed_app(&mut self, id: &str) {
        let name = self.installed_package(id)
            .map_or(id, |pkg| pkg.manifest.name_for(self.lang_code()))
            .to_owned();
        self.start_package(id, &name, None);
    }

    pub(super) fn launch_store_summary(&mut self, summary: &gizlet_packages::store::Summary) {
        self.start_package(&summary.id, summary.name_for(self.lang_code()), Some(&summary.repo));
    }

    /// Keep the filtered results in place on an error. Close the keyboard before
    /// launching so a missing-asset dialog can take the user to details safely.
    pub(super) fn start_package(&mut self, id: &str, name: &str, repo: Option<&str>) {
        let job = self.store.job_for_id(id)
            .or_else(|| repo.and_then(|repo| self.store.download_job_for(repo, id)))
            .map(|(_, status)| status)
            .or_else(|| self.inbox_unpack_status(id));
        let message = match (job, self.installed_kind(id)) {
            (Some(status), _) if status.is_unpacking() => T::HomeUnpackingWaitToast,
            (Some(JobStatus::Removing), _) => T::StoreRemoving,
            (Some(_), _) => T::LaunchDownloadingWait,
            (None, Some(Kind::App))
                if self
                    .apps
                    .iter()
                    .any(|app| app.id() == id && app.manifest.is_generic_rom_descriptor()) =>
            {
                T::LaunchNotRunnable
            }
            (None, Some(Kind::App)) => {
                if self.redesign.drawer == Drawer::Search {
                    self.close_drawer();
                }
                // Preserve the existing retry, asset and parental-control checks.
                return self.launch(id);
            }
            (None, Some(Kind::Service | Kind::Runtime)) => T::LaunchNotRunnable,
            (None, None) => T::LaunchNotInstalled,
        };
        self.toast(message.fmt(self.lang(), &[name]));
        self.ui_sound(Sfx::Edge);
    }

    pub(super) fn activate_home_list_row(&mut self, details: bool) {
        let rows = self.home_list_rows();
        let sel = self.redesign.search.home_list_sel.min(rows.len().saturating_sub(1));
        let action = rows.get(sel).map(|row| HomeItemAction::from_item(row.item, self.lang_code()));
        self.run_home_item_action(action, details);
    }

    fn run_home_item_action(&mut self, item: Option<HomeItemAction>, details: bool) -> bool {
        let Some(action) = item else { return false };
        match action {
            HomeItemAction::Installed(id, _) if details && self.inbox_unpack_status(&id).is_some() => {
                self.open_settings_category(Category::Store);
            }
            HomeItemAction::Installed(id, kind) if details => self.open_details(id, kind),
            HomeItemAction::Installed(id, _) => self.launch_installed_app(&id),
            HomeItemAction::Downloading(repo, id) if details => self.open_downloading_job(repo, id),
            HomeItemAction::Downloading(repo, id) => {
                let name = self.store.summary_for_job_id(&id, &repo)
                    .map(|s| s.name_for(self.lang_code()))
                    .or_else(|| self.store.job_for_id(&id).map(|(job, _)| job.name.as_str()))
                    .unwrap_or(&id)
                    .to_owned();
                self.start_package(&id, &name, Some(&repo));
            }
            HomeItemAction::Unpacking(_) if details => self.open_settings_category(Category::Store),
            HomeItemAction::Unpacking(name) => self.toast(T::HomeUnpackingWaitToast.fmt(self.lang(), &[&name])),
        }
        true
    }

    fn shelf_item_action(&self, idx: usize) -> Option<HomeItemAction> {
        let lc = self.lang_code();
        self.home_scope_items().get(idx).map(|item| HomeItemAction::from_item(*item, lc))
    }

    pub(super) fn redesigned_home_input(&mut self, actions: &[Action]) {
        if self.in_home_list() {
            self.home_list_input(actions);
            return;
        }
        if self.home_shows_welcome_cover() {
            for &a in actions {
                match a {
                    Action::L => return self.switch_module(-1),
                    Action::R => return self.switch_module(1),
                    Action::Up => return self.enter_top_nav_focus(),
                    Action::A | Action::Start => {
                        self.ui_sound(Sfx::Confirm);
                        return self.go_module(NavModule::Store, 1.0);
                    }
                    Action::L2 | Action::R2 | Action::Left | Action::Right | Action::Down | Action::X => {
                        self.ui_sound(Sfx::Edge);
                    }
                    _ => {}
                }
            }
            return;
        }
        let mode = self.home_view_mode();
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 => {
                    self.switch_home_subview(-1);
                    return;
                }
                Action::R2 => {
                    self.switch_home_subview(1);
                    return;
                }
                Action::X if self.home_can_filter() => return self.open_drawer(Drawer::HomeFilter),
                _ => {}
            }
            if self.redesign.home_view == HomeView::Screenshots {
                if self.screenshots_grid_input(a) {
                    return;
                }
                continue;
            }
            if self.redesign.home_view == HomeView::Services {
                let items_len = self.home_service_items().len();
                let cols = self.display_cols();
                if items_len > 0 {
                    self.redesign.home_grid_sel = self.redesign.home_grid_sel.min(items_len - 1);
                } else {
                    self.redesign.home_grid_sel = 0;
                }
                let cur = self.redesign.home_grid_sel;
                match a {
                    Action::Up if items_len == 0 || cur < cols => return self.enter_sub_or_top_nav(),
                    Action::Up | Action::Down | Action::Left | Action::Right if items_len > 0 => {
                        let next = super::grid_step_by(cur, items_len, a, cols, cols * 2);
                        if next != cur {
                            self.redesign.home_grid_sel = next;
                            let pan = ((next % cols) as f32 / (cols.saturating_sub(1).max(1)) as f32 * 2.0 - 1.0) * 0.7;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, pan);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::A if items_len > 0 => {
                        let act = match self.home_service_items().get(cur).copied() {
                            Some(HomeServiceItem::Installed(svc)) => Some((Some(svc.package.id().to_owned()), None, false)),
                            Some(HomeServiceItem::Downloading(job, _)) => Some((None, Some((job.repo.clone(), job.id.clone())), false)),
                            Some(HomeServiceItem::Unpacking(..)) => Some((None, None, true)),
                            None => None,
                        };
                        match act {
                            Some((Some(id), _, _)) => {
                                self.open_details(id, Kind::Service);
                                return;
                            }
                            Some((_, Some((repo, id)), _)) => {
                                self.open_downloading_job(repo, id);
                                return;
                            }
                            Some((_, _, true)) => {
                                self.open_settings_category(Category::Store);
                                return;
                            }
                            _ => {}
                        }
                    }
                    Action::Start if items_len > 0 => {
                        let target = match self.home_service_items().get(cur).copied() {
                            Some(HomeServiceItem::Installed(svc)) => {
                                let running = matches!(svc.state, gizlet_packages::services::State::Running);
                                Some((svc.package.id().to_owned(), running))
                            }
                            Some(HomeServiceItem::Unpacking(item, _)) => {
                                let name = item.name_for(self.lang_code()).to_owned();
                                self.toast(T::HomeUnpackingWaitToast.fmt(self.lang(), &[&name]));
                                return;
                            }
                            _ => None,
                        };
                        if let Some((id, running)) = target {
                            if !self.services.busy() {
                                let next = !running;
                                self.services.switching = Some((ItemId::ServiceRunning(id.clone()), next));
                                self.services.send(super::ServiceOp::Run(id, next), self.time);
                                self.revision += 1;
                                self.ui_sound(Sfx::Confirm);
                            } else {
                                self.ui_sound(Sfx::Edge);
                            }
                            return;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if self.redesign.home_view == HomeView::Updates {
                let cards_len = self.store.app_update_cards.len();
                let cols = self.display_cols();
                let total = if cards_len > 0 { cards_len + 1 } else { 0 };
                let cur = self.redesign.home_grid_sel.min(total.saturating_sub(1));
                match a {
                    Action::Up if total == 0 || cur < cols => return self.enter_sub_or_top_nav(),
                    Action::Up | Action::Down | Action::Left | Action::Right if total > 0 => {
                        let next = super::grid_step_by(cur, total, a, cols, cols * 2);
                        if next != cur {
                            self.redesign.home_grid_sel = next;
                            self.revision += 1;
                            self.ui_sound(Sfx::Move);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::A if total == 0 && !self.store.checking => {
                        self.store.check_updates();
                        self.revision += 1;
                        return;
                    }
                    Action::A if total > 0 && cur == 0 => {
                        match self.store.upgrade_all(self.lang_code()) {
                            Ok(1) => self.toast(self.t(T::StoreUpdateQueued)),
                            Ok(n) if n > 1 => self.toast(T::StoreUpdatesQueued.fmt(self.lang(), &[&n.to_string()])),
                            Ok(_) => {}
                            Err(e) => self.toast(super::store_error(self.lang(), &e)),
                        }
                        return;
                    }
                    Action::A if total > 1 && cur > 0 => {
                        if let Some(card) = self.store.app_update_cards.get(cur - 1).cloned() {
                            return self.open_store_card(card);
                        }
                    }
                    Action::Start if total > 1 && cur > 0 => {
                        if let Some(card) = self.store.app_update_cards.get(cur - 1).cloned() {
                            self.launch_store_summary(&card);
                            return;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if self.home_on_platform_picker() {
                let count = self.home_installed_platform_indices().len();
                match a {
                    Action::Up => return self.enter_top_nav_focus(),
                    Action::Left | Action::Right if count > 0 => {
                        let by = if a == Action::Left { -1 } else { 1 };
                        self.redesign.home_plat_sel =
                            self.step_shelf(SHELF_HOME_PLAT, self.redesign.home_plat_sel, count, by);
                    }
                    Action::A | Action::Start if count > 0 => {
                        let plats = self.home_installed_platform_indices();
                        let sel = self.redesign.home_plat_sel.min(plats.len().saturating_sub(1));
                        self.redesign.home_platform = plats.get(sel).and_then(|&pi| PLATFORMS.get(pi)).map(|p| p.key);
                        self.redesign.home_grid_sel = 0;
                        self.revision += 1;
                        self.ui_sound(Sfx::Confirm);
                    }
                    _ => {}
                }
            } else if mode == ViewMode::Coverflow {
                if self.redesign.home_view == HomeView::Shelf && self.home_row == super::HomeRow::Banner {
                    if self.inbox_banner().is_none() && !self.needs_update_banner() {
                        self.home_row = super::HomeRow::Tiles;
                    } else {
                        match a {
                            Action::Up => {
                                self.home_row = super::HomeRow::Tiles;
                                return self.enter_sub_or_top_nav();
                            }
                            Action::Down => {
                                self.home_row = super::HomeRow::Tiles;
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                                continue;
                            }
                            Action::B => {
                                if self.inbox_banner().is_some() {
                                    self.dismiss_inbox_summary();
                                } else {
                                    self.needs_update.dismissed = true;
                                }
                                self.home_row = super::HomeRow::Tiles;
                                self.revision += 1;
                                self.ui_sound(Sfx::Back);
                                continue;
                            }
                            Action::A => {
                                if self.inbox_banner().is_some() {
                                    self.home_row = super::HomeRow::Tiles;
                                    self.open_settings_category(Category::Store);
                                } else {
                                    self.update_needing();
                                }
                                return;
                            }
                            _ => continue,
                        }
                    }
                }
                let is_recent_shelf = self.redesign.home_view == HomeView::Shelf;
                let n = if is_recent_shelf { self.home_shelf_len() } else { self.home_scope_items().len() };
                match a {
                    Action::Up if is_recent_shelf && (self.inbox_banner().is_some() || self.needs_update_banner()) => {
                        self.home_row = super::HomeRow::Banner;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                    Action::Up => return self.enter_sub_or_top_nav(),
                    Action::Left | Action::Right if n > 0 => {
                        let by = if a == Action::Left { -1 } else { 1 };
                        self.pending_install_focus = None;
                        self.home_tile = self.step_shelf(SHELF_HOME, self.home_tile, n, by);
                    }
                    Action::A | Action::Start if is_recent_shelf && self.home_shelf_on_all() => {
                        self.redesign.home_view = HomeView::All;
                        self.redesign.home_platform = None;
                        self.redesign.home_grid_sel = 0;
                        self.home_tile = 0;
                        self.revision += 1;
                        self.ui_sound(Sfx::Confirm);
                    }
                    Action::A | Action::Start if is_recent_shelf && self.home_shelf_on_platforms() => {
                        self.redesign.home_view = HomeView::Platforms;
                        self.redesign.home_platform = None;
                        self.redesign.home_plat_sel = 0;
                        self.revision += 1;
                        self.ui_sound(Sfx::Confirm);
                    }
                    Action::A | Action::Start if n > 0 => {
                        let action = self.shelf_item_action(self.home_tile);
                        if self.run_home_item_action(action, a == Action::A) {
                            return;
                        }
                    }
                    _ => {}
                }
            } else {
                let is_recent_shelf = self.redesign.home_view == HomeView::Shelf;
                let has_banner = is_recent_shelf && !self.kids && (self.inbox_banner().is_some() || self.needs_update_banner());
                if is_recent_shelf && self.home_row == super::HomeRow::Banner {
                    if !has_banner {
                        self.home_row = super::HomeRow::Tiles;
                    } else {
                        match a {
                            Action::Up => {
                                self.home_row = super::HomeRow::Tiles;
                                return self.enter_sub_or_top_nav();
                            }
                            Action::Down => {
                                self.home_row = super::HomeRow::Tiles;
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                                continue;
                            }
                            Action::B => {
                                if self.inbox_banner().is_some() {
                                    self.dismiss_inbox_summary();
                                } else {
                                    self.needs_update.dismissed = true;
                                }
                                self.home_row = super::HomeRow::Tiles;
                                self.revision += 1;
                                self.ui_sound(Sfx::Back);
                                continue;
                            }
                            Action::A => {
                                if self.inbox_banner().is_some() {
                                    self.home_row = super::HomeRow::Tiles;
                                    self.open_settings_category(Category::Store);
                                } else {
                                    self.update_needing();
                                }
                                return;
                            }
                            _ => continue,
                        }
                    }
                }
                let items_len = self.home_scope_items().len();
                if items_len > 0 {
                    self.redesign.home_grid_sel = self.redesign.home_grid_sel.min(items_len - 1);
                } else {
                    self.redesign.home_grid_sel = 0;
                }
                let cols = self.display_cols();
                match a {
                    Action::Up if has_banner && (items_len == 0 || self.redesign.home_grid_sel < cols) => {
                        self.home_row = super::HomeRow::Banner;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                    Action::Up if items_len == 0 || self.redesign.home_grid_sel < cols => {
                        return self.enter_sub_or_top_nav();
                    }
                    Action::Up | Action::Down | Action::Left | Action::Right if items_len > 0 => {
                        let cur = self.redesign.home_grid_sel.min(items_len - 1);
                        let next = super::grid_step_by(cur, items_len, a, cols, cols * 2);
                        if next != cur {
                            self.pending_install_focus = None;
                            self.redesign.home_grid_sel = next;
                            let pan = ((next % cols) as f32 / (cols.saturating_sub(1).max(1)) as f32 * 2.0 - 1.0) * 0.7;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, pan);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::A | Action::Start if items_len > 0 => {
                        let sel = self.redesign.home_grid_sel.min(items_len - 1);
                        let action = self
                            .home_scope_items()
                            .get(sel)
                            .map(|item| HomeItemAction::from_item(*item, self.lang_code()));
                        if self.run_home_item_action(action, a == Action::A) {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn redesigned_store_input(&mut self, actions: &[Action]) {
        self.store.set_clock(self.boot_time());
        self.sync_store_view_mode();
        if self.in_store_all_list() {
            self.store_all_list_input(actions);
            return;
        }
        let mode = self.store_view_mode();
        let is_all_sec = self.store.section.is_list();
        let is_primary_sec = self.store.section.is_primary();
        let cols = self.display_cols();
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 if is_all_sec => {
                    self.step_store_all_sort(-1);
                    self.store.want_shown();
                    continue;
                }
                Action::R2 if is_all_sec => {
                    self.step_store_all_sort(1);
                    self.store.want_shown();
                    continue;
                }
                Action::L2 if is_primary_sec => {
                    self.store.step_primary_section(-1);
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Tab, -0.4);
                    continue;
                }
                Action::R2 if is_primary_sec => {
                    self.store.step_primary_section(1);
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Tab, 0.4);
                    continue;
                }
                Action::X if self.store.can_filter() => return self.open_drawer(Drawer::StoreFilter),
                Action::Y => {
                    if self.store.trigger_manual_refresh() {
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                    return;
                }
                Action::B if self.opened_for.is_some() => {
                    self.pages.pop();
                    self.revision += 1;
                    return;
                }
                _ => {}
            }

            if mode == ViewMode::Coverflow {
                let items = self.store.browse_display_items();
                let n = items.len();
                match a {
                    Action::Up => return self.enter_sub_or_top_nav(),
                    Action::Left | Action::Right if n > 0 => {
                        let by = if a == Action::Left { -1 } else { 1 };
                        self.store.store_sel = self.step_shelf(SHELF_STORE, self.store.store_sel, n, by);
                        self.store.maybe_load_more_browse(1);
                        self.store.want_shown();
                    }
                    Action::A if n > 0 => {
                        let sel = self.store.store_sel.min(n - 1);
                        let card = items[sel].clone();
                        return self.open_store_card(card);
                    }
                    Action::Start if n > 0 => {
                        let sel = self.store.store_sel.min(n - 1);
                        let card = items[sel].clone();
                        self.launch_store_summary(&card);
                        return;
                    }
                    Action::A | Action::Start if n == 0 && self.store_shows_offline_cover() => {
                        self.activate_store_offline_action();
                        return;
                    }
                    Action::A => {
                        match self.store.browse_status() {
                            crate::storefront::CatalogStatus::Failed(_) => self.activate_store_offline_action(),
                            _ => {}
                        }
                        return;
                    }
                    _ => {}
                }
                continue;
            }

            let total = self.store.browse_cell_count();
            let has_hero = self.store_shows_hero();
            let is_updates = self.store.section == StoreSection::Updates;
            let banner_offset = usize::from(has_hero);
            let on_top_row = banner_offset > 0 && self.store.store_sel == 0;
            match a {
                Action::Up if total == 0 || on_top_row || (banner_offset == 0 && self.store.store_sel < cols) => {
                    return self.enter_sub_or_top_nav();
                }
                Action::Left | Action::Right if has_hero && self.store.store_sel == 0 => {
                    let d = if a == Action::Left { -1 } else { 1 };
                    if self.store.step_carousel(d, self.time) {
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, d as f32 * 0.45);
                    } else {
                        self.ui_sound_at(Sfx::Edge, d as f32 * 0.6);
                    }
                }
                Action::Up | Action::Down | Action::Left | Action::Right if total > 0 => {
                    let cur = self.store.store_sel.min(total - 1);
                    let next = if on_top_row {
                        if a == Action::Down && total > 1 { 1 } else { 0 }
                    } else {
                        let g_idx = cur - banner_offset;
                        let g_len = total - banner_offset;
                        match a {
                            Action::Up if g_idx < cols && banner_offset > 0 => 0,
                            _ => banner_offset + super::grid_step_by(g_idx, g_len, a, cols, cols * 2),
                        }
                    };
                    if next != cur {
                        self.store.store_sel = next;
                        self.store.maybe_load_more_browse(cols);
                        self.store.want_shown();
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        if a == Action::Down && !is_updates {
                            self.store.maybe_load_more_browse(cols);
                        }
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::A if is_updates && total == 0 && !self.store.checking => {
                    self.store.check_updates();
                    self.revision += 1;
                    return;
                }
                Action::Down if total == 0 && !is_updates => {
                    self.store.maybe_load_more_browse(cols);
                }
                Action::Start => {
                    if let Some(card) = self.store.browse_focused_summary().cloned() {
                        self.launch_store_summary(&card);
                    } else if self.store_shows_offline_cover() {
                        self.activate_store_offline_action();
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }
                Action::A if self.store.browse_update_all_focused() => {
                    match self.store.upgrade_all(self.lang_code()) {
                        Ok(1) => self.toast(self.t(T::StoreUpdateQueued)),
                        Ok(n) if n > 1 => self.toast(T::StoreUpdatesQueued.fmt(self.lang(), &[&n.to_string()])),
                        Ok(_) => {}
                        Err(e) => self.toast(super::store_error(self.lang(), &e)),
                    }
                    return;
                }
                Action::A => {
                    if let Some(card) = self.store.browse_focused_summary().cloned() {
                        return self.open_store_card(card);
                    }
                    if matches!(self.store.browse_status(), crate::storefront::CatalogStatus::Failed(_)) {
                        self.activate_store_offline_action();
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    pub(super) fn redesigned_services_input(&mut self, actions: &[Action]) {
        let installed = self.installed_services().len();
        let total = installed + SystemServiceKind::ALL.len();
        let cols = 5usize;
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::B => {
                    self.pages.pop();
                    self.revision += 1;
                    self.ui_sound(Sfx::Back);
                    return;
                }
                Action::Up | Action::Down | Action::Left | Action::Right if total > 0 => {
                    let cur = self.redesign.services_sel.min(total - 1);
                    let next = if cur < installed {
                        let r = cur / cols;
                        let c = cur % cols;
                        let rows_inst = installed.div_ceil(cols);
                        match a {
                            Action::Left if c > 0 => cur - 1,
                            Action::Right if c + 1 < cols && cur + 1 < installed => cur + 1,
                            Action::Up if r > 0 => cur - cols,
                            Action::Down if r + 1 < rows_inst => (cur + cols).min(installed - 1),
                            Action::Down => installed + c.min(SystemServiceKind::ALL.len() - 1),
                            _ => cur,
                        }
                    } else {
                        let sc = cur - installed;
                        match a {
                            Action::Left if sc > 0 => cur - 1,
                            Action::Right if sc + 1 < SystemServiceKind::ALL.len() => cur + 1,
                            Action::Up if installed > 0 => {
                                let last_row_start = ((installed - 1) / cols) * cols;
                                (last_row_start + sc).min(installed - 1)
                            }
                            _ => cur,
                        }
                    };
                    if next != cur {
                        self.redesign.services_sel = next;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::A | Action::Y if total > 0 => {
                    let sel = self.redesign.services_sel.min(total - 1);
                    if sel < installed {
                        if let Some(svc) = self.installed_services().get(sel) {
                            let id = svc.package.id().to_owned();
                            self.open_details(id, Kind::Service);
                            return;
                        }
                    } else if let Some(&sys) = SystemServiceKind::ALL.get(sel - installed) {
                        self.open_settings_cat_focus(sys.category(), true);
                        self.ui_sound(Sfx::Confirm);
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn power_page_input(&mut self, actions: &[Action]) {
        let n = POWER_TILES.len();
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::B => {
                    self.pages.pop();
                    self.revision += 1;
                    self.ui_sound(Sfx::Back);
                    return;
                }
                Action::Left | Action::Right => {
                    let d = if a == Action::Left { -1 } else { 1 };
                    let next = (self.redesign.power_sel as i32 + d).clamp(0, (n - 1) as i32) as usize;
                    if next != self.redesign.power_sel {
                        self.redesign.power_sel = next;
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, (next as f32 - 1.0) * 0.5);
                    } else {
                        self.ui_sound_at(Sfx::Edge, d as f32 * 0.6);
                    }
                }
                Action::A => {
                    let action = POWER_TILES[self.redesign.power_sel.min(n - 1)].0;
                    self.trigger_power_action(action);
                    return;
                }
                _ => {}
            }
        }
    }

    pub fn trigger_power_action(&mut self, action: PowerAction) {
        if !self.power_action_supported(action) {
            self.toast(self.t(T::QuickPowerUnavailable));
            self.ui_sound(Sfx::Edge);
            return;
        }
        if matches!(action, PowerAction::Reboot | PowerAction::PowerOff) {
            if self.store.busy() {
                self.toast(self.t(T::StoreWait));
                return;
            }
            if self.freq_saving() {
                self.toast(self.t(T::FreqWait));
                return;
            }
            if self.inbox.state.as_ref().is_some_and(|s| s.applying) {
                self.toast(self.t(T::InboxPowerWait));
                return;
            }
        }
        let downloading = self.updates.as_ref().is_some_and(super::Updates::downloading);
        if self.installing_update() && !downloading {
            self.toast(self.t(T::OtaWait));
            return;
        }
        if downloading && action == PowerAction::Sleep {
            self.toast(self.t(T::OtaWait));
            return;
        }
        let label = match action {
            PowerAction::Sleep => T::Sleep,
            PowerAction::Reboot => T::Reboot,
            PowerAction::PowerOff => T::PowerOff,
        };
        if downloading {
            let title = self.t(T::OtaPowerCancels).into();
            self.dialog = Some(Dialog {
                title,
                details: Vec::new(),
                warning: self.perf_reboot_warning(),
                buttons: vec![
                    (self.t(label).into(), DialogAction::Power(action)),
                    (self.t(T::Cancel).into(), DialogAction::Close),
                ],
                focus: 1,
                opened: self.time,
            });
        } else if matches!(action, PowerAction::Reboot | PowerAction::PowerOff) {
            let title = self
                .t(if action == PowerAction::Reboot { T::ConfirmReboot } else { T::ConfirmPowerOff })
                .into();
            self.dialog = Some(Dialog {
                title,
                details: Vec::new(),
                warning: self.perf_reboot_warning(),
                buttons: vec![
                    (self.t(label).into(), DialogAction::Power(action)),
                    (self.t(T::Cancel).into(), DialogAction::Close),
                ],
                focus: 1,
                opened: self.time,
            });
        } else {
            self.system.send(Request::Power(action));
            self.toast(self.t(label));
        }
        self.revision += 1;
    }

    // ------------------------------------------------------------ Settings: Downloads & Runtimes

    pub(super) fn system_service_active(&self, kind: SystemServiceKind) -> bool {
        match kind {
            SystemServiceKind::Ssh => self
                .snapshot
                .as_ref()
                .and_then(|s| s.ssh.as_ref().ok())
                .is_some_and(|s| s.running),
            SystemServiceKind::Remote => self.remote.running(),
            SystemServiceKind::Lan => self.lan.is_connected(),
            SystemServiceKind::Cast => self.cast.is_casting(),
        }
    }

    pub(super) fn services_settings_items(&self) -> Vec<Item> {
        let l = self.lang();
        let lc = self.lang_code();
        let t = |k: T| k.get(l).to_string();
        let mut items = vec![Item::section(t(T::ServicesInstalled))];
        let installed = self.installed_services();
        if self.services.list.is_none() && installed.is_empty() {
            items.push(Item::new(ItemId::None, t(T::ServicesReading), ItemValue::Busy));
        } else if installed.is_empty() {
            items.push(Item::notice(t(T::Services), t(T::NavServicesBlurb)));
        } else {
            for svc in installed {
                let name = svc.package.manifest.name_for(lc);
                let state = if matches!(svc.state, gizlet_packages::services::State::Running) {
                    t(T::QuickOn)
                } else {
                    t(T::QuickOff)
                };
                items.push(Item::new(
                    ItemId::OpenService(svc.package.id().to_owned()),
                    format!("{name} · {state}"),
                    ItemValue::Button,
                ));
            }
        }
        items.push(Item::section(t(T::ServicesSystem)));
        for kind in SystemServiceKind::ALL {
            let status = if self.system_service_active(kind) { t(T::QuickOn) } else { t(T::QuickOff) };
            items.push(Item::new(
                ItemId::OpenSystemService(kind),
                format!("{} · {status}", kind.title().get(l)),
                ItemValue::Button,
            ));
        }
        items
    }

    pub(super) fn downloads_settings_items(&self) -> Vec<Item> {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let mut items = vec![Item::section(t(T::DownloadsActive))];
        let mut has_job = false;
        for (job, status) in self.store.jobs() {
            has_job = true;
            let status_txt = status.label(l);
            if job.can_cancel {
                items.push(Item::new(
                    ItemId::StoreCancel(job.id.clone()),
                    format!("{} · {status_txt}", job.name),
                    ItemValue::Button,
                ));
            } else {
                items.push(Item::new(
                    ItemId::None,
                    format!("{} · {status_txt}", job.name),
                    ItemValue::Busy,
                ));
            }
        }
        if !has_job {
            items.push(Item::notice(t(T::DownloadsIdle), t(T::DownloadsIdleBody)));
        }
        items.push(Item::section(t(T::DownloadsPending)));
        let update_label = |label: T, count: usize| {
            let status = if count > 0 {
                T::StoreUpdateCount.fmt(l, &[&count.to_string()])
            } else if self.store.checking {
                t(T::OtaChecking)
            } else if self.store.update_error.is_some() {
                t(T::OtaCheckFailed)
            } else if self.store.checked {
                t(T::StoreUpToDate)
            } else {
                return t(label);
            };
            format!("{} · {status}", t(label))
        };
        let store_lbl = update_label(T::DownloadsStoreRow, self.store.app_updates_count());
        let rt_lbl = update_label(T::DownloadsRuntimesRow, self.store.runtime_updates_count());
        items.push(Item::new(ItemId::OpenStoreUpdates, store_lbl, ItemValue::Button));
        items.push(Item::new(ItemId::OpenRuntimes, rt_lbl, ItemValue::Button));
        items
    }

    pub(super) fn runtimes_settings_items(&self) -> Vec<Item> {
        if self.redesign.runtime_detail_id.is_some() {
            return self.runtime_detail_items();
        }
        let l = self.lang();
        let lc = self.lang_code();
        let t = |k: T| k.get(l).to_string();
        let mut items = Vec::new();
        let ups = self.store.runtime_updates_count();
        if ups > 0 {
            items.push(Item::new(
                ItemId::RuntimeUpdateAll,
                T::RuntimesUpdateAll.fmt(l, &[&ups.to_string()]),
                ItemValue::Button,
            ));
        }
        let unused: Vec<&apps::RuntimeUsage> = self
            .runtimes
            .iter()
            .filter(|rt| rt.dependents.is_empty() && !rt.mounted)
            .collect();
        if !unused.is_empty() {
            let bytes: u64 = unused.iter().map(|r| r.size).sum();
            items.push(Item::new(
                ItemId::RuntimeCleanUnused,
                T::RuntimesCleanUnused.fmt(l, &[&unused.len().to_string(), &human_size(bytes)]),
                ItemValue::Button,
            ));
        }
        let ch_label = match self.store.runtime_catalog_channel {
            Channel::Dev => t(T::ChannelDev),
            Channel::Stable => t(T::ChannelStable),
        };
        items.push(Item::new(ItemId::RuntimeCatalogChannel, t(T::RuntimesCatalogChannel), ItemValue::Choice(ch_label)));

        let inst_bytes: u64 = self.runtimes.iter().map(|r| r.size).sum();
        items.push(Item::section(T::RuntimesInstalled.fmt(
            l,
            &[&self.runtimes.len().to_string(), &human_size(inst_bytes)],
        )));
        for rt in &self.runtimes {
            let m = &rt.package.manifest;
            let name = m.name_for(lc);
            let upd = self.store.update_for(rt.package.id()).and_then(|u| u.version.as_deref());
            let job = self.store.job_for_id(rt.package.id());
            let tail = if let Some((_, st)) = job {
                st.label(l)
            } else if let Some(nv) = upd {
                format!("{} → {nv}", m.version)
            } else if rt.mounted {
                format!("{} · {}", t(T::RuntimesMounted), human_size(rt.size))
            } else if rt.dependents.is_empty() {
                format!("{} · {}", t(T::RuntimesUnused), human_size(rt.size))
            } else {
                format!("{} · {}", T::RuntimesUsedBy.fmt(l, &[&rt.dependents.len().to_string()]), human_size(rt.size))
            };
            items.push(Item::new(
                ItemId::RuntimeOpen(rt.package.id().to_owned()),
                format!("{name} · {tail}"),
                ItemValue::Button,
            ));
        }
        if self.runtimes.is_empty() {
            items.push(Item::info(t(T::StorageRuntimes), t(T::StorageRuntimesNone)));
        }

        match &self.store.runtime_catalog {
            Load::Loading => {
                items.push(Item::section(T::RuntimesAvailable.fmt(l, &["…"])));
                items.push(Item::new(ItemId::None, t(T::RuntimesLoading), ItemValue::Busy));
            }
            Load::Failed(_) => {
                items.push(Item::section(T::RuntimesAvailable.fmt(l, &["0"])));
                items.push(Item::notice(t(T::RuntimesTitle), t(T::RuntimesFailed)));
            }
            Load::Ready(catalog) => {
                let installed_ids: std::collections::HashSet<&str> =
                    self.runtimes.iter().map(|r| r.package.id()).collect();
                let avail: Vec<_> = catalog.iter().filter(|e| !installed_ids.contains(e.id.as_str())).collect();
                items.push(Item::section(T::RuntimesAvailable.fmt(l, &[&avail.len().to_string()])));
                if avail.is_empty() {
                    items.push(Item::info(t(T::RuntimesTitle), t(T::RuntimesEmpty)));
                } else {
                    for e in avail {
                        let sz = e.package.total_size().map(human_size).unwrap_or_default();
                        let tail = if let Some((_, st)) = self.store.job_for_id(&e.id) {
                            st.label(l)
                        } else if sz.is_empty() {
                            format!("v{}", e.version)
                        } else {
                            format!("v{} · {sz}", e.version)
                        };
                        items.push(Item::new(
                            ItemId::RuntimeOpen(e.id.clone()),
                            format!("{} · {tail}", e.name_for(lc)),
                            ItemValue::Button,
                        ));
                    }
                }
            }
        }
        items
    }

    pub fn runtime_detail_items(&self) -> Vec<Item> {
        let l = self.lang();
        let lc = self.lang_code();
        let t = |k: T| k.get(l).to_string();
        let Some(id) = self.redesign.runtime_detail_id.as_deref() else {
            return Vec::new();
        };
        let mut items = vec![Item::new(ItemId::RuntimeBack, t(T::RuntimesBack), ItemValue::Button)];
        let installed = self.runtimes.iter().find(|r| r.package.id() == id);
        let catalog = self
            .store
            .runtime_catalog
            .ready()
            .and_then(|list| list.iter().find(|e| e.id == id));
        let job = self.store.job_for_id(id);

        if let Some((j, st)) = job {
            if j.can_cancel {
                items.push(Item::new(
                    ItemId::StoreCancel(j.id.clone()),
                    format!("{} · {}", st.label(l), t(T::DownloadsCancelHint)),
                    ItemValue::Button,
                ));
            } else {
                items.push(Item::new(ItemId::None, st.label(l), ItemValue::Busy));
            }
        } else if let Some(rt) = installed {
            let m = &rt.package.manifest;
            let name = m.name_for(lc).to_string();
            let repo = rt.repo.clone().or_else(|| catalog.map(|c| c.repo.clone()));
            let upd = self.store.update_for(id);
            if rt.mounted {
                items.push(Item::notice(t(T::RuntimesMounted), t(T::RuntimesMountedHint)));
            } else {
                if let Some(u) = upd {
                    let nv = u.version.as_deref().unwrap_or("new");
                    items.push(Item::new(
                        ItemId::RuntimeUpgrade(id.to_owned()),
                        T::RuntimesUpdateTo.fmt(l, &[nv]),
                        ItemValue::Button,
                    ));
                }
                if rt.dependents.is_empty() {
                    items.push(Item::new(
                        ItemId::RuntimeRemove {
                            repo: repo.clone().unwrap_or_default(),
                            id: id.to_owned(),
                            name: name.clone(),
                        },
                        T::RuntimesUninstallFree.fmt(l, &[&human_size(rt.size)]),
                        ItemValue::Button,
                    ));
                } else {
                    items.push(Item::notice(t(T::RuntimesUsedBy).replace("{}", &rt.dependents.len().to_string()), t(T::RuntimesInUseHint)));
                }
            }
            if let Some(repo) = repo {
                let cur_ch = self.store.channel_of(id).unwrap_or(Channel::Stable);
                let next_ch = crate::storefront::other_channel(cur_ch);
                let cur_lbl = match cur_ch {
                    Channel::Dev => t(T::ChannelDev),
                    Channel::Stable => t(T::ChannelStable),
                };
                items.push(Item::new(
                    ItemId::RuntimeChannel { repo, id: id.to_owned(), name, channel: next_ch },
                    t(T::RuntimesChannel),
                    ItemValue::Choice(cur_lbl),
                ));
            }
        } else if let Some(entry) = catalog {
            let sz = entry.package.total_size().map(human_size).unwrap_or_else(|| "—".into());
            items.push(Item::new(
                ItemId::RuntimeInstall {
                    repo: entry.repo.clone(),
                    id: entry.id.clone(),
                    name: entry.name_for(lc).to_string(),
                },
                T::RuntimesDownload.fmt(l, &[&sz]),
                ItemValue::Button,
            ));
        }

        items.push(Item::section(t(T::RuntimesAbout)));
        let name = installed
            .map(|r| r.package.manifest.name_for(lc).to_string())
            .or_else(|| catalog.map(|c| c.name_for(lc).to_string()))
            .unwrap_or_else(|| id.to_owned());
        let desc = installed
            .and_then(|r| r.package.manifest.description_for(lc).map(str::to_string))
            .or_else(|| catalog.and_then(|c| c.description_for(lc).map(str::to_string)))
            .unwrap_or_default();
        if !desc.is_empty() {
            items.push(Item::notice(name, desc));
        }
        if let Some(rt) = installed {
            let ver = match self.store.update_for(id).and_then(|u| u.version.as_deref()) {
                Some(nv) => format!("{} → {nv}", rt.package.manifest.version),
                None => rt.package.manifest.version.clone(),
            };
            items.push(Item::info(t(T::RuntimesVersion), ver));
            items.push(Item::info(t(T::RuntimesSizeDisk), human_size(rt.size)));
            let src = rt
                .repo
                .as_deref()
                .map(gizlet_packages::store::source_name)
                .map(str::to_string)
                .unwrap_or_else(|| t(T::RuntimesLocal));
            items.push(Item::info(t(T::RuntimesSource), src));
            let deps = if rt.dependents.is_empty() {
                t(T::RuntimesNone)
            } else {
                rt.dependents.join(", ")
            };
            items.push(Item::new(ItemId::None, t(T::RuntimesDependents), ItemValue::WideInfo(deps)));
            if !rt.package.manifest.mount_names.is_empty() {
                items.push(Item::new(
                    ItemId::None,
                    t(T::RuntimesMounts),
                    ItemValue::WideInfo(rt.package.manifest.mount_names.join(", ")),
                ));
            }
        } else if let Some(entry) = catalog {
            items.push(Item::info(t(T::RuntimesVersion), entry.version.clone()));
            let sz = entry.package.total_size().map(human_size).unwrap_or_else(|| "—".into());
            items.push(Item::info(t(T::RuntimesSizeDownload), sz));
            items.push(Item::info(t(T::RuntimesSource), gizlet_packages::store::source_name(&entry.repo)));
            items.push(Item::info(t(T::RuntimesDependents), t(T::RuntimesNone)));
        }
        items
    }

    pub(super) fn activate_runtime_or_download(&mut self, id: &ItemId) -> bool {
        let l = self.lang();
        match id {
            ItemId::Mute => {
                self.toggle_mute();
                true
            }
            ItemId::BgmOn => {
                self.toggle_bgm();
                true
            }
            ItemId::OpenRuntimes => {
                self.open_settings_cat_focus(Category::Runtimes, true);
                true
            }
            ItemId::OpenService(id) => {
                self.open_service(id.clone());
                true
            }
            ItemId::OpenSystemService(kind) => {
                self.open_settings_cat_focus(kind.category(), true);
                true
            }
            ItemId::OpenStoreUpdates => {
                self.go_module(NavModule::Store, -1.0);
                self.store.select_section(StoreSection::Updates, false);
                self.revision += 1;
                true
            }
            ItemId::RuntimeOpen(rt_id) => {
                self.redesign.runtime_detail_id = Some(rt_id.clone());
                self.focus.item = 0;
                self.revision += 1;
                true
            }
            ItemId::RuntimeBack => {
                self.redesign.runtime_detail_id = None;
                self.focus.item = 0;
                self.revision += 1;
                true
            }
            ItemId::RuntimeCatalogChannel => {
                let next = crate::storefront::other_channel(self.store.runtime_catalog_channel);
                self.store.ensure_runtime_catalog(next, true);
                self.revision += 1;
                true
            }
            ItemId::RuntimeUpdateAll => {
                match self.store.upgrade_all_runtimes(self.lang_code()) {
                    Ok(1) => self.toast(self.t(T::StoreUpdateQueued)),
                    Ok(n) if n > 1 => self.toast(T::StoreUpdatesQueued.fmt(l, &[&n.to_string()])),
                    Ok(_) => {}
                    Err(e) => self.toast(super::store_error(l, &e)),
                }
                true
            }
            ItemId::RuntimeCleanUnused => {
                let unused: Vec<&apps::RuntimeUsage> = self
                    .runtimes
                    .iter()
                    .filter(|rt| rt.dependents.is_empty() && !rt.mounted)
                    .collect();
                if unused.is_empty() {
                    self.toast(self.t(T::RuntimesCleanNone));
                } else {
                    let bytes: u64 = unused.iter().map(|r| r.size).sum();
                    self.dialog = Some(Dialog {
                        title: T::RuntimesCleanConfirm.fmt(l, &[&unused.len().to_string(), &human_size(bytes)]),
                        details: Vec::new(),
                        warning: None,
                        buttons: vec![
                            (self.t(T::Delete).into(), DialogAction::RuntimeCleanUnused),
                            (self.t(T::Cancel).into(), DialogAction::Close),
                        ],
                        focus: 1,
                        opened: self.time,
                    });
                }
                true
            }
            ItemId::RuntimeInstall { repo, id, name } => {
                let ch = self.store.runtime_catalog_channel;
                let res = self.store.install(repo, id, name, Kind::Runtime, ch);
                self.store_job_result(res);
                true
            }
            ItemId::RuntimeUpgrade(rt_id) => {
                if let Some(u) = self.store.update_for(rt_id).cloned() {
                    let name = u.name_for(self.lang_code()).to_string();
                    let res = self.store.upgrade(&u, &name);
                    self.store_job_result(res);
                }
                true
            }
            ItemId::RuntimeRemove { repo, id, name } => {
                self.dialog = Some(Dialog {
                    title: T::RuntimesUninstallConfirm.fmt(l, &[name]),
                    details: Vec::new(),
                    warning: None,
                    buttons: vec![
                        (
                            self.t(T::Delete).into(),
                            DialogAction::StoreRemove { repo: repo.clone(), id: id.clone(), name: name.clone() },
                        ),
                        (self.t(T::Cancel).into(), DialogAction::Close),
                    ],
                    focus: 1,
                    opened: self.time,
                });
                true
            }
            ItemId::RuntimeChannel { repo, id, name, channel } => {
                let res = self.store.set_channel(repo, id, name, *channel);
                self.store_job_result(res);
                true
            }
            _ => false,
        }
    }

    pub(super) fn start_runtime_gc(&mut self) {
        if self.redesign.runtime_gc_work.is_some() {
            return;
        }
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.redesign.runtime_gc_work = Some(rx);
        std::thread::spawn(move || {
            let lib = Library::new(prefix);
            let _ = tx.send(lib.gc_runtimes());
        });
    }

    pub(super) fn poll_redesign(&mut self) {
        // Keep Store carousel auto-advancing when idle on Featured/Downloads.
        if self.page() == Page::Store
            && self.redesign.drawer == Drawer::None
            && self.launching.is_none()
            && !self.scripted
            && self.store.browse_shows_hero(self.store.browse_items().len())
            && self.time - self.store.carousel_at >= 5.0
        {
            if self.store.step_carousel(1, self.time) {
                self.revision += 1;
            }
        }
        // Auto-fetch updates / runtime catalog once settled on Downloads or Runtimes.
        let dl_on = !self.kids && self.page() == Page::Settings && self.focused_category() == Category::Downloads;
        let dl_settled = !self.kids && self.settings_category_settled(Category::Downloads);
        if dl_settled && !self.redesign.downloads_page_open {
            self.store.check_updates_if_stale();
        }
        self.redesign.downloads_page_open = dl_on && (self.redesign.downloads_page_open || dl_settled);

        if self.wifi.editor.as_ref().is_some_and(|e| {
            self.page() != Page::Settings || self.focused_category() != e.category || !self.focus.in_content
        }) {
            self.wifi.editor = None;
        }
        if !self.time_saving
            && self.time_editor.is_some()
            && (self.page() != Page::Settings || self.focused_category() != Category::Time || !self.focus.in_content)
        {
            self.time_editor = None;
        }
        if !self.pages.contains(&Page::Settings) && !self.freq_saving() && !self.perf_draft.is_empty() {
            self.perf_draft = super::PerfDraft::default();
            self.revision += 1;
        }
        if self.focus.on_reboot
            && (self.page() != Page::Settings || self.focus.in_content || !self.has_unified_reboot_dock())
        {
            self.focus.on_reboot = false;
            self.revision += 1;
        }
        let rt_on = !self.kids && self.page() == Page::Settings && self.focused_category() == Category::Runtimes;
        let rt_settled = !self.kids && self.settings_category_settled(Category::Runtimes);
        let rt_needs_retry = matches!(self.store.runtime_catalog, Load::Loading) && !self.store.runtime_catalog_pending();
        if rt_settled && (!self.redesign.runtimes_page_open || rt_needs_retry) {
            self.store.ensure_runtime_catalog(self.store.runtime_catalog_channel, false);
            self.store.check_updates_if_stale();
        }
        if !rt_on {
            self.redesign.runtime_detail_id = None;
        }
        self.redesign.runtimes_page_open = rt_on && (self.redesign.runtimes_page_open || rt_settled);

        // Poll background explicit GC completion.
        if let Some(rx) = &self.redesign.runtime_gc_work {
            match rx.try_recv() {
                Ok(removed) => {
                    self.redesign.runtime_gc_work = None;
                    let n = removed.len();
                    if n == 0 {
                        self.toast(self.t(T::RuntimesCleanNone));
                    } else {
                        self.toast(T::RuntimesCleanDone.fmt(self.lang(), &[&n.to_string()]));
                        self.force_apps_refresh();
                        self.store.check_updates();
                    }
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => self.redesign.runtime_gc_work = None,
            }
        }
        // Keep quick_sel clamped if background audio ends while Fn is open.
        if self.redesign.drawer == Drawer::Quick {
            let max_r = self.quick_row_count().saturating_sub(1);
            if self.redesign.quick_sel.0 > max_r {
                let c = self.redesign.quick_col.min(self.quick_row_len(max_r) - 1);
                self.redesign.quick_sel = (max_r, c);
            }
        }
        if self.redesign.drawer == Drawer::Nav {
            let (offset, mods) = self.nav_modules();
            self.redesign.nav_sel = self.redesign.nav_sel.min((offset + mods.len()).saturating_sub(1));
        } else if self.redesign.drawer == Drawer::HomeNav {
            let max_home_nav = self.home_nav_items().len().saturating_sub(1);
            self.redesign.home_nav_sel = self.redesign.home_nav_sel.min(max_home_nav);
        }
        if self.in_dense_list() || self.redesign.drawer == Drawer::Search {
            self.sync_search_indices();
        }
    }

    pub fn is_launching(&self) -> bool {
        self.launching.is_some()
    }
}

#[cfg(test)]
mod home_download_visibility_tests {
    use super::*;
    use gizlet_packages::apps::{AssetKind, Kind};
    use gizlet_packages::rom_catalog::RomRuleEntry;
    use gizlet_packages::store::Progress;
    use gizlet_packages::store_jobs::Job;
    use std::collections::BTreeMap;

    fn mk_job(id: &str) -> Job {
        Job {
            repo: format!("github.com/gizlet/{id}"),
            id: id.into(),
            name: id.into(),
            removing: false,
            can_cancel: true,
            cancelling: false,
            progress: Some(Progress::Downloading(25, 100)),
            switching: None,
            kind: Some(Kind::App),
            unpacking: false,
        }
    }

    fn mk_rule(id: &str, download: bool, required: bool) -> RomRuleEntry {
        RomRuleEntry {
            repo: format!("github.com/gizlet/{id}"),
            id: id.into(),
            platform: Some("port".into()),
            name: id.into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: None,
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: None,
            can_direct_launch: false,
            asset: "data".into(),
            kind: AssetKind::Dir,
            mount: "data".into(),
            download,
            required,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: Vec::new(),
        }
    }

    #[test]
    fn home_downloads_hide_only_required_local_asset_rules_not_hosted_or_optional_rules() {
        let prefix = std::env::temp_dir().join(format!("gizlet-home-dl-rules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);

        app.roms.rules.entries = vec![
            mk_rule("dev.example.hosted-dlc", true, true),
            mk_rule("dev.example.optional-local", false, false),
            mk_rule("dev.example.required-local", false, true),
        ];
        app.store.job = Some(mk_job("dev.example.hosted-dlc"));
        app.store.queue = vec![
            mk_job("dev.example.optional-local"),
            mk_job("dev.example.required-local"),
        ];

        let visible: Vec<&str> = app
            .home_downloading_jobs()
            .into_iter()
            .map(|(j, _)| j.id.as_str())
            .collect();
        assert_eq!(visible, vec!["dev.example.hosted-dlc", "dev.example.optional-local"]);

        let _ = std::fs::remove_dir_all(&prefix);
    }
}
