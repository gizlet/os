//! `我的 ROM` (`Page::Roms`) application state, background sync/scan workers,
//! multi-card selection, platform filtering (`L2`/`R2`), on-demand Store install
//! with auto-launch, and offline direct-launch fallback.

use super::{App, Page};
use crate::assets::PLATFORMS;
use crate::i18n::T;
use crate::input::Action;
use gizlet_launcher::apps::{Kind, Library};
use gizlet_launcher::local_assets::{self, MountedVolumes, ScanMode, ScanProgress};
use gizlet_launcher::rom_catalog::{
    self, RomCard, RomGameRow, RomGameState, RomRulesCache, VolumeMatchCache,
};
use gizlet_launcher::store::{Channel, Rating, Store, Summary};
use rayui::platform::sound::Sfx;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

/// Sidebar item in `我的 ROM`'s Switch-style left navigation rail.
/// Every item corresponds 1-to-1 to a right-pane view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsSidebarItem {
    Recent,
    AllCards,
    Card(usize),
    Tools,
}

/// Selected game scope in `我的 ROM` (preserved while visiting `Tools`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RomsScope {
    Recent,
    #[default]
    AllCards,
    Card(String),
}

/// Action cards inside the right-pane `工具` (`Tools`) menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsToolAction {
    FastScan,
    DeepScan,
    SyncRules,
}

impl RomsToolAction {
    pub const ALL: [Self; 3] = [Self::FastScan, Self::DeepScan, Self::SyncRules];
}

/// Active background task on `Page::Roms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsJobKind {
    SyncRules,
    Rematch,
    FastScan,
    DeepScan,
}

struct RomsDiskSnapshot {
    mounted: Option<MountedVolumes>,
    rules: RomRulesCache,
    cards: Vec<RomCard>,
    match_caches: HashMap<String, VolumeMatchCache>,
    played_times: BTreeMap<String, u64>,
}

enum RomsWorkerMsg {
    Progress(ScanProgress),
    Done {
        kind: RomsJobKind,
        snapshot: RomsDiskSnapshot,
        rules_changed: bool,
        error: Option<String>,
    },
}

/// Game waiting for its on-demand Store install or update to finish before auto-launching.
#[derive(Clone, Debug)]
pub struct PendingRomLaunch {
    pub id: String,
    pub game: RomGameRow,
    pub started_at: f64,
    /// True when updating an already-installed shell before launching (falls back to
    /// launching the existing local copy if the update fails).
    pub upgrading: bool,
}

pub struct RomsState {
    pub rules: RomRulesCache,
    pub cards: Vec<RomCard>,
    pub match_caches: HashMap<String, VolumeMatchCache>,
    /// Unfiltered matched games for `active_card_volume` (all platforms).
    pub scope_games: Vec<RomGameRow>,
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
    /// Cached count of matched ROM games with a recorded play timestamp (`O(1)` in draw).
    pub recent_games_count: usize,
    /// True once the user explicitly navigated the left sidebar (suppresses initial auto-landing on `Recent`).
    pub user_picked_scope: bool,
    /// Cached count of unique games in `rules` (`O(1)` in draw).
    pub rule_unique_games: usize,
    /// Focused button index inside the `工具` right pane (`0..RomsToolAction::ALL.len()`).
    pub tool_sel: usize,
    /// Focused index inside `sidebar_items()`.
    pub sidebar_sel: usize,
    /// Currently selected game scope (`Recent`, `AllCards`, or specific card).
    /// Stays preserved while focus moves to `Tools`.
    pub active_scope: RomsScope,
    /// False = focus in left sidebar, True = focus in right pane (game grid or tools buttons).
    pub in_content: bool,
    /// Focused tile index inside `games`.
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
    /// Active background job (sync / rematch / fast scan / deep scan).
    pub active_job: Option<RomsJobKind>,
    pub job_progress: Option<ScanProgress>,
    worker_rx: Option<Receiver<RomsWorkerMsg>>,
    worker_cancel: Option<Arc<AtomicBool>>,
    /// Lightweight background disk loader (`rom-rules.json` + `.meta.json` + `rom-matches/*.json`)
    /// so entering `Page::Roms` never blocks the UI thread with synchronous file I/O or gunzip.
    disk_load_rx: Option<Receiver<RomsDiskSnapshot>>,
    disk_reload_queued: bool,
    /// Game queued for Store install via `A` that should auto-launch on completion
    /// (or fall back to offline direct-launch if download fails and runtime is ready).
    pub pending_launch: Option<PendingRomLaunch>,
    /// Last movement timestamp for focus pop animations.
    pub moved: f64,
}

impl Default for RomsState {
    fn default() -> Self {
        Self {
            rules: RomRulesCache::default(),
            cards: Vec::new(),
            match_caches: HashMap::new(),
            scope_games: Vec::new(),
            all_playable_games: Vec::new(),
            revision: 0,
            platforms: vec![None],
            platform_idx: 0,
            games: Vec::new(),
            played_times: BTreeMap::new(),
            recent_games_count: 0,
            user_picked_scope: false,
            rule_unique_games: 0,
            tool_sel: 0,
            sidebar_sel: 1, // AllCards by default until initial load sees recent history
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
            worker_rx: None,
            worker_cancel: None,
            disk_load_rx: None,
            disk_reload_queued: false,
            pending_launch: None,
            moved: -10.0,
        }
    }
}

impl RomsState {
    pub fn sidebar_items(&self) -> Vec<RomsSidebarItem> {
        let mut items = Vec::with_capacity(self.cards.len() + 3);
        items.push(RomsSidebarItem::Recent);
        items.push(RomsSidebarItem::AllCards);
        for i in 0..self.cards.len() {
            items.push(RomsSidebarItem::Card(i));
        }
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
            RomsScope::Recent | RomsScope::AllCards => None,
        }
    }

    pub fn active_platform(&self) -> Option<&str> {
        self.platforms
            .get(self.platform_idx)
            .and_then(|p| p.as_deref())
    }

    pub fn focused_game(&self) -> Option<&RomGameRow> {
        self.games.get(self.game_sel)
    }

    /// True when the `工具` (`Tools`) action menu is shown in the right pane.
    pub fn showing_tools_pane(&self) -> bool {
        self.focused_sidebar_item() == RomsSidebarItem::Tools
    }

    pub fn focused_tool_action(&self) -> RomsToolAction {
        RomsToolAction::ALL
            .get(self.tool_sel)
            .copied()
            .unwrap_or(RomsToolAction::FastScan)
    }

    pub fn total_unique_games(&self) -> usize {
        self.total_matched_games
    }

    pub fn playable_games_count(&self) -> usize {
        self.all_playable_games.len()
    }

    pub fn busy(&self) -> bool {
        self.active_job.is_some()
    }

    pub fn is_loading_disk(&self) -> bool {
        self.disk_load_rx.is_some()
    }

    fn sidebar_index_for_active_scope(&self) -> usize {
        match &self.active_scope {
            RomsScope::Recent => 0,
            RomsScope::AllCards => 1,
            RomsScope::Card(vk) => self
                .cards
                .iter()
                .position(|c| c.volume_key == *vk)
                .map_or(1, |idx| 2 + idx),
        }
    }
}

pub(super) fn canonical_platform_order(plat: &str) -> usize {
    PLATFORMS
        .iter()
        .position(|p| p.key.eq_ignore_ascii_case(plat))
        .unwrap_or(100)
}

impl App {
    /// Called when switching into `Page::Roms`. Never blocks the UI thread on disk I/O:
    /// uses the startup-preloaded in-memory cache immediately (0 ms) or triggers a non-blocking
    /// background load if not yet ready, then kicks off optional incremental rule sync / rematch.
    pub(super) fn enter_roms(&mut self) {
        if self.roms.loaded {
            if !self.roms.showing_tools_pane() {
                self.roms.in_content = !self.roms.games.is_empty();
            }
            self.roms.moved = self.time;
            self.want_visible_rom_icons();
            self.maybe_start_roms_background_sync();
        } else {
            self.roms.moved = self.time;
            self.start_roms_disk_load(false);
        }
    }

    fn maybe_start_roms_background_sync(&mut self) {
        if self.roms.busy() {
            return;
        }
        let online = self.snapshot.as_ref().is_some_and(|s| s.has_network());
        if online {
            self.store.check_updates_if_stale();
        }
        if online && !self.roms.synced_once {
            self.start_roms_sync_rules(false);
        } else if self.roms_needs_background_rematch() {
            self.start_roms_rematch_only();
        }
    }

    /// Loads `rom-rules.json`, card summaries (`.meta.json`), and `rom-matches/*.json` on a
    /// background thread so the launcher UI thread stays at 60 FPS with zero disk stalls.
    pub(super) fn start_roms_disk_load(&mut self, refresh_mounts: bool) {
        if self.roms.disk_load_rx.is_some() {
            self.roms.disk_reload_queued = true;
            return;
        }
        let prefix = self.prefix.clone();
        let cached_mounted = self.mounted_volumes.clone();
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
                let rules = rom_catalog::load_rom_rules(&prefix);
                let (cards, match_caches) = rom_catalog::list_rom_cards(&prefix, &mounted);
                let played_times = Library::new(prefix).played();
                let _ = tx.send(RomsDiskSnapshot {
                    mounted: mounted_opt,
                    rules,
                    cards,
                    match_caches,
                    played_times,
                });
            });
    }

    fn apply_roms_disk_snapshot(&mut self, snap: RomsDiskSnapshot) {
        let was_loaded = self.roms.loaded;
        if let Some(m) = snap.mounted {
            self.mounted_volumes = m;
        }
        self.roms.rules = snap.rules;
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
        self.rebuild_roms_games(None);
        // On first load, land on `最近游玩` if the user has ROM play history, otherwise `全部存储卡`.
        if !was_loaded && !self.roms.user_picked_scope && !self.roms.showing_tools_pane() {
            if self.roms.recent_games_count > 0 {
                self.roms.active_scope = RomsScope::Recent;
                self.roms.sidebar_sel = 0;
                self.rebuild_roms_games(None);
            } else {
                self.roms.active_scope = RomsScope::AllCards;
                self.roms.sidebar_sel = 1;
            }
        }
        if self.page() == Page::Roms {
            if !was_loaded && !self.roms.showing_tools_pane() && !self.roms.games.is_empty() {
                self.roms.in_content = true;
            }
            self.want_visible_rom_icons();
            if !was_loaded {
                self.maybe_start_roms_background_sync();
            }
        }
        self.revision += 1;
    }

    /// Synchronous reload helper retained for unit tests.
    pub fn reload_roms_from_disk(&mut self) {
        let rules = rom_catalog::load_rom_rules(&self.prefix);
        let (cards, match_caches) = rom_catalog::list_rom_cards(&self.prefix, &self.mounted_volumes);
        let played_times = self.library.played();
        self.apply_roms_disk_snapshot(RomsDiskSnapshot {
            mounted: None,
            rules,
            cards,
            match_caches,
            played_times,
        });
    }

    fn cached_installed_runtime_specs(&self) -> HashSet<String> {
        let mut specs = HashSet::with_capacity(self.runtimes.len() * 2);
        for rt in &self.runtimes {
            let id = rt.package.id();
            specs.insert(id.to_ascii_lowercase());
            if let Some(origin) = self.store.origins.get(id) {
                if !origin.repo.trim().is_empty() {
                    specs.insert(origin.repo.to_ascii_lowercase());
                }
            }
        }
        specs
    }

    /// Recomputes `scope_games`, dynamic `platforms`, and filtered `games` purely in RAM
    /// (zero disk I/O) while preserving focus by ID.
    pub fn rebuild_roms_games(&mut self, focus_id: Option<&str>) {
        let keep_id = focus_id
            .map(ToOwned::to_owned)
            .or_else(|| self.roms.focused_game().map(|g| g.id.clone()));
        let keep_plat = self.roms.active_platform().map(ToOwned::to_owned);

        let mut installing = HashSet::new();
        if let Some(job) = &self.store.job {
            installing.insert(job.id.clone());
        }
        for job in &self.store.queue {
            installing.insert(job.id.clone());
        }
        let runtime_specs = self.cached_installed_runtime_specs();

        self.roms.total_matched_games = {
            let mut ids = HashSet::new();
            for mc in self.roms.match_caches.values() {
                for r in &mc.results {
                    if !r.matches.is_empty() {
                        ids.insert(r.id.as_str());
                    }
                }
            }
            ids.len()
        };

        let all_cards_games = rom_catalog::build_rom_games_with_runtimes(
            &self.roms.rules,
            &self.roms.cards,
            &self.roms.match_caches,
            None,
            &self.apps,
            &runtime_specs,
            &installing,
            self.lang_code(),
        );
        self.roms.recent_games_count = all_cards_games
            .iter()
            .filter(|g| self.roms.played_times.get(&g.id).copied().unwrap_or(0) > 0)
            .count();
        self.roms.all_playable_games = all_cards_games
            .iter()
            .filter(|g| g.is_playable())
            .cloned()
            .collect();

        let lc = self.lang_code();
        self.roms.scope_games = match &self.roms.active_scope {
            RomsScope::AllCards => self.roms.all_playable_games.clone(),
            RomsScope::Recent => {
                let mut recent: Vec<RomGameRow> = all_cards_games
                    .into_iter()
                    .filter(|g| self.roms.played_times.get(&g.id).copied().unwrap_or(0) > 0)
                    .collect();
                recent.sort_by(|a, b| {
                    let ta = self.roms.played_times.get(&a.id).copied().unwrap_or(0);
                    let tb = self.roms.played_times.get(&b.id).copied().unwrap_or(0);
                    tb.cmp(&ta)
                        .then_with(|| {
                            a.name_for(lc)
                                .to_ascii_lowercase()
                                .cmp(&b.name_for(lc).to_ascii_lowercase())
                        })
                        .then_with(|| a.id.cmp(&b.id))
                });
                recent
            }
            RomsScope::Card(vk) => rom_catalog::build_rom_games_with_runtimes(
                &self.roms.rules,
                &self.roms.cards,
                &self.roms.match_caches,
                Some(vk.as_str()),
                &self.apps,
                &runtime_specs,
                &installing,
                lc,
            ),
        };
        self.roms.revision = self.roms.revision.wrapping_add(1);

        let mut plat_set: Vec<String> = Vec::new();
        for g in &self.roms.scope_games {
            let key = g.platform.clone().unwrap_or_else(|| "other".into());
            if !plat_set.iter().any(|p| p == &key) {
                plat_set.push(key);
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
            .as_deref()
            .and_then(|kp| {
                self.roms
                    .platforms
                    .iter()
                    .position(|p| p.as_deref() == Some(kp))
            })
            .unwrap_or(0);

        self.roms.rule_unique_games = self.roms.rules.unique_game_count();
        self.apply_roms_platform_filter(keep_id.as_deref());
    }

    pub fn roms_can_filter(&self) -> bool {
        !self.roms.showing_tools_pane()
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

        if let Some(id) = keep_id {
            if let Some(pos) = self.roms.games.iter().position(|g| g.id == id) {
                self.roms.game_sel = pos;
                return;
            }
        }
        if self.roms.games.is_empty() {
            self.roms.game_sel = 0;
        } else {
            self.roms.game_sel = self.roms.game_sel.min(self.roms.games.len() - 1);
        }
    }

    fn roms_needs_background_rematch(&self) -> bool {
        if self.roms.rules.entries.is_empty() {
            return false;
        }
        for card in &self.roms.cards {
            if !card.indexed {
                continue;
            }
            match self.roms.match_caches.get(&card.volume_key) {
                None => return true,
                Some(mc) => {
                    if card.online
                        && (mc.offline_preview
                            || mc.rules_epoch != self.roms.rules.epoch
                            || mc.rules_rev != self.roms.rules.rev
                            || card.indexed_at.as_deref().unwrap_or("") != mc.indexed_at)
                    {
                        return true;
                    }
                    if !card.online
                        && mc.offline_preview
                        && (mc.rules_epoch != self.roms.rules.epoch
                            || mc.rules_rev != self.roms.rules.rev)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn want_visible_rom_icons(&mut self) {
        if self.roms.showing_tools_pane() || self.roms.games.is_empty() {
            return;
        }
        let start = self.roms.game_sel.saturating_sub(6);
        let end = (self.roms.game_sel + 16).min(self.roms.games.len());
        let urls: Vec<String> = self.roms.games[start..end]
            .iter()
            .filter_map(|g| g.device_icon_url.clone())
            .filter(|u| !u.trim().is_empty())
            .collect();
        for url in urls {
            self.store.want(&url);
        }
    }

    fn start_roms_sync_rules(&mut self, notify: bool) {
        if self.roms.busy() {
            return;
        }
        self.roms.synced_once = true;
        self.roms.active_job = Some(RomsJobKind::SyncRules);
        self.roms.job_progress = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        self.roms.worker_cancel = Some(cancel);
        let (tx, rx) = mpsc::channel();
        self.roms.worker_rx = Some(rx);

        let prefix = self.prefix.clone();
        let mounted = self.mounted_volumes.clone();
        let fallback_rules = self.roms.rules.clone();
        self.revision += 1;
        if notify {
            self.toast(self.t(T::RomsSyncingToast));
        }

        std::thread::spawn(move || {
            let library = Library::new(prefix.clone());
            let store = Store::new(&library);
            match rom_catalog::sync_rom_rules_incremental(&prefix, &store) {
                Ok((rules, changed)) => {
                    let _ = rom_catalog::rematch_volumes(
                        &prefix,
                        &rules,
                        &mounted,
                        None,
                        ScanMode::Fast,
                        changed,
                        &cancel_bg,
                    );
                    let (cards, match_caches) = rom_catalog::list_rom_cards(&prefix, &mounted);
                    let played_times = library.played();
                    let _ = tx.send(RomsWorkerMsg::Done {
                        kind: RomsJobKind::SyncRules,
                        snapshot: RomsDiskSnapshot {
                            mounted: None,
                            rules,
                            cards,
                            match_caches,
                            played_times,
                        },
                        rules_changed: changed,
                        error: None,
                    });
                }
                Err(err) => {
                    // Even if offline or API not yet deployed, still rematch locally cached rules.
                    let _ = rom_catalog::rematch_volumes(
                        &prefix,
                        &fallback_rules,
                        &mounted,
                        None,
                        ScanMode::Fast,
                        false,
                        &cancel_bg,
                    );
                    let (cards, match_caches) = rom_catalog::list_rom_cards(&prefix, &mounted);
                    let played_times = library.played();
                    let _ = tx.send(RomsWorkerMsg::Done {
                        kind: RomsJobKind::SyncRules,
                        snapshot: RomsDiskSnapshot {
                            mounted: None,
                            rules: fallback_rules,
                            cards,
                            match_caches,
                            played_times,
                        },
                        rules_changed: false,
                        error: notify.then_some(err),
                    });
                }
            }
        });
    }

    fn start_roms_rematch_only(&mut self) {
        if self.roms.busy() {
            return;
        }
        self.roms.active_job = Some(RomsJobKind::Rematch);
        self.roms.job_progress = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        self.roms.worker_cancel = Some(cancel);
        let (tx, rx) = mpsc::channel();
        self.roms.worker_rx = Some(rx);

        let prefix = self.prefix.clone();
        let mounted = self.mounted_volumes.clone();
        let rules = self.roms.rules.clone();
        self.revision += 1;

        std::thread::spawn(move || {
            let res = rom_catalog::rematch_volumes(
                &prefix,
                &rules,
                &mounted,
                None,
                ScanMode::Fast,
                false,
                &cancel_bg,
            );
            let error = res.err().map(|e| e.to_string());
            let (cards, match_caches) = rom_catalog::list_rom_cards(&prefix, &mounted);
            let played_times = Library::new(prefix).played();
            let _ = tx.send(RomsWorkerMsg::Done {
                kind: RomsJobKind::Rematch,
                snapshot: RomsDiskSnapshot {
                    mounted: None,
                    rules,
                    cards,
                    match_caches,
                    played_times,
                },
                rules_changed: false,
                error,
            });
        });
    }

    pub(super) fn start_roms_scan(&mut self, mode: ScanMode, target_volume: Option<String>) {
        if self.roms.busy() {
            self.toast(self.t(T::RomsScanBusyToast));
            return;
        }
        self.mounted_volumes = MountedVolumes::detect();
        if let Some(vk) = target_volume.as_deref() {
            if !self
                .mounted_volumes
                .scannable_volumes(&self.prefix)
                .iter()
                .any(|v| v.key == vk)
            {
                self.toast(self.t(T::RomsCardOfflineToast));
                return;
            }
        } else if self.mounted_volumes.scannable_volumes(&self.prefix).is_empty() {
            self.toast(self.t(T::AssetsScanNoRoots));
            return;
        }

        let kind = if mode == ScanMode::Deep {
            RomsJobKind::DeepScan
        } else {
            RomsJobKind::FastScan
        };
        self.roms.active_job = Some(kind);
        self.roms.job_progress = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        self.roms.worker_cancel = Some(cancel);
        let (tx, rx) = mpsc::channel();
        self.roms.worker_rx = Some(rx);

        let prefix = self.prefix.clone();
        let mounted = self.mounted_volumes.clone();
        let rules = self.roms.rules.clone();
        self.revision += 1;
        let l = self.lang();
        self.toast(if mode == ScanMode::Deep {
            T::RomsDeepScanStarted.get(l)
        } else {
            T::RomsFastScanStarted.get(l)
        });

        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let res = rom_catalog::refresh_and_match_volumes(
                &prefix,
                &rules,
                &mounted,
                target_volume.as_deref(),
                mode,
                &cancel_bg,
                &mut |p| {
                    let _ = tx_prog.send(RomsWorkerMsg::Progress(p.clone()));
                },
            );
            let error = res.err().map(|e| e.to_string());
            let (cards, match_caches) = rom_catalog::list_rom_cards(&prefix, &mounted);
            let played_times = Library::new(prefix).played();
            let _ = tx.send(RomsWorkerMsg::Done {
                kind,
                snapshot: RomsDiskSnapshot {
                    mounted: None,
                    rules,
                    cards,
                    match_caches,
                    played_times,
                },
                rules_changed: false,
                error,
            });
        });
    }

    /// Polled every frame in `App::update` to drain background disk loads, sync/scan updates,
    /// and auto-launch games whose on-demand Store install just completed.
    pub(super) fn poll_roms(&mut self) {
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
            self.revision += 1;
        }
        for msg in msgs {
            match msg {
                RomsWorkerMsg::Progress(p) => {
                    self.roms.job_progress = Some(p);
                    self.revision += 1;
                }
                RomsWorkerMsg::Done {
                    kind,
                    snapshot,
                    rules_changed,
                    error,
                } => {
                    self.roms.worker_rx = None;
                    self.roms.worker_cancel = None;
                    self.roms.active_job = None;
                    self.roms.job_progress = None;
                    self.apply_roms_disk_snapshot(snapshot);
                    let l = self.lang();
                    if let Some(err) = error {
                        self.toast(T::Failed.fmt(l, &[&err]));
                    } else {
                        match kind {
                            RomsJobKind::FastScan | RomsJobKind::DeepScan => {
                                let count = self.roms.total_unique_games();
                                self.toast(T::RomsScanDoneToast.fmt(l, &[&count.to_string()]));
                            }
                            RomsJobKind::SyncRules if rules_changed => {
                                let count = self.roms.rules.unique_game_count();
                                self.toast(T::RomsSyncDoneToast.fmt(l, &[&count.to_string()]));
                            }
                            _ => {}
                        }
                    }
                    self.revision += 1;
                }
            }
        }

        // Handle pending on-demand install/update -> auto-launch (with offline direct-launch fallback).
        if let Some(pending) = self.roms.pending_launch.clone() {
            let installed_now = self.apps.iter().any(|a| a.id() == pending.id);
            let still_working = self.store.job_for_id(&pending.id).is_some()
                || self.store.unpack_job_for(&pending.id).is_some();
            if installed_now && !still_working {
                self.roms.pending_launch = None;
                self.ensure_rom_app_bound_and_launch(&pending.id);
            } else if !still_working && self.time - pending.started_at > 1.2 {
                // Store install failed or was cancelled before finishing.
                self.roms.pending_launch = None;
                if pending.upgrading && installed_now {
                    self.ensure_rom_app_bound_and_launch(&pending.id);
                } else if pending.game.can_direct_launch && pending.game.runtime_installed {
                    self.direct_launch_rom_game(&pending.game);
                }
            }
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
        let store = Store::new(&self.library);
        let cached_icon = self
            .store
            .art_path(game.device_icon_url.as_deref())
            .map(std::path::PathBuf::as_path);
        match rom_catalog::provision_direct_launch_shell(
            &self.prefix,
            &self.library,
            &store,
            game,
            cached_icon,
            &self.mounted_volumes,
        ) {
            Ok(id) => {
                self.apps = self.library.scan();
                self.store.origins = store.origins();
                self.refresh_asset_state();
                self.apps_revision += 1;
                self.record_rom_played_in_memory(&id);
                self.rebuild_roms_games(Some(&id));
                self.start_roms_disk_load(false);
                self.revision += 1;
                self.launch(&id);
            }
            Err(err) => {
                let l = self.lang();
                self.toast(T::Failed.fmt(l, &[&err]));
            }
        }
    }

    fn open_focused_rom_detail(&mut self) {
        let Some(game) = self.roms.focused_game().cloned() else {
            return;
        };
        self.open_rom_game_detail(&game);
    }

    pub(super) fn open_rom_game_detail(&mut self, game: &RomGameRow) {
        self.open_rom_detail_by_meta(
            &game.id,
            &game.repo,
            &game.name,
            &game.names,
            &game.tags,
            game.platform.as_deref(),
            game.color.as_deref(),
            game.device_icon_url.as_deref(),
        );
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
        if self.apps.iter().any(|a| a.id() == id) {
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
                if online {
                    if let Some(update) = self.store.update_for(&game.id).cloned() {
                        if matches!(self.store.upgrade(&update, &name), Ok(n) if n > 0) {
                            self.roms.pending_launch = Some(PendingRomLaunch {
                                id: game.id.clone(),
                                game: game.clone(),
                                started_at: self.time,
                                upgrading: true,
                            });
                            self.rebuild_roms_games(Some(&game.id));
                            self.toast(T::RomsUpdatingLaunchToast.fmt(l, &[&name]));
                            self.ui_sound(Sfx::Confirm);
                            self.revision += 1;
                            return;
                        }
                    } else if self
                        .apps
                        .iter()
                        .any(|a| a.id() == game.id && a.manifest.version == "0.0.0-direct")
                    {
                        if matches!(
                            self.store.install(&game.repo, &game.id, &name, Kind::App, Channel::Stable),
                            Ok(n) if n > 0
                        ) {
                            self.roms.pending_launch = Some(PendingRomLaunch {
                                id: game.id.clone(),
                                game: game.clone(),
                                started_at: self.time,
                                upgrading: true,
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
                                started_at: self.time,
                                upgrading: false,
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
                            self.roms.tool_sel = self.roms.tool_sel.min(RomsToolAction::ALL.len() - 1);
                            self.roms.moved = self.time;
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.35);
                        } else if !self.roms.games.is_empty() {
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
                            RomsSidebarItem::Recent => {
                                if !self.roms.games.is_empty() {
                                    self.roms.in_content = true;
                                    self.roms.moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound_at(Sfx::Move, 0.35);
                                } else {
                                    self.ui_sound(Sfx::Edge);
                                }
                            }
                            RomsSidebarItem::AllCards => {
                                if !self.roms.games.is_empty() {
                                    self.roms.in_content = true;
                                    self.roms.moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound_at(Sfx::Move, 0.35);
                                } else {
                                    self.start_roms_scan(ScanMode::Fast, None);
                                }
                            }
                            RomsSidebarItem::Card(i) => {
                                if let Some(card) = self.roms.cards.get(i).cloned() {
                                    if card.online && !card.indexed {
                                        self.start_roms_scan(ScanMode::Fast, Some(card.volume_key));
                                    } else if !self.roms.games.is_empty() {
                                        self.roms.in_content = true;
                                        self.roms.moved = self.time;
                                        self.revision += 1;
                                        self.ui_sound_at(Sfx::Move, 0.35);
                                    } else if card.online {
                                        self.start_roms_scan(ScanMode::Fast, Some(card.volume_key));
                                    } else {
                                        self.ui_sound(Sfx::Edge);
                                    }
                                }
                            }
                            RomsSidebarItem::Tools => {
                                self.roms.in_content = true;
                                self.roms.tool_sel = self.roms.tool_sel.min(RomsToolAction::ALL.len() - 1);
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
                let total = RomsToolAction::ALL.len();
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
                        RomsToolAction::FastScan => self.start_roms_scan(ScanMode::Fast, None),
                        RomsToolAction::DeepScan => self.start_roms_scan(ScanMode::Deep, None),
                        RomsToolAction::SyncRules => self.start_roms_sync_rules(true),
                    },
                    _ => {}
                }
            } else {
                let n = self.roms.games.len();
                let cols = self.roms.grid_cols.get().max(1);
                match a {
                    Action::Up => {
                        if self.roms.game_sel < cols {
                            self.enter_top_nav_focus();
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
                        self.activate_focused_rom_game();
                    }
                    _ => {}
                }
            }
        }
    }

    fn on_roms_sidebar_focus_changed(&mut self) {
        self.roms.user_picked_scope = true;
        if self.roms.showing_tools_pane() {
            self.roms.tool_sel = 0;
            return;
        }
        let next_scope = match self.roms.focused_sidebar_item() {
            RomsSidebarItem::Recent => Some(RomsScope::Recent),
            RomsSidebarItem::AllCards => Some(RomsScope::AllCards),
            RomsSidebarItem::Card(i) => self
                .roms
                .cards
                .get(i)
                .map(|c| RomsScope::Card(c.volume_key.clone())),
            RomsSidebarItem::Tools => None,
        };
        if let Some(scope) = next_scope {
            if self.roms.active_scope != scope {
                self.roms.active_scope = scope;
                self.roms.game_sel = 0;
                self.rebuild_roms_games(None);
                self.want_visible_rom_icons();
            }
        }
    }
}
