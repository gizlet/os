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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomsSidebarItem {
    AllCards,
    Card(usize),
    FastScan,
    DeepScan,
    SyncRules,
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

/// Aggregated game entry from `rom-rules.json` displayed in the right-pane Rules Library
/// (`同步规则`) so users can inspect every rule/game supported by the synced rulebook.
#[derive(Clone, Debug)]
pub struct RomRuleGameSummary {
    pub repo: String,
    pub id: String,
    pub platform: Option<String>,
    pub name: String,
    pub names: BTreeMap<String, String>,
    pub color: Option<String>,
    pub device_icon_url: Option<String>,
    pub slot_count: usize,
    pub can_direct_launch: bool,
    pub matched: bool,
}

impl RomRuleGameSummary {
    pub fn name_for(&self, lang: &str) -> &str {
        if let Some(exact) = self.names.get(lang).filter(|s| !s.trim().is_empty()) {
            return exact;
        }
        let lower = lang.to_ascii_lowercase();
        for (k, v) in &self.names {
            if !v.trim().is_empty() && k.to_ascii_lowercase() == lower {
                return v;
            }
        }
        if let Some(prefix) = lower.split(['-', '_']).next() {
            for (k, v) in &self.names {
                if !v.trim().is_empty() && k.to_ascii_lowercase().starts_with(prefix) {
                    return v;
                }
            }
        }
        if !self.name.trim().is_empty() {
            &self.name
        } else {
            &self.id
        }
    }

    pub fn rgb(&self) -> Option<[u8; 3]> {
        let hex = self.color.as_deref()?.trim().strip_prefix('#')?;
        if hex.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some([r, g, b])
    }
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
    /// All unique games covered by `rules` (for the `同步规则` right-pane catalog).
    pub rule_all_games: Vec<RomRuleGameSummary>,
    /// Dynamic platform keys available in `rule_all_games` (`None` = All).
    pub rule_platforms: Vec<Option<String>>,
    /// Index into `rule_platforms`.
    pub rule_platform_idx: usize,
    /// Filtered rules-catalog games shown in the `同步规则` right pane.
    pub rule_games: Vec<RomRuleGameSummary>,
    /// Total direct-launch-eligible games in `rules`.
    pub rule_direct_games: usize,
    /// Focused row inside the `同步规则` right pane (`0` = Sync Now card, `1..=rule_games.len()` = game).
    pub rule_sel: usize,
    /// Focused index inside `sidebar_items()`.
    pub sidebar_sel: usize,
    /// Currently selected card filter (`None` = All Cards, `Some(vk)` = specific card).
    /// Stays preserved while focus moves to Tools (`FastScan` / `DeepScan` / `SyncRules`).
    pub active_card_volume: Option<String>,
    /// False = focus in left sidebar, True = focus in right game list.
    pub in_content: bool,
    /// Focused row inside `games`.
    pub game_sel: usize,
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
            rule_all_games: Vec::new(),
            rule_platforms: vec![None],
            rule_platform_idx: 0,
            rule_games: Vec::new(),
            rule_direct_games: 0,
            rule_sel: 0,
            sidebar_sel: 0,
            active_card_volume: None,
            in_content: false,
            game_sel: 0,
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
        let mut items = Vec::with_capacity(self.cards.len() + 4);
        items.push(RomsSidebarItem::AllCards);
        for i in 0..self.cards.len() {
            items.push(RomsSidebarItem::Card(i));
        }
        items.push(RomsSidebarItem::FastScan);
        items.push(RomsSidebarItem::DeepScan);
        items.push(RomsSidebarItem::SyncRules);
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
        let vk = self.active_card_volume.as_deref()?;
        self.cards.iter().find(|c| c.volume_key == vk)
    }

    pub fn active_platform(&self) -> Option<&str> {
        self.platforms
            .get(self.platform_idx)
            .and_then(|p| p.as_deref())
    }

    pub fn focused_game(&self) -> Option<&RomGameRow> {
        self.games.get(self.game_sel)
    }

    /// True when the `同步规则` Rules Library view is shown in the right pane.
    pub fn showing_rules_pane(&self) -> bool {
        self.focused_sidebar_item() == RomsSidebarItem::SyncRules
    }

    pub fn active_rule_platform(&self) -> Option<&str> {
        self.rule_platforms
            .get(self.rule_platform_idx)
            .and_then(|p| p.as_deref())
    }

    pub fn focused_rule_game(&self) -> Option<&RomRuleGameSummary> {
        self.rule_sel
            .checked_sub(1)
            .and_then(|idx| self.rule_games.get(idx))
    }

    pub fn total_unique_games(&self) -> usize {
        self.total_matched_games
    }

    pub fn busy(&self) -> bool {
        self.active_job.is_some()
    }

    pub fn is_loading_disk(&self) -> bool {
        self.disk_load_rx.is_some()
    }

    fn sidebar_index_for_active_card(&self) -> usize {
        if let Some(vk) = self.active_card_volume.as_deref() {
            if let Some(idx) = self.cards.iter().position(|c| c.volume_key == vk) {
                return 1 + idx;
            }
        }
        0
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
            if !self.roms.showing_rules_pane() {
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
                let _ = tx.send(RomsDiskSnapshot {
                    mounted: mounted_opt,
                    rules,
                    cards,
                    match_caches,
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
        self.roms.loaded = true;
        if let Some(vk) = self.roms.active_card_volume.as_deref() {
            if !self.roms.cards.iter().any(|c| c.volume_key == vk) {
                self.roms.active_card_volume = None;
            }
        }
        let max_sb = self.roms.sidebar_items().len().saturating_sub(1);
        self.roms.sidebar_sel = self.roms.sidebar_sel.min(max_sb);
        self.rebuild_roms_games(None);
        if self.page() == Page::Roms {
            if !was_loaded && !self.roms.showing_rules_pane() && !self.roms.games.is_empty() {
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
        self.apply_roms_disk_snapshot(RomsDiskSnapshot {
            mounted: None,
            rules,
            cards,
            match_caches,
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

        self.roms.scope_games = rom_catalog::build_rom_games_with_runtimes(
            &self.roms.rules,
            &self.roms.cards,
            &self.roms.match_caches,
            self.roms.active_card_volume.as_deref(),
            &self.apps,
            &runtime_specs,
            &installing,
            self.lang_code(),
        );
        self.roms.all_playable_games = if self.roms.active_card_volume.is_none() {
            self.roms
                .scope_games
                .iter()
                .filter(|g| g.is_playable())
                .cloned()
                .collect()
        } else {
            rom_catalog::build_rom_games_with_runtimes(
                &self.roms.rules,
                &self.roms.cards,
                &self.roms.match_caches,
                None,
                &self.apps,
                &runtime_specs,
                &installing,
                self.lang_code(),
            )
            .into_iter()
            .filter(RomGameRow::is_playable)
            .collect()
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

        self.apply_roms_platform_filter(keep_id.as_deref());
        self.rebuild_roms_rule_catalog();
    }

    fn rebuild_roms_rule_catalog(&mut self) {
        let keep_rule_plat = self.roms.active_rule_platform().map(ToOwned::to_owned);
        let keep_rule_id = self.roms.focused_rule_game().map(|g| g.id.clone());
        let matched_ids: HashSet<&str> = self
            .roms
            .match_caches
            .values()
            .flat_map(|mc| mc.results.iter())
            .filter(|r| !r.matches.is_empty())
            .map(|r| r.id.as_str())
            .collect();

        let mut grouped: BTreeMap<&str, Vec<&rom_catalog::RomRuleEntry>> = BTreeMap::new();
        for entry in &self.roms.rules.entries {
            grouped.entry(entry.id.as_str()).or_default().push(entry);
        }

        let lc = self.lang_code();
        let mut all_games: Vec<RomRuleGameSummary> = Vec::with_capacity(grouped.len());
        let mut direct_games = 0usize;
        for (id, entries) in grouped {
            let Some(first) = entries.first().copied() else {
                continue;
            };
            let can_direct = entries.iter().any(|e| e.can_direct_launch);
            if can_direct {
                direct_games += 1;
            }
            all_games.push(RomRuleGameSummary {
                repo: first.repo.clone(),
                id: id.to_owned(),
                platform: first.platform.clone(),
                name: first.name.clone(),
                names: first.names.clone(),
                color: first.color.clone(),
                device_icon_url: first.device_icon_url.clone(),
                slot_count: entries.len(),
                can_direct_launch: can_direct,
                matched: matched_ids.contains(id),
            });
        }
        all_games.sort_by(|a, b| {
            let pa = a.platform.as_deref().unwrap_or("other");
            let pb = b.platform.as_deref().unwrap_or("other");
            b.matched
                .cmp(&a.matched)
                .then_with(|| canonical_platform_order(pa).cmp(&canonical_platform_order(pb)))
                .then_with(|| pa.cmp(pb))
                .then_with(|| {
                    a.name_for(lc)
                        .to_ascii_lowercase()
                        .cmp(&b.name_for(lc).to_ascii_lowercase())
                })
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut plat_set: Vec<String> = Vec::new();
        for g in &all_games {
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

        self.roms.rule_all_games = all_games;
        self.roms.rule_direct_games = direct_games;
        self.roms.rule_platforms = platforms;
        self.roms.rule_platform_idx = keep_rule_plat
            .as_deref()
            .and_then(|kp| {
                self.roms
                    .rule_platforms
                    .iter()
                    .position(|p| p.as_deref() == Some(kp))
            })
            .unwrap_or(0);
        self.apply_roms_rule_platform_filter(keep_rule_id.as_deref());
    }

    fn apply_roms_rule_platform_filter(&mut self, keep_id: Option<&str>) {
        let active_plat = self.roms.active_rule_platform().map(ToOwned::to_owned);
        self.roms.rule_games = self
            .roms
            .rule_all_games
            .iter()
            .filter(|g| match active_plat.as_deref() {
                None => true,
                Some(p) => g.platform.as_deref().unwrap_or("other") == p,
            })
            .cloned()
            .collect();
        if self.roms.rule_sel == 0 {
            return;
        }
        if let Some(id) = keep_id {
            if let Some(pos) = self.roms.rule_games.iter().position(|g| g.id == id) {
                self.roms.rule_sel = pos + 1;
                return;
            }
        }
        self.roms.rule_sel = self.roms.rule_sel.min(self.roms.rule_games.len());
    }

    pub(super) fn switch_roms_rule_platform(&mut self, delta: i32) {
        let n = self.roms.rule_platforms.len();
        if n <= 1 {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let cur = self.roms.rule_platform_idx.min(n - 1) as i32;
        self.roms.rule_platform_idx = (cur + delta).rem_euclid(n as i32) as usize;
        self.apply_roms_rule_platform_filter(None);
        self.roms.rule_sel = 0;
        self.roms.moved = self.time;
        self.want_visible_rom_icons();
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    fn apply_roms_platform_filter(&mut self, keep_id: Option<&str>) {
        let active_plat = self.roms.active_platform().map(ToOwned::to_owned);
        self.roms.games = self
            .roms
            .scope_games
            .iter()
            .filter(|g| match active_plat.as_deref() {
                None => true,
                Some(p) => g.platform.as_deref().unwrap_or("other") == p,
            })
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
        if self.roms.showing_rules_pane() {
            if self.roms.rule_games.is_empty() {
                return;
            }
            let focus = self.roms.rule_sel.saturating_sub(1);
            let start = focus.saturating_sub(6);
            let end = (focus + 16).min(self.roms.rule_games.len());
            let urls: Vec<String> = self.roms.rule_games[start..end]
                .iter()
                .filter_map(|g| g.device_icon_url.clone())
                .filter(|u| !u.trim().is_empty())
                .collect();
            for url in urls {
                self.store.want(&url);
            }
            return;
        }
        if self.roms.games.is_empty() {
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
                    let _ = tx.send(RomsWorkerMsg::Done {
                        kind: RomsJobKind::SyncRules,
                        snapshot: RomsDiskSnapshot {
                            mounted: None,
                            rules,
                            cards,
                            match_caches,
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
                    let _ = tx.send(RomsWorkerMsg::Done {
                        kind: RomsJobKind::SyncRules,
                        snapshot: RomsDiskSnapshot {
                            mounted: None,
                            rules: fallback_rules,
                            cards,
                            match_caches,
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
            let _ = tx.send(RomsWorkerMsg::Done {
                kind: RomsJobKind::Rematch,
                snapshot: RomsDiskSnapshot {
                    mounted: None,
                    rules,
                    cards,
                    match_caches,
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
            let _ = tx.send(RomsWorkerMsg::Done {
                kind,
                snapshot: RomsDiskSnapshot {
                    mounted: None,
                    rules,
                    cards,
                    match_caches,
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
            tags: Vec::new(),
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

    fn scan_target_for_roms(&self) -> Option<String> {
        let card = self.roms.active_card()?;
        card.online.then(|| card.volume_key.clone())
    }

    pub(super) fn roms_page_input(&mut self, actions: &[Action]) {
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 => {
                    if self.roms.showing_rules_pane() {
                        self.switch_roms_rule_platform(-1);
                    } else {
                        self.switch_roms_platform(-1);
                    }
                    return;
                }
                Action::R2 => {
                    if self.roms.showing_rules_pane() {
                        self.switch_roms_rule_platform(1);
                    } else {
                        self.switch_roms_platform(1);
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
                        if self.roms.showing_rules_pane() {
                            self.roms.in_content = true;
                            self.roms.rule_sel = self.roms.rule_sel.min(self.roms.rule_games.len());
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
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
                            RomsSidebarItem::FastScan => {
                                let target = self.scan_target_for_roms();
                                self.start_roms_scan(ScanMode::Fast, target);
                            }
                            RomsSidebarItem::DeepScan => {
                                let target = self.scan_target_for_roms();
                                self.start_roms_scan(ScanMode::Deep, target);
                            }
                            RomsSidebarItem::SyncRules => {
                                self.roms.in_content = true;
                                self.roms.rule_sel = 0;
                                self.roms.moved = self.time;
                                self.want_visible_rom_icons();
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
            } else if self.roms.showing_rules_pane() {
                let total = 1 + self.roms.rule_games.len();
                match a {
                    Action::Up => {
                        if self.roms.rule_sel == 0 {
                            self.enter_top_nav_focus();
                        } else {
                            self.roms.rule_sel -= 1;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        }
                    }
                    Action::Down => {
                        if self.roms.rule_sel + 1 < total {
                            self.roms.rule_sel += 1;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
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
                    Action::A => {
                        if self.roms.rule_sel == 0 {
                            self.start_roms_sync_rules(true);
                        } else if let Some(rg) = self.roms.focused_rule_game().cloned() {
                            self.open_rom_detail_by_meta(
                                &rg.id,
                                &rg.repo,
                                &rg.name,
                                &rg.names,
                                rg.platform.as_deref(),
                                rg.color.as_deref(),
                                rg.device_icon_url.as_deref(),
                            );
                        }
                    }
                    Action::Start => {
                        if self.roms.rule_sel == 0 {
                            self.start_roms_sync_rules(true);
                        } else if let Some(rg) = self.roms.focused_rule_game().cloned() {
                            if let Some(playable) = self
                                .roms
                                .all_playable_games
                                .iter()
                                .find(|g| g.id == rg.id)
                                .cloned()
                            {
                                self.activate_rom_game(playable);
                            } else {
                                self.open_rom_detail_by_meta(
                                    &rg.id,
                                    &rg.repo,
                                    &rg.name,
                                    &rg.names,
                                    rg.platform.as_deref(),
                                    rg.color.as_deref(),
                                    rg.device_icon_url.as_deref(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                let n = self.roms.games.len();
                match a {
                    Action::Up => {
                        if self.roms.game_sel == 0 {
                            self.enter_top_nav_focus();
                        } else {
                            self.roms.game_sel -= 1;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        }
                    }
                    Action::Down => {
                        if self.roms.game_sel + 1 < n {
                            self.roms.game_sel += 1;
                            self.roms.moved = self.time;
                            self.want_visible_rom_icons();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, 0.2);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::Left | Action::B => {
                        self.roms.in_content = false;
                        self.roms.sidebar_sel = self.roms.sidebar_index_for_active_card();
                        self.roms.moved = self.time;
                        self.revision += 1;
                        self.ui_sound(if a == Action::B { Sfx::Back } else { Sfx::Move });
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
        if self.roms.showing_rules_pane() {
            self.roms.rule_sel = 0;
            self.want_visible_rom_icons();
            return;
        }
        let next_scope = match self.roms.focused_sidebar_item() {
            RomsSidebarItem::AllCards => Some(None),
            RomsSidebarItem::Card(i) => self
                .roms
                .cards
                .get(i)
                .map(|c| Some(c.volume_key.clone())),
            RomsSidebarItem::FastScan | RomsSidebarItem::DeepScan | RomsSidebarItem::SyncRules => {
                None
            }
        };
        if let Some(scope) = next_scope {
            if self.roms.active_card_volume != scope {
                self.roms.active_card_volume = scope;
                self.roms.game_sel = 0;
                self.rebuild_roms_games(None);
                self.want_visible_rom_icons();
            }
        }
    }
}
