//! `我的 ROM` (`Page::Roms`) application state, background sync/scan workers,
//! multi-card selection, platform filtering (`L2`/`R2`), on-demand Store install
//! with auto-launch, and offline direct-launch fallback.

use super::{App, Dialog, DialogAction, DialogDetail, Item, ItemId, ItemValue, Page, ResolvedRomArt};
use crate::i18n::T;
use crate::input::Action;
use gizlet_base::settings::RomCoverSource;
use gizlet_packages::apps::{Kind, Library};
use gizlet_packages::gizlet_rom::generic::{
    descriptor_extensions, descriptor_runtime_label, file_matches_descriptor,
    runtime_id_for_runner,
};
use gizlet_packages::gizlet_rom::matcher::{filter_unclaimed_picker_shells, PickerShellCandidate};
use gizlet_packages::local_assets::{self, MountedVolumes, ScanMode, ScanPhase, ScanProgress};
use gizlet_packages::rom_catalog::{
    self, RomCard, RomGameRow, RomGameState, RomRulesCache, VolumeMatchCache,
};
use gizlet_packages::rom_index::{self, MaterializeSummary, RomIndexSource};
use gizlet_packages::rom_media;
use gizlet_packages::rom_overrides::{
    self, AdditionalBinding, CustomCoverRef, ManualRomEntry, RomOverridesFile,
};
use gizlet_packages::rom_saves::{
    self, SaveCandidate, SaveImportAction, SaveImportMode, SaveImportState, SaveImportSummary,
};
use gizlet_packages::store::{Channel, Rating, Store, Summary};
use rayui::platform::sound::Sfx;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::SystemTime;

/// Sidebar item in `我的 ROM`'s Switch-style left navigation rail.
/// Every item corresponds 1-to-1 to a right-pane view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsSidebarItem {
    AllCards,
    Card(usize),
    Manual,
    Tools,
}

/// Selected game scope in `我的 ROM` (preserved while visiting `Tools`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RomsScope {
    #[default]
    AllCards,
    Card(String),
    Manual,
}

/// Action cards inside the right-pane `工具` (`Tools`) menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsToolAction {
    UpdateIndex,
    FastScan,
    DeepScan,
    ImportSaves,
    CoverSource,
    LocalVideos,
    ClearOfflineCards,
}

/// Duration (seconds) Beat 3 holds the green completion badge before Beat 4 reveals the library.
pub const ROMS_CELEBRATE_HOLD: f64 = 0.78;
/// Duration (seconds) Beat 4 slides the sidebar in and fades out the welcome cover.
pub const ROMS_REVEAL_DUR: f64 = 0.44;

/// Primary button action shown on the `我的 ROM` empty-state card when no games are visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsEmptyAction {
    /// Active `X` tag filter hid every game: clear the filter in one press.
    ClearFilter,
    /// Explicit user-triggered initialization: sync latest rules (non-fatal if offline) + fast scan & match.
    AutoInit,
    /// Add a local ROM manually inside the orthogonal `手动添加` tab.
    AddManualGame,
    /// Remove the cached index for the currently selected unplugged/offline UUID card.
    RemoveOfflineCard,
}

/// Active state for `Page::RomMatchPicker` (pure positive Additional Binding selector).
#[derive(Clone, Debug)]
pub struct RomMatchPickerState {
    pub file_key: String,
    pub platform: String,
    pub old_app_id: String,
    pub volume_key: String,
    pub display_path: String,
    pub zip_entry: Option<String>,
    pub zip_entry_b64: Option<String>,
    pub current_title: String,
    pub candidates: Vec<PickerShellCandidate>,
}

/// Active background task on `Page::Roms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsJobKind {
    AutoInit,
    UpdateIndex,
    FastScan,
    DeepScan,
}

/// Explicit 4-stage progress for visible indexing & shell materialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RomsJobStage {
    SyncIndex,
    ScanCard { files_visited: usize },
    MatchRoms { checked: usize, total: usize, found: usize },
    MaterializeShells { done: usize, total: usize },
}

type LoadedAssetState = (
    local_assets::AssetBindings,
    local_assets::AssetIndex,
);

/// Stamp of the active external `io.gizlet.runtime-rom-index` manifest (or `None` when using built-in).
fn rom_index_runtime_stamp(library: &Library) -> Option<(SystemTime, u64)> {
    let rt = library.find_runtime(rom_index::ROM_INDEX_RUNTIME_ID).ok()?;
    let meta = std::fs::metadata(rt.dir.join("manifest.json")).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

type CachedRomIndex = (
    RomRulesCache,
    String,
    RomIndexSource,
    Option<(SystemTime, u64)>,
);

struct RomsDiskSnapshot {
    mounted: Option<MountedVolumes>,
    /// `None` means the active `rom-index` runtime stamp matched the already-loaded index.
    rules: Option<CachedRomIndex>,
    overrides: RomOverridesFile,
    cards: Vec<RomCard>,
    match_caches: HashMap<String, VolumeMatchCache>,
    played_times: BTreeMap<String, u64>,
    asset_state: Option<LoadedAssetState>,
}

fn load_asset_state(prefix: &std::path::Path) -> LoadedAssetState {
    (
        local_assets::load_bindings(prefix),
        local_assets::load_index(prefix),
    )
}

/// Repairs auto-bindings for installed apps that declare local-capable asset slots
/// and currently have at least one unready, non-protected slot.
fn rebind_unready_installed_apps(
    prefix: &std::path::Path,
    library: &Library,
    apps: &[gizlet_packages::apps::App],
    mounted: &MountedVolumes,
    cancel: &AtomicBool,
) {
    if apps.is_empty() {
        return;
    }
    let bindings = local_assets::load_bindings(prefix);
    let index = local_assets::load_index(prefix);
    for pkg in apps {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let app_bindings = bindings.apps.get(pkg.id());
        let needs_rebind =
            local_assets::resolve_app_slots_with(library, pkg, mounted, &bindings, &index)
                .into_iter()
                .zip(&pkg.manifest.assets)
                .any(|(slot, asset)| {
                    asset.is_local_capable()
                        && !asset.detect.is_empty()
                        && !slot.status.is_ready()
                        && !app_bindings
                            .and_then(|s| s.get(&asset.name))
                            .is_some_and(|b| b.mode.is_protected())
                });
        if needs_rebind {
            let _ = local_assets::bind_single_app_from_file_index(prefix, &pkg.manifest, mounted);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_roms_worker_snapshot(
    prefix: &std::path::Path,
    library: &Library,
    rules: RomRulesCache,
    index_version: String,
    index_source: RomIndexSource,
    installed_apps: &[gizlet_packages::apps::App],
    mounted: &MountedVolumes,
    include_mounted: bool,
    rebind: bool,
    cancel: &AtomicBool,
) -> RomsDiskSnapshot {
    if rebind && !cancel.load(Ordering::Acquire) {
        rebind_unready_installed_apps(prefix, library, installed_apps, mounted, cancel);
    }
    let (cards, match_caches) = rom_catalog::list_rom_cards(prefix, mounted);
    let overrides = rom_overrides::load(prefix);
    let played_times = library.played();
    let asset_state = Some(load_asset_state(prefix));
    let rules_stamp = rom_index_runtime_stamp(library);
    RomsDiskSnapshot {
        mounted: include_mounted.then(|| mounted.clone()),
        rules: Some((rules, index_version, index_source, rules_stamp)),
        overrides,
        cards,
        match_caches,
        played_times,
        asset_state,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_roms_scan_work<F, M>(
    prefix: &std::path::Path,
    rules: RomRulesCache,
    index_version: String,
    index_source: RomIndexSource,
    installed_apps: &[gizlet_packages::apps::App],
    mounted: MountedVolumes,
    target_volume: Option<&str>,
    mode: ScanMode,
    offline_msg: &str,
    no_roots_msg: &str,
    cancel: &AtomicBool,
    on_progress: &mut F,
    on_materialize: &mut M,
) -> (RomsDiskSnapshot, MaterializeSummary, Option<String>)
where
    F: FnMut(&ScanProgress),
    M: FnMut(usize, usize),
{
    let error = if let Some(vk) = target_volume {
        if !mounted.scannable_volumes(prefix).iter().any(|v| v.key == vk) {
            Some(offline_msg.to_owned())
        } else {
            rom_catalog::refresh_and_match_volumes(
                prefix,
                &rules,
                &mounted,
                Some(vk),
                mode,
                cancel,
                on_progress,
            )
            .err()
            .map(|e| e.to_string())
        }
    } else if mounted.scannable_volumes(prefix).is_empty() {
        Some(no_roots_msg.to_owned())
    } else {
        rom_catalog::refresh_and_match_volumes(
            prefix,
            &rules,
            &mounted,
            None,
            mode,
            cancel,
            on_progress,
        )
        .err()
        .map(|e| e.to_string())
    };
    let library = Library::new(prefix.to_path_buf());
    let store = Store::new(&library);
    let mut error = error;
    let materialize = if error.is_none() && !cancel.load(Ordering::Acquire) {
        match rom_index::materialize_rom_shells_batch(
            prefix,
            &library,
            &store,
            &rules,
            &mounted,
            cancel,
            &mut |mp| on_materialize(mp.done, mp.total),
        ) {
            Ok(summary) => summary,
            Err(err) => {
                error = Some(err.message);
                err.partial
            }
        }
    } else {
        MaterializeSummary::default()
    };
    let snapshot = finish_roms_worker_snapshot(
        prefix,
        &library,
        rules,
        index_version,
        index_source,
        installed_apps,
        &mounted,
        true,
        error.is_none(),
        cancel,
    );
    (snapshot, materialize, error)
}

enum RomsWorkerMsg {
    Progress(ScanProgress),
    Stage(RomsJobStage),
    Done {
        kind: RomsJobKind,
        snapshot: RomsDiskSnapshot,
        rules_changed: bool,
        materialize: MaterializeSummary,
        error: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingRomLaunchPhase {
    /// Store install or upgrade job is currently queued or running.
    Installing,
    /// Offline direct-launch shell is being provisioned on a background worker.
    Provisioning,
    /// Install or direct-launch provisioning succeeded; waiting for the forced async
    /// app rescan (`force_apps_refresh`) to finish updating `self.apps` before launching.
    WaitingAppsRefresh,
}

/// Game waiting for its on-demand Store install or update to finish before auto-launching.
#[derive(Clone, Debug)]
pub struct PendingRomLaunch {
    pub id: String,
    pub game: RomGameRow,
    /// True when updating an already-installed shell before launching (falls back to
    /// launching the existing local copy if the update fails).
    pub upgrading: bool,
    pub phase: PendingRomLaunchPhase,
}

pub struct RomsState {
    pub rules: RomRulesCache,
    /// SemVer of the active offline ROM catalog index (`gizlet/rom-index`).
    pub index_version: String,
    /// Whether the active index came from the built-in baseline or the external SquashFS runtime.
    pub index_source: RomIndexSource,
    /// `(mtime, len)` stamp of the installed `io.gizlet.runtime-rom-index` manifest so background
    /// refreshes skip decompressing `rom-index.json.gz` when unchanged.
    rules_stamp: Option<(SystemTime, u64)>,
    /// Persisted pure-positive additional bindings, custom titles, and orthogonal manual games.
    pub overrides: RomOverridesFile,
    /// Latest in-memory snapshot of `asset-bindings.json` for sticky 1-to-1 affinity.
    pub asset_bindings: local_assets::AssetBindings,
    /// Store game IDs claimed by automatic exact rules (never offered in `RomMatchPicker`).
    pub auto_occupied_game_ids: HashSet<String>,
    /// Store game IDs claimed by either automatic exact rules or active `additional_bindings`.
    pub occupied_game_ids: HashSet<String>,
    pub cards: Vec<RomCard>,
    pub match_caches: HashMap<String, VolumeMatchCache>,
    /// Unfiltered matched games for `active_card_volume` (all platforms).
    pub scope_games: Vec<RomGameRow>,
    /// Cached `RomsScope::AllCards` game list (all playable games + installed unplayable
    /// games) so switching sidebar cards back to `AllCards` avoids rebuilding from rules.
    all_cards_scope_games: Vec<RomGameRow>,
    /// Orthogonal user-created manual games shown exclusively in `RomsScope::Manual`.
    pub manual_games: Vec<RomGameRow>,
    /// Precomputed per-card visible game lists (built with `Some(volume_key)` before
    /// cross-repository deduplication so two repositories sharing an app ID across
    /// different cards each appear on their matching card, while keeping sidebar counts
    /// and right-pane lists strictly identical).
    card_scope_games: HashMap<String, Vec<RomGameRow>>,
    /// All currently playable games across all online storage cards & platforms
    /// (shown in `Page::Roms`'s `Select` quick-search list).
    pub all_playable_games: Vec<RomGameRow>,
    /// Monotonic revision bumped whenever `all_playable_games` / `games` rebuilds.
    pub revision: u64,
    /// Dynamic platform keys available in `scope_games` (`None` = All).
    pub platforms: Vec<Option<String>>,
    /// Index into `platforms`.
    pub platform_idx: usize,
    /// Filtered games currently shown in the right pane.
    pub games: Vec<RomGameRow>,
    /// Last-played timestamps (`app_id -> unix_secs`) loaded from the profile's `recent.ini`.
    pub played_times: BTreeMap<String, u64>,
    /// Cached count of unique games in `rules` (`O(1)` in draw).
    pub rule_unique_games: usize,
    /// Focused button index inside the `工具` right pane (`0..RomsToolAction::ALL.len()`).
    pub tool_sel: usize,
    /// Focused index inside `sidebar_items()`.
    pub sidebar_sel: usize,
    /// Currently selected game scope (`AllCards`, specific card, or orthogonal `Manual`).
    /// Stays preserved while focus moves to `Tools`.
    pub active_scope: RomsScope,
    /// False = focus in left sidebar, True = focus in right pane (game grid or tools buttons).
    pub in_content: bool,
    /// Focused tile index inside right pane (in `Manual` scope with games, `0` is `＋ 添加游戏`).
    pub game_sel: usize,
    /// Multi-select canonical game genre tag bitmask (`X` filter drawer, OR semantics).
    pub filter_tags: u32,
    /// Preferred column count (`3`, `4`, or `5`) for `Page::Roms` right-pane grid.
    pub cols_pref: usize,
    /// Last rendered column count for `Page::Roms` right-pane grid (3 on 640×480).
    pub grid_cols: std::cell::Cell<usize>,
    /// True once initial rule sync has been attempted this launcher session.
    pub synced_once: bool,
    /// True once disk caches have been loaded at least once.
    pub loaded: bool,
    /// Cached count of unique matched games across all known storage cards (`O(1)` in draw).
    pub total_matched_games: usize,
    /// Active background job (index update / fast scan / deep scan).
    pub active_job: Option<RomsJobKind>,
    pub job_progress: Option<ScanProgress>,
    pub job_stage: Option<RomsJobStage>,
    worker_rx: Option<Receiver<RomsWorkerMsg>>,
    worker_cancel: Option<Arc<AtomicBool>>,
    /// Active fullscreen local preview video lightbox `(vol_root, video_path)` on `Page::AppDetails`.
    pub video_fullscreen: Option<(PathBuf, PathBuf)>,
    /// Background single-game Store icon fetch (`使用商店素材作为图标`).
    icon_fetch_rx: Option<Receiver<(String, Result<PathBuf, String>)>>,
    pub icon_fetching_id: Option<String>,
    /// Paths evicted from `ArtCache` after fetching a Store icon or changing custom cover.
    cover_evictions: Vec<PathBuf>,
    /// Lightweight background disk loader (`rom-rules.json` + `.meta.json` + `rom-matches/*.json`)
    /// so entering `Page::Roms` never blocks the UI thread with synchronous file I/O or gunzip.
    disk_load_rx: Option<Receiver<RomsDiskSnapshot>>,
    disk_reload_queued: bool,
    /// Background worker for offline direct-launch shell provisioning so acquiring the
    /// Store lock never blocks the UI thread during concurrent installs.
    direct_launch_rx: Option<Receiver<(String, Result<String, String>)>>,
    /// Background discovery worker for `RomsToolAction::ImportSaves`.
    save_scan_rx: Option<Receiver<Vec<SaveCandidate>>>,
    /// Background importer worker for batch save import.
    save_import_rx: Option<Receiver<Result<SaveImportSummary, String>>>,
    /// Pending candidates discovered by `RomsToolAction::ImportSaves` awaiting Dialog confirm.
    pub pending_save_candidates: Vec<SaveCandidate>,
    /// Cached single-game legacy save candidate `(app_id, Option<SaveCandidate>)` so
    /// `Page::AppDetails` renders in O(1) RAM with zero disk I/O per frame.
    pub detail_save: Option<(String, Option<SaveCandidate>)>,
    /// Active state for `Page::RomMatchPicker` (Additional Binding).
    pub picker: Option<RomMatchPickerState>,
    /// Game queued for Store install or offline direct-launch provisioning that should
    /// auto-launch once the post-install app rescan completes.
    pub pending_launch: Option<PendingRomLaunch>,
    /// Unprovisioned generic/manual/additional-bound local ROM currently open inside
    /// `Page::AppDetails` (cleared on `close_details`, superseded once installed).
    pub detail_game: Option<RomGameRow>,
    /// Last movement timestamp for focus pop animations.
    pub moved: f64,
    /// Timestamp when `Page::Roms` was entered (drives 0.45 s welcome cover entrance).
    pub welcome_entered_at: f64,
    /// True while an `AutoInit` started from the full-stage welcome cover is running or celebrating.
    pub welcome_init_active: bool,
    /// Timestamp when `AutoInit` started from the welcome cover (Beat 1 button morph).
    pub init_started_at: f64,
    /// Timestamp when welcome-cover `AutoInit` finished (Beat 3 celebration -> Beat 4 reveal).
    pub init_celebrate_at: Option<f64>,
    /// Number of playable games discovered by the just-finished welcome `AutoInit`.
    pub init_celebrate_count: usize,
}

impl Default for RomsState {
    fn default() -> Self {
        Self {
            rules: RomRulesCache::default(),
            index_version: rom_index::BUILTIN_VERSION.to_owned(),
            index_source: RomIndexSource::Builtin,
            rules_stamp: None,
            overrides: RomOverridesFile::default(),
            asset_bindings: local_assets::AssetBindings::default(),
            auto_occupied_game_ids: HashSet::new(),
            occupied_game_ids: HashSet::new(),
            cards: Vec::new(),
            match_caches: HashMap::new(),
            scope_games: Vec::new(),
            all_cards_scope_games: Vec::new(),
            manual_games: Vec::new(),
            card_scope_games: HashMap::new(),
            all_playable_games: Vec::new(),
            revision: 0,
            platforms: vec![None],
            platform_idx: 0,
            games: Vec::new(),
            played_times: BTreeMap::new(),
            rule_unique_games: 0,
            tool_sel: 0,
            sidebar_sel: 0,
            active_scope: RomsScope::AllCards,
            in_content: false,
            game_sel: 0,
            filter_tags: 0,
            cols_pref: 4,
            grid_cols: std::cell::Cell::new(4),
            synced_once: false,
            loaded: false,
            total_matched_games: 0,
            active_job: None,
            job_progress: None,
            job_stage: None,
            worker_rx: None,
            worker_cancel: None,
            video_fullscreen: None,
            icon_fetch_rx: None,
            icon_fetching_id: None,
            cover_evictions: Vec::new(),
            disk_load_rx: None,
            disk_reload_queued: false,
            direct_launch_rx: None,
            save_scan_rx: None,
            save_import_rx: None,
            pending_save_candidates: Vec::new(),
            detail_save: None,
            picker: None,
            pending_launch: None,
            detail_game: None,
            moved: -10.0,
            welcome_entered_at: -10.0,
            welcome_init_active: false,
            init_started_at: -10.0,
            init_celebrate_at: None,
            init_celebrate_count: 0,
        }
    }
}

impl RomsState {
    pub fn sidebar_items(&self) -> Vec<RomsSidebarItem> {
        let mut items = Vec::with_capacity(self.cards.len() + 3);
        items.push(RomsSidebarItem::AllCards);
        for i in 0..self.cards.len() {
            items.push(RomsSidebarItem::Card(i));
        }
        items.push(RomsSidebarItem::Manual);
        items.push(RomsSidebarItem::Tools);
        items
    }

    pub fn focused_sidebar_item(&self) -> RomsSidebarItem {
        let items = self.sidebar_items();
        items
            .get(self.sidebar_sel)
            .copied()
            .unwrap_or(RomsSidebarItem::AllCards)
    }

    pub fn active_card(&self) -> Option<&RomCard> {
        let RomsScope::Card(vk) = &self.active_scope else {
            return None;
        };
        self.cards.iter().find(|c| c.volume_key == *vk)
    }

    pub fn active_card_volume(&self) -> Option<&str> {
        match &self.active_scope {
            RomsScope::Card(vk) => Some(vk.as_str()),
            RomsScope::AllCards | RomsScope::Manual => None,
        }
    }

    pub fn active_platform(&self) -> Option<&str> {
        self.platforms
            .get(self.platform_idx)
            .and_then(|p| p.as_deref())
    }

    /// True when the right pane is showing the orthogonal `手动添加` tab.
    pub fn showing_manual_scope(&self) -> bool {
        !self.showing_tools_pane() && self.active_scope == RomsScope::Manual
    }

    /// Total interactive tiles in the right-pane grid. In `Manual` scope with >=1 game,
    /// tile 0 is the `＋ 添加游戏` card and tiles `1..` are the manual games.
    pub fn grid_tile_count(&self) -> usize {
        if self.showing_manual_scope() && !self.games.is_empty() {
            self.games.len() + 1
        } else {
            self.games.len()
        }
    }

    pub fn is_add_manual_tile_focused(&self) -> bool {
        self.showing_manual_scope() && !self.games.is_empty() && self.game_sel == 0
    }

    pub fn focused_game(&self) -> Option<&RomGameRow> {
        if self.showing_manual_scope() {
            if self.games.is_empty() || self.game_sel == 0 {
                None
            } else {
                self.games.get(self.game_sel - 1)
            }
        } else {
            self.games.get(self.game_sel)
        }
    }

    /// True when the `工具` (`Tools`) action menu is shown in the right pane.
    pub fn showing_tools_pane(&self) -> bool {
        self.focused_sidebar_item() == RomsSidebarItem::Tools
    }

    /// Number of currently unplugged/offline UUID cards with cached indices.
    pub fn offline_cards_count(&self) -> usize {
        self.cards.iter().filter(|c| !c.online).count()
    }

    /// Action cards currently available inside the `工具` (`Tools`) right pane.
    pub fn tool_actions(&self) -> Vec<RomsToolAction> {
        let mut actions = vec![
            RomsToolAction::UpdateIndex,
            RomsToolAction::FastScan,
            RomsToolAction::DeepScan,
            RomsToolAction::ImportSaves,
            RomsToolAction::CoverSource,
            RomsToolAction::LocalVideos,
        ];
        if self.offline_cards_count() > 0 {
            actions.push(RomsToolAction::ClearOfflineCards);
        }
        actions
    }

    pub fn focused_tool_action(&self) -> RomsToolAction {
        let actions = self.tool_actions();
        actions
            .get(self.tool_sel)
            .copied()
            .unwrap_or(RomsToolAction::UpdateIndex)
    }

    pub fn total_unique_games(&self) -> usize {
        self.total_matched_games
    }

    pub fn playable_games_count(&self) -> usize {
        self.all_playable_games.len()
    }

    /// Count displayed beside `全部` in the sidebar and caption bar; matches the exact
    /// number of unfiltered games shown in `RomsScope::AllCards`.
    pub fn all_cards_games_count(&self) -> usize {
        self.all_cards_scope_games.len()
    }

    pub fn manual_games_count(&self) -> usize {
        self.manual_games.len()
    }

    /// Count displayed beside a storage card in the sidebar and caption bar; matches
    /// the exact number of unfiltered games shown in `RomsScope::Card(volume_key)`.
    pub fn card_games_count(&self, volume_key: &str) -> usize {
        self.card_scope_games.get(volume_key).map_or(0, Vec::len)
    }

    pub fn busy(&self) -> bool {
        self.active_job.is_some()
            || self.save_scan_rx.is_some()
            || self.save_import_rx.is_some()
    }

    pub fn is_loading_disk(&self) -> bool {
        self.disk_load_rx.is_some()
    }

    pub fn provisioning(&self) -> bool {
        self.direct_launch_rx.is_some()
    }

    pub fn find_row_by_id(&self, id: &str) -> Option<&RomGameRow> {
        self.all_cards_scope_games
            .iter()
            .find(|g| g.id == id)
            .or_else(|| self.manual_games.iter().find(|g| g.id == id))
            .or_else(|| self.scope_games.iter().find(|g| g.id == id))
            .or_else(|| {
                self.card_scope_games
                    .values()
                    .find_map(|games| games.iter().find(|g| g.id == id))
            })
            .or_else(|| self.detail_game.as_ref().filter(|g| g.id == id))
    }

    pub fn display_name_for_app(&self, id: &str) -> Option<String> {
        if let Some(m) = self.overrides.manual_game(id) {
            return Some(m.display_title());
        }
        if let Some(row) = self.find_row_by_id(id) {
            if let Some(fk) = rom_catalog::primary_rom_source_for_game(row).map(|(vk, p, ze)| {
                let b64 = row
                    .exact_source
                    .as_ref()
                    .and_then(|s| s.zip_entry_b64.as_deref())
                    .or_else(|| {
                        row.generic_source
                            .as_ref()
                            .and_then(|s| s.zip_entry_b64.as_deref())
                    });
                rom_overrides::rom_file_key(vk, p, ze, b64)
            }) {
                if let Some(custom) = self.overrides.title_for(&fk) {
                    return Some(custom.to_owned());
                }
            }
        }
        None
    }

    fn sidebar_index_for_active_scope(&self) -> usize {
        match &self.active_scope {
            RomsScope::AllCards => 0,
            RomsScope::Card(vk) => self
                .cards
                .iter()
                .position(|c| c.volume_key == *vk)
                .map_or(0, |idx| 1 + idx),
            RomsScope::Manual => 1 + self.cards.len(),
        }
    }
}

pub(super) fn canonical_platform_order(plat: &str) -> usize {
    gizlet_base::platforms::current().sort_order(plat)
}

fn rom_row_visible_in_scope(row: &RomGameRow, card_online: Option<bool>) -> bool {
    match card_online {
        // `AllCards` and online cards show playable games plus installed apps
        // (excluding uninstalled partial `MissingSlots` hits).
        None | Some(true) => row.is_playable() || row.installed,
        // Offline (unplugged) cards retain their complete cached games plus installed
        // apps so users can inspect or remove offline cards while still dropping partial
        // uninstalled `MissingSlots` noise.
        Some(false) => row.state != RomGameState::MissingSlots || row.installed,
    }
}

impl App {
    /// Called when switching into `Page::Roms`. Never blocks the UI thread and NEVER kicks off
    /// automatic matching, scanning, or network rule sync: shows already-cached games instantly
    /// (0 ms), or presents an explicit one-tap `AutoInit` full-stage welcome cover when uninitialized.
    pub(super) fn enter_roms(&mut self) {
        self.roms.welcome_entered_at = self.time;
        if self.roms.loaded {
            if !self.roms.showing_tools_pane() {
                self.roms.in_content =
                    !self.roms.games.is_empty() || self.roms_empty_action().is_some();
            }
            self.roms.moved = self.time;
            self.want_visible_rom_icons();
        } else {
            self.roms.moved = self.time;
            self.start_roms_disk_load(false);
        }
    }

    /// Elapsed seconds since welcome-cover `AutoInit` completed, while Beat 3 (celebration)
    /// and Beat 4 (sidebar slide-in reveal) are still playing.
    pub fn roms_celebrate_elapsed(&self) -> Option<f64> {
        let at = self.roms.init_celebrate_at?;
        let elapsed = (self.time - at).max(0.0);
        (elapsed < ROMS_CELEBRATE_HOLD + ROMS_REVEAL_DUR).then_some(elapsed)
    }

    /// True when `我的 ROM` should present the sidebar-free full-stage welcome cover:
    /// first-time uninitialized state (0 indexed cards and 0 matched games), OR while an
    /// `AutoInit` launched from that cover is animating through Beats 1–4.
    pub fn roms_in_welcome_cover(&self) -> bool {
        if self.in_roms_list()
            || self.roms.showing_tools_pane()
            || self.roms.showing_manual_scope()
            || self.roms.focused_sidebar_item() == RomsSidebarItem::Manual
            || !self.roms.manual_games.is_empty()
        {
            return false;
        }
        if self.roms.welcome_init_active || self.roms_celebrate_elapsed().is_some() {
            return true;
        }
        self.roms.loaded
            && self.roms.total_matched_games == 0
            && self.roms.games.is_empty()
            && self.roms.filter_tags == 0
            && !self.roms.cards.iter().any(|c| c.indexed)
    }

    /// True while the `我的 ROM` welcome cover has active entrance, scan, celebration, or reveal motion.
    pub fn roms_welcome_animating(&self) -> bool {
        if !self.roms_in_welcome_cover() {
            return false;
        }
        self.roms.busy()
            || self.roms_celebrate_elapsed().is_some()
            || (self.time - self.roms.welcome_entered_at < 0.50)
    }

    /// Primary action available in the `我的 ROM` right-pane empty state (purely in RAM, 0 ms).
    pub fn roms_empty_action(&self) -> Option<RomsEmptyAction> {
        if self.roms.showing_tools_pane() || !self.roms.games.is_empty() {
            return None;
        }
        if self.roms.filter_tags != 0 {
            return Some(RomsEmptyAction::ClearFilter);
        }
        if self.roms.is_loading_disk() && !self.roms.loaded {
            return None;
        }
        if self.roms.showing_manual_scope() {
            return (!self.kids).then_some(RomsEmptyAction::AddManualGame);
        }
        if self.roms.active_card().is_some_and(|c| !c.online) {
            return (!self.roms.busy()).then_some(RomsEmptyAction::RemoveOfflineCard);
        }
        Some(RomsEmptyAction::AutoInit)
    }

    /// True when the `Y` shortcut can quickly add a manual game inside the Manual tab.
    pub fn roms_can_add_manual(&self) -> bool {
        !self.kids
            && !self.in_roms_list()
            && !self.roms.busy()
            && self.roms.showing_manual_scope()
    }

    /// True when the `Y` shortcut can prompt to remove the selected offline UUID card's index.
    pub fn roms_can_remove_offline_card(&self) -> bool {
        !self.roms_in_welcome_cover()
            && !self.roms.showing_tools_pane()
            && !self.in_roms_list()
            && !self.roms.busy()
            && self.roms.active_card().is_some_and(|c| !c.online)
    }

    /// True when the user has not initialized/indexed any ROM library yet (unindexed online
    /// card, indexed card with no cached matches, or empty rules with zero matched games).
    /// Pure in-RAM check.
    pub fn roms_needs_init(&self) -> bool {
        if let Some(card) = self.roms.active_card() {
            if !card.online {
                return false;
            }
            if !card.indexed || !self.roms.match_caches.contains_key(&card.volume_key) {
                return true;
            }
            return self.roms.rules.entries.is_empty() && self.roms.total_matched_games == 0;
        }
        if self.roms.cards.is_empty() {
            return true;
        }
        if self.roms.cards.iter().any(|c| {
            c.online && (!c.indexed || !self.roms.match_caches.contains_key(&c.volume_key))
        }) {
            return true;
        }
        self.roms.rules.entries.is_empty() && self.roms.total_matched_games == 0
    }

    /// Loads `rom-rules.json` (only if its `(mtime, len)` stamp changed), card summaries
    /// (`.meta.json`), and `rom-matches/*.json` on a background thread so the launcher UI
    /// thread stays at 60 FPS with zero disk stalls.
    pub(super) fn start_roms_disk_load(&mut self, refresh_mounts: bool) {
        if self.roms.disk_load_rx.is_some() {
            self.roms.disk_reload_queued = true;
            return;
        }
        let prefix = self.prefix.clone();
        let cached_mounted = self.mounted_volumes.clone();
        let cached_rules_stamp = self.roms.loaded.then_some(self.roms.rules_stamp);
        let (tx, rx) = mpsc::channel();
        self.roms.disk_load_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("roms-load".into())
            .spawn(move || {
                let (mounted_opt, mounted) = if refresh_mounts {
                    let m = MountedVolumes::detect();
                    (Some(m.clone()), m)
                } else {
                    (None, cached_mounted)
                };
                let library = Library::new(prefix.clone());
                let next_stamp = rom_index_runtime_stamp(&library);
                let rules = if cached_rules_stamp == Some(next_stamp) {
                    None
                } else {
                    let active = rom_index::load_active_rom_index(&library);
                    let ver = active.version().to_owned();
                    let src = active.source;
                    Some((active.to_rules_cache(), ver, src, next_stamp))
                };
                let _ = rom_catalog::prune_non_uuid_volume_caches(&library, &mounted);
                let (cards, match_caches) = rom_catalog::list_rom_cards(&prefix, &mounted);
                let overrides = rom_overrides::load(&prefix);
                let played_times = library.played();
                let _ = tx.send(RomsDiskSnapshot {
                    mounted: mounted_opt,
                    rules,
                    overrides,
                    cards,
                    match_caches,
                    played_times,
                    asset_state: None,
                });
            });
    }

    fn apply_roms_disk_snapshot(&mut self, snap: RomsDiskSnapshot) {
        let was_loaded = self.roms.loaded;
        if let Some(m) = snap.mounted {
            self.mounted_volumes = m;
        }
        let had_asset_state = snap.asset_state.is_some();
        if let Some((bindings, index)) = snap.asset_state {
            self.apply_asset_state_loaded_inner(bindings, index, false);
        }
        let unchanged = was_loaded
            && !had_asset_state
            && snap.rules.is_none()
            && self.roms.overrides == snap.overrides
            && self.roms.cards == snap.cards
            && self.roms.match_caches == snap.match_caches
            && self.roms.played_times == snap.played_times;
        if unchanged {
            return;
        }
        if let Some((rules, index_version, index_source, rules_stamp)) = snap.rules {
            self.roms.rules = rules;
            self.roms.index_version = index_version;
            self.roms.index_source = index_source;
            self.roms.rules_stamp = rules_stamp;
        }
        self.roms.overrides = snap.overrides;
        self.roms.cards = snap.cards;
        self.roms.match_caches = snap.match_caches;
        self.roms.played_times = snap.played_times;
        self.roms.loaded = true;
        if let RomsScope::Card(vk) = &self.roms.active_scope {
            if !self.roms.cards.iter().any(|c| c.volume_key == *vk) {
                self.roms.active_scope = RomsScope::AllCards;
            }
        }
        let max_sb = self.roms.sidebar_items().len().saturating_sub(1);
        self.roms.sidebar_sel = self.roms.sidebar_sel.min(max_sb);
        let max_tool = self.roms.tool_actions().len().saturating_sub(1);
        self.roms.tool_sel = self.roms.tool_sel.min(max_tool);
        self.rebuild_roms_games(None);
        if self.page() == Page::AppDetails {
            if let Some(id) = self.app_id.clone() {
                self.refresh_detail_save_for(&id);
            }
        }
        if self.page() == Page::Roms {
            if self.in_roms_list() {
                self.sync_search_indices();
                let max_row = self.roms_list_rows().len().saturating_sub(1);
                self.redesign.search.roms_list_sel = self.redesign.search.roms_list_sel.min(max_row);
            } else {
                if !was_loaded && !self.roms.showing_tools_pane() {
                    self.roms.in_content =
                        !self.roms.games.is_empty() || self.roms_empty_action().is_some();
                }
                self.want_visible_rom_icons();
            }
        }
        self.revision += 1;
    }

    /// Synchronous reload helper retained for unit tests.
    pub fn reload_roms_from_disk(&mut self) {
        let rules_stamp = rom_index_runtime_stamp(&self.library);
        let active = rom_index::load_active_rom_index(&self.library);
        let rules = active.to_rules_cache();
        let index_version = active.version().to_owned();
        let index_source = active.source;
        let overrides = rom_overrides::load(&self.prefix);
        let (cards, match_caches) = rom_catalog::list_rom_cards(&self.prefix, &self.mounted_volumes);
        let played_times = self.library.played();
        self.apply_roms_disk_snapshot(RomsDiskSnapshot {
            mounted: None,
            rules: Some((rules, index_version, index_source, rules_stamp)),
            overrides,
            cards,
            match_caches,
            played_times,
            asset_state: None,
        });
    }

    fn local_asset_apps(&self) -> Vec<gizlet_packages::apps::App> {
        self.apps
            .iter()
            .filter(|a| {
                a.manifest.schema() >= 5
                    && !a.manifest.is_generic_rom_descriptor()
                    && a.manifest
                        .assets
                        .iter()
                        .any(|s| s.is_local_capable() && !s.detect.is_empty())
            })
            .cloned()
            .collect()
    }

    fn cached_installed_runtime_specs(&self) -> HashSet<String> {
        let mut specs = HashSet::with_capacity(self.runtimes.len() * 2);
        for rt in &self.runtimes {
            let id = rt.package.id();
            specs.insert(id.to_ascii_lowercase());
            if let Some(repo) = rt.repo.as_deref().filter(|r| !r.trim().is_empty()) {
                specs.insert(repo.to_ascii_lowercase());
            }
            if let Some(origin) = self.store.origins.get(id) {
                if !origin.repo.trim().is_empty() {
                    specs.insert(origin.repo.to_ascii_lowercase());
                }
            }
        }
        specs
    }

    fn fallback_installed_rom_row(&self, pkg: &gizlet_packages::apps::App) -> RomGameRow {
        use gizlet_packages::local_assets::AppPlayability;
        let id = pkg.id();
        let mut volume_keys = self
            .app_asset_volumes
            .get(id)
            .cloned()
            .unwrap_or_default();
        let runtime_specs = self.cached_installed_runtime_specs();
        let installing = self.roms_installing_ids();
        let runtime_installed = rom_catalog::app_runtimes_installed(pkg, &runtime_specs);
        let is_installing =
            installing.contains(id) || rom_catalog::app_runtime_installing(pkg, &installing);
        let (state, online, mut primary_card_name, missing_slot_names) = if is_installing {
            (RomGameState::Installing, true, pkg.volume_label.clone(), Vec::new())
        } else {
            match self.app_playability.get(id) {
                Some(AppPlayability::Offline { volume_label, .. }) => (
                    RomGameState::CardOffline,
                    false,
                    volume_label.clone(),
                    Vec::new(),
                ),
                Some(AppPlayability::Missing { slot_title }) => (
                    RomGameState::MissingSlots,
                    false,
                    pkg.volume_label.clone(),
                    vec![slot_title.clone()],
                ),
                _ if !runtime_installed => (
                    RomGameState::NeedPrepare,
                    true,
                    pkg.volume_label.clone(),
                    Vec::new(),
                ),
                _ => (
                    RomGameState::ReadyInstalled,
                    true,
                    pkg.volume_label.clone(),
                    Vec::new(),
                ),
            }
        };
        if volume_keys.is_empty() && !pkg.volume_key.is_empty() {
            volume_keys.push(pkg.volume_key.clone());
        } else if matches!(
            state,
            RomGameState::ReadyInstalled | RomGameState::NeedPrepare | RomGameState::Installing
        ) {
            if let Some(card_name) = volume_keys.iter().find_map(|vk| {
                self.roms
                    .cards
                    .iter()
                    .find(|c| c.volume_key == *vk)
                    .map(|c| c.display_name.clone())
            }) {
                primary_card_name = card_name;
            }
        }
        let repo = self
            .store
            .origins
            .get(id)
            .map(|o| o.repo.clone())
            .unwrap_or_default();
        let runner_id = pkg
            .manifest
            .runner
            .as_deref()
            .and_then(runtime_id_for_runner);
        RomGameRow {
            repo,
            id: id.to_string(),
            platform: self.package_platform(pkg).map(ToOwned::to_owned),
            name: pkg.manifest.name.clone(),
            names: pkg.manifest.names.clone(),
            tags: self.package_tags(pkg).to_vec(),
            color: pkg.manifest.color.clone(),
            device_icon_url: None,
            runner: pkg.manifest.runner.clone(),
            runner_id,
            runtimes: pkg.manifest.runtimes.clone(),
            args: pkg.manifest.args.clone(),
            entry: (!pkg.manifest.entry.is_empty()).then(|| pkg.manifest.entry.clone()),
            can_direct_launch: pkg.is_pure_rom_shell(),
            slots: Arc::from([]),
            state,
            installed: true,
            runtime_installed,
            matched_slots: 0,
            required_slots: 0,
            missing_slot_names,
            volume_keys,
            primary_card_name,
            primary_path: String::new(),
            online,
            generic_source: None,
            exact_source: None,
            manual_source: None,
            local_media: None,
        }
    }

    /// Reconciles installed ROM/port rows against the app's real asset/binding readiness
    /// (`self.app_playability`), so an installed game with a valid hosted asset pack stays
    /// playable even if a previously scanned removable card containing a duplicate ROM is ejected,
    /// while materialized shells missing emulator runtimes remain in `NeedPrepare` / `Installing`.
    fn apply_installed_readiness(&self, rows: &mut [RomGameRow], installing: &HashSet<String>) {
        use gizlet_packages::local_assets::AppPlayability;
        for row in rows {
            if !row.installed
                || installing.contains(&row.id)
                || row.state == RomGameState::Installing
            {
                continue;
            }
            match self.app_playability.get(&row.id) {
                None | Some(AppPlayability::Ready) => {
                    row.state = if row.runtime_installed {
                        RomGameState::ReadyInstalled
                    } else {
                        RomGameState::NeedPrepare
                    };
                    row.online = true;
                    row.missing_slot_names.clear();
                }
                Some(AppPlayability::Offline { volume_label, .. }) => {
                    row.state = RomGameState::CardOffline;
                    row.online = false;
                    if !volume_label.is_empty() {
                        row.primary_card_name = volume_label.clone();
                    }
                }
                Some(AppPlayability::Missing { slot_title }) => {
                    row.state = RomGameState::MissingSlots;
                    row.online = false;
                    if row.missing_slot_names.is_empty() {
                        row.missing_slot_names = vec![slot_title.clone()];
                    }
                }
            }
        }
    }

    fn roms_installing_ids(&self) -> HashSet<String> {
        let mut installing = HashSet::new();
        if let Some(job) = &self.store.job {
            installing.insert(job.id.clone());
        }
        for job in &self.store.queue {
            installing.insert(job.id.clone());
        }
        if let Some(pending) = &self.roms.pending_launch {
            installing.insert(pending.id.clone());
            installing.insert(pending.game.id.clone());
        }
        installing
    }

    fn installed_times_map(apps: &[gizlet_packages::apps::App]) -> HashMap<&str, u64> {
        apps.iter()
            .map(|pkg| {
                let secs = pkg
                    .installed
                    .duration_since(std::time::SystemTime::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                (pkg.id(), secs)
            })
            .collect()
    }

    fn refresh_roms_platforms_and_filter(
        &mut self,
        keep_plat: Option<&str>,
        keep_id: Option<&str>,
    ) {
        let mut plat_set: Vec<String> = Vec::new();
        for g in &self.roms.scope_games {
            let key = g.platform.as_deref().unwrap_or("other");
            if !plat_set.iter().any(|p| p == key) {
                plat_set.push(key.to_owned());
            }
        }
        plat_set.sort_by(|a, b| {
            canonical_platform_order(a)
                .cmp(&canonical_platform_order(b))
                .then_with(|| a.cmp(b))
        });

        let mut platforms: Vec<Option<String>> = Vec::with_capacity(plat_set.len() + 1);
        platforms.push(None);
        for p in plat_set {
            platforms.push(Some(p));
        }
        self.roms.platforms = platforms;
        self.roms.platform_idx = keep_plat
            .and_then(|kp| {
                self.roms
                    .platforms
                    .iter()
                    .position(|p| p.as_deref() == Some(kp))
            })
            .unwrap_or(0);
        self.apply_roms_platform_filter(keep_id);
    }

    /// Rebuilds ONLY `scope_games`, `platforms`, and filtered `games` for the active
    /// sidebar card scope directly from cached `all_cards_scope_games` / `card_scope_games`
    /// (zero rule rescan).
    fn rebuild_roms_scope(&mut self, focus_id: Option<&str>) {
        let keep_id = focus_id
            .map(ToOwned::to_owned)
            .or_else(|| self.roms.focused_game().map(|g| g.id.clone()));
        let keep_plat = self.roms.active_platform().map(ToOwned::to_owned);

        self.roms.scope_games = match &self.roms.active_scope {
            RomsScope::AllCards => self.roms.all_cards_scope_games.clone(),
            RomsScope::Card(vk) => self
                .roms
                .card_scope_games
                .get(vk)
                .cloned()
                .unwrap_or_default(),
            RomsScope::Manual => self.roms.manual_games.clone(),
        };
        self.roms.revision = self.roms.revision.wrapping_add(1);
        self.refresh_roms_platforms_and_filter(keep_plat.as_deref(), keep_id.as_deref());
    }

    /// Recomputes `all_playable_games`, `all_cards_scope_games`, `card_scope_games`,
    /// `manual_games`, `scope_games`, dynamic `platforms`, and filtered `games` purely in RAM
    /// (zero disk I/O) while preserving focus by ID.
    pub fn rebuild_roms_games(&mut self, focus_id: Option<&str>) {
        let keep_id = focus_id
            .map(ToOwned::to_owned)
            .or_else(|| self.roms.focused_game().map(|g| g.id.clone()));
        let keep_plat = self.roms.active_platform().map(ToOwned::to_owned);

        let installing = self.roms_installing_ids();
        let runtime_specs = self.cached_installed_runtime_specs();

        let installed_times = Self::installed_times_map(&self.apps);
        let played_times = &self.roms.played_times;
        let activity = |g: &RomGameRow| {
            let p = played_times.get(&g.id).copied().unwrap_or(0);
            let i = installed_times.get(g.id.as_str()).copied().unwrap_or(0);
            (p.max(i), p, i)
        };

        let manual_ids: HashSet<String> = self
            .roms
            .overrides
            .manual_games
            .iter()
            .map(|m| m.id.clone())
            .collect();

        let fallback_installed: Vec<RomGameRow> = self
            .apps
            .iter()
            .filter(|pkg| {
                self.is_local_asset_package(pkg)
                    && !pkg.manifest.is_generic_rom_descriptor()
                    && !manual_ids.contains(pkg.id())
                    && !pkg.id().starts_with("io.gizlet.manual.")
            })
            .map(|pkg| self.fallback_installed_rom_row(pkg))
            .collect();

        let built_all = rom_catalog::build_rom_games_full(
            &self.roms.rules,
            &self.roms.cards,
            &self.roms.match_caches,
            None,
            &self.apps,
            &runtime_specs,
            &installing,
            &self.roms.asset_bindings,
            &self.roms.overrides,
            self.lang_code(),
        );
        self.roms.auto_occupied_game_ids = built_all.auto_occupied_game_ids;
        self.roms.occupied_game_ids = built_all.occupied_game_ids;
        let mut all_resolved = built_all.games;
        self.apply_installed_readiness(&mut all_resolved, &installing);
        let all_emitted: HashSet<String> = all_resolved.iter().map(|g| g.id.clone()).collect();
        for row in &fallback_installed {
            if !all_emitted.contains(&row.id) {
                all_resolved.push(row.clone());
            }
        }
        all_resolved.sort_by(|a, b| activity(b).cmp(&activity(a)));

        let mut manual_rows = rom_catalog::build_manual_rom_games(
            &self.roms.overrides,
            &self.roms.cards,
            &self.apps,
            &runtime_specs,
            &installing,
            self.lang_code(),
        );
        self.apply_installed_readiness(&mut manual_rows, &installing);
        manual_rows.sort_by(|a, b| activity(b).cmp(&activity(a)));

        let mut playable: Vec<RomGameRow> = all_resolved
            .iter()
            .filter(|g| g.is_playable())
            .cloned()
            .collect();
        for m in &manual_rows {
            if m.is_playable() && !playable.iter().any(|g| g.id == m.id) {
                playable.push(m.clone());
            }
        }
        let all_cards_scope: Vec<RomGameRow> = all_resolved
            .into_iter()
            .filter(|g| rom_row_visible_in_scope(g, None))
            .collect();

        let mut card_scopes = HashMap::with_capacity(self.roms.cards.len());
        for card in &self.roms.cards {
            let built_card = rom_catalog::build_rom_games_full(
                &self.roms.rules,
                &self.roms.cards,
                &self.roms.match_caches,
                Some(&card.volume_key),
                &self.apps,
                &runtime_specs,
                &installing,
                &self.roms.asset_bindings,
                &self.roms.overrides,
                self.lang_code(),
            );
            let mut card_games = built_card.games;
            self.apply_installed_readiness(&mut card_games, &installing);
            let card_emitted: HashSet<String> = card_games.iter().map(|g| g.id.clone()).collect();
            for row in &fallback_installed {
                if !card_emitted.contains(&row.id)
                    && row.volume_keys.iter().any(|vk| vk == &card.volume_key)
                {
                    card_games.push(row.clone());
                }
            }
            card_games.retain(|g| rom_row_visible_in_scope(g, Some(card.online)));
            card_games.sort_by(|a, b| activity(b).cmp(&activity(a)));
            card_scopes.insert(card.volume_key.clone(), card_games);
        }

        self.roms.all_playable_games = playable;
        self.roms.all_cards_scope_games = all_cards_scope;
        self.roms.manual_games = manual_rows;
        self.roms.card_scope_games = card_scopes;
        self.roms.total_matched_games = self.roms.all_cards_scope_games.len();

        self.roms.scope_games = match &self.roms.active_scope {
            RomsScope::AllCards => self.roms.all_cards_scope_games.clone(),
            RomsScope::Card(vk) => self
                .roms
                .card_scope_games
                .get(vk)
                .cloned()
                .unwrap_or_default(),
            RomsScope::Manual => self.roms.manual_games.clone(),
        };
        self.roms.revision = self.roms.revision.wrapping_add(1);
        self.roms.rule_unique_games = self.roms.rules.unique_game_count();
        self.refresh_roms_platforms_and_filter(keep_plat.as_deref(), keep_id.as_deref());
    }

    pub fn roms_can_filter(&self) -> bool {
        !self.roms.showing_tools_pane() && !self.roms_in_welcome_cover()
    }

    pub(crate) fn rom_game_tag_mask(&self, game: &RomGameRow) -> u32 {
        let mut mask = 0u32;
        let mut add = |tags: &[String]| {
            for tag in tags {
                if let Some(bit) = super::tag_index(tag, Kind::App) {
                    mask |= 1u32 << bit;
                }
            }
        };
        add(&game.tags);
        if let Some(origin_tags) = self.store.origins.get(&game.id).and_then(|o| o.tags.as_deref()) {
            add(origin_tags);
        }
        if let Some(summary) = self.store.summary_for_job_id(&game.id, &game.repo) {
            add(&summary.tags);
        }
        mask
    }

    pub(super) fn apply_roms_platform_filter(&mut self, keep_id: Option<&str>) {
        let active_plat = self.roms.active_platform().map(ToOwned::to_owned);
        let filter_tags = self.roms.filter_tags;
        self.roms.games = self
            .roms
            .scope_games
            .iter()
            .filter(|g| match active_plat.as_deref() {
                None => true,
                Some(p) => g.platform.as_deref().unwrap_or("other") == p,
            })
            .filter(|g| filter_tags == 0 || (self.rom_game_tag_mask(g) & filter_tags) != 0)
            .cloned()
            .collect();

        let tile_offset = usize::from(self.roms.showing_manual_scope() && !self.roms.games.is_empty());
        if let Some(id) = keep_id {
            if let Some(pos) = self.roms.games.iter().position(|g| g.id == id) {
                self.roms.game_sel = pos + tile_offset;
                return;
            }
        }
        let tile_count = self.roms.grid_tile_count();
        if tile_count == 0 {
            self.roms.game_sel = 0;
        } else {
            self.roms.game_sel = self.roms.game_sel.min(tile_count - 1);
        }
    }

    /// Grid browsing NEVER triggers automatic Store icon network downloads;
    /// covers are rendered strictly from local SD-card boxart or locally installed `icon.png`.
    pub(crate) fn want_visible_rom_icons(&mut self) {
        self.store.want_external_art(Vec::new());
    }

    fn start_roms_update_index(&mut self, notify: bool) {
        if self.roms.busy() {
            return;
        }
        self.roms.synced_once = true;
        self.roms.active_job = Some(RomsJobKind::UpdateIndex);
        self.roms.job_progress = None;
        self.roms.job_stage = Some(RomsJobStage::SyncIndex);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        self.roms.worker_cancel = Some(cancel);
        let (tx, rx) = mpsc::channel();
        self.roms.worker_rx = Some(rx);

        let prefix = self.prefix.clone();
        let installed_apps = self.local_asset_apps();
        self.revision += 1;
        if notify {
            self.toast(self.t(T::RomsStageSyncIndex));
        }

        std::thread::spawn(move || {
            let mounted = MountedVolumes::detect();
            let library = Library::new(prefix.clone());
            let store = Store::new(&library);
            let _ = tx.send(RomsWorkerMsg::Stage(RomsJobStage::SyncIndex));
            // Stage 1: check & install newer hidden `io.gizlet.runtime-rom-index` (non-fatal offline).
            let (rules_changed, sync_err) =
                match rom_index::sync_rom_index_runtime(&library, &store, None) {
                    Ok(rom_index::SyncRomIndexOutcome::Updated { .. }) => (true, None),
                    Ok(rom_index::SyncRomIndexOutcome::AlreadyCurrent { .. }) => (false, None),
                    Err(err) => (false, Some(err)),
                };
            let active = rom_index::load_active_rom_index(&library);
            let rules = active.to_rules_cache();
            let index_version = active.version().to_owned();
            let index_source = active.source;

            // Stage 3: rematch all cached volumes against active offline index (and resolve local media).
            let tx_prog = tx.clone();
            let _ = rom_catalog::rematch_volumes_with_progress(
                &prefix,
                &rules,
                &mounted,
                None,
                ScanMode::Fast,
                true,
                &cancel_bg,
                &mut |p| {
                    let _ = tx_prog.send(RomsWorkerMsg::Progress(p.clone()));
                },
            );

            // Stage 4: materialize & refresh standard `apps/<id>/` ROM shells cleanly.
            let mut materialize_err: Option<String> = None;
            let materialize = if !cancel_bg.load(Ordering::Acquire) {
                let tx_mat = tx.clone();
                match rom_index::materialize_rom_shells_batch(
                    &prefix,
                    &library,
                    &store,
                    &rules,
                    &mounted,
                    &cancel_bg,
                    &mut |mp| {
                        let _ = tx_mat.send(RomsWorkerMsg::Stage(RomsJobStage::MaterializeShells {
                            done: mp.done,
                            total: mp.total,
                        }));
                    },
                ) {
                    Ok(summary) => summary,
                    Err(err) => {
                        materialize_err = Some(err.message);
                        err.partial
                    }
                }
            } else {
                MaterializeSummary::default()
            };

            let snapshot = finish_roms_worker_snapshot(
                &prefix,
                &library,
                rules,
                index_version,
                index_source,
                &installed_apps,
                &mounted,
                true,
                materialize_err.is_none(),
                &cancel_bg,
            );
            let _ = tx.send(RomsWorkerMsg::Done {
                kind: RomsJobKind::UpdateIndex,
                snapshot,
                rules_changed,
                materialize,
                // Always propagate local materialization errors; offline remote sync errors stay
                // non-fatal when shells were refreshed cleanly using the built-in/installed index.
                error: materialize_err.or_else(|| {
                    (notify
                        && materialize.created == 0
                        && materialize.refreshed == 0
                        && materialize.unchanged == 0)
                        .then_some(sync_err)
                        .flatten()
                }),
            });
        });
    }

    /// Explicit 4-stage user-triggered initialization:
    /// 1. Check/update offline `rom-index` runtime (non-fatal offline -> uses built-in baseline).
    /// 2. Scan mounted storage cards (`IndexingFiles`).
    /// 3. Match ROMs + discover local boxart/videos (`Matching`).
    /// 4. Materialize & refresh standard `apps/<id>/` shells (`MaterializeShells`).
    fn start_roms_auto_init(&mut self, target_volume: Option<String>) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            return;
        }

        let from_welcome = self.roms_in_welcome_cover();
        self.roms.synced_once = true;
        self.roms.active_job = Some(RomsJobKind::AutoInit);
        self.roms.job_progress = None;
        self.roms.job_stage = Some(RomsJobStage::SyncIndex);
        self.roms.welcome_init_active = from_welcome;
        self.roms.init_started_at = self.time;
        self.roms.init_celebrate_at = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        self.roms.worker_cancel = Some(cancel);
        let (tx, rx) = mpsc::channel();
        self.roms.worker_rx = Some(rx);

        let prefix = self.prefix.clone();
        let installed_apps = self.local_asset_apps();
        let offline_msg = self.t(T::RomsCardOfflineToast).to_string();
        self.revision += 1;
        if !from_welcome {
            self.toast(self.t(T::RomsAutoInitStarted));
        }

        std::thread::spawn(move || {
            let mounted = MountedVolumes::detect();
            let library = Library::new(prefix.clone());
            let store = Store::new(&library);
            let _ = rom_catalog::prune_non_uuid_volume_caches(&library, &mounted);
            let vols = mounted.scannable_volumes(&prefix);
            let target_offline = target_volume
                .as_deref()
                .is_some_and(|vk| !vols.iter().any(|v| v.key == vk));

            // Stage 1: update hidden `rom-index` SquashFS if online (transparent offline fallback).
            let _ = tx.send(RomsWorkerMsg::Stage(RomsJobStage::SyncIndex));
            let rules_changed = if !target_offline && !cancel_bg.load(Ordering::Acquire) {
                matches!(
                    rom_index::sync_rom_index_runtime(&library, &store, None),
                    Ok(rom_index::SyncRomIndexOutcome::Updated { .. })
                )
            } else {
                false
            };
            let active = rom_index::load_active_rom_index(&library);
            let rules = active.to_rules_cache();
            let index_version = active.version().to_owned();
            let index_source = active.source;

            // Stage 2: scan mounted storage volumes.
            let tx_prog = tx.clone();
            let mut rebind = false;
            let mut built_indices = Vec::new();
            let mut index_err: Option<String> = None;
            if !target_offline && !cancel_bg.load(Ordering::Acquire) && !vols.is_empty() {
                match local_assets::refresh_volume_file_index_with_indices(
                    &prefix,
                    &vols,
                    &mounted,
                    target_volume.as_deref(),
                    ScanMode::Fast,
                    &cancel_bg,
                    &mut |p| {
                        let _ = tx_prog.send(RomsWorkerMsg::Progress(p.clone()));
                    },
                ) {
                    Ok((_, built)) => built_indices = built,
                    Err(err) => index_err = Some(err.to_string()),
                }
            }

            // Stage 3: match ROMs + discover local boxart/videos in one pass.
            let mut materialize = MaterializeSummary::default();
            let error = if target_offline {
                Some(offline_msg)
            } else if let Some(err) = index_err {
                Some(err)
            } else if cancel_bg.load(Ordering::Acquire) || vols.is_empty() {
                None
            } else {
                match rom_catalog::match_built_volumes_and_save(
                    &prefix,
                    &rules,
                    &vols,
                    &built_indices,
                    target_volume.as_deref(),
                    ScanMode::Fast,
                    &cancel_bg,
                    &mut |p| {
                        let _ = tx_prog.send(RomsWorkerMsg::Progress(p.clone()));
                    },
                ) {
                    Ok(_) => {
                        rebind = true;
                        // Stage 4: batch-materialize standard `apps/<id>/` shells.
                        let mut mat_err = None;
                        if !cancel_bg.load(Ordering::Acquire) {
                            let tx_mat = tx.clone();
                            match rom_index::materialize_rom_shells_batch(
                                &prefix,
                                &library,
                                &store,
                                &rules,
                                &mounted,
                                &cancel_bg,
                                &mut |mp| {
                                    let _ = tx_mat.send(RomsWorkerMsg::Stage(
                                        RomsJobStage::MaterializeShells {
                                            done: mp.done,
                                            total: mp.total,
                                        },
                                    ));
                                },
                            ) {
                                Ok(summary) => materialize = summary,
                                Err(err) => {
                                    materialize = err.partial;
                                    mat_err = Some(err.message);
                                }
                            }
                        }
                        mat_err
                    }
                    Err(err) => Some(err.to_string()),
                }
            };
            let snapshot = finish_roms_worker_snapshot(
                &prefix,
                &library,
                rules,
                index_version,
                index_source,
                &installed_apps,
                &mounted,
                true,
                rebind,
                &cancel_bg,
            );
            let _ = tx.send(RomsWorkerMsg::Done {
                kind: RomsJobKind::AutoInit,
                snapshot,
                rules_changed,
                materialize,
                error,
            });
        });
    }

    fn activate_roms_empty_action(&mut self) {
        if self.roms.busy() {
            return;
        }
        match self.roms_empty_action() {
            Some(RomsEmptyAction::ClearFilter) => {
                self.roms.filter_tags = 0;
                self.apply_roms_platform_filter(None);
                self.roms.in_content =
                    !self.roms.games.is_empty() || self.roms_empty_action().is_some();
                self.roms.moved = self.time;
                self.want_visible_rom_icons();
                self.revision += 1;
                self.ui_sound(Sfx::Confirm);
            }
            Some(RomsEmptyAction::AutoInit) => {
                let target_vol = self.roms.active_card_volume().map(ToOwned::to_owned);
                self.ui_sound(Sfx::Confirm);
                self.start_roms_auto_init(target_vol);
            }
            Some(RomsEmptyAction::AddManualGame) => {
                self.ui_sound(Sfx::Confirm);
                self.open_manual_runtime_picker();
            }
            Some(RomsEmptyAction::RemoveOfflineCard) => {
                self.prompt_remove_focused_offline_rom_card();
            }
            None => {
                self.ui_sound(Sfx::Edge);
            }
        }
    }

    pub(super) fn prompt_remove_focused_offline_rom_card(&mut self) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            self.ui_sound(Sfx::Edge);
            return;
        }
        let Some(card) = self.roms.active_card().filter(|c| !c.online).cloned() else {
            self.ui_sound(Sfx::Edge);
            return;
        };
        let l = self.lang();
        self.dialog = Some(Dialog {
            title: T::RomsRemoveOfflineTitle.get(l).into(),
            details: vec![DialogDetail {
                text: T::RomsRemoveOfflineDetail.fmt(l, &[&card.display_name]),
                danger: false,
            }],
            warning: None,
            buttons: vec![
                (T::Cancel.get(l).into(), DialogAction::Close),
                (
                    T::RomsRemoveOfflineConfirm.get(l).into(),
                    DialogAction::RemoveOfflineRomCard {
                        volume_key: card.volume_key,
                        name: card.display_name,
                    },
                ),
            ],
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
        self.ui_sound(Sfx::Confirm);
    }

    pub(super) fn prompt_clear_all_offline_rom_cards(&mut self) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            self.ui_sound(Sfx::Edge);
            return;
        }
        let count = self.roms.offline_cards_count();
        if count == 0 {
            self.toast(self.t(T::RomsNoOfflineCardsToast));
            self.ui_sound(Sfx::Edge);
            return;
        }
        let l = self.lang();
        self.dialog = Some(Dialog {
            title: T::RomsClearOfflineTitle.get(l).into(),
            details: vec![DialogDetail {
                text: T::RomsClearOfflineDetail.fmt(l, &[&count.to_string()]),
                danger: false,
            }],
            warning: None,
            buttons: vec![
                (T::Cancel.get(l).into(), DialogAction::Close),
                (
                    T::RomsClearOfflineConfirm.get(l).into(),
                    DialogAction::ClearOfflineRomCards,
                ),
            ],
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
        self.ui_sound(Sfx::Confirm);
    }

    pub(super) fn remove_offline_rom_card(&mut self, volume_key: &str, name: &str) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            return;
        }
        if self.mounted_volumes.is_volume_mounted(volume_key)
            || self
                .roms
                .cards
                .iter()
                .any(|c| c.volume_key == volume_key && c.online)
        {
            return;
        }
        if let Err(err) =
            local_assets::remove_volume_index(&self.library, volume_key, &self.mounted_volumes)
        {
            let l = self.lang();
            self.toast(T::Failed.fmt(l, &[&err]));
            return;
        }
        self.roms.cards.retain(|c| c.volume_key != volume_key);
        self.roms.match_caches.remove(volume_key);
        if self.roms.active_card_volume() == Some(volume_key) {
            self.roms.active_scope = RomsScope::AllCards;
            self.roms.in_content = false;
            self.roms.sidebar_sel = 0;
        } else {
            let max_sb = self.roms.sidebar_items().len().saturating_sub(1);
            self.roms.sidebar_sel = self.roms.sidebar_sel.min(max_sb);
        }
        let max_tool = self.roms.tool_actions().len().saturating_sub(1);
        self.roms.tool_sel = self.roms.tool_sel.min(max_tool);
        self.refresh_asset_state();
        self.rebuild_roms_games(None);
        self.want_visible_rom_icons();
        let l = self.lang();
        self.toast(T::RomsRemoveOfflineDoneToast.fmt(l, &[name]));
        self.revision += 1;
        self.start_roms_disk_load(false);
    }

    pub(super) fn clear_all_offline_rom_cards(&mut self) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            return;
        }
        let targets: Vec<String> = self
            .roms
            .cards
            .iter()
            .filter(|c| !c.online && !self.mounted_volumes.is_volume_mounted(&c.volume_key))
            .map(|c| c.volume_key.clone())
            .collect();
        if targets.is_empty() {
            self.toast(self.t(T::RomsNoOfflineCardsToast));
            return;
        }
        let mut removed = 0usize;
        let mut removed_set: HashSet<String> = HashSet::new();
        for vk in &targets {
            match local_assets::remove_volume_index(&self.library, vk, &self.mounted_volumes) {
                Ok(_) => {
                    removed += 1;
                    removed_set.insert(vk.clone());
                }
                Err(err) => {
                    let l = self.lang();
                    self.toast(T::Failed.fmt(l, &[&err]));
                    break;
                }
            }
        }
        if removed == 0 {
            return;
        }
        let was_tools = self.roms.showing_tools_pane();
        self.roms.cards.retain(|c| !removed_set.contains(&c.volume_key));
        for vk in &removed_set {
            self.roms.match_caches.remove(vk);
        }
        if self
            .roms
            .active_card_volume()
            .is_some_and(|vk| removed_set.contains(vk))
        {
            self.roms.active_scope = RomsScope::AllCards;
        }
        let items = self.roms.sidebar_items();
        if was_tools {
            self.roms.sidebar_sel = items
                .iter()
                .position(|i| *i == RomsSidebarItem::Tools)
                .unwrap_or(0);
        } else {
            self.roms.sidebar_sel = self.roms.sidebar_sel.min(items.len().saturating_sub(1));
        }
        let max_tool = self.roms.tool_actions().len().saturating_sub(1);
        self.roms.tool_sel = self.roms.tool_sel.min(max_tool);
        self.refresh_asset_state();
        self.rebuild_roms_games(None);
        self.want_visible_rom_icons();
        let l = self.lang();
        self.toast(T::RomsClearOfflineDoneToast.fmt(l, &[&removed.to_string()]));
        self.revision += 1;
        self.start_roms_disk_load(false);
    }

    pub(super) fn start_roms_scan(&mut self, mode: ScanMode, target_volume: Option<String>) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            return;
        }

        let kind = if mode == ScanMode::Deep {
            RomsJobKind::DeepScan
        } else {
            RomsJobKind::FastScan
        };
        self.roms.active_job = Some(kind);
        self.roms.job_progress = None;
        self.roms.job_stage = Some(RomsJobStage::ScanCard { files_visited: 0 });
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        self.roms.worker_cancel = Some(cancel);
        let (tx, rx) = mpsc::channel();
        self.roms.worker_rx = Some(rx);

        let prefix = self.prefix.clone();
        let rules = self.roms.rules.clone();
        let index_version = self.roms.index_version.clone();
        let index_source = self.roms.index_source;
        let installed_apps = self.local_asset_apps();
        let offline_msg = self.t(T::RomsCardOfflineToast).to_string();
        let no_roots_msg = self.t(T::AssetsScanNoRoots).to_string();
        self.revision += 1;
        let l = self.lang();
        self.toast(if mode == ScanMode::Deep {
            T::RomsDeepScanStarted.get(l)
        } else {
            T::RomsFastScanStarted.get(l)
        });

        std::thread::spawn(move || {
            let mounted = MountedVolumes::detect();
            let tx_prog = tx.clone();
            let tx_mat = tx.clone();
            let (snapshot, materialize, error) = run_roms_scan_work(
                &prefix,
                rules,
                index_version,
                index_source,
                &installed_apps,
                mounted,
                target_volume.as_deref(),
                mode,
                &offline_msg,
                &no_roots_msg,
                &cancel_bg,
                &mut |p| {
                    let _ = tx_prog.send(RomsWorkerMsg::Progress(p.clone()));
                },
                &mut |done, total| {
                    let _ = tx_mat.send(RomsWorkerMsg::Stage(RomsJobStage::MaterializeShells {
                        done,
                        total,
                    }));
                },
            );
            let _ = tx.send(RomsWorkerMsg::Done {
                kind,
                snapshot,
                rules_changed: false,
                materialize,
                error,
            });
        });
    }

    /// Polled every frame in `App::update` to drain background disk loads, sync/scan updates,
    /// and auto-launch games whose on-demand Store install just completed.
    pub(super) fn poll_roms(&mut self) {
        if let Some(at) = self.roms.init_celebrate_at {
            if self.time - at >= ROMS_CELEBRATE_HOLD + ROMS_REVEAL_DUR {
                self.roms.init_celebrate_at = None;
                self.roms.welcome_init_active = false;
                self.revision += 1;
            }
        }
        if let Some(rx) = &self.roms.disk_load_rx {
            match rx.try_recv() {
                Ok(snap) => {
                    self.roms.disk_load_rx = None;
                    self.apply_roms_disk_snapshot(snap);
                    if std::mem::take(&mut self.roms.disk_reload_queued) {
                        self.start_roms_disk_load(false);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.roms.disk_load_rx = None;
                }
            }
        }
        let mut msgs = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.roms.worker_rx {
            loop {
                match rx.try_recv() {
                    Ok(m) => msgs.push(m),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.roms.worker_rx = None;
            self.roms.worker_cancel = None;
            self.roms.active_job = None;
            self.roms.job_progress = None;
            self.roms.job_stage = None;
            self.revision += 1;
        }
        for msg in msgs {
            match msg {
                RomsWorkerMsg::Stage(st) => {
                    self.roms.job_stage = Some(st);
                    self.revision += 1;
                }
                RomsWorkerMsg::Progress(p) => {
                    self.roms.job_stage = Some(match p.phase {
                        ScanPhase::IndexingFiles => RomsJobStage::ScanCard {
                            files_visited: p.files_visited,
                        },
                        ScanPhase::Matching => RomsJobStage::MatchRoms {
                            checked: p.files_checked,
                            total: p.files_total.max(p.files_visited),
                            found: p.matches_found,
                        },
                    });
                    self.roms.job_progress = Some(p);
                    self.revision += 1;
                }
                RomsWorkerMsg::Done {
                    kind,
                    snapshot,
                    rules_changed,
                    materialize,
                    error,
                } => {
                    self.roms.worker_rx = None;
                    self.roms.worker_cancel = None;
                    self.roms.active_job = None;
                    self.roms.job_progress = None;
                    self.roms.job_stage = None;
                    self.apply_roms_disk_snapshot(snapshot);
                    let touched_shells = materialize.touched_shells();
                    if touched_shells > 0 {
                        self.store.refresh_origins_async();
                        self.force_apps_refresh();
                    }
                    let l = self.lang();
                    if let Some(err) = error {
                        self.roms.welcome_init_active = false;
                        self.roms.init_celebrate_at = None;
                        self.toast(T::Failed.fmt(l, &[&err]));
                    } else {
                        match kind {
                            RomsJobKind::AutoInit => {
                                let count = self.roms.playable_games_count();
                                if self.roms.welcome_init_active {
                                    // Trigger Beat 3 (celebration) -> Beat 4 (sidebar slide-in reveal).
                                    self.roms.init_celebrate_at = Some(self.time);
                                    self.roms.init_celebrate_count = count;
                                    self.ui_sound(Sfx::Confirm);
                                    if !self.roms.showing_tools_pane() && !self.roms.games.is_empty() {
                                        self.roms.in_content = true;
                                        self.roms.game_sel = 0;
                                    }
                                } else if count > 0 {
                                    self.toast(T::RomsAutoInitDoneToast.fmt(l, &[&count.to_string()]));
                                    if !self.roms.showing_tools_pane() && !self.roms.games.is_empty() {
                                        self.roms.in_content = true;
                                        self.roms.game_sel = 0;
                                    }
                                } else {
                                    self.toast(T::RomsAutoInitEmptyToast.get(l));
                                }
                            }
                            RomsJobKind::FastScan | RomsJobKind::DeepScan => {
                                let count = self.roms.total_unique_games();
                                if touched_shells > 0 {
                                    self.toast(T::RomsMaterializeDoneToast.fmt(
                                        l,
                                        &[&touched_shells.to_string(), &count.to_string()],
                                    ));
                                } else {
                                    self.toast(T::RomsScanDoneToast.fmt(l, &[&count.to_string()]));
                                }
                            }
                            RomsJobKind::UpdateIndex => {
                                let count = self.roms.total_unique_games();
                                if touched_shells > 0 {
                                    self.toast(T::RomsMaterializeDoneToast.fmt(
                                        l,
                                        &[&touched_shells.to_string(), &count.to_string()],
                                    ));
                                } else if rules_changed {
                                    let uniq = self.roms.rules.unique_game_count();
                                    self.toast(T::RomsSyncDoneToast.fmt(l, &[&uniq.to_string()]));
                                }
                            }
                        }
                    }
                    self.revision += 1;
                }
            }
        }

        // Poll manual single-game Store icon fetch (`使用商店素材作为图标`).
        if let Some(rx) = &self.roms.icon_fetch_rx {
            match rx.try_recv() {
                Ok((id, result)) => {
                    self.roms.icon_fetch_rx = None;
                    if self.roms.icon_fetching_id.as_deref() == Some(id.as_str()) {
                        self.roms.icon_fetching_id = None;
                    }
                    let l = self.lang();
                    match result {
                        Ok(icon_path) => {
                            if let Some(fk) = self
                                .roms
                                .find_row_by_id(&id)
                                .and_then(Self::rom_file_key_for_game)
                            {
                                if self.roms.overrides.custom_cover_for(&fk).is_some() {
                                    if let Ok((next_ov, ())) =
                                        rom_overrides::update(&self.prefix, |ov| {
                                            ov.remove_custom_cover(&fk);
                                        })
                                    {
                                        self.roms.overrides = next_ov;
                                    }
                                }
                            }
                            self.roms.cover_evictions.push(icon_path);
                            if let Some(origin) = self.store.origins.get_mut(&id) {
                                origin.prefer_store_icon = true;
                            }
                            self.store.refresh_origins_async();
                            self.force_apps_refresh();
                            self.apps_revision += 1;
                            self.toast(T::RomUseStoreIconDone.get(l));
                        }
                        Err(err) => {
                            self.toast(T::Failed.fmt(l, &[&err]));
                        }
                    }
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.roms.icon_fetch_rx = None;
                    self.roms.icon_fetching_id = None;
                    self.revision += 1;
                }
            }
        }

        if let Some(rx) = &self.roms.direct_launch_rx {
            match rx.try_recv() {
                Ok((id, Ok(installed_id))) => {
                    self.roms.direct_launch_rx = None;
                    if let Some(pending) = self.roms.pending_launch.as_mut() {
                        if pending.id == id && pending.phase == PendingRomLaunchPhase::Provisioning {
                            pending.id = installed_id;
                            pending.phase = PendingRomLaunchPhase::WaitingAppsRefresh;
                        }
                    }
                    self.force_apps_refresh();
                    self.revision += 1;
                }
                Ok((id, Err(err))) => {
                    self.roms.direct_launch_rx = None;
                    if self.roms.pending_launch.as_ref().is_some_and(|p| {
                        p.id == id && p.phase == PendingRomLaunchPhase::Provisioning
                    }) {
                        self.roms.pending_launch = None;
                        self.rebuild_roms_games(None);
                    }
                    let l = self.lang();
                    self.toast(T::Failed.fmt(l, &[&err]));
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.roms.direct_launch_rx = None;
                    if self
                        .roms
                        .pending_launch
                        .as_ref()
                        .is_some_and(|p| p.phase == PendingRomLaunchPhase::Provisioning)
                    {
                        self.roms.pending_launch = None;
                        self.rebuild_roms_games(None);
                    }
                    self.revision += 1;
                }
            }
        }

        // Poll background batch save discovery (`RomsToolAction::ImportSaves`).
        if let Some(rx) = &self.roms.save_scan_rx {
            match rx.try_recv() {
                Ok(candidates) => {
                    self.roms.save_scan_rx = None;
                    self.on_batch_save_scan_done(candidates);
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.roms.save_scan_rx = None;
                    self.revision += 1;
                }
            }
        }
        // Poll background batch save import worker.
        if let Some(rx) = &self.roms.save_import_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.roms.save_import_rx = None;
                    let l = self.lang();
                    match result {
                        Ok(summary) => {
                            let imported = summary.total_imported().to_string();
                            let backed = summary.imported_with_backup.to_string();
                            if !summary.failed.is_empty() && summary.total_imported() == 0 {
                                let first_err = &summary.failed[0].1;
                                self.toast(T::Failed.fmt(l, &[first_err]));
                            } else {
                                self.toast(T::RomsImportBatchDoneToast.fmt(l, &[&imported, &backed]));
                            }
                            if let Some(id) = self.app_id.clone() {
                                self.refresh_detail_save_for(&id);
                            }
                        }
                        Err(err) => {
                            self.toast(T::Failed.fmt(l, &[&err]));
                        }
                    }
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.roms.save_import_rx = None;
                    self.revision += 1;
                }
            }
        }

        // Handle pending on-demand install/update/provisioning -> auto-launch once the forced
        // post-install app rescan has finished updating `self.apps` and `self.runtimes`.
        if self.roms.pending_launch.as_ref().is_some_and(|p| {
            p.phase == PendingRomLaunchPhase::WaitingAppsRefresh
                && !self.apps_work
                && !self.apps_refresh_queued
        }) {
            let pending = self.roms.pending_launch.take().unwrap();
            if pending.id != pending.game.id {
                // A shared emulator runtime (`Kind::Runtime`) just finished installing.
                // Chain any remaining missing runtimes (e.g. extra `runtimes` deps) before launch;
                // once all runtimes exist, launch materialized shells directly or provision first.
                if let Some((next_repo, next_rid)) = self.next_missing_rom_runtime(&pending.game) {
                    self.start_install_missing_rom_runtime(pending.game, next_repo, next_rid);
                } else if self.apps.iter().any(|a| a.id() == pending.game.id) {
                    self.ensure_rom_app_bound_and_launch(&pending.game.id);
                } else {
                    self.direct_launch_rom_game(&pending.game);
                }
            } else if self.apps.iter().any(|a| a.id() == pending.id) {
                self.ensure_rom_app_bound_and_launch(&pending.id);
            }
        }
    }

    pub(super) fn on_rom_install_succeeded(&mut self, id: &str) {
        if let Some(pending) = self.roms.pending_launch.as_mut() {
            if pending.id == id && pending.phase == PendingRomLaunchPhase::Installing {
                pending.phase = PendingRomLaunchPhase::WaitingAppsRefresh;
            }
        }
    }

    pub(super) fn on_rom_install_cancelled(&mut self, id: &str) {
        if self
            .roms
            .pending_launch
            .as_ref()
            .is_some_and(|p| p.id == id && p.phase == PendingRomLaunchPhase::Installing)
        {
            self.roms.pending_launch = None;
            if self.roms.loaded {
                self.rebuild_roms_games(None);
            }
        }
    }

    pub(super) fn on_rom_install_failed(&mut self, id: &str) {
        if !self
            .roms
            .pending_launch
            .as_ref()
            .is_some_and(|p| p.id == id && p.phase == PendingRomLaunchPhase::Installing)
        {
            return;
        }
        let pending = self.roms.pending_launch.take().unwrap();
        if pending.upgrading && self.apps.iter().any(|a| a.id() == pending.id) {
            self.ensure_rom_app_bound_and_launch(&pending.id);
        } else if pending.game.can_direct_launch && pending.game.runtime_installed {
            self.direct_launch_rom_game(&pending.game);
        } else if self.roms.loaded {
            self.rebuild_roms_games(None);
        }
    }

    pub(super) fn on_roms_mounts_or_apps_changed(&mut self) {
        if self.roms.loaded {
            // Update playability/install badges in RAM immediately (0 ms), then refresh
            // card summaries & match caches off the UI thread.
            self.rebuild_roms_games(None);
            if self.page() == Page::Roms {
                self.want_visible_rom_icons();
            }
            self.start_roms_disk_load(false);
        } else if self.page() == Page::Roms {
            self.start_roms_disk_load(false);
        }
    }

    fn record_rom_played_in_memory(&mut self, id: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs().max(1));
        self.roms.played_times.insert(id.to_owned(), now);
    }

    fn ensure_rom_app_bound_and_launch(&mut self, id: &str) {
        if let Some(pkg) = self.apps.iter().find(|a| a.id() == id).cloned() {
            if self.app_playability.contains_key(id) {
                let _ = local_assets::bind_single_app_from_file_index(
                    &self.prefix,
                    &pkg.manifest,
                    &self.mounted_volumes,
                );
                self.refresh_asset_state();
            }
        }
        self.record_rom_played_in_memory(id);
        self.launch(id);
    }

    fn direct_launch_rom_game(&mut self, game: &RomGameRow) {
        if self.roms.direct_launch_rx.is_some() {
            self.toast(self.t(T::StoreWait));
            return;
        }
        let prefix = self.prefix.clone();
        let game_bg = game.clone();
        let cached_icon = self
            .store
            .art_path(game.device_icon_url.as_deref())
            .cloned();
        let mounted = self.mounted_volumes.clone();
        let (tx, rx) = mpsc::channel();
        self.roms.direct_launch_rx = Some(rx);
        self.roms.pending_launch = Some(PendingRomLaunch {
            id: game.id.clone(),
            game: game.clone(),
            upgrading: false,
            phase: PendingRomLaunchPhase::Provisioning,
        });
        self.rebuild_roms_games(Some(&game.id));
        self.revision += 1;
        let _ = std::thread::Builder::new()
            .name("roms-provision".into())
            .spawn(move || {
                let library = Library::new(prefix.clone());
                let store = Store::new(&library);
                let res = rom_catalog::provision_direct_launch_shell(
                    &prefix,
                    &library,
                    &store,
                    &game_bg,
                    cached_icon.as_deref(),
                    &mounted,
                );
                let _ = tx.send((game_bg.id, res));
            });
    }

    fn open_focused_rom_detail(&mut self) {
        if self.roms.is_add_manual_tile_focused() {
            self.ui_sound(Sfx::Confirm);
            self.open_manual_runtime_picker();
            return;
        }
        let Some(game) = self.roms.focused_game().cloned() else {
            return;
        };
        self.open_rom_game_detail(&game);
    }

    pub(super) fn open_rom_game_detail(&mut self, game: &RomGameRow) {
        if self
            .apps
            .iter()
            .any(|a| a.id() == game.id && !a.manifest.is_generic_rom_descriptor())
        {
            self.open_details(game.id.clone(), Kind::App);
            self.refresh_detail_save_for(&game.id);
            self.ui_sound(Sfx::Confirm);
            return;
        }
        // Always local-first: open offline-safe `Page::AppDetails` directly (never jumps to
        // a network-dependent `Page::StoreDetail` by default; users can press "View in Store" inside).
        self.open_pending_rom_details(game.clone());
        self.ui_sound(Sfx::Confirm);
    }

    pub(super) fn open_pending_rom_details(&mut self, game: RomGameRow) {
        let id = game.id.clone();
        self.app_id = Some(id.clone());
        self.roms.detail_game = Some(game);
        self.refresh_detail_save_for(&id);
        self.push(Page::AppDetails);
        self.focus.item = self
            .app_items()
            .iter()
            .position(|item| item.id != ItemId::None)
            .unwrap_or(1);
    }

    /// The unprovisioned generic/manual/additional-bound ROM currently shown on `Page::AppDetails`.
    /// Yields automatically once its per-ROM shell has been provisioned into `self.apps`,
    /// and prefers the freshest row from `all_cards_scope_games` / `manual_games` so live
    /// download or card state transitions update immediately.
    pub(crate) fn selected_pending_rom(&self) -> Option<&RomGameRow> {
        if self.selected_app().is_some() {
            return None;
        }
        let id = self.app_id.as_deref()?;
        let fallback = self.roms.detail_game.as_ref().filter(|g| g.id == id)?;
        self.roms.find_row_by_id(id).or(Some(fallback))
    }

    fn rom_runtime_job_id(game: &RomGameRow) -> Option<String> {
        game.runner_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| game.runner.as_deref().and_then(runtime_id_for_runner))
    }

    pub(crate) fn pending_rom_can_start(&self) -> bool {
        let Some(game) = self.selected_pending_rom() else {
            return false;
        };
        let rt_busy = Self::rom_runtime_job_id(game)
            .is_some_and(|rid| self.store.job_for_id(&rid).is_some())
            || self.store.job_for_id(&game.id).is_some();
        let provisioning = self
            .roms
            .pending_launch
            .as_ref()
            .is_some_and(|p| p.game.id == game.id);
        !rt_busy
            && !provisioning
            && matches!(
                game.state,
                RomGameState::ReadyDirectLaunch
                    | RomGameState::NeedPrepare
                    | RomGameState::ReadyInstalled
            )
    }

    pub(super) fn rom_platform_label(&self, plat: Option<&str>) -> Option<String> {
        let key = plat?.trim();
        if key.is_empty() {
            return None;
        }
        let lc = self.lang_code();
        let reg = gizlet_base::platforms::current();
        if let Some(entry) = reg.resolve(key) {
            return Some(entry.display_name(lc).to_owned());
        }
        crate::assets::platform(key)
            .map(|pl| pl.display_name(self.lang()).to_owned())
            .or_else(|| Some(key.to_ascii_uppercase()))
    }

    fn rom_runtime_label(game: &RomGameRow) -> Option<String> {
        let runner = game.runner.as_deref()?.trim();
        if runner.is_empty() {
            return None;
        }
        let name = runner.rsplit('/').next().unwrap_or(runner);
        let core = game
            .args
            .windows(2)
            .find(|w| w[0] == "--core")
            .map(|w| w[1].trim())
            .filter(|s| !s.is_empty());
        Some(match core {
            Some(c) => format!("{name} ({c})"),
            None => name.to_owned(),
        })
    }

    /// Appends the unified `本地 ROM` management section for any local ROM game
    /// (both installed apps in `package_items` and unprovisioned rows in `pending_rom_items`).
    /// Strictly enforces zero negative rules: automatic Store matches never expose a detach action.
    pub(super) fn append_rom_local_section(&self, items: &mut Vec<Item>, game: &RomGameRow) {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();

        let source_tuple = rom_catalog::primary_rom_source_for_game(game);
        let (zip_entry, zip_entry_b64) = if let Some(s) = &game.manual_source {
            (s.zip_entry.clone(), s.zip_entry_b64.clone())
        } else if let Some(s) = &game.exact_source {
            (s.zip_entry.clone(), s.zip_entry_b64.clone())
        } else if let Some(s) = &game.generic_source {
            (s.zip_entry.clone(), s.zip_entry_b64.clone())
        } else {
            (None, None)
        };
        let file_key = source_tuple.map(|(vk, path, ze)| {
            rom_overrides::rom_file_key(vk, path, ze, zip_entry_b64.as_deref())
        });
        let rel_path = match zip_entry.as_deref().filter(|e| !e.trim().is_empty()) {
            Some(entry) if !game.primary_path.is_empty() => format!("{}#{entry}", game.primary_path),
            _ => game.primary_path.clone(),
        };
        let cached_save = self
            .roms
            .detail_save
            .as_ref()
            .filter(|(id, _)| id == &game.id)
            .and_then(|(_, opt)| opt.as_ref());

        let is_additional = game
            .exact_source
            .as_ref()
            .is_some_and(|s| s.is_additional_binding);
        let is_generic = game.generic_source.is_some();
        let is_manual = game.manual_source.is_some();
        let has_video = self.resolve_rom_video(game).is_some();
        let has_store_repo = !game.repo.trim().is_empty();
        let has_any_row = !rel_path.is_empty()
            || (!self.kids && (file_key.is_some() || has_store_repo))
            || has_video
            || cached_save.is_some()
            || is_manual;
        if !has_any_row {
            return;
        }

        items.push(Item::section(t(T::RomsLocalRomSection)));
        if !rel_path.is_empty() {
            let file_loc = if game.primary_card_name.trim().is_empty() {
                rel_path
            } else {
                format!("{} · {rel_path}", game.primary_card_name)
            };
            items.push(Item::info(t(T::RomsDetailFile), file_loc));
        }

        if has_video {
            items.push(Item::new(
                ItemId::RomPreviewVideo,
                t(T::RomPreviewVideo),
                ItemValue::Button,
            ));
        }

        if !self.kids && has_store_repo {
            if self.roms.icon_fetching_id.as_deref() == Some(game.id.as_str()) {
                items.push(Item::new(
                    ItemId::None,
                    t(T::RomUseStoreIconBusy),
                    ItemValue::Busy,
                ));
            } else {
                items.push(Item::new(
                    ItemId::RomUseStoreIcon {
                        id: game.id.clone(),
                        repo: game.repo.clone(),
                    },
                    t(T::RomUseStoreIcon),
                    ItemValue::Button,
                ));
            }
            if !self.pages.contains(&Page::StoreDetail) {
                items.push(Item::new(
                    ItemId::RomOpenStorePage(game.repo.clone()),
                    t(T::RomOpenStorePage),
                    ItemValue::Button,
                ));
            }
        }

        if !self.kids {
            if let (Some(fk), Some((vk, path, _))) = (file_key.as_ref(), source_tuple) {
                if self.mounted_volumes.is_volume_mounted(vk) {
                    items.push(Item::new(
                        ItemId::RomPickCover {
                            file_key: fk.clone(),
                            app_id: game.id.clone(),
                            volume_key: vk.to_owned(),
                            rom_rel: path.to_owned(),
                        },
                        t(T::RomPickCover),
                        ItemValue::Button,
                    ));
                    if self.roms.overrides.custom_cover_for(fk).is_some()
                        || self
                            .store
                            .origins
                            .get(&game.id)
                            .is_some_and(|o| o.prefer_store_icon)
                    {
                        items.push(Item::new(
                            ItemId::RomClearCover {
                                file_key: fk.clone(),
                                app_id: game.id.clone(),
                            },
                            t(T::RomClearCover),
                            ItemValue::Button,
                        ));
                    }
                }
                if is_generic {
                    if let Some(plat) = game.platform.as_deref().filter(|p| !p.trim().is_empty()) {
                        items.push(Item::new(
                            ItemId::RomMatchPicker {
                                file_key: fk.clone(),
                                platform: plat.to_owned(),
                                old_app_id: game.id.clone(),
                                volume_key: vk.to_owned(),
                                display_path: path.to_owned(),
                                zip_entry: zip_entry.clone(),
                                zip_entry_b64: zip_entry_b64.clone(),
                                current_title: game.name_for(self.lang_code()).to_owned(),
                            },
                            t(T::RomsMatchStore),
                            ItemValue::Button,
                        ));
                    }
                } else if is_additional {
                    if let Some(plat) = game.platform.as_deref().filter(|p| !p.trim().is_empty()) {
                        items.push(Item::new(
                            ItemId::RomMatchPicker {
                                file_key: fk.clone(),
                                platform: plat.to_owned(),
                                old_app_id: game.id.clone(),
                                volume_key: vk.to_owned(),
                                display_path: path.to_owned(),
                                zip_entry: zip_entry.clone(),
                                zip_entry_b64: zip_entry_b64.clone(),
                                current_title: game.name_for(self.lang_code()).to_owned(),
                            },
                            t(T::RomsMatchChange),
                            ItemValue::Button,
                        ));
                    }
                    items.push(Item::new(
                        ItemId::RomClearAdditionalBinding {
                            file_key: fk.clone(),
                            app_id: game.id.clone(),
                        },
                        t(T::RomsMatchClear),
                        ItemValue::Button,
                    ));
                }

                items.push(Item::new(
                    ItemId::RomRename {
                        file_key: fk.clone(),
                        app_id: game.id.clone(),
                        is_manual,
                    },
                    t(T::RomsRename),
                    ItemValue::Button,
                ));
            }
        }

        if let Some(cand) = cached_save {
            let fname = cand
                .source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("save");
            let sz = super::human_size(cand.source_size);
            if cand.state == SaveImportState::AlreadySynced {
                items.push(Item::info(
                    t(T::RomsImportSaveSynced),
                    format!("{fname} · {sz}"),
                ));
            } else {
                items.push(Item::new(
                    ItemId::RomImportSaveSingle(game.id.clone()),
                    format!("{} · {fname} ({sz})", t(T::RomsImportSaveSingle)),
                    ItemValue::Button,
                ));
            }
        }

        if is_manual && !self.kids {
            items.push(Item::new(
                ItemId::RomRemoveManual(game.id.clone()),
                t(T::RomsManualRemove),
                ItemValue::Button,
            ));
        }
    }

    pub(super) fn pending_rom_items(&self, game: &RomGameRow) -> Vec<Item> {
        let l = self.lang();
        let t = |k: T| k.get(l).to_string();
        let title = game.name_for(self.lang_code());
        let platform_label = self.rom_platform_label(game.platform.as_deref());
        let heading = match platform_label.as_deref() {
            Some(plat) => format!("{title} · {plat}"),
            None => title.to_owned(),
        };
        let mut items = vec![Item::section(heading)];

        let active_job = self.store.job_for_id(&game.id).or_else(|| {
            Self::rom_runtime_job_id(game).and_then(|rid| self.store.job_for_id(&rid))
        });
        let provisioning = self
            .roms
            .pending_launch
            .as_ref()
            .is_some_and(|p| p.game.id == game.id);

        if let Some((job, status)) = active_job {
            items.push(Item::new(ItemId::None, status.label(l), ItemValue::Busy));
            if job.can_cancel && !job.cancelling {
                items.push(Item::new(
                    ItemId::RomDetailCancel(job.id.clone()),
                    t(T::StoreCancelDownload),
                    ItemValue::Button,
                ));
            }
        } else if provisioning {
            items.push(Item::new(ItemId::None, t(T::StorePreparing), ItemValue::Busy));
        } else {
            match game.state {
                RomGameState::ReadyDirectLaunch | RomGameState::ReadyInstalled => {
                    items.push(Item::new(
                        ItemId::RomDetailActivate,
                        t(T::Open),
                        ItemValue::Button,
                    ));
                }
                RomGameState::NeedPrepare => {
                    items.push(Item::new(
                        ItemId::RomDetailActivate,
                        t(T::RomsActionPrepare),
                        ItemValue::Button,
                    ));
                    items.push(Item::notice(
                        t(T::RomsStatePrepare),
                        t(T::RomsDetailPrepareNote),
                    ));
                }
                RomGameState::CardOffline => {
                    items.push(Item::notice(
                        t(T::RomsStateOffline),
                        T::RomsInsertCardToast.fmt(l, &[&game.primary_card_name]),
                    ));
                }
                RomGameState::MissingSlots => {
                    let slots = game.missing_slot_names.join(", ");
                    items.push(Item::notice(
                        t(T::RomsStateMissing),
                        T::RomsMissingSlotsToast.fmt(l, &[&slots]),
                    ));
                }
                RomGameState::Installing => {
                    items.push(Item::new(ItemId::None, t(T::StorePreparing), ItemValue::Busy));
                }
            }
        }

        self.append_rom_local_section(&mut items, game);

        items.push(Item::section(t(T::PackageAbout)));
        if let Some(plat) = platform_label {
            items.push(Item::info(t(T::FilterPlatform), plat));
        }
        if let Some(rt) = Self::rom_runtime_label(game) {
            items.push(Item::info(t(T::StoreRuntime), rt));
        }
        items.push(Item::info(t(T::PackageSource), t(T::RomsDetailLocalSource)));
        items.push(Item::info(t(T::PackageId), &game.id));
        items
    }

    #[allow(clippy::too_many_arguments)]
    fn open_rom_detail_by_meta(
        &mut self,
        id: &str,
        repo: &str,
        name: &str,
        names: &BTreeMap<String, String>,
        tags: &[String],
        platform: Option<&str>,
        color: Option<&str>,
        device_icon_url: Option<&str>,
    ) {
        if self
            .apps
            .iter()
            .any(|a| a.id() == id && !a.manifest.is_generic_rom_descriptor())
        {
            self.open_details(id.to_owned(), Kind::App);
            self.ui_sound(Sfx::Confirm);
            return;
        }
        if repo.trim().is_empty() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let summary = Summary {
            repo: repo.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            names: names.clone(),
            description: None,
            descriptions: BTreeMap::new(),
            kind: "app".into(),
            category: Some("game".into()),
            tags: tags.to_vec(),
            color: color.map(ToOwned::to_owned),
            license: None,
            device_icon_url: device_icon_url.map(ToOwned::to_owned),
            device_cover_url: None,
            version: None,
            created_at: None,
            updated_at: None,
            downloads: 0,
            marks: Vec::new(),
            awesome: false,
            curated: false,
            hero: false,
            rating: Rating::default(),
            likes: 0,
            comments: 0,
            fame: 0,
            share_url: None,
            visibility: "listed".into(),
            channels: None,
            capabilities: None,
            platform: platform.map(ToOwned::to_owned),
            requires_local_assets: true,
            permissions: Vec::new(),
        };
        self.store.open(repo, Some(summary));
        self.push(Page::StoreDetail);
        self.ui_sound(Sfx::Confirm);
    }

    fn activate_focused_rom_game(&mut self) {
        let Some(game) = self.roms.focused_game().cloned() else {
            return;
        };
        self.activate_rom_game(game);
    }

    /// Finds the first missing `(store_repo, runtime_id)` among `runner` and `runtimes`.
    fn first_missing_runtime_spec(
        &self,
        runner: Option<&str>,
        runner_id: Option<&str>,
        runtimes: &[String],
    ) -> Option<(String, String)> {
        let installed = self.cached_installed_runtime_specs();
        let check = |spec: &str, id_hint: Option<&str>| -> Option<(String, String)> {
            let trimmed = spec.trim();
            if trimmed.is_empty() {
                return None;
            }
            let rid = id_hint
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| runtime_id_for_runner(trimmed));
            let present = installed.contains(&trimmed.to_ascii_lowercase())
                || rid
                    .as_deref()
                    .is_some_and(|r| installed.contains(&r.to_ascii_lowercase()));
            if present {
                return None;
            }
            rid.map(|r| (trimmed.to_owned(), r))
        };
        if let Some(r) = runner {
            if let Some(missing) = check(r, runner_id) {
                return Some(missing);
            }
        }
        for rt in runtimes {
            if let Some(missing) = check(rt, None) {
                return Some(missing);
            }
        }
        None
    }

    pub(super) fn next_missing_rom_runtime(&self, game: &RomGameRow) -> Option<(String, String)> {
        if let Some(missing) = self.first_missing_runtime_spec(
            game.runner.as_deref(),
            game.runner_id.as_deref(),
            &game.runtimes,
        ) {
            return Some(missing);
        }
        if let Some(app) = self.apps.iter().find(|a| a.id() == game.id) {
            return self.first_missing_runtime_spec(
                app.manifest.runner.as_deref(),
                game.runner_id.as_deref(),
                &app.manifest.runtimes,
            );
        }
        None
    }

    fn start_install_missing_rom_runtime(
        &mut self,
        game: RomGameRow,
        rt_repo: String,
        rt_id: String,
    ) {
        let l = self.lang();
        let name = game.name_for(self.lang_code()).to_string();
        if !self.snapshot.as_ref().is_some_and(|s| s.has_network()) {
            self.toast(self.t(T::RomsOfflineNeedNetToast));
            self.ui_sound(Sfx::Edge);
            return;
        }
        if rt_repo.trim().is_empty() || !rt_repo.contains('/') {
            self.toast(self.t(T::RomsOfflineNeedNetToast));
            self.ui_sound(Sfx::Edge);
            return;
        }
        match self
            .store
            .install(&rt_repo, &rt_id, &name, Kind::Runtime, Channel::Stable)
        {
            Ok(n) if n > 0 => {
                let focus_id = game.id.clone();
                self.roms.pending_launch = Some(PendingRomLaunch {
                    id: rt_id,
                    game,
                    upgrading: false,
                    phase: PendingRomLaunchPhase::Installing,
                });
                self.rebuild_roms_games(Some(&focus_id));
                self.toast(T::RomsPreparingLaunchToast.fmt(l, &[&name]));
                self.ui_sound(Sfx::Confirm);
                self.revision += 1;
            }
            Ok(_) => {
                self.toast(self.t(T::StoreWait));
                self.ui_sound(Sfx::Edge);
            }
            Err(err) => {
                self.toast(T::Failed.fmt(l, &[&err.to_string()]));
                self.ui_sound(Sfx::Edge);
            }
        }
    }

    /// Intercepts launches of installed pure ROM shells from Home / Library / AppDetails when
    /// one or more declared runtimes (`runner` or `runtimes`) are not yet installed, routing
    /// them through the Store runtime-preparation flow instead of failing with missing runtime.
    pub(super) fn maybe_prepare_missing_rom_runtime_for_app(
        &mut self,
        app: &gizlet_packages::apps::App,
    ) -> bool {
        if !app.is_pure_rom_shell() {
            return false;
        }
        let rom_row = self.roms.find_row_by_id(app.id()).cloned();
        let runner_id_hint = rom_row.as_ref().and_then(|r| r.runner_id.as_deref());
        let Some((rt_repo, rt_id)) = self.first_missing_runtime_spec(
            app.manifest.runner.as_deref(),
            runner_id_hint,
            &app.manifest.runtimes,
        ) else {
            return false;
        };
        let game = rom_row.unwrap_or_else(|| self.fallback_installed_rom_row(app));
        self.start_install_missing_rom_runtime(game, rt_repo, rt_id);
        true
    }

    pub(super) fn activate_rom_game(&mut self, game: RomGameRow) {
        let l = self.lang();
        let name = game.name_for(self.lang_code()).to_string();
        match game.state {
            RomGameState::Installing => {
                self.toast(self.t(T::StoreWait));
                self.ui_sound(Sfx::Edge);
            }
            RomGameState::CardOffline => {
                self.toast(T::RomsInsertCardToast.fmt(l, &[&game.primary_card_name]));
                self.ui_sound(Sfx::Edge);
            }
            RomGameState::MissingSlots => {
                let slots = game.missing_slot_names.join(", ");
                self.toast(T::RomsMissingSlotsToast.fmt(l, &[&slots]));
                self.ui_sound(Sfx::Edge);
            }
            RomGameState::ReadyInstalled => {
                let online = self.snapshot.as_ref().is_some_and(|s| s.has_network());
                let managed_by_index = self
                    .store
                    .origins
                    .get(&game.id)
                    .is_some_and(|o| o.managed_by_rom_index)
                    || self.apps.iter().any(|a| {
                        a.id() == game.id
                            && (a.is_pure_rom_shell()
                                || a.manifest.version == gizlet_packages::rom_catalog::DIRECT_LAUNCH_VERSION)
                    });
                // Non-ROM apps (e.g. Ports) still follow Store updates; ROM shells are updated
                // exclusively via `rom-index` and launch directly offline with zero Store checks.
                if online && !managed_by_index && game.generic_source.is_none() && !game.repo.trim().is_empty() {
                    if let Some(update) = self.store.update_for(&game.id).cloned() {
                        if matches!(self.store.upgrade(&update, &name), Ok(n) if n > 0) {
                            self.roms.pending_launch = Some(PendingRomLaunch {
                                id: game.id.clone(),
                                game: game.clone(),
                                upgrading: true,
                                phase: PendingRomLaunchPhase::Installing,
                            });
                            self.rebuild_roms_games(Some(&game.id));
                            self.toast(T::RomsUpdatingLaunchToast.fmt(l, &[&name]));
                            self.ui_sound(Sfx::Confirm);
                            self.revision += 1;
                            return;
                        }
                    }
                }
                self.ui_sound(Sfx::Confirm);
                self.ensure_rom_app_bound_and_launch(&game.id);
            }
            RomGameState::ReadyDirectLaunch | RomGameState::NeedPrepare => {
                let is_pure_rom_plat = game
                    .platform
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|p| {
                        !p.is_empty()
                            && !matches!(
                                p.to_ascii_lowercase().as_str(),
                                "native" | "port" | "portmaster"
                            )
                    });
                if game.generic_source.is_some()
                    || game.manual_source.is_some()
                    || (is_pure_rom_plat && game.can_direct_launch)
                {
                    if game.state == RomGameState::ReadyDirectLaunch {
                        self.ui_sound(Sfx::Confirm);
                        self.direct_launch_rom_game(&game);
                    } else if let Some((rt_repo, rt_id)) = self.next_missing_rom_runtime(&game) {
                        self.start_install_missing_rom_runtime(game, rt_repo, rt_id);
                    } else if self.apps.iter().any(|a| a.id() == game.id) {
                        self.ui_sound(Sfx::Confirm);
                        self.ensure_rom_app_bound_and_launch(&game.id);
                    } else {
                        self.toast(self.t(T::RomsOfflineNeedNetToast));
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }
                let online = self.snapshot.as_ref().is_some_and(|s| s.has_network());
                if online {
                    match self
                        .store
                        .install(&game.repo, &game.id, &name, Kind::App, Channel::Stable)
                    {
                        Ok(n) if n > 0 => {
                            self.roms.pending_launch = Some(PendingRomLaunch {
                                id: game.id.clone(),
                                game: game.clone(),
                                upgrading: false,
                                phase: PendingRomLaunchPhase::Installing,
                            });
                            self.rebuild_roms_games(Some(&game.id));
                            self.toast(T::RomsPreparingLaunchToast.fmt(l, &[&name]));
                            self.ui_sound(Sfx::Confirm);
                            self.revision += 1;
                        }
                        Ok(_) => {
                            self.toast(self.t(T::StoreWait));
                            self.ui_sound(Sfx::Edge);
                        }
                        Err(_) if game.state == RomGameState::ReadyDirectLaunch => {
                            self.ui_sound(Sfx::Confirm);
                            self.direct_launch_rom_game(&game);
                        }
                        Err(err) => {
                            self.toast(T::Failed.fmt(l, &[&err.to_string()]));
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                } else if game.state == RomGameState::ReadyDirectLaunch {
                    self.ui_sound(Sfx::Confirm);
                    self.direct_launch_rom_game(&game);
                } else {
                    self.toast(self.t(T::RomsOfflineNeedNetToast));
                    self.ui_sound(Sfx::Edge);
                }
            }
        }
    }

    pub(super) fn switch_roms_platform(&mut self, delta: i32) {
        let n = self.roms.platforms.len();
        if n <= 1 {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let cur = self.roms.platform_idx.min(n - 1) as i32;
        self.roms.platform_idx = (cur + delta).rem_euclid(n as i32) as usize;
        self.apply_roms_platform_filter(None);
        self.roms.game_sel = 0;
        self.roms.moved = self.time;
        self.want_visible_rom_icons();
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    pub(super) fn roms_page_input(&mut self, actions: &[Action]) {
        if self.roms_in_welcome_cover() {
            for &a in actions {
                match a {
                    Action::L => return self.switch_module(-1),
                    Action::R => return self.switch_module(1),
                    Action::Up => return self.enter_top_nav_focus(),
                    Action::A | Action::Start => {
                        if !self.roms.busy() && self.roms.init_celebrate_at.is_none() {
                            self.ui_sound(Sfx::Confirm);
                            self.start_roms_auto_init(None);
                        }
                    }
                    Action::B => {
                        if self.roms.busy() {
                            if let Some(cancel) = &self.roms.worker_cancel {
                                cancel.store(true, Ordering::Release);
                                self.roms.welcome_init_active = false;
                                self.toast(self.t(T::Cancel));
                            }
                        } else if self.roms.init_celebrate_at.is_some() {
                            // Fast-forward celebration straight into the revealed library.
                            self.roms.init_celebrate_at = None;
                            self.roms.welcome_init_active = false;
                            self.revision += 1;
                        } else {
                            self.go_module(super::NavModule::Home, -1.0);
                            self.ui_sound(Sfx::Back);
                        }
                    }
                    Action::Left | Action::Right | Action::Down | Action::L2 | Action::R2 | Action::X => {
                        self.ui_sound(Sfx::Edge);
                    }
                    _ => {}
                }
            }
            return;
        }
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 => {
                    if self.roms.showing_tools_pane() {
                        self.ui_sound(Sfx::Edge);
                    } else {
                        self.switch_roms_platform(-1);
                    }
                    return;
                }
                Action::R2 => {
                    if self.roms.showing_tools_pane() {
                        self.ui_sound(Sfx::Edge);
                    } else {
                        self.switch_roms_platform(1);
                    }
                    return;
                }
                Action::X => {
                    if self.roms_can_filter() {
                        return self.open_drawer(super::Drawer::RomsFilter);
                    }
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::Y => {
                    if self.roms_can_add_manual() {
                        self.ui_sound(Sfx::Confirm);
                        self.open_manual_runtime_picker();
                    } else if self.roms_can_remove_offline_card() {
                        self.prompt_remove_focused_offline_rom_card();
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }
                _ => {}
            }

            if !self.roms.in_content {
                let items = self.roms.sidebar_items();
                let n = items.len();
                match a {
                    Action::Up => {
                        if self.roms.sidebar_sel == 0 {
                            self.enter_top_nav_focus();
                        } else {
                            self.roms.sidebar_sel -= 1;
                            self.on_roms_sidebar_focus_changed();
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, -0.35);
                        }
                    }
                    Action::Down => {
                        if self.roms.sidebar_sel + 1 < n {
                            self.roms.sidebar_sel += 1;
                            self.on_roms_sidebar_focus_changed();
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, -0.35);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::Right => {
                        if self.roms.showing_tools_pane() {
                            self.roms.in_content = true;
                            let max_tool = self.roms.tool_actions().len().saturating_sub(1);
                            self.roms.tool_sel = self.roms.tool_sel.min(max_tool);
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.35);
                        } else if !self.roms.games.is_empty() || self.roms_empty_action().is_some() {
                            self.roms.in_content = true;
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.35);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::A | Action::Start => {
                        match self.roms.focused_sidebar_item() {
                            RomsSidebarItem::AllCards | RomsSidebarItem::Card(_) | RomsSidebarItem::Manual => {
                                if !self.roms.games.is_empty() {
                                    self.roms.in_content = true;
                                    self.roms.moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound_at(Sfx::Move, 0.35);
                                } else if self.roms_empty_action().is_some() {
                                    self.roms.in_content = true;
                                    self.roms.moved = self.time;
                                    self.activate_roms_empty_action();
                                } else {
                                    self.ui_sound(Sfx::Edge);
                                }
                            }
                            RomsSidebarItem::Tools => {
                                self.roms.in_content = true;
                                let max_tool = self.roms.tool_actions().len().saturating_sub(1);
                                self.roms.tool_sel = self.roms.tool_sel.min(max_tool);
                                self.roms.moved = self.time;
                                self.revision += 1;
                                self.ui_sound_at(Sfx::Move, 0.35);
                            }
                        }
                    }
                    Action::B => {
                        if self.roms.busy() {
                            if let Some(cancel) = &self.roms.worker_cancel {
                                cancel.store(true, Ordering::Release);
                                self.toast(self.t(T::Cancel));
                            }
                        } else {
                            self.go_module(super::NavModule::Home, -1.0);
                            self.ui_sound(Sfx::Back);
                        }
                    }
                    _ => {}
                }
            } else if self.roms.showing_tools_pane() {
                let total = self.roms.tool_actions().len();
                match a {
                    Action::Up => {
                        if self.roms.tool_sel == 0 {
                            self.enter_top_nav_focus();
                        } else {
                            self.roms.tool_sel -= 1;
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        }
                    }
                    Action::Down => {
                        if self.roms.tool_sel + 1 < total {
                            self.roms.tool_sel += 1;
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::Left | Action::B => {
                        self.roms.in_content = false;
                        self.roms.moved = self.time;
                        self.revision += 1;
                        self.ui_sound(if a == Action::B { Sfx::Back } else { Sfx::Move });
                    }
                    Action::A | Action::Start => match self.roms.focused_tool_action() {
                        RomsToolAction::UpdateIndex => self.start_roms_update_index(true),
                        RomsToolAction::FastScan => self.start_roms_scan(ScanMode::Fast, None),
                        RomsToolAction::DeepScan => self.start_roms_scan(ScanMode::Deep, None),
                        RomsToolAction::ImportSaves => self.start_batch_save_scan(),
                        RomsToolAction::CoverSource => {
                            self.settings.rom_cover_source = match self.settings.rom_cover_source {
                                RomCoverSource::LocalFirst => RomCoverSource::StoreFirst,
                                RomCoverSource::StoreFirst => RomCoverSource::LocalFirst,
                            };
                            self.save();
                            self.revision += 1;
                            self.ui_sound(Sfx::Confirm);
                        }
                        RomsToolAction::LocalVideos => {
                            self.settings.rom_local_videos = !self.settings.rom_local_videos;
                            self.save();
                            self.revision += 1;
                            self.ui_sound(Sfx::Confirm);
                        }
                        RomsToolAction::ClearOfflineCards => {
                            self.prompt_clear_all_offline_rom_cards();
                        }
                    },
                    _ => {}
                }
            } else if self.roms.games.is_empty() {
                match a {
                    Action::Up => self.enter_sub_or_top_nav(),
                    Action::Left => {
                        self.roms.in_content = false;
                        self.roms.sidebar_sel = self.roms.sidebar_index_for_active_scope();
                        self.roms.moved = self.time;
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, -0.35);
                    }
                    Action::B => {
                        if self.roms.busy() {
                            if let Some(cancel) = &self.roms.worker_cancel {
                                cancel.store(true, Ordering::Release);
                                self.toast(self.t(T::Cancel));
                            }
                        } else {
                            self.roms.in_content = false;
                            self.roms.sidebar_sel = self.roms.sidebar_index_for_active_scope();
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound(Sfx::Back);
                        }
                    }
                    Action::A | Action::Start => {
                        self.activate_roms_empty_action();
                    }
                    Action::Down | Action::Right => {
                        self.ui_sound(Sfx::Edge);
                    }
                    _ => {}
                }
            } else {
                let n = self.roms.grid_tile_count();
                let cols = self.roms.grid_cols.get().max(1);
                match a {
                    Action::Up => {
                        if self.roms.game_sel < cols {
                            self.enter_sub_or_top_nav();
                        } else {
                            self.roms.game_sel -= cols;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        }
                    }
                    Action::Down => {
                        let cur_row = self.roms.game_sel / cols;
                        let total_rows = n.div_ceil(cols);
                        if cur_row + 1 < total_rows {
                            self.roms.game_sel = (self.roms.game_sel + cols).min(n - 1);
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::Left => {
                        if n == 0 || self.roms.game_sel % cols == 0 {
                            self.roms.in_content = false;
                            self.roms.sidebar_sel = self.roms.sidebar_index_for_active_scope();
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, -0.35);
                        } else {
                            self.roms.game_sel -= 1;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, -0.15);
                        }
                    }
                    Action::Right => {
                        if self.roms.game_sel + 1 < n {
                            self.roms.game_sel += 1;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.25);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::B => {
                        self.roms.in_content = false;
                        self.roms.sidebar_sel = self.roms.sidebar_index_for_active_scope();
                        self.roms.moved = self.time;
                        self.revision += 1;
                        self.ui_sound(Sfx::Back);
                    }
                    Action::A => {
                        self.open_focused_rom_detail();
                    }
                    Action::Start => {
                        if self.roms.is_add_manual_tile_focused() {
                            self.ui_sound(Sfx::Confirm);
                            self.open_manual_runtime_picker();
                        } else {
                            self.activate_focused_rom_game();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn on_roms_sidebar_focus_changed(&mut self) {
        if self.roms.showing_tools_pane() {
            self.roms.tool_sel = 0;
            self.want_visible_rom_icons();
            return;
        }
        let next_scope = match self.roms.focused_sidebar_item() {
            RomsSidebarItem::AllCards => Some(RomsScope::AllCards),
            RomsSidebarItem::Card(i) => self
                .roms
                .cards
                .get(i)
                .map(|c| RomsScope::Card(c.volume_key.clone())),
            RomsSidebarItem::Manual => Some(RomsScope::Manual),
            RomsSidebarItem::Tools => None,
        };
        if let Some(scope) = next_scope {
            if self.roms.active_scope != scope {
                self.roms.active_scope = scope;
                self.roms.game_sel = 0;
                self.rebuild_roms_scope(None);
                self.want_visible_rom_icons();
            } else {
                // Returning from Tools to the previously selected scope restores cover downloads.
                self.want_visible_rom_icons();
            }
        }
    }

    // =========================================================================
    // T#329 Additional Binding (`Page::RomMatchPicker`), Rename, Manual Tab,
    // and T#337 Legacy Battery Save Discovery & Import
    // =========================================================================

    /// Refreshes the cached single-game legacy save candidate for `Page::AppDetails`.
    pub(super) fn refresh_detail_save_for(&mut self, app_id: &str) {
        let Some(row) = self.roms.find_row_by_id(app_id).cloned() else {
            self.roms.detail_save = None;
            return;
        };
        let mut cache = rom_saves::DirCache::default();
        let cand = rom_saves::discover_save_for_game(
            &self.prefix,
            self.library.profile(),
            &self.mounted_volumes,
            &row,
            self.lang_code(),
            &mut cache,
        );
        self.roms.detail_save = Some((app_id.to_owned(), cand));
    }

    /// Persists a custom display title (or resets to default if empty) for a ROM.
    pub(super) fn apply_rom_rename(
        &mut self,
        file_key: &str,
        app_id: &str,
        is_manual: bool,
        new_title: &str,
    ) {
        let trimmed = new_title.trim();
        let fk = file_key.to_owned();
        let aid = app_id.to_owned();
        let title_owned = trimmed.to_owned();
        match rom_overrides::update(&self.prefix, |ov| {
            if is_manual {
                if let Some(m) = ov.manual_games.iter_mut().find(|m| m.id == aid) {
                    m.title = (!title_owned.is_empty()).then(|| title_owned.clone());
                }
            }
            ov.set_title(fk, title_owned);
        }) {
            Ok((next_ov, ())) => {
                self.roms.overrides = next_ov;
                self.rebuild_roms_games(Some(app_id));
                self.apps_revision += 1;
                self.revision += 1;
                self.toast(self.t(T::RomsRenamedToast));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    /// Opens `Page::RomMatchPicker` showing all unclaimed same-platform Store shells
    /// for an unmatched generic ROM or an existing user-attached Additional Binding.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_rom_match_picker(
        &mut self,
        file_key: String,
        platform: String,
        old_app_id: String,
        volume_key: String,
        display_path: String,
        zip_entry: Option<String>,
        zip_entry_b64: Option<String>,
        current_title: String,
    ) {
        let installed_ids: HashSet<String> = self
            .apps
            .iter()
            .filter(|a| !a.manifest.is_generic_rom_descriptor())
            .map(|a| a.id().to_owned())
            .collect();
        let current_target = self
            .roms
            .overrides
            .additional_binding_for(&file_key)
            .map(|b| b.id.as_str());
        let fname_for_match = display_path.clone();
        let zip_for_match = zip_entry.clone();
        let candidates = filter_unclaimed_picker_shells(
            &self.roms.rules.entries,
            &platform,
            &self.roms.occupied_game_ids,
            current_target,
            &installed_ids,
            self.lang_code(),
            |entry| {
                local_assets::rule_tree::filename_matches_game_title(
                    &fname_for_match,
                    zip_for_match.as_deref(),
                    &entry.id,
                    &entry.name,
                    &entry.names,
                )
            },
        );
        self.roms.picker = Some(RomMatchPickerState {
            file_key,
            platform,
            old_app_id,
            volume_key,
            display_path,
            zip_entry,
            zip_entry_b64,
            current_title,
            candidates,
        });
        self.redesign.search.picker_query.clear();
        self.redesign.search.picker_list_sel = 0;
        self.redesign.search.picker_index_key = (u64::MAX, self.lang());
        self.redesign.search.ime = crate::ime::Ime::default();
        self.redesign.search.focus_list = true;
        self.push(Page::RomMatchPicker);
        self.sync_search_indices();
        self.redesign.drawer = super::Drawer::Search;
        self.revision += 1;
        self.ui_sound(Sfx::Confirm);
    }

    /// Confirms the currently selected Store shell in `Page::RomMatchPicker`,
    /// saves the pure-positive `AdditionalBinding`, migrates any played generic saves,
    /// cleans up any redundant generic shell, and opens the target Store page/details.
    pub(super) fn confirm_rom_match_picker(&mut self) {
        let rows = self.picker_list_rows();
        if rows.is_empty() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let sel = self.redesign.search.picker_list_sel.min(rows.len() - 1);
        let chosen = rows[sel].candidate.clone();
        let Some(picker) = self.roms.picker.take() else {
            return;
        };
        let binding = AdditionalBinding {
            repo: chosen.repo.clone(),
            id: chosen.id.clone(),
            volume_key: Some(picker.volume_key.clone()),
            display_path: Some(picker.display_path.clone()),
            zip_entry: picker.zip_entry.clone(),
            zip_entry_b64: picker.zip_entry_b64.clone(),
        };
        let fk = picker.file_key.clone();
        let updated = match rom_overrides::update(&self.prefix, |ov| {
            ov.set_additional_binding(fk, binding);
        }) {
            Ok((ov, ())) => ov,
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
                self.roms.picker = Some(picker);
                return;
            }
        };
        self.roms.overrides = updated;

        // If the ROM previously ran under an installed generic shell (`io.gizlet.rom.*`),
        // migrate its battery saves to the newly bound Store shell's exact entry stem and
        // remove the now-redundant generic shell so Home doesn't keep a duplicate icon.
        if picker.old_app_id != chosen.id && picker.old_app_id.starts_with("io.gizlet.rom.") {
            let src_stem = self
                .roms
                .find_row_by_id(&picker.old_app_id)
                .and_then(|r| {
                    rom_catalog::resolve_rom_entry_stem(
                        r,
                        &picker.display_path,
                        picker.zip_entry.as_deref(),
                    )
                })
                .or_else(|| Some("game".to_owned()));
            let dst_stem = self
                .roms
                .rules
                .entries
                .iter()
                .find(|r| {
                    !r.generic
                        && r.id == chosen.id
                        && r.repo.eq_ignore_ascii_case(&chosen.repo)
                        && r.entry.is_some()
                })
                .or_else(|| {
                    self.roms
                        .rules
                        .entries
                        .iter()
                        .find(|r| !r.generic && r.id == chosen.id && r.entry.is_some())
                })
                .and_then(|r| r.entry.as_deref())
                .and_then(|entry| {
                    let fname = entry.rsplit('/').next().unwrap_or(entry);
                    rom_saves::rom_filename_stem(fname)
                })
                .or_else(|| Some("game".to_owned()));
            let (_, migration_errors) = rom_saves::migrate_saves_across_all_profiles(
                &self.library,
                &picker.old_app_id,
                &chosen.id,
                src_stem.as_deref(),
                dst_stem.as_deref(),
            );
            if migration_errors.is_empty() {
                if self.apps.iter().any(|a| a.id() == picker.old_app_id) {
                    let _ = self.library.remove(&picker.old_app_id);
                    self.force_apps_refresh();
                }
            } else {
                let reason = migration_errors
                    .iter()
                    .map(|(p, e)| format!("{p}: {e}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                self.toast(T::Failed.fmt(self.lang(), &[&reason]));
            }
        }

        // If the target Store shell is already installed, bind its primary slot immediately.
        if self.apps.iter().any(|a| a.id() == chosen.id) {
            let _ = local_assets::bind_rom_source_manual(
                &self.prefix,
                &chosen.id,
                &chosen.primary_slot,
                &picker.volume_key,
                &picker.display_path,
                picker.zip_entry.as_deref(),
                picker.zip_entry_b64.as_deref(),
                &self.mounted_volumes,
            );
            self.refresh_asset_state();
        }

        self.redesign.drawer = super::Drawer::None;
        self.rebuild_roms_games(Some(&chosen.id));

        // Pop `Page::RomMatchPicker` (and the old generic `Page::AppDetails` underneath).
        while matches!(self.page(), Page::RomMatchPicker | Page::AppDetails) && self.pages.len() > 1 {
            self.pages.pop();
        }

        if let Some(row) = self.roms.find_row_by_id(&chosen.id).cloned() {
            self.open_rom_game_detail(&row);
        } else {
            self.open_rom_detail_by_meta(
                &chosen.id,
                &chosen.repo,
                &chosen.name,
                &chosen.names,
                &[],
                Some(&chosen.platform),
                None,
                None,
            );
        }
        let l = self.lang();
        self.toast(T::RomsMatchBoundToast.fmt(l, &[&chosen.display_name]));
        self.revision += 1;
    }

    /// Removes a user-added positive `AdditionalBinding` (zero negative rules: simply deletes the entry).
    pub(super) fn clear_additional_binding(&mut self, file_key: &str, app_id: &str) {
        let fk = file_key.to_owned();
        let aid = app_id.to_owned();
        match rom_overrides::update(&self.prefix, |ov| {
            ov.remove_additional_binding(&fk);
            ov.remove_additional_binding_by_id(&aid);
        }) {
            Ok((ov, ())) => {
                self.roms.overrides = ov;
                if let Some(pkg) = self.apps.iter().find(|a| a.id() == app_id).cloned() {
                    if let Some(slot) = pkg.manifest.assets.iter().find(|a| {
                        a.kind == gizlet_packages::apps::AssetKind::File
                            && !a.name.to_ascii_lowercase().starts_with("bios")
                    }) {
                        let _ = local_assets::unbind(&self.library, app_id, &slot.name);
                        let _ = local_assets::bind_single_app_from_file_index(
                            &self.prefix,
                            &pkg.manifest,
                            &self.mounted_volumes,
                        );
                    }
                    self.refresh_asset_state();
                }
                self.rebuild_roms_games(None);
                if self.page() == Page::AppDetails && self.selected_app().is_none() {
                    self.roms.detail_game = None;
                    if self.pages.len() > 1 {
                        self.pages.pop();
                    }
                }
                self.toast(self.t(T::RomsMatchClearedToast));
                self.revision += 1;
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    /// Step 1 of the orthogonal `手动添加` workflow: pick emulator Runtime first.
    pub(super) fn open_manual_runtime_picker(&mut self) {
        if self.kids {
            return;
        }
        let l = self.lang();
        let lc = self.lang_code();
        let installed_specs = self.cached_installed_runtime_specs();
        let mut descs: Vec<&gizlet_packages::rom_catalog::RomRuleEntry> =
            rom_catalog::builtin_generic_descriptors().iter().collect();
        descs.sort_by(|a, b| {
            let a_inst = a
                .runner
                .as_deref()
                .is_some_and(|r| installed_specs.contains(&r.to_ascii_lowercase()))
                || a.runner_id
                    .as_deref()
                    .is_some_and(|r| installed_specs.contains(&r.to_ascii_lowercase()));
            let b_inst = b
                .runner
                .as_deref()
                .is_some_and(|r| installed_specs.contains(&r.to_ascii_lowercase()))
                || b.runner_id
                    .as_deref()
                    .is_some_and(|r| installed_specs.contains(&r.to_ascii_lowercase()));
            b_inst
                .cmp(&a_inst)
                .then_with(|| {
                    canonical_platform_order(a.platform.as_deref().unwrap_or("other"))
                        .cmp(&canonical_platform_order(b.platform.as_deref().unwrap_or("other")))
                })
                .then_with(|| a.name_for(lc).cmp(b.name_for(lc)))
        });

        let mut buttons = Vec::with_capacity(descs.len() + 1);
        for d in descs {
            let plat_name = self
                .rom_platform_label(d.platform.as_deref())
                .unwrap_or_else(|| d.name_for(lc).to_owned());
            let rt_summary = descriptor_runtime_label(d);
            let is_inst = d
                .runner
                .as_deref()
                .is_some_and(|r| installed_specs.contains(&r.to_ascii_lowercase()))
                || d.runner_id
                    .as_deref()
                    .is_some_and(|r| installed_specs.contains(&r.to_ascii_lowercase()));
            let tag = if is_inst {
                T::RomsManualInstalledTag.get(l)
            } else {
                T::RomsManualDownloadTag.get(l)
            };
            buttons.push((
                format!("{plat_name} · {rt_summary} · {tag}"),
                DialogAction::RomManualPickRuntime {
                    descriptor_id: d.id.clone(),
                },
            ));
        }
        buttons.push((T::Cancel.get(l).into(), DialogAction::Close));

        self.dialog = Some(Dialog {
            title: T::RomsManualPickRuntime.get(l).into(),
            details: Vec::new(),
            warning: None,
            buttons,
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    /// Step 1.5 of `手动添加`: choose storage card (auto-skipped if only 1 online card).
    pub(super) fn open_manual_card_or_file_browser(&mut self, descriptor_id: String) {
        self.mounted_volumes = MountedVolumes::detect();
        let vols = self.mounted_volumes.scannable_volumes(&self.prefix);
        let l = self.lang();
        if vols.is_empty() {
            self.toast(T::RomsManualNoCardsToast.get(l));
            return;
        }
        if vols.len() == 1 {
            let v = &vols[0];
            let start = self.manual_browser_start_dir(&descriptor_id, &v.mount_root);
            self.open_manual_file_browser(descriptor_id, v.key.clone(), start, false, 0);
            return;
        }
        let mut buttons: Vec<(String, DialogAction)> = vols
            .iter()
            .map(|v| {
                let lbl = if v.label.trim().is_empty() {
                    v.key.clone()
                } else {
                    format!("{} ({})", v.label, v.mount_root.display())
                };
                (
                    lbl,
                    DialogAction::RomManualPickCard {
                        descriptor_id: descriptor_id.clone(),
                        volume_key: v.key.clone(),
                    },
                )
            })
            .collect();
        buttons.push((T::Cancel.get(l).into(), DialogAction::Close));
        self.dialog = Some(Dialog {
            title: T::RomsManualPickCard.get(l).into(),
            details: Vec::new(),
            warning: None,
            buttons,
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    pub(super) fn manual_browser_start_dir(&self, descriptor_id: &str, vol_root: &std::path::Path) -> PathBuf {
        let desc = rom_catalog::builtin_generic_descriptors()
            .iter()
            .find(|d| d.id == descriptor_id);
        if let Some(plat) = desc.and_then(|d| d.platform.as_deref()) {
            let reg = gizlet_base::platforms::current();
            for hint in reg.folder_hints(plat) {
                for base in [vol_root.join("roms"), vol_root.join("Roms"), vol_root.to_path_buf()] {
                    let cand = base.join(hint);
                    if cand.is_dir() {
                        return cand;
                    }
                }
            }
        }
        for fallback in ["roms", "Roms", "ROMS"] {
            let cand = vol_root.join(fallback);
            if cand.is_dir() {
                return cand;
            }
        }
        vol_root.to_path_buf()
    }

    /// Step 2 of `手动添加`: paginated extension-filtered directory browser inside one mounted card.
    pub(super) fn open_manual_file_browser(
        &mut self,
        descriptor_id: String,
        volume_key: String,
        dir: PathBuf,
        show_all: bool,
        page: usize,
    ) {
        const PAGE_SIZE: usize = 60;
        let l = self.lang();
        let Some(vol) = self
            .mounted_volumes
            .volumes
            .iter()
            .find(|v| v.key == volume_key)
            .cloned()
        else {
            self.toast(T::RomsManualNoCardsToast.get(l));
            return;
        };
        let Some(desc) = rom_catalog::builtin_generic_descriptors()
            .iter()
            .find(|d| d.id == descriptor_id)
        else {
            return;
        };
        let safe_dir = if dir.starts_with(&vol.mount_root) && dir.is_dir() {
            dir
        } else {
            vol.mount_root.clone()
        };
        let allow_transparent_zip = !desc.platform.as_deref().is_some_and(|p| {
            gizlet_base::platforms::current().preserves_rom_stem(p)
        });

        let mut buttons: Vec<(String, DialogAction)> = Vec::new();
        if safe_dir != vol.mount_root {
            if let Some(parent) = safe_dir.parent().filter(|p| p.starts_with(&vol.mount_root)) {
                buttons.push((
                    T::AssetBrowseParent.get(l).into(),
                    DialogAction::RomManualBrowse {
                        descriptor_id: descriptor_id.clone(),
                        volume_key: volume_key.clone(),
                        dir: parent.to_path_buf(),
                        show_all,
                        page: 0,
                    },
                ));
            }
        }
        let toggle_lbl = if show_all {
            T::RomsManualFilterSupported.get(l)
        } else {
            T::RomsManualShowAllFiles.get(l)
        };
        buttons.push((
            toggle_lbl.into(),
            DialogAction::RomManualBrowse {
                descriptor_id: descriptor_id.clone(),
                volume_key: volume_key.clone(),
                dir: safe_dir.clone(),
                show_all: !show_all,
                page: 0,
            },
        ));

        let mut entries: Vec<(bool, String, PathBuf)> = std::fs::read_dir(&safe_dir)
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
                    if local_assets::is_forbidden_dir_name(&name.to_ascii_lowercase()) {
                        return None;
                    }
                    Some((true, name, path))
                } else if ft.is_file() {
                    if show_all || file_matches_descriptor(&name, desc, allow_transparent_zip) {
                        Some((false, name, path))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));

        let total_pages = entries.len().div_ceil(PAGE_SIZE).max(1);
        let cur_page = page.min(total_pages - 1);
        let start_idx = cur_page * PAGE_SIZE;
        let end_idx = (start_idx + PAGE_SIZE).min(entries.len());

        if cur_page > 0 {
            buttons.push((
                T::RomsManualPrevPage.fmt(l, &[&cur_page.to_string(), &total_pages.to_string()]),
                DialogAction::RomManualBrowse {
                    descriptor_id: descriptor_id.clone(),
                    volume_key: volume_key.clone(),
                    dir: safe_dir.clone(),
                    show_all,
                    page: cur_page - 1,
                },
            ));
        }

        for (is_dir, name, path) in &entries[start_idx..end_idx] {
            if *is_dir {
                buttons.push((
                    format!("{name}/"),
                    DialogAction::RomManualBrowse {
                        descriptor_id: descriptor_id.clone(),
                        volume_key: volume_key.clone(),
                        dir: path.clone(),
                        show_all,
                        page: 0,
                    },
                ));
            } else {
                buttons.push((
                    name.clone(),
                    DialogAction::RomManualSelectFile {
                        descriptor_id: descriptor_id.clone(),
                        volume_key: volume_key.clone(),
                        path: path.clone(),
                    },
                ));
            }
        }

        if cur_page + 1 < total_pages {
            buttons.push((
                T::RomsManualNextPage.fmt(
                    l,
                    &[&(cur_page + 2).to_string(), &total_pages.to_string()],
                ),
                DialogAction::RomManualBrowse {
                    descriptor_id: descriptor_id.clone(),
                    volume_key: volume_key.clone(),
                    dir: safe_dir.clone(),
                    show_all,
                    page: cur_page + 1,
                },
            ));
        }
        buttons.push((T::Cancel.get(l).into(), DialogAction::Close));

        let base_title = safe_dir
            .strip_prefix(&vol.mount_root)
            .ok()
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .map(|r| format!("{} / {r}", vol.label))
            .unwrap_or_else(|| {
                if vol.label.trim().is_empty() {
                    T::RomsManualPickFile.get(l).into()
                } else {
                    vol.label.clone()
                }
            });
        let rel_title = if total_pages > 1 {
            format!("{base_title} ({}/{total_pages})", cur_page + 1)
        } else {
            base_title
        };
        self.dialog = Some(Dialog {
            title: rel_title,
            details: Vec::new(),
            warning: None,
            buttons,
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    /// Finalizes creating an orthogonal manual ROM game entry in `rom-overrides.json`.
    pub(super) fn create_manual_rom_game(
        &mut self,
        descriptor_id: &str,
        volume_key: &str,
        path: &std::path::Path,
    ) {
        let l = self.lang();
        let Some(desc) = rom_catalog::builtin_generic_descriptors()
            .iter()
            .find(|d| d.id == descriptor_id)
        else {
            return;
        };
        let Some(vol) = self
            .mounted_volumes
            .volumes
            .iter()
            .find(|v| v.key == volume_key)
            .cloned()
        else {
            self.toast(T::RomsManualNoCardsToast.get(l));
            return;
        };
        let Ok(canonical) = std::fs::canonicalize(path) else {
            self.toast(T::Failed.fmt(l, &[&path.display().to_string()]));
            return;
        };
        let resolve_root = local_assets::file_index::load_volume_file_index(&self.prefix, &vol.key)
            .map(|fi| local_assets::resolve_file_index_root(&vol, &fi))
            .unwrap_or_else(|| vol.mount_root.clone());
        let Ok(rel) = canonical
            .strip_prefix(&resolve_root)
            .or_else(|_| canonical.strip_prefix(&vol.mount_root))
        else {
            self.toast(T::RomsManualNoCardsToast.get(l));
            return;
        };
        let display_path = rel.to_string_lossy().replace('\\', "/");

        let plat = desc.platform.as_deref().unwrap_or("other");
        let keeps_zip_intact = gizlet_base::platforms::current().preserves_rom_stem(plat)
            || descriptor_extensions(desc).iter().any(|e| e == ".zip");
        let allowed_exts: BTreeSet<String> = descriptor_extensions(desc).into_iter().collect();
        let (zip_entry, zip_entry_b64) =
            match local_assets::inspect_single_rom_zip(&canonical, &allowed_exts, keeps_zip_intact)
            {
                Ok(pair) => pair,
                Err(err) => {
                    self.toast(T::Failed.fmt(l, &[&err]));
                    return;
                }
            };

        let runner = desc.runner.clone().unwrap_or_default();
        let runner_id = desc
            .runner_id
            .clone()
            .or_else(|| runtime_id_for_runner(&runner));
        let manual_id = rom_overrides::manual_rom_synthetic_id(
            plat,
            &runner,
            &desc.args,
            volume_key,
            &display_path,
            zip_entry.as_deref(),
            zip_entry_b64.as_deref(),
        );
        let entry = ManualRomEntry {
            id: manual_id.clone(),
            platform: plat.to_owned(),
            runner,
            runner_id,
            args: desc.args.clone(),
            entry: desc.entry.clone(),
            volume_key: volume_key.to_owned(),
            display_path: display_path.clone(),
            zip_entry,
            zip_entry_b64,
            title: None,
        };
        let title_display = entry.display_title();
        match rom_overrides::update(&self.prefix, |ov| {
            ov.upsert_manual_game(entry);
        }) {
            Ok((ov, ())) => {
                self.roms.overrides = ov;
                self.roms.active_scope = RomsScope::Manual;
                self.roms.sidebar_sel = self.roms.sidebar_index_for_active_scope();
                self.rebuild_roms_games(Some(&manual_id));
                self.roms.in_content = true;
                self.toast(T::RomsManualAddedToast.fmt(l, &[&title_display]));
                if let Some(row) = self.roms.find_row_by_id(&manual_id).cloned() {
                    self.open_rom_game_detail(&row);
                }
                self.revision += 1;
            }
            Err(err) => {
                self.toast(T::Failed.fmt(l, &[&err]));
            }
        }
    }

    pub(super) fn prompt_remove_manual_rom(&mut self, app_id: &str) {
        let l = self.lang();
        let title = self
            .roms
            .overrides
            .manual_game(app_id)
            .map(ManualRomEntry::display_title)
            .unwrap_or_else(|| app_id.to_owned());
        self.dialog = Some(Dialog {
            title: T::RomsManualRemove.get(l).into(),
            details: vec![DialogDetail {
                text: T::RomsManualRemoveConfirm.fmt(l, &[&title]),
                danger: false,
            }],
            warning: None,
            buttons: vec![
                (T::Cancel.get(l).into(), DialogAction::Close),
                (
                    T::RomsManualRemove.get(l).into(),
                    DialogAction::RomManualRemoveConfirm {
                        app_id: app_id.to_owned(),
                        title,
                    },
                ),
            ],
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    pub(super) fn remove_manual_rom(&mut self, app_id: &str, title: &str) {
        let aid = app_id.to_owned();
        match rom_overrides::update(&self.prefix, |ov| {
            ov.remove_manual_game(&aid);
        }) {
            Ok((ov, ())) => {
                self.roms.overrides = ov;
                if self.apps.iter().any(|a| a.id() == app_id) {
                    let _ = self.library.remove(app_id);
                    self.force_apps_refresh();
                }
                self.rebuild_roms_games(None);
                if self.page() == Page::AppDetails {
                    self.roms.detail_game = None;
                    if self.pages.len() > 1 {
                        self.pages.pop();
                    }
                }
                let l = self.lang();
                self.toast(T::RomsManualRemovedToast.fmt(l, &[title]));
                self.revision += 1;
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    /// Single-game T#337 legacy save import confirmation dialog.
    pub(super) fn open_single_save_import_dialog(&mut self, app_id: &str) {
        let l = self.lang();
        let Some(cand) = self
            .roms
            .detail_save
            .as_ref()
            .filter(|(id, _)| id == app_id)
            .and_then(|(_, opt)| opt.clone())
        else {
            self.toast(T::RomsImportBatchNoneToast.get(l));
            return;
        };
        if cand.state == SaveImportState::AlreadySynced {
            self.toast(T::RomsImportSaveSynced.get(l));
            return;
        }
        let fname = cand
            .source_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("save");
        let sz = super::human_size(cand.source_size);
        let (title, details, btn_lbl, mode) = if cand.state == SaveImportState::Conflict {
            (
                T::RomsImportSaveSingleConflictTitle.get(l).into(),
                vec![
                    DialogDetail {
                        text: format!("{fname} ({sz})"),
                        danger: false,
                    },
                    DialogDetail {
                        text: T::RomsImportSaveSingleConflictDesc.get(l).into(),
                        danger: true,
                    },
                ],
                T::RomsImportSaveSingleConfirmBtn.get(l).into(),
                SaveImportMode::AllWithBackup,
            )
        } else {
            (
                T::RomsImportSaveSingle.get(l).into(),
                vec![DialogDetail {
                    text: format!("{} · {fname} ({sz})", cand.game_title),
                    danger: false,
                }],
                T::RomsImportSaveSingle.get(l).into(),
                SaveImportMode::NewOnly,
            )
        };
        self.dialog = Some(Dialog {
            title,
            details,
            warning: None,
            buttons: vec![
                (T::Cancel.get(l).into(), DialogAction::Close),
                (
                    btn_lbl,
                    DialogAction::RomImportSaveSingleConfirm {
                        app_id: app_id.to_owned(),
                        mode,
                    },
                ),
            ],
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    pub(super) fn confirm_single_save_import(&mut self, app_id: &str, mode: SaveImportMode) {
        let l = self.lang();
        let Some(cand) = self
            .roms
            .detail_save
            .as_ref()
            .filter(|(id, _)| id == app_id)
            .and_then(|(_, opt)| opt.clone())
        else {
            return;
        };
        match rom_saves::import_one_for_profile(
            &self.library,
            self.library.profile(),
            &cand,
            mode,
        ) {
            Ok(SaveImportAction::ImportedNew) => {
                self.refresh_detail_save_for(app_id);
                self.toast(T::RomsImportSaveDoneToast.fmt(l, &[&cand.game_title]));
            }
            Ok(SaveImportAction::ImportedWithBackup) => {
                self.refresh_detail_save_for(app_id);
                self.toast(T::RomsImportSaveBackupToast.fmt(l, &[&cand.game_title]));
            }
            Ok(SaveImportAction::SkippedAlreadySynced) => {
                self.refresh_detail_save_for(app_id);
                self.toast(T::RomsImportSaveSynced.get(l));
            }
            Ok(SaveImportAction::SkippedConflict) => {
                self.refresh_detail_save_for(app_id);
                self.toast(T::RomsImportSaveSingleConflictTitle.get(l));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(l, &[&err]));
            }
        }
        self.revision += 1;
    }

    /// Background batch discovery across ALL automatic + manual ROMs (`RomsToolAction::ImportSaves`).
    pub(super) fn start_batch_save_scan(&mut self) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            return;
        }
        let prefix = self.prefix.clone();
        let profile_root = self.library.profile().to_path_buf();
        let mut games = self.roms.all_cards_scope_games.clone();
        games.extend(self.roms.manual_games.iter().cloned());
        let lang = self.lang_code().to_owned();
        let (tx, rx) = mpsc::channel();
        self.roms.save_scan_rx = Some(rx);
        self.revision += 1;
        let _ = std::thread::Builder::new()
            .name("roms-save-scan".into())
            .spawn(move || {
                let mounted = MountedVolumes::detect();
                let found = rom_saves::discover_saves_for_games(
                    &prefix,
                    &profile_root,
                    &mounted,
                    &games,
                    &lang,
                );
                let _ = tx.send(found);
            });
    }

    fn on_batch_save_scan_done(&mut self, candidates: Vec<SaveCandidate>) {
        let l = self.lang();
        let new_count = candidates
            .iter()
            .filter(|c| c.state == SaveImportState::New)
            .count();
        let conflict_count = candidates
            .iter()
            .filter(|c| c.state == SaveImportState::Conflict)
            .count();
        let synced_count = candidates
            .iter()
            .filter(|c| c.state == SaveImportState::AlreadySynced)
            .count();
        let actionable = new_count + conflict_count;
        if actionable == 0 {
            self.roms.pending_save_candidates.clear();
            if synced_count > 0 {
                self.toast(T::RomsImportSaveSynced.get(l));
            } else {
                self.toast(T::RomsImportBatchNoneToast.get(l));
            }
            return;
        }

        self.roms.pending_save_candidates = candidates;
        let mut details = Vec::new();
        if new_count > 0 {
            details.push(DialogDetail {
                text: format!("{}: {new_count}", T::RomsImportBatchNew.get(l)),
                danger: false,
            });
        }
        if conflict_count > 0 {
            details.push(DialogDetail {
                text: format!("{}: {conflict_count}", T::RomsImportBatchConflict.get(l)),
                danger: true,
            });
        }
        if synced_count > 0 {
            details.push(DialogDetail {
                text: format!("{}: {synced_count}", T::RomsImportBatchSynced.get(l)),
                danger: false,
            });
        }

        let mut buttons = vec![(T::Cancel.get(l).into(), DialogAction::Close)];
        if new_count > 0 {
            buttons.push((
                T::RomsImportBatchNewOnlyBtn.fmt(l, &[&new_count.to_string()]),
                DialogAction::RomImportSavesBatch {
                    mode: SaveImportMode::NewOnly,
                },
            ));
        }
        if conflict_count > 0 {
            buttons.push((
                T::RomsImportBatchAllBtn.fmt(l, &[&actionable.to_string()]),
                DialogAction::RomImportSavesBatch {
                    mode: SaveImportMode::AllWithBackup,
                },
            ));
        }

        self.dialog = Some(Dialog {
            title: T::RomsImportBatchTitle.fmt(l, &[&actionable.to_string()]),
            details,
            warning: None,
            buttons,
            focus: 0,
            opened: self.time,
        });
    }

    pub(super) fn start_batch_save_import(&mut self, mode: SaveImportMode) {
        if self.roms.save_import_rx.is_some() {
            return;
        }
        let candidates = std::mem::take(&mut self.roms.pending_save_candidates);
        if candidates.is_empty() {
            return;
        }
        let prefix = self.prefix.clone();
        let profile_root = self.library.profile().to_path_buf();
        let (tx, rx) = mpsc::channel();
        self.roms.save_import_rx = Some(rx);
        self.revision += 1;
        let _ = std::thread::Builder::new()
            .name("roms-save-import".into())
            .spawn(move || {
                let library = Library::new(prefix);
                let res = rom_saves::import_batch_for_profile(&library, &profile_root, &candidates, mode);
                let _ = tx.send(res);
            });
    }

    // =========================================================================
    // Local ROM Boxart, Preview Video, Cover Picker & On-Demand Store Icon
    // =========================================================================

    fn rom_file_key_for_game(game: &RomGameRow) -> Option<String> {
        let (vk, path, ze) = rom_catalog::primary_rom_source_for_game(game)?;
        let b64 = game
            .manual_source
            .as_ref()
            .and_then(|s| s.zip_entry_b64.as_deref())
            .or_else(|| game.exact_source.as_ref().and_then(|s| s.zip_entry_b64.as_deref()))
            .or_else(|| game.generic_source.as_ref().and_then(|s| s.zip_entry_b64.as_deref()));
        Some(rom_overrides::rom_file_key(vk, path, ze, b64))
    }

    fn online_volume_root(&self, volume_key: &str) -> Option<PathBuf> {
        self.mounted_volumes
            .volumes
            .iter()
            .find(|v| v.key == volume_key)
            .map(|v| v.mount_root.clone())
            .or_else(|| {
                self.roms
                    .cards
                    .iter()
                    .find(|c| c.online && c.volume_key == volume_key)
                    .and_then(|c| c.mount_root.clone())
            })
    }

    fn primary_online_volume_root(&self, game: &RomGameRow) -> Option<PathBuf> {
        if let Some((vk, _, _)) = rom_catalog::primary_rom_source_for_game(game) {
            if let Some(root) = self.online_volume_root(vk) {
                return Some(root);
            }
        }
        game.volume_keys
            .iter()
            .find_map(|vk| self.online_volume_root(vk))
    }

    /// Resolves local-only artwork for a ROM game (ZERO network URLs):
    /// 1. User's explicit custom local cover (`rom-overrides.json::custom_covers`) always wins if mounted.
    /// 2. `RomCoverSource::LocalFirst` (default): local card boxart -> installed `apps/<id>/icon.png`.
    /// 3. `RomCoverSource::StoreFirst`: installed `apps/<id>/icon.png` -> local card boxart.
    pub fn resolve_rom_art(&self, game: &RomGameRow) -> Option<ResolvedRomArt> {
        if let Some(fk) = Self::rom_file_key_for_game(game) {
            if let Some(custom) = self.roms.overrides.custom_cover_for(&fk) {
                if let Some(vol_root) = self.online_volume_root(&custom.volume_key) {
                    if gizlet_packages::local_assets::file_index::is_safe_relative_path(&custom.rel_path) {
                        return Some(ResolvedRomArt::LocalBoxArt {
                            path: vol_root.join(&custom.rel_path),
                            vol_root,
                        });
                    }
                }
            }
        }

        let local_boxart = game
            .local_media
            .as_ref()
            .and_then(|m| m.cover_rel.as_deref())
            .filter(|rel| gizlet_packages::local_assets::file_index::is_safe_relative_path(rel))
            .and_then(|rel| {
                let vol_root = self.primary_online_volume_root(game)?;
                Some(ResolvedRomArt::LocalBoxArt {
                    path: vol_root.join(rel),
                    vol_root,
                })
            });

        let app_icon = self
            .apps
            .iter()
            .find(|pkg| pkg.id() == game.id)
            .and_then(|pkg| pkg.icon_ref())
            .map(|(path, stamp)| ResolvedRomArt::AppIcon {
                path: path.to_path_buf(),
                stamp,
            });

        if self
            .store
            .origins
            .get(&game.id)
            .is_some_and(|o| o.prefer_store_icon)
        {
            return app_icon.or(local_boxart);
        }

        match self.settings.rom_cover_source {
            RomCoverSource::LocalFirst => local_boxart.or(app_icon),
            RomCoverSource::StoreFirst => app_icon.or(local_boxart),
        }
    }

    /// Unified local-only artwork resolver for any installed app (Home / Library / Kids / AppDetails).
    pub fn resolve_app_art(&self, pkg: &gizlet_packages::apps::App) -> Option<ResolvedRomArt> {
        if let Some(row) = self.roms.find_row_by_id(pkg.id()) {
            return self.resolve_rom_art(row);
        }
        pkg.icon_ref().map(|(path, stamp)| ResolvedRomArt::AppIcon {
            path: path.to_path_buf(),
            stamp,
        })
    }

    /// Resolves `(vol_root, video_path)` for a ROM game's local preview video on a mounted card.
    pub fn resolve_rom_video(&self, game: &RomGameRow) -> Option<(PathBuf, PathBuf)> {
        let rel = game
            .local_media
            .as_ref()?
            .video_rel
            .as_deref()
            .filter(|r| gizlet_packages::local_assets::file_index::is_safe_relative_path(r))?;
        let vol_root = self.primary_online_volume_root(game)?;
        Some((vol_root.clone(), vol_root.join(rel)))
    }

    /// Active ROM game shown on `Page::AppDetails` (either installed or pending).
    pub fn active_detail_rom_game(&self) -> Option<&RomGameRow> {
        if self.page() != Page::AppDetails {
            return None;
        }
        if let Some(id) = self.app_id.as_deref() {
            if let Some(row) = self.roms.find_row_by_id(id) {
                return Some(row);
            }
        }
        self.selected_pending_rom()
    }

    pub fn rom_video_fullscreen_open(&self) -> bool {
        self.page() == Page::AppDetails && self.roms.video_fullscreen.is_some()
    }

    pub(super) fn open_rom_video_fullscreen(&mut self) {
        let Some(game) = self.active_detail_rom_game().cloned() else {
            self.ui_sound(Sfx::Edge);
            return;
        };
        let Some((vol_root, path)) = self.resolve_rom_video(&game) else {
            self.ui_sound(Sfx::Edge);
            return;
        };
        self.roms.video_fullscreen = Some((vol_root, path));
        self.revision += 1;
        self.ui_sound(Sfx::Confirm);
    }

    pub fn drain_rom_cover_evictions(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.roms.cover_evictions)
    }

    /// Manually downloads ONE game's Store icon into `apps/<id>/icon.png` on user demand.
    pub(super) fn start_fetch_store_icon(&mut self, id: String, repo: String) {
        let l = self.lang();
        if !self.has_network() {
            self.toast(T::RomUseStoreIconOffline.get(l));
            self.ui_sound(Sfx::Edge);
            return;
        }
        if self.roms.icon_fetch_rx.is_some() {
            self.toast(self.t(T::StoreWait));
            self.ui_sound(Sfx::Edge);
            return;
        }
        // If this ROM has not been materialized into `apps/<id>/` yet, provision it first.
        if !self.apps.iter().any(|a| a.id() == id) {
            if let Some(game) = self.roms.find_row_by_id(&id).cloned() {
                let library = Library::new(self.prefix.clone());
                let store = Store::new(&library);
                let _ = rom_catalog::provision_direct_launch_shell(
                    &self.prefix,
                    &library,
                    &store,
                    &game,
                    None,
                    &self.mounted_volumes,
                );
                self.force_apps_refresh();
            }
        }
        let prefix = self.prefix.clone();
        let id_bg = id.clone();
        let (tx, rx) = mpsc::channel();
        self.roms.icon_fetching_id = Some(id);
        self.roms.icon_fetch_rx = Some(rx);
        self.revision += 1;
        self.ui_sound(Sfx::Confirm);
        let _ = std::thread::Builder::new()
            .name("rom-store-icon".into())
            .spawn(move || {
                let library = Library::new(prefix);
                let store = Store::new(&library);
                let res = store
                    .fetch_store_icon_into_app(&library, &id_bg, &repo)
                    .map_err(|e| e.to_string());
                let _ = tx.send((id_bg, res));
            });
    }

    /// Offline-safe Store page jump from `Page::AppDetails`: never breaks the page when offline.
    pub(super) fn open_rom_store_page_safe(&mut self, repo: &str) {
        let l = self.lang();
        if repo.trim().is_empty() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        if !self.has_network() {
            self.toast(T::RomOpenStorePageOffline.get(l));
            self.ui_sound(Sfx::Edge);
            return;
        }
        let summary = self.active_detail_rom_game().map(|game| Summary {
            repo: repo.to_owned(),
            id: game.id.clone(),
            name: game.name.clone(),
            names: game.names.clone(),
            description: None,
            descriptions: BTreeMap::new(),
            kind: "app".into(),
            category: Some("game".into()),
            tags: game.tags.clone(),
            color: game.color.clone(),
            license: None,
            device_icon_url: None,
            device_cover_url: None,
            version: None,
            created_at: None,
            updated_at: None,
            downloads: 0,
            marks: Vec::new(),
            awesome: false,
            curated: false,
            hero: false,
            rating: Rating::default(),
            likes: 0,
            comments: 0,
            fame: 0,
            share_url: None,
            visibility: "listed".into(),
            channels: None,
            capabilities: None,
            platform: game.platform.clone(),
            requires_local_assets: true,
            permissions: Vec::new(),
        });
        self.store.enter(self.boot_time());
        self.store.open(repo, summary);
        self.push(Page::StoreDetail);
        self.ui_sound(Sfx::Confirm);
    }

    /// Opens a volume-contained local image browser starting near the ROM's folder.
    pub(super) fn open_rom_cover_picker_for_rom(
        &mut self,
        file_key: String,
        app_id: String,
        volume_key: String,
        rom_rel: String,
    ) {
        let Some(vol_root) = self.online_volume_root(&volume_key) else {
            self.toast(self.t(T::RomsCardOfflineToast));
            self.ui_sound(Sfx::Edge);
            return;
        };
        let rom_dir = rom_rel
            .rsplit_once('/')
            .map(|(d, _)| vol_root.join(d))
            .filter(|p| p.starts_with(&vol_root) && p.is_dir())
            .unwrap_or_else(|| vol_root.clone());
        let start_dir = ["media", "images", "Imgs", "covers", "boxart"]
            .iter()
            .map(|sub| rom_dir.join(sub))
            .find(|p| p.starts_with(&vol_root) && p.is_dir())
            .unwrap_or(rom_dir);
        self.open_rom_cover_browser(file_key, app_id, volume_key, start_dir, 0);
    }

    pub(super) fn open_rom_cover_browser(
        &mut self,
        file_key: String,
        app_id: String,
        volume_key: String,
        dir: PathBuf,
        page: usize,
    ) {
        const PAGE_SIZE: usize = 60;
        let l = self.lang();
        let Some(vol_root) = self.online_volume_root(&volume_key) else {
            self.toast(T::RomsCardOfflineToast.get(l));
            return;
        };
        let safe_dir = if dir.starts_with(&vol_root) && dir.is_dir() {
            dir
        } else {
            vol_root.clone()
        };
        let mut buttons: Vec<(String, DialogAction)> = Vec::new();
        if safe_dir != vol_root {
            if let Some(parent) = safe_dir.parent().filter(|p| p.starts_with(&vol_root)) {
                buttons.push((
                    T::AssetBrowseParent.get(l).into(),
                    DialogAction::RomCoverBrowse {
                        file_key: file_key.clone(),
                        app_id: app_id.clone(),
                        volume_key: volume_key.clone(),
                        dir: parent.to_path_buf(),
                        page: 0,
                    },
                ));
            }
        }

        let mut entries: Vec<(bool, String, PathBuf)> = std::fs::read_dir(&safe_dir)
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
                    if local_assets::is_forbidden_dir_name(&name.to_ascii_lowercase()) {
                        return None;
                    }
                    Some((true, name, path))
                } else if ft.is_file() {
                    let lower = name.to_ascii_lowercase();
                    if !lower.ends_with(".p8.png")
                        && (lower.ends_with(".png")
                            || lower.ends_with(".jpg")
                            || lower.ends_with(".jpeg")
                            || lower.ends_with(".bmp"))
                    {
                        Some((false, name, path))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));

        let total_pages = entries.len().div_ceil(PAGE_SIZE).max(1);
        let cur_page = page.min(total_pages - 1);
        let start_idx = cur_page * PAGE_SIZE;
        let end_idx = (start_idx + PAGE_SIZE).min(entries.len());

        if cur_page > 0 {
            buttons.push((
                T::RomsManualPrevPage.fmt(l, &[&cur_page.to_string(), &total_pages.to_string()]),
                DialogAction::RomCoverBrowse {
                    file_key: file_key.clone(),
                    app_id: app_id.clone(),
                    volume_key: volume_key.clone(),
                    dir: safe_dir.clone(),
                    page: cur_page - 1,
                },
            ));
        }
        for (is_dir, name, path) in &entries[start_idx..end_idx] {
            if *is_dir {
                buttons.push((
                    format!("{name}/"),
                    DialogAction::RomCoverBrowse {
                        file_key: file_key.clone(),
                        app_id: app_id.clone(),
                        volume_key: volume_key.clone(),
                        dir: path.clone(),
                        page: 0,
                    },
                ));
            } else {
                buttons.push((
                    name.clone(),
                    DialogAction::RomCoverSelect {
                        file_key: file_key.clone(),
                        app_id: app_id.clone(),
                        volume_key: volume_key.clone(),
                        path: path.clone(),
                    },
                ));
            }
        }
        if cur_page + 1 < total_pages {
            buttons.push((
                T::RomsManualNextPage.fmt(
                    l,
                    &[&(cur_page + 2).to_string(), &total_pages.to_string()],
                ),
                DialogAction::RomCoverBrowse {
                    file_key: file_key.clone(),
                    app_id: app_id.clone(),
                    volume_key: volume_key.clone(),
                    dir: safe_dir.clone(),
                    page: cur_page + 1,
                },
            ));
        }
        buttons.push((T::Cancel.get(l).into(), DialogAction::Close));

        let details = if entries.is_empty() {
            vec![DialogDetail {
                text: T::RomCoverPickerEmpty.get(l).into(),
                danger: false,
            }]
        } else {
            Vec::new()
        };
        let rel_title = safe_dir
            .strip_prefix(&vol_root)
            .ok()
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .map(|r| format!("{} · /{r}", T::RomCoverPickerTitle.get(l)))
            .unwrap_or_else(|| T::RomCoverPickerTitle.get(l).into());
        self.dialog = Some(Dialog {
            title: rel_title,
            details,
            warning: None,
            buttons,
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    pub(super) fn apply_rom_custom_cover(
        &mut self,
        file_key: &str,
        app_id: &str,
        volume_key: &str,
        path: &std::path::Path,
    ) {
        let l = self.lang();
        let Some(vol_root) = self.online_volume_root(volume_key) else {
            self.toast(T::RomsCardOfflineToast.get(l));
            return;
        };
        if let Err(err) = rom_media::open_validated_cover(&vol_root, path) {
            self.toast(T::Failed.fmt(l, &[&err]));
            return;
        }
        let Ok(rel) = path.strip_prefix(&vol_root) else {
            self.toast(T::RomsCardOfflineToast.get(l));
            return;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if let Some(old) = self.roms.overrides.custom_cover_for(file_key) {
            if let Some(old_root) = self.online_volume_root(&old.volume_key) {
                self.roms.cover_evictions.push(old_root.join(&old.rel_path));
            }
        }
        self.roms.cover_evictions.push(path.to_path_buf());
        let fk = file_key.to_owned();
        let cover_ref = CustomCoverRef {
            volume_key: volume_key.to_owned(),
            rel_path: rel_str,
        };
        match rom_overrides::update(&self.prefix, |ov| {
            ov.set_custom_cover(fk, cover_ref);
        }) {
            Ok((next_ov, ())) => {
                self.roms.overrides = next_ov;
                if let Some(origin) = self.store.origins.get_mut(app_id) {
                    if origin.prefer_store_icon {
                        origin.prefer_store_icon = false;
                        let _ = self
                            .store
                            .store()
                            .set_prefer_store_icon(&self.library, app_id, false);
                        self.store.refresh_origins_async();
                    }
                }
                self.rebuild_roms_games(Some(app_id));
                self.apps_revision += 1;
                self.revision += 1;
                self.toast(T::RomCoverSavedToast.get(l));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(l, &[&err]));
            }
        }
    }

    pub(super) fn clear_rom_custom_cover(&mut self, file_key: &str, app_id: &str) {
        let l = self.lang();
        if let Some(old) = self.roms.overrides.custom_cover_for(file_key) {
            if let Some(old_root) = self.online_volume_root(&old.volume_key) {
                self.roms.cover_evictions.push(old_root.join(&old.rel_path));
            }
        }
        let fk = file_key.to_owned();
        match rom_overrides::update(&self.prefix, |ov| {
            ov.remove_custom_cover(&fk);
        }) {
            Ok((next_ov, ())) => {
                self.roms.overrides = next_ov;
                if let Some(origin) = self.store.origins.get_mut(app_id) {
                    if origin.prefer_store_icon {
                        origin.prefer_store_icon = false;
                        let _ = self
                            .store
                            .store()
                            .set_prefer_store_icon(&self.library, app_id, false);
                        self.store.refresh_origins_async();
                    }
                }
                self.rebuild_roms_games(Some(app_id));
                self.apps_revision += 1;
                self.revision += 1;
                self.toast(T::RomCoverClearedToast.get(l));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(l, &[&err]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_packages::apps::{App as InstalledApp, Manifest, RuntimeUsage};
    use std::path::PathBuf;

    fn fake_pkg(id: &str, name: &str, platform: &str, kind: &str) -> InstalledApp {
        fake_pkg_assets(id, name, platform, kind, false)
    }

    fn fake_pkg_assets(
        id: &str,
        name: &str,
        platform: &str,
        kind: &str,
        requires_local_assets: bool,
    ) -> InstalledApp {
        let json = if kind == "runtime" {
            serde_json::json!({
                "schema": 3,
                "id": id,
                "name": name,
                "version": "1.0.0",
                "kind": "runtime",
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "entry": "bin/run",
                "rootfs": "rootfs.sqfs",
            })
        } else if requires_local_assets {
            serde_json::json!({
                "schema": 5,
                "id": id,
                "name": name,
                "version": "1.0.0",
                "kind": kind,
                "platform": platform,
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "entry": "bin/app",
                "assets": [{
                    "name": "rom",
                    "kind": "file",
                    "mount": "rom/game.bin",
                    "download": false,
                    "required": true,
                }],
            })
        } else {
            serde_json::json!({
                "schema": 1,
                "id": id,
                "name": name,
                "version": "1.0.0",
                "kind": kind,
                "platform": platform,
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "entry": "bin/app",
            })
        };
        InstalledApp {
            dir: PathBuf::from("/tmp").join(id),
            manifest: Manifest::parse(&json.to_string()).unwrap(),
            installed: std::time::SystemTime::UNIX_EPOCH,
            icon_path: None,
            icon_stamp: None,
            volume_key: "tf1".into(),
            volume_label: "TF1".into(),
            pending_gzl: None,
            pending_gzl_stamp: None,
        }
    }

    #[test]
    fn installed_port_and_sideloaded_emulator_stay_visible_in_my_roms_and_kids_mode() {
        let prefix = std::env::temp_dir().join(format!("gizlet-roms-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);

        let port = fake_pkg_assets("io.gizlet.port.celeste", "Celeste Port", "port", "app", true);
        let nes = fake_pkg_assets("io.gizlet.nes.sideload", "Homebrew NES", "nes", "app", true);
        let self_contained_port =
            fake_pkg_assets("io.gizlet.port.freeware", "Freeware Port", "port", "app", false);
        let self_contained_nes =
            fake_pkg_assets("io.gizlet.nes.homebrew", "Self-Contained NES", "nes", "app", false);
        app.apps.push(port);
        app.apps.push(nes);
        app.apps.push(self_contained_port);
        app.apps.push(self_contained_nes);

        // Local-asset packages are hidden from Home (My Pocket) and guaranteed visible in My ROMs
        // even with 0 rules/cards; self-contained port/retro apps stay on Home instead.
        assert!(app.is_hidden_from_home(&app.apps[0]));
        assert!(app.is_hidden_from_home(&app.apps[1]));
        assert!(!app.is_hidden_from_home(&app.apps[2]));
        assert!(!app.is_hidden_from_home(&app.apps[3]));
        app.rebuild_roms_games(None);
        assert!(app.roms.all_playable_games.iter().any(|g| g.id == "io.gizlet.port.celeste"));
        assert!(app.roms.all_playable_games.iter().any(|g| g.id == "io.gizlet.nes.sideload"));
        assert!(!app.roms.all_playable_games.iter().any(|g| g.id == "io.gizlet.port.freeware"));
        assert!(!app.roms.all_playable_games.iter().any(|g| g.id == "io.gizlet.nes.homebrew"));
        assert_eq!(app.roms.games.len(), 2);
        assert!(!app.roms_in_welcome_cover());

        // Kids mode keeps parent-allowed emulator and port games accessible.
        let pid = app.profiles.current.clone().unwrap_or_else(|| "default".into());
        app.profiles.current = Some(pid.clone());
        app.parental.set_child(&pid, true);
        app.parental.set_allowed(&pid, "io.gizlet.nes.sideload", true);
        app.parental.set_allowed(&pid, "io.gizlet.port.celeste", true);
        let kids_ids: Vec<&str> = app.kids_apps().iter().map(|a| a.id()).collect();
        assert!(kids_ids.contains(&"io.gizlet.nes.sideload"));
        assert!(kids_ids.contains(&"io.gizlet.port.celeste"));

        // Repository-based runtime specs from RuntimeUsage.repo are recognized without origins.json.
        let rt_pkg = fake_pkg("io.gizlet.runtime.flycast", "Flycast", "native", "runtime");
        app.runtimes.push(RuntimeUsage {
            package: rt_pkg,
            size: 1024,
            repo: Some("github.com/gizlet/runtime-flycast".into()),
            dependents: Vec::new(),
            mounted: false,
        });
        let specs = app.cached_installed_runtime_specs();
        assert!(specs.contains("io.gizlet.runtime.flycast"));
        assert!(specs.contains("github.com/gizlet/runtime-flycast"));

        // An installed emulator game with ready hosted assets (not in app_playability) stays
        // ReadyInstalled and searchable in All Cards even when a cached removable card is offline.
        app.roms.rules.entries.push(gizlet_packages::rom_catalog::RomRuleEntry {
            repo: "gizlet/nes-sideload".into(),
            id: "io.gizlet.nes.sideload".into(),
            platform: Some("nes".into()),
            name: "Homebrew NES".into(),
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
            asset: "rom".into(),
            kind: gizlet_packages::apps::AssetKind::File,
            mount: "rom.nes".into(),
            download: false,
            required: true,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: Vec::new(),
        });
        app.roms.cards.push(RomCard {
            volume_key: "tf2-ejected".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: false,
            indexed: true,
            indexed_at: None,
            scan_mode: Some(ScanMode::Fast),
            files_count: 1,
            zips_count: 0,
            mount_root: None,
            matched_games: 1,
        });
        app.roms.match_caches.insert(
            "tf2-ejected".into(),
            VolumeMatchCache {
                volume_key: "tf2-ejected".into(),
                results: vec![gizlet_packages::local_assets::StatelessRuleResult {
                    id: "io.gizlet.nes.sideload".into(),
                    asset: "rom".into(),
                    repo: "gizlet/nes-sideload".into(),
                    matches: vec![gizlet_packages::local_assets::StatelessMatch {
                        volume: "tf2-ejected".into(),
                        label: "TF2".into(),
                        display_path: "roms/nes/homebrew.nes".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        hash_verified: false,
                    }],
                }],
                ..Default::default()
            },
        );
        app.app_playability.remove("io.gizlet.nes.sideload");
        app.rebuild_roms_games(None);
        let row = app
            .roms
            .all_playable_games
            .iter()
            .find(|g| g.id == "io.gizlet.nes.sideload")
            .expect("hosted installed emulator must remain playable despite ejected card match");
        assert_eq!(row.state, RomGameState::ReadyInstalled);
        assert!(row.online);

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn rom_scan_rebinds_installed_game_with_missing_rom_and_makes_it_launchable() {
        use gizlet_packages::apps::{AssetKind, DetectRule};
        use gizlet_packages::local_assets::{AppPlayability, VolumeInfo};

        let base = std::env::temp_dir().join(format!("gizlet-roms-rebind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let prefix = base.join("data");
        let card = base.join("tf2");
        std::fs::create_dir_all(card.join("roms/nes")).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        let card_canon = std::fs::canonicalize(&card).unwrap();

        let library = Library::new(prefix.clone());
        let app_id = "io.gizlet.nes.contra";
        let app_dir = library.apps_rw_dir().join(app_id);
        std::fs::create_dir_all(&app_dir).unwrap();
        let manifest_json = serde_json::json!({
            "schema": 5,
            "runtime": 1,
            "id": app_id,
            "name": "Contra",
            "version": "1.0.0",
            "kind": "app",
            "category": "game",
            "platform": "nes",
            "target": gizlet_packages::apps::device_target(),
            "tier": "lite",
            "entry": "bin/run",
            "assets": [{
                "name": "rom",
                "kind": "file",
                "mount": "rom.nes",
                "download": false,
                "required": true,
                "title": "ROM",
                "detect": [{
                    "extensions": [".nes"],
                    "checks": [{ "offset": 0, "equals": "NES\x1a" }],
                }],
            }],
        });
        let manifest_str = manifest_json.to_string();
        Manifest::parse(&manifest_str).expect("valid schema 5 test manifest");
        std::fs::write(app_dir.join("manifest.json"), manifest_str).unwrap();

        let vol = VolumeInfo {
            key: "uuid:REBIND-TF2".into(),
            label: "TF2".into(),
            mount_root: card_canon.clone(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);

        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps = app.library.scan();
        assert_eq!(app.apps.len(), 1, "test app must be scanned from apps dir");
        app.mounted_volumes = mounted.clone();
        app.roms.rules.entries.push(rom_catalog::RomRuleEntry {
            repo: "gizlet/contra".into(),
            id: app_id.into(),
            platform: Some("nes".into()),
            name: "Contra".into(),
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
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom.nes".into(),
            download: false,
            required: true,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: vec![DetectRule {
                extensions: vec![".nes".into()],
                checks: vec![gizlet_packages::apps::DetectCheck {
                    offset: Some(0),
                    equals: Some(gizlet_packages::apps::StringOrVec(vec!["NES\x1a".into()])),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        });
        app.refresh_asset_state();
        app.rebuild_roms_games(None);

        // 1. Before copying the ROM onto TF2, the installed game is MissingSlots and Start rejects it.
        assert!(matches!(app.app_playability(app_id), AppPlayability::Missing { .. }));
        let row_missing = app
            .roms
            .games
            .iter()
            .find(|g| g.id == app_id)
            .expect("installed missing game shown in All Cards")
            .clone();
        assert_eq!(row_missing.state, RomGameState::MissingSlots);
        assert!(!app.roms.all_playable_games.iter().any(|g| g.id == app_id));
        app.activate_rom_game(row_missing);
        assert!(!app.roms.played_times.contains_key(app_id));

        // 2. Copy the ROM onto TF2 and run Fast Scan completion through poll_roms().
        std::fs::write(card_canon.join("roms/nes/contra.nes"), b"NES\x1a123456789012").unwrap();
        let cancel = AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &prefix,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        rom_catalog::match_mounted_volume_and_save(
            &prefix,
            &app.roms.rules,
            &vol,
            ScanMode::Fast,
            &cancel,
        )
        .unwrap();
        let installed_apps = app.local_asset_apps();
        let snapshot = finish_roms_worker_snapshot(
            &prefix,
            &library,
            app.roms.rules.clone(),
            rom_index::BUILTIN_VERSION.to_owned(),
            RomIndexSource::Builtin,
            &installed_apps,
            &mounted,
            true,
            true,
            &cancel,
        );
        let (tx, rx) = mpsc::channel();
        tx.send(RomsWorkerMsg::Done {
            kind: RomsJobKind::FastScan,
            snapshot,
            rules_changed: false,
            materialize: MaterializeSummary::default(),
            error: None,
        })
        .unwrap();
        app.roms.active_job = Some(RomsJobKind::FastScan);
        app.roms.worker_rx = Some(rx);
        app.poll_roms();

        // 3. Binding is repaired, app_playability is Ready, row is ReadyInstalled, and Start proceeds.
        assert_eq!(app.app_playability(app_id), &AppPlayability::Ready);
        assert!(local_assets::check_launch_readiness(&app.library, &app.apps[0], &app.mounted_volumes).is_ok());
        let row_ready = app
            .roms
            .all_playable_games
            .iter()
            .find(|g| g.id == app_id)
            .expect("rebound game must enter playable list")
            .clone();
        assert_eq!(row_ready.state, RomGameState::ReadyInstalled);
        assert!(row_ready.online);
        assert!(row_ready.missing_slot_names.is_empty());

        app.activate_rom_game(row_ready);
        assert!(
            app.roms.played_times.contains_key(app_id),
            "Start must proceed into launch after scan repairs binding"
        );
        assert!(app.dialog.is_none(), "launch readiness must not open missing-asset dialog");

        // 4. Removing the ROM and re-scanning clears the stale auto binding and restores MissingSlots.
        std::fs::remove_file(card_canon.join("roms/nes/contra.nes")).unwrap();
        local_assets::refresh_volume_file_index(
            &prefix,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Deep,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        rom_catalog::match_mounted_volume_and_save(
            &prefix,
            &app.roms.rules,
            &vol,
            ScanMode::Deep,
            &cancel,
        )
        .unwrap();
        let snapshot = finish_roms_worker_snapshot(
            &prefix,
            &library,
            app.roms.rules.clone(),
            rom_index::BUILTIN_VERSION.to_owned(),
            RomIndexSource::Builtin,
            &installed_apps,
            &mounted,
            true,
            true,
            &cancel,
        );
        let (tx, rx) = mpsc::channel();
        tx.send(RomsWorkerMsg::Done {
            kind: RomsJobKind::DeepScan,
            snapshot,
            rules_changed: false,
            materialize: MaterializeSummary::default(),
            error: None,
        })
        .unwrap();
        app.roms.active_job = Some(RomsJobKind::DeepScan);
        app.roms.worker_rx = Some(rx);
        app.poll_roms();

        assert!(matches!(app.app_playability(app_id), AppPlayability::Missing { .. }));
        let row_gone = app
            .roms
            .games
            .iter()
            .find(|g| g.id == app_id)
            .expect("installed game stays listed as MissingSlots after ROM removal");
        assert_eq!(row_gone.state, RomGameState::MissingSlots);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pending_rom_launch_waits_for_apps_refresh_without_overwriting_installed_manifest() {
        use gizlet_packages::local_assets::VolumeInfo;

        let base = std::env::temp_dir().join(format!("gizlet-roms-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let prefix = base.join("data");
        let card = base.join("tf2");
        std::fs::create_dir_all(card.join("roms/nes")).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(card.join("roms/nes/mario.nes"), b"NES\x1a123456789012").unwrap();
        let card_canon = std::fs::canonicalize(&card).unwrap();

        let library = Library::new(prefix.clone());
        // Install a valid runtime and index TF2 so direct-launch fallback WOULD succeed if triggered erroneously.
        let rt_dir = library.runtimes_dir().join("io.gizlet.runtime.nes");
        std::fs::create_dir_all(&rt_dir).unwrap();
        std::fs::write(
            rt_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "id": "io.gizlet.runtime.nes",
                "name": "NES Runtime",
                "version": "1.0.0",
                "kind": "runtime",
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "entry": "bin/run",
                "rootfs": "rootfs.sqfs",
            })
            .to_string(),
        )
        .unwrap();

        let vol = VolumeInfo {
            key: "uuid:PENDING-TF2".into(),
            label: "TF2".into(),
            mount_root: card_canon,
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &prefix,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let app_id = "io.gizlet.nes.mario";
        let app_dir = library.apps_rw_dir().join(app_id);
        let slot = rom_catalog::RomRuleEntry {
            repo: "github.com/gizlet/mario".into(),
            id: app_id.into(),
            platform: Some("nes".into()),
            name: "Mario".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: Some("io.gizlet.runtime.nes".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: Some("rom.nes".into()),
            can_direct_launch: true,
            asset: "rom".into(),
            kind: gizlet_packages::apps::AssetKind::File,
            mount: "rom.nes".into(),
            download: false,
            required: true,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: vec![gizlet_packages::apps::DetectRule {
                extensions: vec![".nes".into()],
                ..Default::default()
            }],
        };
        let game = RomGameRow {
            repo: "github.com/gizlet/mario".into(),
            id: app_id.into(),
            platform: Some("nes".into()),
            name: "Mario".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: Some("io.gizlet.runtime.nes".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: Some("rom.nes".into()),
            can_direct_launch: true,
            slots: Arc::from([slot]),
            state: RomGameState::ReadyDirectLaunch,
            installed: false,
            runtime_installed: true,
            matched_slots: 1,
            required_slots: 1,
            missing_slot_names: Vec::new(),
            volume_keys: vec![vol.key.clone()],
            primary_card_name: "TF2".into(),
            primary_path: "roms/nes/mario.nes".into(),
            online: true,
            generic_source: None,
            exact_source: None,
            manual_source: None,
            local_media: None,
        };

        let mut app = App::with_prefix(prefix.clone(), None);
        app.mounted_volumes = mounted;
        app.time = 10.0;
        app.roms.pending_launch = Some(PendingRomLaunch {
            id: app_id.into(),
            game: game.clone(),
            upgrading: false,
            phase: PendingRomLaunchPhase::Installing,
        });

        // Simulate a long Store install (> 1.2s) finishing on disk right before the async rescan completes.
        std::fs::create_dir_all(&app_dir).unwrap();
        let store_manifest = serde_json::json!({
            "schema": 1,
            "id": app_id,
            "name": "Mario Store Edition",
            "version": "2.3.4",
            "kind": "app",
            "platform": "nes",
            "target": gizlet_packages::apps::device_target(),
            "tier": "lite",
            "entry": "bin/app",
        })
        .to_string();
        std::fs::write(app_dir.join("manifest.json"), &store_manifest).unwrap();

        // Store job reports Installed, triggering forced async rescan (`apps_work = true`).
        // `self.apps` does not yet contain `app_id`, and `self.time` is well past 1.2s.
        app.on_rom_install_succeeded(app_id);
        app.apps_work = true;
        app.time = 25.0;
        app.poll_roms();

        // Must NOT overwrite the installed manifest with `0.0.0-direct` and must keep waiting.
        assert!(app.roms.pending_launch.is_some());
        assert_eq!(
            app.roms.pending_launch.as_ref().unwrap().phase,
            PendingRomLaunchPhase::WaitingAppsRefresh
        );
        let on_disk = std::fs::read_to_string(app_dir.join("manifest.json")).unwrap();
        assert!(
            on_disk.contains("\"2.3.4\""),
            "installed Store manifest must not be overwritten by direct-launch shell"
        );
        assert!(!app.roms.played_times.contains_key(app_id));

        // Even if a queued forced refresh is still pending after an older scan finishes, keep waiting.
        app.apps_work = false;
        app.apps_refresh_queued = true;
        app.poll_roms();
        assert!(app.roms.pending_launch.is_some());
        assert!(!app.roms.played_times.contains_key(app_id));

        // Once the forced rescan finishes and populates `self.apps`, auto-launch proceeds cleanly.
        app.apps = app.library.scan();
        app.apps_refresh_queued = false;
        app.poll_roms();
        assert!(app.roms.pending_launch.is_none());
        assert!(app.roms.played_times.contains_key(app_id));

        // Cancelled install clears pending_launch without provisioning a direct-launch shell.
        let _ = std::fs::remove_dir_all(&app_dir);
        app.apps.clear();
        app.roms.played_times.clear();
        app.roms.pending_launch = Some(PendingRomLaunch {
            id: app_id.into(),
            game: game.clone(),
            upgrading: false,
            phase: PendingRomLaunchPhase::Installing,
        });
        app.on_rom_install_cancelled(app_id);
        assert!(app.roms.pending_launch.is_none());
        assert!(!app_dir.exists());

        // Failed install falls back to asynchronous background provisioning (never blocking the
        // UI thread even when another Store/inbox install holds `device/store/.lock`).
        let store_dir = prefix.join("device/store");
        let lock_file = gizlet_base::FileLock::lock(&store_dir.join(".lock")).unwrap();

        app.roms.pending_launch = Some(PendingRomLaunch {
            id: app_id.into(),
            game,
            upgrading: false,
            phase: PendingRomLaunchPhase::Installing,
        });
        app.on_rom_install_failed(app_id);
        assert!(app.roms.provisioning(), "provisioning must run off the UI thread");
        assert_eq!(
            app.roms.pending_launch.as_ref().unwrap().phase,
            PendingRomLaunchPhase::Provisioning
        );
        // Polling while the Store lock is held returns immediately and keeps waiting.
        app.poll_roms();
        assert!(app.roms.provisioning());
        assert!(!app_dir.join("manifest.json").exists());

        // Release the Store lock, let the worker complete, and finish the forced app rescan.
        drop(lock_file);
        for _ in 0..100 {
            app.poll_roms();
            if !app.roms.provisioning() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!app.roms.provisioning());
        assert!(app_dir.join("manifest.json").is_file());
        assert_eq!(
            app.roms.pending_launch.as_ref().unwrap().phase,
            PendingRomLaunchPhase::WaitingAppsRefresh
        );
        app.apps = app.library.scan();
        app.apps_work = false;
        app.apps_refresh_queued = false;
        app.poll_roms();
        assert!(app.roms.pending_launch.is_none());
        assert!(app.roms.played_times.contains_key(app_id));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn canonical_platform_order_ranks_all_23_new_platforms_before_other() {
        let mut prev = canonical_platform_order("atomiswave");
        for spec in &crate::assets::ROM_PLATFORMS {
            let ord = canonical_platform_order(spec.key);
            assert!(ord > prev, "{} order {ord} should follow previous {prev}", spec.key);
            assert!(ord < canonical_platform_order("other"), "{} should precede 'other'", spec.key);
            prev = ord;
        }
        assert_eq!(canonical_platform_order("megadrive"), canonical_platform_order("md"));
        assert_eq!(canonical_platform_order("PS1"), canonical_platform_order("psx"));
    }

    #[test]
    fn rom_cover_art_completion_redraws_without_rebuilding_roms_catalog() {
        let prefix = std::env::temp_dir().join(format!("gizlet-roms-art-norebuild-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.roms.loaded = true;
        app.roms.rules.entries.push(rom_catalog::RomRuleEntry {
            repo: "gizlet/contra".into(),
            id: "io.gizlet.nes.contra".into(),
            platform: Some("nes".into()),
            name: "Contra".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: Some("https://example.invalid/contra.png".into()),
            runner: None,
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: None,
            can_direct_launch: true,
            asset: "rom".into(),
            kind: gizlet_packages::apps::AssetKind::File,
            mount: "rom.nes".into(),
            required: true,
            download: false,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: Vec::new(),
        });
        app.roms.cards.push(RomCard {
            volume_key: "tf2".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: true,
            indexed_at: None,
            scan_mode: Some(ScanMode::Fast),
            files_count: 1,
            zips_count: 0,
            mount_root: None,
            matched_games: 1,
        });
        app.roms.match_caches.insert(
            "tf2".into(),
            VolumeMatchCache {
                volume_key: "tf2".into(),
                results: vec![gizlet_packages::local_assets::StatelessRuleResult {
                    id: "io.gizlet.nes.contra".into(),
                    asset: "rom".into(),
                    repo: "gizlet/contra".into(),
                    matches: vec![gizlet_packages::local_assets::StatelessMatch {
                        volume: "tf2".into(),
                        label: "TF2".into(),
                        display_path: "roms/nes/contra.nes".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        hash_verified: false,
                    }],
                }],
                ..Default::default()
            },
        );
        app.rebuild_roms_games(None);
        app.go_module(crate::app::NavModule::Roms, 1.0);
        assert_eq!(app.page(), Page::Roms);

        let app_rev_before = app.revision;
        let roms_rev_before = app.roms.revision;
        let icon_path = prefix.join("contra.png");
        app.store
            .inject_art_done("https://example.invalid/contra.png", icon_path.clone());
        app.update_store();

        assert!(app.revision > app_rev_before, "cover arrival must still schedule a redraw");
        assert_eq!(
            app.store.art_path(Some("https://example.invalid/contra.png")),
            Some(&icon_path),
            "downloaded cover path must become available immediately"
        );
        assert_eq!(
            app.roms.revision, roms_rev_before,
            "Done::Art must NEVER trigger rebuild_roms_games on the UI thread"
        );

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn roms_cover_queue_prunes_stale_prioritizes_visible_and_clears_on_leave_or_tools() {
        let prefix = std::env::temp_dir().join(format!("gizlet-roms-art-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.roms.loaded = true;
        app.roms.cols_pref = 4;
        app.roms.grid_cols.set(4);

        // Install game 0 with a local icon so My ROMs skips downloading its remote cover.
        let mut local_pkg = fake_pkg("io.gizlet.nes.g00", "NES 00", "nes", "app");
        local_pkg.icon_path = Some(prefix.join("local-g00.png"));
        app.apps.push(local_pkg);

        let mut results = Vec::new();
        for i in 0..32usize {
            let (plat, id) = if i < 24 {
                ("nes", format!("io.gizlet.nes.g{i:02}"))
            } else {
                ("snes", format!("io.gizlet.snes.g{i:02}"))
            };
            let repo = format!("gizlet/{plat}-g{i:02}");
            app.roms.rules.entries.push(rom_catalog::RomRuleEntry {
                repo: repo.clone(),
                id: id.clone(),
                platform: Some(plat.into()),
                name: format!("{plat} {i:02}"),
                names: BTreeMap::new(),
                tags: Vec::new(),
                color: None,
                device_icon_url: Some(format!("https://example.invalid/{plat}-{i:02}.png")),
                runner: None,
                runner_id: None,
                runtimes: Vec::new(),
                args: Vec::new(),
                entry: None,
                can_direct_launch: true,
                asset: "rom".into(),
                kind: gizlet_packages::apps::AssetKind::File,
                mount: "rom.bin".into(),
                required: true,
                download: false,
                generic: false,
                downloads: 0,
                fame: 0,
                detect: Vec::new(),
            });
            results.push(gizlet_packages::local_assets::StatelessRuleResult {
                id,
                asset: "rom".into(),
                repo,
                matches: vec![gizlet_packages::local_assets::StatelessMatch {
                    volume: "tf2".into(),
                    label: "TF2".into(),
                    display_path: format!("roms/{plat}/g{i:02}.bin"),
                    zip_entry: None,
                    zip_entry_b64: None,
                    hash_verified: false,
                }],
            });
        }
        app.roms.cards.push(RomCard {
            volume_key: "tf2".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: true,
            indexed_at: None,
            scan_mode: Some(ScanMode::Fast),
            files_count: 32,
            zips_count: 0,
            mount_root: None,
            matched_games: 32,
        });
        app.roms.match_caches.insert(
            "tf2".into(),
            VolumeMatchCache {
                volume_key: "tf2".into(),
                results,
                ..Default::default()
            },
        );
        app.rebuild_roms_games(None);
        app.go_module(crate::app::NavModule::Roms, 1.0);

        // ROM grid browsing NEVER queues remote Store icon downloads (zero network lag).
        assert!(
            app.store.art_queue_urls().is_empty(),
            "My ROMs grid must NEVER queue automatic remote Store icon downloads"
        );
        app.roms.game_sel = 20;
        app.want_visible_rom_icons();
        assert!(app.store.art_queue_urls().is_empty());

        let snes_idx = app
            .roms
            .platforms
            .iter()
            .position(|p| p.as_deref() == Some("snes"))
            .expect("SNES platform tab present");
        app.roms.platform_idx = snes_idx;
        app.apply_roms_platform_filter(None);
        app.roms.game_sel = 0;
        app.want_visible_rom_icons();
        assert!(app.store.art_queue_urls().is_empty());

        app.roms.in_content = false;
        app.roms.sidebar_sel = app
            .roms
            .sidebar_items()
            .iter()
            .position(|i| *i == RomsSidebarItem::Tools)
            .unwrap();
        app.on_roms_sidebar_focus_changed();
        assert!(app.store.art_queue_urls().is_empty());

        app.go_module(crate::app::NavModule::Home, -1.0);
        assert!(app.store.art_queue_urls().is_empty());

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn disk_load_skips_unchanged_rom_rules_and_select_loads_async() {
        let prefix = crate::app::tests::test_prefix("roms-stamp-async-select");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Roms];

        // 1. Pressing Select before initial load must kick off background loading instead of
        //    blocking the UI thread synchronously, loading the compiled-in `rom-index` offline.
        assert!(!app.roms.loaded);
        app.enter_quick_list();
        assert!(!app.roms.loaded, "Select on unloaded Page::Roms must load asynchronously");
        assert!(app.roms.is_loading_disk());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.roms.is_loading_disk() && std::time::Instant::now() < deadline {
            app.poll_roms();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.roms.loaded);
        assert!(!app.roms.rules.entries.is_empty(), "builtin offline rom-index must load with zero network");

        // 2. Subsequent background reload triggered by app/mount changes must skip re-decompressing
        //    the offline index when the external runtime stamp is unchanged.
        app.roms.rules.updated_at = "kept-in-memory".into();
        let rev_before = app.roms.revision;
        app.start_roms_disk_load(false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.roms.is_loading_disk() && std::time::Instant::now() < deadline {
            app.poll_roms();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            app.roms.rules.updated_at, "kept-in-memory",
            "unchanged rom-index must not be re-parsed on app/mount reload"
        );
        assert_eq!(
            app.roms.revision, rev_before,
            "unchanged disk snapshot must not trigger a redundant catalog rebuild"
        );

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn offline_card_removal_via_empty_button_y_shortcut_and_tools_clear_all() {
        use gizlet_packages::local_assets::file_index::{self, VolumeFileIndex};
        use gizlet_packages::rom_catalog::{
            save_volume_match_cache, volume_match_cache_path, RomRuleEntry, VolumeMatchCache,
        };

        let prefix = crate::app::tests::test_prefix("roms-offline-remove-ui");
        let save_card_cache = |vk: &str, label: &str, with_game: bool| {
            let idx = VolumeFileIndex {
                version: file_index::FILE_INDEX_VERSION,
                volume_key: vk.into(),
                label: label.into(),
                root: "/media/tf2".into(),
                scanned_roots: vec!["/media/tf2".into()],
                indexed_at: "2026-12-29T12:00:00Z".into(),
                scan_mode: ScanMode::Fast,
                ..Default::default()
            };
            file_index::save_volume_file_index(&prefix, &idx).unwrap();
            let results = if with_game {
                vec![gizlet_packages::local_assets::StatelessRuleResult {
                    id: "io.gizlet.nes.contra".into(),
                    asset: "rom".into(),
                    repo: "gizlet/contra".into(),
                    matches: vec![gizlet_packages::local_assets::StatelessMatch {
                        volume: vk.into(),
                        label: label.into(),
                        display_path: "roms/nes/contra.nes".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        hash_verified: false,
                    }],
                }]
            } else {
                Vec::new()
            };
            save_volume_match_cache(
                &prefix,
                &VolumeMatchCache {
                    schema: 1,
                    volume_key: vk.into(),
                    label: label.into(),
                    results,
                    ..Default::default()
                },
            )
            .unwrap();
        };

        save_card_cache("uuid:ONLINE-1111", "TF2 · 系统", false);
        save_card_cache("uuid:OFF-EMPTY", "TF2 (6A92-A900)", false);
        save_card_cache("uuid:OFF-GAMES", "EASYROMS", true);
        save_card_cache("uuid:OFF-EXTRA", "OLD_CARD", false);

        let mut app = App::with_prefix(prefix.clone(), None);
        app.welcome = None;
        app.pages = vec![Page::Roms];
        app.roms.loaded = true;
        app.roms.rules.entries.push(RomRuleEntry {
            repo: "gizlet/contra".into(),
            id: "io.gizlet.nes.contra".into(),
            platform: Some("nes".into()),
            name: "Contra".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: None,
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: None,
            can_direct_launch: true,
            asset: "rom".into(),
            kind: gizlet_packages::apps::AssetKind::File,
            mount: "rom.nes".into(),
            required: true,
            download: false,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: Vec::new(),
        });
        app.roms.cards = vec![
            RomCard {
                volume_key: "uuid:ONLINE-1111".into(),
                label: "系统".into(),
                display_name: "TF2 · 系统".into(),
                online: true,
                indexed: true,
                indexed_at: Some("2026-12-29T12:00:00Z".into()),
                scan_mode: Some(ScanMode::Fast),
                files_count: 10,
                zips_count: 0,
                mount_root: Some(PathBuf::from("/media/tf2")),
                matched_games: 0,
            },
            RomCard {
                volume_key: "uuid:OFF-EMPTY".into(),
                label: "tf2".into(),
                display_name: "TF2 (6A92-A900)".into(),
                online: false,
                indexed: true,
                indexed_at: Some("2026-12-29T12:00:00Z".into()),
                scan_mode: Some(ScanMode::Fast),
                files_count: 0,
                zips_count: 0,
                mount_root: None,
                matched_games: 0,
            },
            RomCard {
                volume_key: "uuid:OFF-GAMES".into(),
                label: "EASYROMS".into(),
                display_name: "EASYROMS".into(),
                online: false,
                indexed: true,
                indexed_at: Some("2026-12-29T12:00:00Z".into()),
                scan_mode: Some(ScanMode::Fast),
                files_count: 1,
                zips_count: 0,
                mount_root: None,
                matched_games: 1,
            },
            RomCard {
                volume_key: "uuid:OFF-EXTRA".into(),
                label: "OLD_CARD".into(),
                display_name: "OLD_CARD".into(),
                online: false,
                indexed: true,
                indexed_at: Some("2026-12-29T12:00:00Z".into()),
                scan_mode: Some(ScanMode::Fast),
                files_count: 0,
                zips_count: 0,
                mount_root: None,
                matched_games: 0,
            },
        ];
        app.roms.match_caches.insert(
            "uuid:OFF-GAMES".into(),
            rom_catalog::load_volume_match_cache(&prefix, "uuid:OFF-GAMES").unwrap(),
        );
        app.rebuild_roms_games(None);
        app.roms.in_content = false;

        // 1. Online card cannot be removed with Y.
        app.roms.sidebar_sel = 1; // uuid:ONLINE-1111
        app.on_roms_sidebar_focus_changed();
        assert!(!app.roms_can_remove_offline_card());
        app.roms_page_input(&[Action::Y]);
        assert!(app.dialog.is_none());

        // 2. Empty offline card exposes RemoveOfflineCard button and A opens confirmation dialog.
        app.roms.sidebar_sel = 2; // uuid:OFF-EMPTY
        app.on_roms_sidebar_focus_changed();
        assert!(app.roms_can_remove_offline_card());
        assert_eq!(app.roms_empty_action(), Some(RomsEmptyAction::RemoveOfflineCard));
        app.roms_page_input(&[Action::A]);
        let dlg = app.dialog.take().expect("confirmation dialog opened");
        assert!(matches!(
            dlg.buttons.get(1),
            Some((_, DialogAction::RemoveOfflineRomCard { volume_key, .. })) if volume_key == "uuid:OFF-EMPTY"
        ));
        app.remove_offline_rom_card("uuid:OFF-EMPTY", "TF2 (6A92-A900)");
        assert!(!app.roms.cards.iter().any(|c| c.volume_key == "uuid:OFF-EMPTY"));
        assert!(!file_index::file_index_path(&prefix, "uuid:OFF-EMPTY").exists());
        assert!(!volume_match_cache_path(&prefix, "uuid:OFF-EMPTY").exists());

        // 3. Offline card WITH matched games (non-empty grid) can be removed via Y shortcut.
        let easy_idx = app
            .roms
            .cards
            .iter()
            .position(|c| c.volume_key == "uuid:OFF-GAMES")
            .unwrap();
        app.roms.sidebar_sel = 1 + easy_idx;
        app.on_roms_sidebar_focus_changed();
        assert!(!app.roms.games.is_empty());
        assert!(app.roms_can_remove_offline_card());
        app.roms_page_input(&[Action::Y]);
        let dlg = app.dialog.take().expect("Y opens offline removal dialog even with games");
        assert!(matches!(
            dlg.buttons.get(1),
            Some((_, DialogAction::RemoveOfflineRomCard { volume_key, .. })) if volume_key == "uuid:OFF-GAMES"
        ));
        app.remove_offline_rom_card("uuid:OFF-GAMES", "EASYROMS");
        assert!(!app.roms.cards.iter().any(|c| c.volume_key == "uuid:OFF-GAMES"));
        assert!(!file_index::file_index_path(&prefix, "uuid:OFF-GAMES").exists());
        assert!(!volume_match_cache_path(&prefix, "uuid:OFF-GAMES").exists());

        // 4. Tools pane shows ClearOfflineCards while offline cards remain, and hides it after clearing all.
        assert_eq!(app.roms.offline_cards_count(), 1);
        assert!(app.roms.tool_actions().contains(&RomsToolAction::ClearOfflineCards));
        app.roms.sidebar_sel = app.roms.sidebar_items().len() - 1; // Tools
        app.on_roms_sidebar_focus_changed();
        app.roms.in_content = true;
        app.roms.tool_sel = app.roms.tool_actions().len() - 1;
        assert_eq!(app.roms.focused_tool_action(), RomsToolAction::ClearOfflineCards);
        app.roms_page_input(&[Action::A]);
        let dlg = app.dialog.take().expect("Tools clear-all opens confirmation dialog");
        assert!(matches!(
            dlg.buttons.get(1),
            Some((_, DialogAction::ClearOfflineRomCards))
        ));
        app.clear_all_offline_rom_cards();
        assert_eq!(app.roms.offline_cards_count(), 0);
        assert!(!app.roms.tool_actions().contains(&RomsToolAction::ClearOfflineCards));
        assert!(app.roms.cards.iter().any(|c| c.volume_key == "uuid:ONLINE-1111"));
        assert!(!file_index::file_index_path(&prefix, "uuid:OFF-EXTRA").exists());

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn sidebar_all_and_card_counts_stay_consistent_with_displayed_games() {
        use gizlet_packages::apps::AssetKind;
        use gizlet_packages::local_assets::{StatelessMatch, StatelessRuleResult};
        use gizlet_packages::rom_catalog::{GenericRomMatch, RomRuleEntry};

        let prefix = std::env::temp_dir().join(format!(
            "gizlet-roms-counts-consistency-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.roms.loaded = true;

        // 1. Two self-packaged/unmatched PSP apps installed on TF1 (FB #539) + one installed
        //    on TF1 whose manual ROM binding points to TF2.
        let mut psp1 = fake_pkg_assets("io.gizlet.psp.witch", "Witch Trial", "psp", "app", true);
        psp1.volume_key = "uuid:TF1-DATA".into();
        psp1.volume_label = "GIZLETDATA".into();
        let mut psp2 = fake_pkg_assets("io.gizlet.psp.custom", "Custom PSP", "psp", "app", true);
        psp2.volume_key = "uuid:TF1-DATA".into();
        psp2.volume_label = "GIZLETDATA".into();
        let mut cross = fake_pkg_assets("io.gizlet.psp.bound-tf2", "Bound TF2", "psp", "app", true);
        cross.volume_key = "uuid:TF1-DATA".into();
        cross.volume_label = "GIZLETDATA".into();
        app.apps.extend([psp1, psp2, cross]);
        app.app_asset_volumes
            .insert("io.gizlet.psp.bound-tf2".into(), vec!["uuid:TF2-SAMSUNG".into()]);

        // 2. Rules:
        //    - Complete PS1 game (1 required slot) -> matched on TF2
        //    - Partial PS1 game (2 required slots: bios + rom) -> only bios matched on TF2 (FB #407)
        //    - Complete NES game -> matched on offline card EASYROMS
        //    - Partial NES game (2 required slots) -> only 1 slot matched on offline card EASYROMS
        //    - Generic GBA descriptor -> duplicated on BOTH TF1 and TF2
        let mk_rule = |repo: &str, id: &str, plat: &str, asset: &str, generic: bool| RomRuleEntry {
            repo: repo.into(),
            id: id.into(),
            platform: Some(plat.into()),
            name: id.into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: Some("io.gizlet.runtime.rag".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: Some("rom.bin".into()),
            can_direct_launch: true,
            asset: asset.into(),
            kind: AssetKind::File,
            mount: format!("{asset}.bin"),
            download: false,
            required: true,
            generic,
            downloads: 0,
            fame: 0,
            detect: Vec::new(),
        };
        app.roms.rules.entries = vec![
            mk_rule("gizlet/ps1-ok", "io.gizlet.ps1.ok", "psx", "rom", false),
            mk_rule("gizlet/ps1-partial", "io.gizlet.ps1.partial", "psx", "bios", false),
            mk_rule("gizlet/ps1-partial", "io.gizlet.ps1.partial", "psx", "rom", false),
            mk_rule("gizlet/nes-off", "io.gizlet.nes.off", "nes", "rom", false),
            mk_rule("gizlet/nes-off-part", "io.gizlet.nes.offpart", "nes", "bios", false),
            mk_rule("gizlet/nes-off-part", "io.gizlet.nes.offpart", "nes", "rom", false),
            mk_rule("gizlet/generic-gba", "io.gizlet.generic.gba", "gba", "rom", true),
        ];

        app.roms.cards = vec![
            RomCard {
                volume_key: "uuid:TF1-DATA".into(),
                label: "GIZLETDATA".into(),
                display_name: "TF1 · GIZLETDATA".into(),
                online: true,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 1,
                zips_count: 0,
                mount_root: Some(PathBuf::from("/media/tf1")),
                matched_games: 0, // intentionally stale raw count to ensure UI ignores it
            },
            RomCard {
                volume_key: "uuid:TF2-SAMSUNG".into(),
                label: "Samsung".into(),
                display_name: "TF2 · Samsung".into(),
                online: true,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 10,
                zips_count: 0,
                mount_root: Some(PathBuf::from("/media/tf2")),
                matched_games: 99, // intentionally inflated raw count to ensure UI ignores it
            },
            RomCard {
                volume_key: "uuid:OFF-EASYROMS".into(),
                label: "EASYROMS".into(),
                display_name: "EASYROMS".into(),
                online: false,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 5,
                zips_count: 0,
                mount_root: None,
                matched_games: 2,
            },
        ];

        let generic_hit = GenericRomMatch {
            synthetic_id: "io.gizlet.local.gba.mother3".into(),
            descriptor_repo: "gizlet/generic-gba".into(),
            descriptor_id: "io.gizlet.generic.gba".into(),
            asset: "rom".into(),
            platform: "gba".into(),
            title: "Mother 3".into(),
            display_path: "roms/gba/mother3.gba".into(),
            zip_entry: None,
            zip_entry_b64: None,
        };
        app.roms.match_caches.insert(
            "uuid:TF1-DATA".into(),
            VolumeMatchCache {
                volume_key: "uuid:TF1-DATA".into(),
                generic_matches: vec![generic_hit.clone()],
                ..Default::default()
            },
        );
        app.roms.match_caches.insert(
            "uuid:TF2-SAMSUNG".into(),
            VolumeMatchCache {
                volume_key: "uuid:TF2-SAMSUNG".into(),
                results: vec![
                    StatelessRuleResult {
                        id: "io.gizlet.ps1.ok".into(),
                        asset: "rom".into(),
                        repo: "gizlet/ps1-ok".into(),
                        matches: vec![StatelessMatch {
                            volume: "uuid:TF2-SAMSUNG".into(),
                            label: "Samsung".into(),
                            display_path: "roms/psx/ok.chd".into(),
                            zip_entry: None,
                            zip_entry_b64: None,
                            hash_verified: false,
                        }],
                    },
                    StatelessRuleResult {
                        id: "io.gizlet.ps1.partial".into(),
                        asset: "bios".into(),
                        repo: "gizlet/ps1-partial".into(),
                        matches: vec![StatelessMatch {
                            volume: "uuid:TF2-SAMSUNG".into(),
                            label: "Samsung".into(),
                            display_path: "bios/scph5501.bin".into(),
                            zip_entry: None,
                            zip_entry_b64: None,
                            hash_verified: false,
                        }],
                    },
                ],
                generic_matches: vec![generic_hit],
                ..Default::default()
            },
        );
        app.roms.match_caches.insert(
            "uuid:OFF-EASYROMS".into(),
            VolumeMatchCache {
                volume_key: "uuid:OFF-EASYROMS".into(),
                results: vec![
                    StatelessRuleResult {
                        id: "io.gizlet.nes.off".into(),
                        asset: "rom".into(),
                        repo: "gizlet/nes-off".into(),
                        matches: vec![StatelessMatch {
                            volume: "uuid:OFF-EASYROMS".into(),
                            label: "EASYROMS".into(),
                            display_path: "roms/nes/contra.nes".into(),
                            zip_entry: None,
                            zip_entry_b64: None,
                            hash_verified: false,
                        }],
                    },
                    StatelessRuleResult {
                        id: "io.gizlet.nes.offpart".into(),
                        asset: "bios".into(),
                        repo: "gizlet/nes-off-part".into(),
                        matches: vec![StatelessMatch {
                            volume: "uuid:OFF-EASYROMS".into(),
                            label: "EASYROMS".into(),
                            display_path: "bios/disksys.rom".into(),
                            zip_entry: None,
                            zip_entry_b64: None,
                            hash_verified: false,
                        }],
                    },
                ],
                ..Default::default()
            },
        );

        app.rebuild_roms_games(None);

        // AllCards: 2 TF1 PSP + 1 TF2-bound PSP + 1 PS1 ok + 1 generic Mother 3 = 5.
        assert_eq!(app.roms.all_cards_games_count(), 5);
        assert_eq!(app.roms.games.len(), 5);
        assert!(!app.roms.games.iter().any(|g| g.id == "io.gizlet.ps1.partial"));
        assert!(!app.roms.games.iter().any(|g| g.id == "io.gizlet.nes.off"));

        // TF1: 2 self-packaged PSP + 1 generic Mother 3 = 3 (never 0, never misattributes TF2-bound app).
        assert_eq!(app.roms.card_games_count("uuid:TF1-DATA"), 3);
        app.roms.active_scope = RomsScope::Card("uuid:TF1-DATA".into());
        app.rebuild_roms_scope(None);
        assert_eq!(app.roms.games.len(), 3);
        assert!(app.roms.games.iter().any(|g| g.id == "io.gizlet.psp.witch"));
        assert!(app.roms.games.iter().any(|g| g.id == "io.gizlet.psp.custom"));
        assert!(app.roms.games.iter().any(|g| g.id == "io.gizlet.local.gba.mother3"));
        assert!(!app.roms.games.iter().any(|g| g.id == "io.gizlet.psp.bound-tf2"));

        // TF2: 1 TF2-bound PSP + 1 PS1 ok + 1 generic Mother 3 = 3 (drops uninstalled MissingSlots; <= AllCards).
        assert_eq!(app.roms.card_games_count("uuid:TF2-SAMSUNG"), 3);
        assert!(app.roms.card_games_count("uuid:TF2-SAMSUNG") <= app.roms.all_cards_games_count());
        app.roms.active_scope = RomsScope::Card("uuid:TF2-SAMSUNG".into());
        app.rebuild_roms_scope(None);
        assert_eq!(app.roms.games.len(), 3);
        assert!(app.roms.games.iter().any(|g| g.id == "io.gizlet.psp.bound-tf2"));
        assert!(app.roms.games.iter().any(|g| g.id == "io.gizlet.ps1.ok"));
        assert!(app.roms.games.iter().any(|g| g.id == "io.gizlet.local.gba.mother3"));
        assert!(!app.roms.games.iter().any(|g| g.id == "io.gizlet.ps1.partial"));

        // Offline card EASYROMS: retains 1 complete offline game, strips 1 uninstalled partial hit.
        assert_eq!(app.roms.card_games_count("uuid:OFF-EASYROMS"), 1);
        app.roms.active_scope = RomsScope::Card("uuid:OFF-EASYROMS".into());
        app.rebuild_roms_scope(None);
        assert_eq!(app.roms.games.len(), 1);
        assert_eq!(app.roms.games[0].id, "io.gizlet.nes.off");

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn two_repos_sharing_app_id_across_two_cards_stay_visible_on_both_cards() {
        use gizlet_packages::apps::AssetKind;
        use gizlet_packages::local_assets::{ScanMode, StatelessMatch, StatelessRuleResult};
        use gizlet_packages::rom_catalog::{RomCard, RomRuleEntry, VolumeMatchCache};
        use std::collections::BTreeMap;

        let prefix = std::env::temp_dir().join(format!(
            "gizlet-roms-two-repos-two-cards-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.roms.loaded = true;

        let mk_rule = |repo: &str| RomRuleEntry {
            repo: repo.into(),
            id: "io.gizlet.shared.rpg".into(),
            platform: Some("gba".into()),
            name: "Shared RPG".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: Some("io.gizlet.runtime.rag".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: Some("rom.gba".into()),
            can_direct_launch: true,
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom.gba".into(),
            download: false,
            required: true,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: Vec::new(),
        };
        app.roms.rules.entries = vec![mk_rule("gizlet/rpg-rev-a"), mk_rule("gizlet/rpg-rev-b")];
        app.roms.cards = vec![
            RomCard {
                volume_key: "uuid:CARD-A".into(),
                label: "CardA".into(),
                display_name: "TF1 · CardA".into(),
                online: true,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 1,
                zips_count: 0,
                mount_root: Some(PathBuf::from("/media/tf1")),
                matched_games: 1,
            },
            RomCard {
                volume_key: "uuid:CARD-B".into(),
                label: "CardB".into(),
                display_name: "TF2 · CardB".into(),
                online: true,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 1,
                zips_count: 0,
                mount_root: Some(PathBuf::from("/media/tf2")),
                matched_games: 1,
            },
        ];
        app.roms.match_caches.insert(
            "uuid:CARD-A".into(),
            VolumeMatchCache {
                volume_key: "uuid:CARD-A".into(),
                results: vec![StatelessRuleResult {
                    id: "io.gizlet.shared.rpg".into(),
                    asset: "rom".into(),
                    repo: "gizlet/rpg-rev-a".into(),
                    matches: vec![StatelessMatch {
                        volume: "uuid:CARD-A".into(),
                        label: "CardA".into(),
                        display_path: "roms/gba/rev-a.gba".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        hash_verified: true,
                    }],
                }],
                ..Default::default()
            },
        );
        app.roms.match_caches.insert(
            "uuid:CARD-B".into(),
            VolumeMatchCache {
                volume_key: "uuid:CARD-B".into(),
                results: vec![StatelessRuleResult {
                    id: "io.gizlet.shared.rpg".into(),
                    asset: "rom".into(),
                    repo: "gizlet/rpg-rev-b".into(),
                    matches: vec![StatelessMatch {
                        volume: "uuid:CARD-B".into(),
                        label: "CardB".into(),
                        display_path: "roms/gba/rev-b.gba".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        hash_verified: true,
                    }],
                }],
                ..Default::default()
            },
        );

        app.rebuild_roms_games(None);

        // AllCards deduplicates by app ID to 1 game.
        assert_eq!(app.roms.all_cards_games_count(), 1);
        assert_eq!(app.roms.games.len(), 1);

        // Card A keeps its own repository match and path.
        assert_eq!(app.roms.card_games_count("uuid:CARD-A"), 1);
        app.roms.active_scope = RomsScope::Card("uuid:CARD-A".into());
        app.rebuild_roms_scope(None);
        assert_eq!(app.roms.games.len(), 1);
        assert_eq!(app.roms.games[0].repo, "gizlet/rpg-rev-a");
        assert_eq!(app.roms.games[0].primary_path, "roms/gba/rev-a.gba");

        // Card B also keeps its own repository match and path (never dropped by AllCards dedup).
        assert_eq!(app.roms.card_games_count("uuid:CARD-B"), 1);
        app.roms.active_scope = RomsScope::Card("uuid:CARD-B".into());
        app.rebuild_roms_scope(None);
        assert_eq!(app.roms.games.len(), 1);
        assert_eq!(app.roms.games[0].repo, "gizlet/rpg-rev-b");
        assert_eq!(app.roms.games[0].primary_path, "roms/gba/rev-b.gba");

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn generic_rom_detail_never_redirects_to_shared_platform_descriptor() {
        use gizlet_packages::apps::{AssetKind, DetectRule};
        use gizlet_packages::local_assets::{self, MountedVolumes, ScanMode, VolumeInfo};
        use gizlet_packages::rom_catalog::{GenericRomMatch, RomRuleEntry};

        let base = std::env::temp_dir().join(format!(
            "gizlet-roms-generic-detail-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let prefix = base.join("data");
        let card = base.join("tf2");
        std::fs::create_dir_all(card.join("roms/nes")).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(card.join("roms/nes/contra.nes"), b"NES\x1a111111111111").unwrap();
        std::fs::write(card.join("roms/nes/mario.nes"), b"NES\x1a222222222222").unwrap();
        let card_canon = std::fs::canonicalize(&card).unwrap();

        let library = Library::new(prefix.clone());
        // Install shared runtime `io.gizlet.runtime-rag`.
        let rt_dir = library.runtimes_dir().join("io.gizlet.runtime-rag");
        std::fs::create_dir_all(&rt_dir).unwrap();
        std::fs::write(
            rt_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "id": "io.gizlet.runtime-rag",
                "name": "RetroArch Gizlet",
                "version": "1.0.0",
                "kind": "runtime",
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "entry": "bin/run",
                "rootfs": "rootfs.sqfs",
            })
            .to_string(),
        )
        .unwrap();
        // Pre-install the shared generic platform descriptor `io.gizlet.platform.nes`
        // (simulating an affected device or a previous `NeedPrepare` runtime install).
        let desc_dir = library.apps_rw_dir().join("io.gizlet.platform.nes");
        std::fs::create_dir_all(&desc_dir).unwrap();
        std::fs::write(
            desc_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 5,
                "id": "io.gizlet.platform.nes",
                "name": "NES",
                "version": "1.0.0",
                "kind": "app",
                "category": "game",
                "platform": "nes",
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "runner": "io.gizlet.runtime-rag",
                "args": ["--core", "nestopia"],
                "entry": "rom/game.nes",
                "assets": [{
                    "name": "rom",
                    "kind": "file",
                    "mount": "rom/game.nes",
                    "download": false,
                    "required": true,
                    "generic": true,
                    "detect": [{ "extensions": [".nes"] }]
                }]
            })
            .to_string(),
        )
        .unwrap();

        let vol = VolumeInfo {
            key: "uuid:GEN-TF2".into(),
            label: "TF2".into(),
            mount_root: card_canon.clone(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &prefix,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps = app.library.scan();
        app.runtimes = app
            .library
            .runtimes()
            .into_iter()
            .map(|package| RuntimeUsage {
                package,
                repo: Some("github.com/gizlet/runtime-rag".into()),
                size: 0,
                mounted: false,
                dependents: Vec::new(),
            })
            .collect();
        app.mounted_volumes = mounted.clone();
        app.roms.loaded = true;
        app.roms.rules.entries = vec![RomRuleEntry {
            repo: "gizlet.io/idy/rom-nes".into(),
            id: "io.gizlet.platform.nes".into(),
            platform: Some("nes".into()),
            name: "NES".into(),
            names: BTreeMap::new(),
            tags: vec!["arcade".into()],
            color: Some("#d9484d".into()),
            device_icon_url: None,
            runner: Some("io.gizlet.runtime-rag".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: vec!["--core".into(), "nestopia".into()],
            entry: Some("rom/game.nes".into()),
            can_direct_launch: true,
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/game.nes".into(),
            download: false,
            required: true,
            generic: true,
            downloads: 0,
            fame: 0,
            detect: vec![DetectRule {
                extensions: vec![".nes".into()],
                ..Default::default()
            }],
        }];
        app.roms.cards = vec![RomCard {
            volume_key: vol.key.clone(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: true,
            indexed_at: None,
            scan_mode: Some(ScanMode::Fast),
            files_count: 2,
            zips_count: 0,
            mount_root: Some(card_canon),
            matched_games: 2,
        }];
        let contra_id = "io.gizlet.rom.nes.111111111111".to_string();
        let mario_id = "io.gizlet.rom.nes.222222222222".to_string();
        app.roms.match_caches.insert(
            vol.key.clone(),
            VolumeMatchCache {
                volume_key: vol.key.clone(),
                generic_matches: vec![
                    GenericRomMatch {
                        synthetic_id: contra_id.clone(),
                        platform: "nes".into(),
                        title: "contra".into(),
                        descriptor_repo: "gizlet.io/idy/rom-nes".into(),
                        descriptor_id: "io.gizlet.platform.nes".into(),
                        asset: "rom".into(),
                        display_path: "roms/nes/contra.nes".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                    },
                    GenericRomMatch {
                        synthetic_id: mario_id.clone(),
                        platform: "nes".into(),
                        title: "mario".into(),
                        descriptor_repo: "gizlet.io/idy/rom-nes".into(),
                        descriptor_id: "io.gizlet.platform.nes".into(),
                        asset: "rom".into(),
                        display_path: "roms/nes/mario.nes".into(),
                        zip_entry: None,
                        zip_entry_b64: None,
                    },
                ],
                ..Default::default()
            },
        );
        app.rebuild_roms_games(None);
        assert_eq!(app.roms.games.len(), 2);
        assert!(app.local_asset_apps().is_empty(), "generic descriptor must be excluded from local_asset_apps");

        // 1. Enter Page::Roms and press A on `contra` -> opens Page::AppDetails for `contra_id`, NEVER `io.gizlet.platform.nes`.
        app.pages = vec![Page::Home, Page::Roms];
        app.roms.in_content = true;
        let contra_idx = app.roms.games.iter().position(|g| g.id == contra_id).unwrap();
        app.roms.game_sel = contra_idx;
        app.handle_input(&crate::input::Input { pressed: vec![Action::A], ..Default::default() }, 0.016);
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.app_id.as_deref(), Some(contra_id.as_str()));
        assert!(app.store.detail.is_none(), "generic ROM must not open StoreDetail");
        assert_eq!(app.selected_pending_rom().map(|g| g.id.as_str()), Some(contra_id.as_str()));
        assert!(app.pending_rom_can_start());
        assert_eq!(app.top_bar_title(), "contra");

        let items = app.app_items();
        assert_eq!(items[app.focus.item].id, ItemId::RomDetailActivate);
        assert!(
            items.iter().any(|i| matches!(&i.value, ItemValue::Info(v) if v.contains("roms/nes/contra.nes"))),
            "pending generic ROM detail must display its own ROM file path"
        );

        // Press A on the primary button -> provisions `contra_id` (isolated per-ROM shell) and launches it.
        app.handle_input(&crate::input::Input { pressed: vec![Action::A], ..Default::default() }, 0.016);
        assert_eq!(
            app.roms.pending_launch.as_ref().map(|p| p.id.as_str()),
            Some(contra_id.as_str())
        );
        // Wait for background provisioning thread to finish.
        for _ in 0..200 {
            app.poll_roms();
            if app.roms.direct_launch_rx.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.roms.direct_launch_rx.is_none());
        app.apps = app.library.scan();
        app.store.origins = app.store.store().all_origins(&app.library);
        app.apps_work = false;
        app.apps_refresh_queued = false;
        app.poll_roms();
        assert!(app.apps.iter().any(|a| a.id() == contra_id));
        assert!(app.roms.played_times.contains_key(&contra_id), "contra shell must launch");
        assert!(!app.roms.played_times.contains_key("io.gizlet.platform.nes"));
        app.launching = None;

        // Now that `contra_id` is installed, AppDetails promotes seamlessly to installed AppDetails
        // with NO broken empty StorePage button or invalid channel items.
        assert!(app.selected_pending_rom().is_none());
        assert_eq!(app.selected_app().map(|a| a.id()), Some(contra_id.as_str()));
        let installed_items = app.app_items();
        assert!(installed_items.iter().any(|i| i.id == ItemId::PackageOpen(contra_id.clone())));
        assert!(!installed_items.iter().any(|i| matches!(i.id, ItemId::PackageStorePage(_))));
        assert!(!installed_items.iter().any(|i| matches!(i.id, ItemId::PackageChannel(..))));

        // 2. Press B back to Page::Roms, open Select quick-search list and press A on `mario`
        // -> opens `mario_id` in Page::AppDetails (NEVER `contra_id` or `io.gizlet.platform.nes`),
        // and B restores Drawer::Search cleanly.
        app.handle_input(&crate::input::Input { pressed: vec![Action::B], ..Default::default() }, 0.016);
        assert_eq!(app.page(), Page::Roms);
        assert!(app.roms.detail_game.is_none());
        app.rebuild_roms_games(None);

        app.handle_input(&crate::input::Input { pressed: vec![Action::Select], ..Default::default() }, 0.016);
        assert!(app.in_roms_list(), "Select must open My ROMs quick-search dense list");
        let list_mario_idx = app
            .roms_list_rows()
            .iter()
            .position(|r| r.game.id == mario_id)
            .expect("mario must appear in My ROMs quick-search list");
        app.redesign.search.roms_list_sel = list_mario_idx;
        app.redesign.search.focus_list = true;
        app.handle_input(&crate::input::Input { pressed: vec![Action::A], ..Default::default() }, 0.016);
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.app_id.as_deref(), Some(mario_id.as_str()));
        assert_eq!(app.selected_pending_rom().map(|g| g.id.as_str()), Some(mario_id.as_str()));
        assert_eq!(app.top_bar_title(), "mario");
        assert!(
            app.app_items()
                .iter()
                .any(|i| matches!(&i.value, ItemValue::Info(v) if v.contains("roms/nes/mario.nes")))
        );

        // Press START inside pending AppDetails -> provisions & launches `mario_id`.
        app.handle_input(&crate::input::Input { pressed: vec![Action::Start], ..Default::default() }, 0.016);
        assert_eq!(
            app.roms.pending_launch.as_ref().map(|p| p.id.as_str()),
            Some(mario_id.as_str())
        );
        for _ in 0..200 {
            app.poll_roms();
            if app.roms.direct_launch_rx.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.apps = app.library.scan();
        app.apps_work = false;
        app.apps_refresh_queued = false;
        app.poll_roms();
        assert!(app.apps.iter().any(|a| a.id() == mario_id));
        assert!(app.roms.played_times.contains_key(&mario_id), "mario shell must launch independently");

        // Verify both shells bound their own distinct ROM files.
        let bindings = local_assets::load_bindings(&prefix);
        assert!(bindings.apps[&contra_id]["rom"].path.ends_with("contra.nes"));
        assert!(bindings.apps[&mario_id]["rom"].path.ends_with("mario.nes"));
        assert!(!bindings.apps.contains_key("io.gizlet.platform.nes"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn generic_rom_detail_states_and_descriptor_launch_guards() {
        use crate::storefront::{DetailFocus, DetailView, Load, Offer};
        use gizlet_packages::rom_catalog::GenericRomSource;
        use gizlet_packages::store::{Detail, Rating, Summary};

        let prefix = std::env::temp_dir().join(format!(
            "gizlet-roms-generic-states-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();

        let library = Library::new(prefix.clone());
        let desc_dir = library.apps_rw_dir().join("io.gizlet.platform.nes");
        std::fs::create_dir_all(&desc_dir).unwrap();
        std::fs::write(
            desc_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 5,
                "id": "io.gizlet.platform.nes",
                "name": "NES",
                "version": "1.0.0",
                "kind": "app",
                "category": "game",
                "platform": "nes",
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "runner": "io.gizlet.runtime-rag",
                "args": ["--core", "nestopia"],
                "entry": "rom/game.nes",
                "assets": [{
                    "name": "rom",
                    "kind": "file",
                    "mount": "rom/game.nes",
                    "download": false,
                    "required": true,
                    "generic": true,
                    "detect": [{ "extensions": [".nes"] }]
                }]
            })
            .to_string(),
        )
        .unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps = app.library.scan();

        // 1. Installed generic platform descriptor cannot be started, launched, or offered Open in StoreDetail.
        assert!(!app.can_start_app("io.gizlet.platform.nes"));
        app.launch("io.gizlet.platform.nes");
        assert!(!app.is_launching(), "launch() must refuse generic platform descriptors");

        let desc_summary = Summary {
            repo: "gizlet.io/idy/rom-nes".into(),
            id: "io.gizlet.platform.nes".into(),
            name: "NES".into(),
            names: BTreeMap::new(),
            description: None,
            descriptions: BTreeMap::new(),
            kind: "app".into(),
            category: Some("game".into()),
            tags: Vec::new(),
            color: None,
            license: None,
            device_icon_url: None,
            device_cover_url: None,
            version: Some("1.0.0".into()),
            created_at: None,
            updated_at: None,
            downloads: 0,
            marks: Vec::new(),
            awesome: false,
            curated: false,
            hero: false,
            rating: Rating::default(),
            likes: 0,
            comments: 0,
            fame: 0,
            share_url: None,
            visibility: "listed".into(),
            channels: None,
            capabilities: None,
            platform: Some("nes".into()),
            requires_local_assets: true,
            permissions: Vec::new(),
        };
        app.store.detail = Some(DetailView {
            repo: "gizlet.io/idy/rom-nes".into(),
            preview: Some(desc_summary.clone()),
            data: Load::Ready(Detail {
                summary: desc_summary,
                owner: "idy".into(),
                device_screenshots: Vec::new(),
                video_url: None,
                videos: Vec::new(),
                controls: Vec::new(),
                packages: Vec::new(),
                developer: None,
                links: BTreeMap::new(),
                github_url: None,
                private: false,
            }),
            focus: DetailFocus::Actions(0),
            viewer: None,
            qr: None,
            about_step: 0,
            about_steps: std::cell::Cell::new(0),
            channel: None,
            my_rating: None,
            my_rating_fetched: false,
            rating_pending: false,
            like_pending: false,
            comments_preview: Load::Loading,
            comments_preview_fetched: false,
            community_col: 0,
        });
        let offers = app.store_offers();
        assert!(!offers.contains(&Offer::Open), "StoreDetail must not offer Open for generic descriptor");
        assert!(!offers.contains(&Offer::Manage), "StoreDetail must not offer Manage for generic descriptor");

        // AppDetails on generic descriptor must not offer PackageOpen or asset rebind slots.
        app.app_id = Some("io.gizlet.platform.nes".into());
        let desc_items = app.app_items();
        assert!(!desc_items.iter().any(|i| matches!(i.id, ItemId::PackageOpen(_))));
        assert!(!desc_items.iter().any(|i| matches!(i.id, ItemId::AppAsset(..))));
        app.app_id = None;

        // 2. NeedPrepare & CardOffline states on pending generic ROM AppDetails.
        let mk_generic = |state: RomGameState| RomGameRow {
            repo: String::new(),
            id: "io.gizlet.rom.nes.aaaaaaaaaaaa".into(),
            platform: Some("nes".into()),
            name: "Snow Bros".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: Some("#d9484d".into()),
            device_icon_url: None,
            runner: Some("github.com/gizlet/runtime-rag".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: vec!["--core".into(), "nestopia".into()],
            entry: Some("rom/game.nes".into()),
            can_direct_launch: true,
            slots: Arc::from([]),
            state,
            installed: false,
            runtime_installed: false,
            matched_slots: 1,
            required_slots: 1,
            missing_slot_names: Vec::new(),
            volume_keys: vec!["uuid:TF2".into()],
            primary_card_name: "TF2".into(),
            primary_path: "roms/nes/snow.nes".into(),
            online: state != RomGameState::CardOffline,
            generic_source: Some(GenericRomSource {
                descriptor_repo: "gizlet.io/idy/rom-nes".into(),
                descriptor_id: "io.gizlet.platform.nes".into(),
                asset: "rom".into(),
                volume_key: "uuid:TF2".into(),
                display_path: "roms/nes/snow.nes".into(),
                zip_entry: None,
                zip_entry_b64: None,
            }),
            exact_source: None,
            manual_source: None,
            local_media: None,
        };

        app.open_rom_game_detail(&mk_generic(RomGameState::NeedPrepare));
        assert_eq!(app.page(), Page::AppDetails);
        assert!(app.pending_rom_can_start());
        let prep_items = app.app_items();
        assert!(prep_items.iter().any(|i| i.id == ItemId::RomDetailActivate && i.label == app.t(T::RomsActionPrepare)));
        assert!(prep_items.iter().any(|i| matches!(&i.value, ItemValue::Info(v) if v == "runtime-rag (nestopia)")));
        app.close_details();

        app.open_rom_game_detail(&mk_generic(RomGameState::CardOffline));
        assert_eq!(app.page(), Page::AppDetails);
        assert!(!app.pending_rom_can_start());
        let off_items = app.app_items();
        assert!(!off_items.iter().any(|i| i.id == ItemId::RomDetailActivate));
        assert!(off_items.iter().any(|i| matches!(i.value, ItemValue::Notice { .. })));

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn manual_file_browser_paginates_beyond_120_and_opens_uninstalled_manual_detail() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-roms-manual-page-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let prefix = base.join("data");
        let card = base.join("tf2");
        let gba_dir = card.join("roms/gba");
        std::fs::create_dir_all(&gba_dir).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        for i in 0..145 {
            std::fs::write(gba_dir.join(format!("game_{i:03}.gba")), b"GBA").unwrap();
        }

        let mut app = App::with_prefix(prefix.clone(), None);
        let card_canon = std::fs::canonicalize(&card).unwrap();
        app.mounted_volumes = gizlet_packages::local_assets::MountedVolumes::from_volumes(vec![
            gizlet_packages::local_assets::VolumeInfo {
                key: "uuid:TF2-PAGE".into(),
                label: "TF2".into(),
                mount_root: card_canon.clone(),
            },
        ]);
        let gba_desc = rom_catalog::builtin_generic_descriptors()
            .iter()
            .find(|d| d.platform.as_deref() == Some("gba"))
            .expect("builtin gba descriptor")
            .id
            .clone();

        // Page 0: has game_000..game_059 + Next button, no Prev button.
        app.open_manual_file_browser(
            gba_desc.clone(),
            "uuid:TF2-PAGE".into(),
            card_canon.join("roms/gba"),
            false,
            0,
        );
        let dlg0 = app.dialog.as_ref().expect("page 0 dialog");
        assert!(dlg0.title.contains("(1/3)"), "title={}", dlg0.title);
        assert!(dlg0.buttons.iter().any(|(lbl, _)| lbl == "game_000.gba"));
        assert!(!dlg0.buttons.iter().any(|(lbl, _)| lbl == "game_144.gba"));
        assert!(dlg0.buttons.iter().any(|(_, a)| matches!(a, DialogAction::RomManualBrowse { page: 1, .. })));

        // Page 2: reaches game_144.gba (beyond 120) and exposes Prev button.
        app.open_manual_file_browser(
            gba_desc.clone(),
            "uuid:TF2-PAGE".into(),
            card_canon.join("roms/gba"),
            false,
            2,
        );
        let dlg2 = app.dialog.as_ref().expect("page 2 dialog");
        assert!(dlg2.title.contains("(3/3)"), "title={}", dlg2.title);
        assert!(dlg2.buttons.iter().any(|(lbl, _)| lbl == "game_144.gba"));
        assert!(dlg2.buttons.iter().any(|(_, a)| matches!(a, DialogAction::RomManualBrowse { page: 1, .. })));

        // Shared `open_rom_game_detail` opens an uninstalled manual game cleanly (e.g. from search list).
        let manual_row = RomGameRow {
            repo: String::new(),
            id: "io.gizlet.manual.gba.deadbeef1234".into(),
            platform: Some("gba".into()),
            name: "game_144".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: Some("github.com/gizlet/runtime-rag".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: vec!["--core".into(), "mgba".into()],
            entry: Some("rom/game.gba".into()),
            can_direct_launch: true,
            slots: Arc::from([]),
            state: RomGameState::NeedPrepare,
            installed: false,
            runtime_installed: false,
            matched_slots: 1,
            required_slots: 1,
            missing_slot_names: Vec::new(),
            volume_keys: vec!["uuid:TF2-PAGE".into()],
            primary_card_name: "TF2".into(),
            primary_path: "roms/gba/game_144.gba".into(),
            online: true,
            generic_source: None,
            exact_source: None,
            manual_source: Some(ManualRomEntry {
                id: "io.gizlet.manual.gba.deadbeef1234".into(),
                platform: "gba".into(),
                runner: "github.com/gizlet/runtime-rag".into(),
                runner_id: None,
                args: vec!["--core".into(), "mgba".into()],
                entry: Some("rom/game.gba".into()),
                volume_key: "uuid:TF2-PAGE".into(),
                display_path: "roms/gba/game_144.gba".into(),
                zip_entry: None,
                zip_entry_b64: None,
                title: None,
            }),
            local_media: None,
        };
        app.open_rom_game_detail(&manual_row);
        assert_eq!(app.page(), Page::AppDetails);
        assert!(app.selected_pending_rom().is_some());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fresh_card_materialized_rom_shell_stays_need_prepare_until_runtimes_installed_and_launches_through_store() {
        use gizlet_packages::apps::{AssetKind, DetectCheck, DetectRule, StringOrVec};
        use gizlet_packages::local_assets::VolumeInfo;
        use gizlet_packages::rom_catalog::{
            match_mounted_volume_and_save, RomGameState, RomRuleEntry, RomRulesCache,
        };
        use gizlet_packages::rom_index::materialize_rom_shells_batch;
        use std::sync::atomic::AtomicBool;

        let base = std::env::temp_dir().join(format!(
            "gizlet-fresh-card-materialized-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let prefix = base.join("data");
        let card = base.join("tf2");
        std::fs::create_dir_all(card.join("roms/nes")).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(card.join("roms/nes/Contra.nes"), b"NES\x1aFRESH_CARD_ROM").unwrap();
        let card_canon = std::fs::canonicalize(&card).unwrap();

        let vol = VolumeInfo {
            key: "uuid:FRESH-CARD".into(),
            label: "TF2".into(),
            mount_root: card_canon.clone(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let lib = Library::new(prefix.clone());
        let store = Store::new(&lib);
        let rules = RomRulesCache {
            schema: 1,
            epoch: 1,
            rev: 1,
            updated_at: "test".into(),
            entries: vec![RomRuleEntry {
                repo: "github.com/gizlet/nes-contra".into(),
                id: "io.gizlet.nes.contra".into(),
                platform: Some("nes".into()),
                name: "Contra".into(),
                names: BTreeMap::new(),
                tags: vec!["action".into()],
                color: None,
                device_icon_url: None,
                runner: Some("github.com/gizlet/runtime-rag".into()),
                runner_id: Some("io.gizlet.runtime-rag".into()),
                runtimes: vec!["github.com/gizlet/runtime-extra".into()],
                args: vec!["--core".into(), "nestopia".into()],
                entry: Some("rom/game.nes".into()),
                can_direct_launch: true,
                asset: "rom".into(),
                kind: AssetKind::File,
                mount: "rom/game.nes".into(),
                required: true,
                download: false,
                generic: false,
                downloads: 0,
                fame: 0,
                detect: vec![DetectRule {
                    extensions: vec![".nes".into()],
                    checks: vec![DetectCheck {
                        contains: Some(StringOrVec(vec!["FRESH_CARD_ROM".into()])),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            }],
            shard_revs: BTreeMap::new(),
        };

        let cancel = AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &prefix,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let mc = match_mounted_volume_and_save(&prefix, &rules, &vol, ScanMode::Fast, &cancel)
            .unwrap()
            .expect("match cache");

        // Fresh card: zero runtimes installed, yet batch materialization creates the shell.
        let summary = materialize_rom_shells_batch(
            &prefix,
            &lib,
            &store,
            &rules,
            &mounted,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(summary.created, 1);
        assert!(lib.get("io.gizlet.nes.contra").is_ok());

        let mut app = App::with_prefix(prefix.clone(), None);
        app.mounted_volumes = mounted.clone();
        app.apps = lib.scan();
        app.runtimes.clear();
        app.store.origins = store.all_origins(&lib);
        app.roms.asset_bindings = local_assets::load_bindings(&prefix);
        app.app_playability.clear();
        app.roms.rules = rules;
        app.roms.cards = vec![RomCard {
            volume_key: vol.key.clone(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: true,
            indexed_at: Some("1".into()),
            scan_mode: Some(ScanMode::Fast),
            files_count: 1,
            zips_count: 0,
            mount_root: Some(card_canon),
            matched_games: 1,
        }];
        app.roms.match_caches.insert(vol.key.clone(), mc);
        app.rebuild_roms_games(None);

        let row = app
            .roms
            .all_playable_games
            .iter()
            .find(|g| g.id == "io.gizlet.nes.contra")
            .expect("materialized shell row")
            .clone();
        assert!(row.installed);
        assert!(!row.runtime_installed);
        assert_eq!(
            row.state,
            RomGameState::NeedPrepare,
            "fresh-card materialized shell without runtimes must stay NeedPrepare"
        );

        // Offline launch from My ROMs or Home/Details refuses cleanly with offline notice (never fails launching).
        let mut offline_snap = crate::system::probe(prefix.clone());
        offline_snap.network.clear();
        if let Ok(ports) = offline_snap.usb_ports.as_mut() {
            ports.clear();
        }
        app.snapshot = Some(offline_snap.clone());
        app.activate_rom_game(row.clone());
        assert!(!app.is_launching());
        assert!(app.roms.pending_launch.is_none());

        app.launch("io.gizlet.nes.contra");
        assert!(!app.is_launching());
        assert!(app.roms.pending_launch.is_none());

        // Online launch queues `Kind::Runtime` install for `io.gizlet.runtime-rag` (NOT missing-runtime failure).
        let mut online_snap = offline_snap;
        online_snap.network.push(gizlet_base::network::Link {
            name: "wlan0".into(),
            kind: gizlet_base::network::Kind::Wifi,
            addresses: vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 20))],
            connection: 1,
        });
        app.snapshot = Some(online_snap);
        app.activate_rom_game(row);
        assert!(!app.is_launching());
        let pending = app
            .roms
            .pending_launch
            .as_ref()
            .expect("online Start on materialized shell without runtime must queue runtime install");
        assert_eq!(pending.id, "io.gizlet.runtime-rag");
        app.roms.pending_launch = None;
        app.store.job = None;
        app.store.queue.clear();

        // Installing only `runtime-rag` while extra `runtime-extra` is still missing MUST keep NeedPrepare!
        let rt1 = lib.runtimes_dir().join("io.gizlet.runtime-rag");
        std::fs::create_dir_all(&rt1).unwrap();
        std::fs::write(
            rt1.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "kind": "runtime",
                "runtime": 1,
                "id": "io.gizlet.runtime-rag",
                "name": "RAG",
                "version": "1.0.0",
                "tier": "lite",
                "target": gizlet_packages::apps::device_target(),
                "entry": "bin/rag",
                "rootfs": "rag.sqfs"
            })
            .to_string(),
        )
        .unwrap();
        app.runtimes = vec![RuntimeUsage {
            package: lib.find_runtime("io.gizlet.runtime-rag").unwrap(),
            size: 1024,
            repo: Some("github.com/gizlet/runtime-rag".into()),
            dependents: Vec::new(),
            mounted: false,
        }];
        app.rebuild_roms_games(None);
        let row_partial = app
            .roms
            .all_playable_games
            .iter()
            .find(|g| g.id == "io.gizlet.nes.contra")
            .unwrap();
        assert_eq!(
            row_partial.state,
            RomGameState::NeedPrepare,
            "missing extra runtime dependency must keep shell in NeedPrepare"
        );
        assert_eq!(
            app.next_missing_rom_runtime(row_partial),
            Some((
                "github.com/gizlet/runtime-extra".into(),
                "io.gizlet.runtime-extra".into()
            ))
        );

        // Once BOTH runner and extra runtime are installed, state flips to ReadyInstalled.
        let rt2 = lib.runtimes_dir().join("io.gizlet.runtime-extra");
        std::fs::create_dir_all(&rt2).unwrap();
        std::fs::write(
            rt2.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "kind": "runtime",
                "runtime": 1,
                "id": "io.gizlet.runtime-extra",
                "name": "Extra",
                "version": "1.0.0",
                "tier": "lite",
                "target": gizlet_packages::apps::device_target(),
                "rootfs": "extra.sqfs"
            })
            .to_string(),
        )
        .unwrap();
        app.runtimes.push(RuntimeUsage {
            package: lib.find_runtime("io.gizlet.runtime-extra").unwrap(),
            size: 1024,
            repo: Some("github.com/gizlet/runtime-extra".into()),
            dependents: Vec::new(),
            mounted: false,
        });
        app.rebuild_roms_games(None);
        let row_ready = app
            .roms
            .all_playable_games
            .iter()
            .find(|g| g.id == "io.gizlet.nes.contra")
            .unwrap();
        assert!(row_ready.runtime_installed);
        assert_eq!(row_ready.state, RomGameState::ReadyInstalled);

        let _ = std::fs::remove_dir_all(&base);
    }
}
