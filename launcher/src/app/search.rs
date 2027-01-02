//! Zero-icon dense list views (`HomeView::List` and `StoreSection::All`) and
//! the shared right-side live search drawer (`Drawer::Search`) with real-time
//! Hanzi pinyin DP, polyphone, English, multi-word AND, T9 9-key, and Store
//! direct Gizlet ID / GitHub `owner/repo` lookup.

use super::{App, Drawer, HomeItem, Page, Sfx};
use crate::assets::platform;
use crate::i18n::T;
use crate::ime::Ime;
use crate::input::{Action, TextInput};
pub use crate::search_index::SearchPrefixMode;
use crate::search_index::{
    match_entry, parse_store_direct, MatchKind, PinyinTable, SearchEntry, StoreDirectTarget,
};
use crate::storefront::{StoreKind, StoreSection};
use gizlet_base::settings::Language;
use gizlet_packages::apps;
use gizlet_packages::gizlet_rom::matcher::PickerShellCandidate;
use gizlet_packages::rom_catalog::RomGameRow;
use gizlet_packages::store::Summary;
use std::collections::HashMap;

const MAX_QUERY_LEN: usize = 64;

/// Active keypad layout inside [`Drawer::Search`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SearchInputMode {
    #[default]
    Qwerty,
    T9,
}

/// Active focus zone inside the right-side [`Drawer::Search`] drawer so D-pad
/// Up/Down/Left/Right can reach Store source prefix pills (`Auto`/`gizlet.io/`/`github.com/`)
/// and the QWERTY keypad.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SearchFocusZone {
    Prefix(usize),
    #[default]
    Keypad,
}

/// Key inside the compact 5-row 10-column search drawer QWERTY layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKey {
    Char(char),
    Language,
    Clear,
    Space,
    Backspace,
    Done,
}

impl SearchKey {
    pub fn width(self) -> f32 {
        match self {
            Self::Char(_) => 1.0,
            Self::Language => 1.8,
            Self::Clear => 1.5,
            Self::Space => 2.6,
            Self::Backspace => 1.6,
            Self::Done => 2.5,
        }
    }
}

const KB_ROW_0: &[SearchKey] = &[
    SearchKey::Char('1'), SearchKey::Char('2'), SearchKey::Char('3'), SearchKey::Char('4'), SearchKey::Char('5'),
    SearchKey::Char('6'), SearchKey::Char('7'), SearchKey::Char('8'), SearchKey::Char('9'), SearchKey::Char('0'),
];
const KB_ROW_1: &[SearchKey] = &[
    SearchKey::Char('q'), SearchKey::Char('w'), SearchKey::Char('e'), SearchKey::Char('r'), SearchKey::Char('t'),
    SearchKey::Char('y'), SearchKey::Char('u'), SearchKey::Char('i'), SearchKey::Char('o'), SearchKey::Char('p'),
];
const KB_ROW_2: &[SearchKey] = &[
    SearchKey::Char('a'), SearchKey::Char('s'), SearchKey::Char('d'), SearchKey::Char('f'), SearchKey::Char('g'),
    SearchKey::Char('h'), SearchKey::Char('j'), SearchKey::Char('k'), SearchKey::Char('l'), SearchKey::Char('/'),
];
const KB_ROW_3: &[SearchKey] = &[
    SearchKey::Char('z'), SearchKey::Char('x'), SearchKey::Char('c'), SearchKey::Char('v'), SearchKey::Char('b'),
    SearchKey::Char('n'), SearchKey::Char('m'), SearchKey::Char('-'), SearchKey::Char('_'), SearchKey::Char('.'),
];
const KB_ROW_4: &[SearchKey] = &[
    SearchKey::Language,
    SearchKey::Clear,
    SearchKey::Space,
    SearchKey::Backspace,
    SearchKey::Done,
];

pub const SEARCH_KB_ROWS: [&[SearchKey]; 5] = [KB_ROW_0, KB_ROW_1, KB_ROW_2, KB_ROW_3, KB_ROW_4];

/// Persistent in-session state for the zero-icon dense lists and [`Drawer::Search`].
pub struct DenseListSearchState {
    pub home_query: String,
    pub roms_query: String,
    pub store_query: String,
    pub picker_query: String,
    pub home_input_mode: SearchInputMode,
    pub roms_input_mode: SearchInputMode,
    pub store_input_mode: SearchInputMode,
    pub picker_input_mode: SearchInputMode,
    pub prefix_mode: SearchPrefixMode,
    /// Drafts belong to the open drawer, never to the saved Home or Store query.
    pub ime: Ime,
    /// While `Drawer::Search` is open: `false` = focus on right drawer keypad,
    /// `true` = focus on left live-filtered list (seamless `←` / `→` handoff).
    pub focus_list: bool,
    pub zone: SearchFocusZone,
    pub kb_row: usize,
    pub kb_col: usize,
    pub home_list_sel: usize,
    pub roms_list_sel: usize,
    pub picker_list_sel: usize,
    pub home_az_sort: bool,
    pub roms_az_sort: bool,
    /// Active platform filter for `Page::Roms` `Select` playable games list (`None` = All).
    pub roms_platform: Option<String>,
    pub store_az_sort: bool,
    /// Center A–Z jump bubble `(letter, timestamp_secs)` shown for 0.65 s.
    pub az_flash: Option<(char, f64)>,
    home_index_key: (u64, Language),
    home_index: HashMap<String, SearchEntry>,
    roms_index_key: (u64, Language),
    roms_index: HashMap<String, SearchEntry>,
    pub(crate) picker_index_key: (u64, Language),
    picker_index: HashMap<String, SearchEntry>,
    store_index_key: (u64, StoreSection, StoreKind, u32, Language),
    store_index: HashMap<String, SearchEntry>,
    /// What each `store_index` entry was built from, so a new catalog page or a
    /// refreshed list rebuilds only the entries that changed.
    store_index_fp: HashMap<String, u64>,
}

impl Default for DenseListSearchState {
    fn default() -> Self {
        Self {
            home_query: String::new(),
            roms_query: String::new(),
            store_query: String::new(),
            picker_query: String::new(),
            home_input_mode: SearchInputMode::Qwerty,
            roms_input_mode: SearchInputMode::Qwerty,
            store_input_mode: SearchInputMode::Qwerty,
            picker_input_mode: SearchInputMode::Qwerty,
            prefix_mode: SearchPrefixMode::Auto,
            ime: Ime::default(),
            focus_list: false,
            zone: SearchFocusZone::Keypad,
            kb_row: 1,
            kb_col: 0,
            home_list_sel: 0,
            roms_list_sel: 0,
            picker_list_sel: 0,
            home_az_sort: false,
            roms_az_sort: false,
            roms_platform: None,
            store_az_sort: false,
            az_flash: None,
            home_index_key: (u64::MAX, Language::ZhCn),
            home_index: HashMap::new(),
            roms_index_key: (u64::MAX, Language::ZhCn),
            roms_index: HashMap::new(),
            picker_index_key: (u64::MAX, Language::ZhCn),
            picker_index: HashMap::new(),
            store_index_key: (u64::MAX, StoreSection::All, StoreKind::All, u32::MAX, Language::ZhCn),
            store_index: HashMap::new(),
            store_index_fp: HashMap::new(),
        }
    }
}

/// One row in `Page::RomMatchPicker`'s zero-icon Store-shell selector.
#[derive(Clone, Copy)]
pub struct PickerListRow<'a> {
    pub candidate: &'a PickerShellCandidate,
    pub match_kind: Option<MatchKind>,
}

/// One row in Home's zero-icon dense list (`HomeView::List`).
#[derive(Clone, Copy)]
pub struct HomeListRow<'a> {
    pub item: HomeItem<'a>,
    pub letter: char,
    pub match_kind: Option<MatchKind>,
}

/// One row in My ROMs' zero-icon playable-games search list (`Select`).
#[derive(Clone, Copy)]
pub struct RomsListRow<'a> {
    pub game: &'a RomGameRow,
    pub letter: char,
    pub match_kind: Option<MatchKind>,
}

/// One row in Store · All's zero-icon dense list (`StoreSection::All`).
#[derive(Clone)]
pub enum StoreListRow<'a> {
    Direct(StoreDirectTarget),
    Item {
        summary: &'a Summary,
        letter: char,
        match_kind: Option<MatchKind>,
    },
}

impl DenseListSearchState {
    /// A hash of everything [`Self::build_store_entry`] reads.
    fn store_entry_fingerprint(g: &Summary, l: Language) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&g.id, &g.repo, &g.name, &g.names, &g.kind, &g.category, &g.platform, &g.tags).hash(&mut h);
        std::mem::discriminant(&l).hash(&mut h);
        h.finish()
    }

    fn build_store_entry(g: &Summary, l: Language) -> SearchEntry {
        let lc = l.app_code();
        let primary = g.name_for(lc);
        let mut names: Vec<&str> = Vec::with_capacity(2 + g.names.len());
        names.push(&g.name);
        for v in g.names.values() {
            names.push(v.as_str());
        }
        let mut meta: Vec<&str> = Vec::new();
        if g.kind == "service" {
            meta.push("service");
            meta.push("服务");
        } else if g.category.as_deref() == Some("game") {
            meta.push("game");
            meta.push("游戏");
        } else {
            meta.push("app");
            meta.push("应用");
        }
        if let Some(pk) = g.platform.as_deref() {
            meta.push(pk);
            if let Some(pl) = platform(pk) {
                meta.push(pl.name);
                meta.push(pl.display_name(l));
            }
        }
        if super::launcher_tagged(&g.tags) {
            meta.push(T::TagLauncher.get(l));
        }
        meta.extend(g.tags.iter().map(String::as_str));
        SearchEntry::build(&g.id, &g.repo, primary, names, meta)
    }

    /// Rows rendered in Store · All's zero-icon dense list (`StoreSection::All`),
    /// including the pinned row-0 direct-resolve target for Gizlet IDs and GitHub paths.
    pub(crate) fn store_rows<'a>(&self, items: &'a [Summary], lang: Language) -> Vec<StoreListRow<'a>> {
        let lc = lang.app_code();
        let table = PinyinTable::global();
        let query = self.store_query.trim();
        let is_t9 = self.store_input_mode == SearchInputMode::T9;

        if query.is_empty() {
            let mut rows: Vec<StoreListRow<'_>> = items
                .iter()
                .map(|g| {
                    let letter = self
                        .store_index
                        .get(&g.repo)
                        .map_or_else(|| table.initial_letter(g.name_for(lc)), |e| e.letter);
                    StoreListRow::Item { summary: g, letter, match_kind: None }
                })
                .collect();
            if self.store_az_sort {
                rows.sort_by(|a, b| match (a, b) {
                    (StoreListRow::Item { summary: sa, letter: la, .. }, StoreListRow::Item { summary: sb, letter: lb, .. }) => {
                        az_ord(*la, *lb)
                            .then_with(|| sa.name_for(lc).to_lowercase().cmp(&sb.name_for(lc).to_lowercase()))
                    }
                    _ => std::cmp::Ordering::Equal,
                });
            }
            return rows;
        }

        let mut scored: Vec<(u8, StoreListRow<'_>)> = Vec::new();
        for g in items {
            let cached = self.store_index.get(&g.repo);
            let owned;
            let entry = match cached {
                Some(e) => e,
                None => {
                    owned = Self::build_store_entry(g, lang);
                    &owned
                }
            };
            if let Some(m) = match_entry(entry, query, is_t9) {
                scored.push((
                    m.tier,
                    StoreListRow::Item { summary: g, letter: entry.letter, match_kind: Some(m.kind) },
                ));
            }
        }
        scored.sort_by_key(|(tier, _)| *tier);

        let mut rows = Vec::with_capacity(scored.len() + 1);
        if !is_t9 {
            let pairs: Vec<(&str, &str)> = items.iter().map(|g| (g.id.as_str(), g.repo.as_str())).collect();
            if let Some(direct) = parse_store_direct(query, self.prefix_mode, &pairs, scored.len()) {
                rows.push(StoreListRow::Direct(direct));
            }
        }
        rows.extend(scored.into_iter().map(|(_, r)| r));
        rows
    }
}

impl App {
    pub fn in_home_list(&self) -> bool {
        matches!(self.page(), Page::Home | Page::Library)
            && (self.redesign.quick_list
                || self.redesign.drawer == Drawer::Search
                || self.redesign.home_view == super::HomeView::List)
    }

    pub fn in_roms_list(&self) -> bool {
        self.page() == Page::Roms
            && (self.redesign.quick_list || self.redesign.drawer == Drawer::Search)
    }

    pub fn in_store_all_list(&self) -> bool {
        self.page() == Page::Store
            && (self.redesign.quick_list || self.redesign.drawer == Drawer::Search)
    }

    pub fn in_rom_match_picker(&self) -> bool {
        self.page() == Page::RomMatchPicker
    }

    pub fn in_dense_list(&self) -> bool {
        self.in_home_list()
            || self.in_roms_list()
            || self.in_store_all_list()
            || self.in_rom_match_picker()
    }

    pub fn active_search_input_mode(&self) -> SearchInputMode {
        match self.page() {
            Page::Store => self.redesign.search.store_input_mode,
            Page::Roms => self.redesign.search.roms_input_mode,
            Page::RomMatchPicker => self.redesign.search.picker_input_mode,
            _ => self.redesign.search.home_input_mode,
        }
    }

    fn active_search_input_mode_mut(&mut self) -> &mut SearchInputMode {
        match self.page() {
            Page::Store => &mut self.redesign.search.store_input_mode,
            Page::Roms => &mut self.redesign.search.roms_input_mode,
            Page::RomMatchPicker => &mut self.redesign.search.picker_input_mode,
            _ => &mut self.redesign.search.home_input_mode,
        }
    }

    pub fn active_search_query(&self) -> &str {
        match self.page() {
            Page::Store => &self.redesign.search.store_query,
            Page::Roms => &self.redesign.search.roms_query,
            Page::RomMatchPicker => &self.redesign.search.picker_query,
            _ => &self.redesign.search.home_query,
        }
    }

    fn active_search_query_mut(&mut self) -> &mut String {
        match self.page() {
            Page::Store => &mut self.redesign.search.store_query,
            Page::Roms => &mut self.redesign.search.roms_query,
            Page::RomMatchPicker => &mut self.redesign.search.picker_query,
            _ => &mut self.redesign.search.home_query,
        }
    }

    fn build_home_entry(&self, pkg: &apps::App) -> SearchEntry {
        let l = self.lang();
        let lc = self.lang_code();
        let primary = pkg.manifest.name_for(lc);
        let mut names: Vec<&str> = Vec::with_capacity(2 + pkg.manifest.names.len());
        names.push(&pkg.manifest.name);
        for v in pkg.manifest.names.values() {
            names.push(v.as_str());
        }
        let mut meta: Vec<&str> = Vec::new();
        if let Some(pk) = self.package_platform(pkg) {
            meta.push(pk);
            if let Some(pl) = platform(pk) {
                meta.push(pl.name);
                meta.push(pl.display_name(l));
            }
        }
        if self.is_game(pkg) {
            meta.push("game");
            meta.push("游戏");
        } else {
            meta.push("app");
            meta.push("应用");
        }
        let tags = self.package_tags(pkg);
        if super::launcher_tagged(tags) {
            meta.push(T::TagLauncher.get(l));
        }
        meta.extend(tags.iter().map(String::as_str));
        let repo = self
            .store
            .origins
            .get(pkg.id())
            .map_or("", |o| o.repo.as_str());
        SearchEntry::build(pkg.id(), repo, primary, names, meta)
    }

    fn build_roms_entry(&self, game: &RomGameRow) -> SearchEntry {
        let l = self.lang();
        let lc = self.lang_code();
        let primary = game.name_for(lc);
        let mut names: Vec<&str> = Vec::with_capacity(2 + game.names.len());
        names.push(&game.name);
        for v in game.names.values() {
            names.push(v.as_str());
        }
        let mut meta: Vec<&str> = Vec::new();
        meta.push("rom");
        meta.push("游戏");
        if let Some(pk) = game.platform.as_deref() {
            meta.push(pk);
            if let Some(pl) = platform(pk) {
                meta.push(pl.name);
                meta.push(pl.display_name(l));
            }
        }
        if !game.primary_card_name.is_empty() {
            meta.push(&game.primary_card_name);
        }
        SearchEntry::build(&game.id, &game.repo, primary, names, meta)
    }

    fn build_picker_entry(cand: &PickerShellCandidate, lang: Language) -> SearchEntry {
        let mut names: Vec<&str> = Vec::with_capacity(2 + cand.names.len());
        names.push(&cand.name);
        for v in cand.names.values() {
            names.push(v.as_str());
        }
        let mut meta: Vec<&str> = vec![&cand.platform];
        if let Some(pl) = platform(&cand.platform) {
            meta.push(pl.name);
            meta.push(pl.display_name(lang));
        }
        SearchEntry::build(&cand.id, &cand.repo, &cand.display_name, names, meta)
    }

    /// Rebuilds the cached in-memory pinyin indices whenever installed apps, playable
    /// ROM games, Store `All` catalog, or language changes. Store entries whose inputs did not change
    /// are kept: building every pinyin entry of a 1,000-item catalog took 11–16 ms on
    /// an R36S, each time a page of it arrived.
    pub fn sync_search_indices(&mut self) {
        let lang = self.lang();
        if self.page() == Page::RomMatchPicker {
            let pk = (
                self.roms
                    .picker
                    .as_ref()
                    .map_or(0, |p| p.candidates.len() as u64 ^ (self.roms.revision << 16)),
                lang,
            );
            if self.redesign.search.picker_index_key != pk {
                let entries: HashMap<String, SearchEntry> = self
                    .roms
                    .picker
                    .as_ref()
                    .map(|p| {
                        p.candidates
                            .iter()
                            .map(|c| (c.id.clone(), Self::build_picker_entry(c, lang)))
                            .collect()
                    })
                    .unwrap_or_default();
                self.redesign.search.picker_index = entries;
                self.redesign.search.picker_index_key = pk;
            }
        }
        let hk = (self.apps_revision, lang);
        if self.redesign.search.home_index_key != hk {
            let entries: HashMap<String, SearchEntry> = self
                .apps
                .iter()
                .filter(|pkg| !self.is_hidden_from_home(pkg))
                .map(|pkg| (pkg.id().to_owned(), self.build_home_entry(pkg)))
                .collect();
            self.redesign.search.home_index = entries;
            self.redesign.search.home_index_key = hk;
        }
        if self.page() == Page::Roms || self.in_roms_list() {
            let rk = (self.roms.revision, lang);
            if self.redesign.search.roms_index_key != rk {
                let entries: HashMap<String, SearchEntry> = self
                    .roms
                    .all_playable_games
                    .iter()
                    .map(|g| (g.id.clone(), self.build_roms_entry(g)))
                    .collect();
                self.redesign.search.roms_index = entries;
                self.redesign.search.roms_index_key = rk;
            }
        }
        if self.store.section.is_list() || self.in_store_all_list() {
            let sk = (
                self.store.browse_rev,
                self.store.section,
                self.store.store_kind,
                self.store.store_tags,
                lang,
            );
            if self.redesign.search.store_index_key != sk {
                let search = &mut self.redesign.search;
                let mut old = std::mem::take(&mut search.store_index);
                let mut old_fp = std::mem::take(&mut search.store_index_fp);
                let items = self.store.browse_display_items();
                let mut entries = HashMap::with_capacity(items.len());
                let mut fps = HashMap::with_capacity(items.len());
                for g in items {
                    let fp = DenseListSearchState::store_entry_fingerprint(g, lang);
                    let entry = match (old.remove(&g.repo), old_fp.remove(&g.repo)) {
                        (Some(entry), Some(was)) if was == fp => entry,
                        _ => DenseListSearchState::build_store_entry(g, lang),
                    };
                    entries.insert(g.repo.clone(), entry);
                    fps.insert(g.repo.clone(), fp);
                }
                search.store_index = entries;
                search.store_index_fp = fps;
                search.store_index_key = sk;
            }
        }
    }

    fn home_item_playability_tier(&self, item: HomeItem<'_>) -> u8 {
        match item {
            HomeItem::Downloading(..) | HomeItem::Unpacking(..) => 0,
            HomeItem::Installed(pkg) => {
                if self.store.unpack_job_for(pkg.id()).is_some() {
                    0
                } else {
                    self.package_playability_tier(pkg.id())
                }
            }
        }
    }

    /// Rows rendered in Home's `Select` all-search list: ALWAYS covers all installed
    /// apps (plus active downloads/unpacks) regardless of the underlying Home view/filter.
    /// Unplayable apps (`Offline` / `Missing`) are ordered after playable apps.
    pub fn home_list_rows(&self) -> Vec<HomeListRow<'_>> {
        let lc = self.lang_code();
        let table = PinyinTable::global();
        let query = self.redesign.search.home_query.trim();
        let is_t9 = self.redesign.search.home_input_mode == SearchInputMode::T9;

        let mut base: Vec<HomeItem<'_>> = self
            .home_downloading_jobs()
            .into_iter()
            .map(|(job, st)| HomeItem::Downloading(job, st))
            .chain(
                self.home_inbox_unpacking_items()
                    .into_iter()
                    .map(|(item, st)| HomeItem::Unpacking(item, st)),
            )
            .collect();
        let mut installed: Vec<&apps::App> = self
            .home_packages()
            .iter()
            .filter(|pkg| !self.is_hidden_from_home(pkg))
            .collect();
        if query.is_empty() && !self.redesign.search.home_az_sort {
            match self.redesign.home_filter.sort {
                0 => installed.sort_by(|a, b| {
                    self.package_playability_tier(a.id())
                        .cmp(&self.package_playability_tier(b.id()))
                        .then_with(|| b.installed.cmp(&a.installed))
                        .then_with(|| a.id().cmp(b.id()))
                }),
                2 => installed.sort_by(|a, b| {
                    self.package_playability_tier(a.id())
                        .cmp(&self.package_playability_tier(b.id()))
                        .then_with(|| {
                            a.manifest
                                .name_for(lc)
                                .to_ascii_lowercase()
                                .cmp(&b.manifest.name_for(lc).to_ascii_lowercase())
                        })
                        .then_with(|| a.id().cmp(b.id()))
                }),
                _ => installed.sort_by_key(|pkg| self.package_playability_tier(pkg.id())),
            }
        }
        base.extend(installed.into_iter().map(HomeItem::Installed));

        if query.is_empty() {
            let mut rows: Vec<HomeListRow<'_>> = base
                .into_iter()
                .map(|item| {
                    let letter = match item {
                        HomeItem::Installed(pkg) => self
                            .redesign
                            .search
                            .home_index
                            .get(pkg.id())
                            .map_or_else(|| table.initial_letter(pkg.manifest.name_for(lc)), |e| e.letter),
                        HomeItem::Downloading(job, _) => {
                            let name = self.store.summary_for_job(job).map_or(job.name.as_str(), |s| s.name_for(lc));
                            table.initial_letter(name)
                        }
                        HomeItem::Unpacking(item, _) => table.initial_letter(item.name_for(lc)),
                    };
                    HomeListRow { item, letter, match_kind: None }
                })
                .collect();
            if self.redesign.search.home_az_sort {
                rows.sort_by(|a, b| {
                    let na = match a.item {
                        HomeItem::Installed(p) => p.manifest.name_for(lc),
                        HomeItem::Downloading(j, _) => j.name.as_str(),
                        HomeItem::Unpacking(p, _) => p.name_for(lc),
                    };
                    let nb = match b.item {
                        HomeItem::Installed(p) => p.manifest.name_for(lc),
                        HomeItem::Downloading(j, _) => j.name.as_str(),
                        HomeItem::Unpacking(p, _) => p.name_for(lc),
                    };
                    self.home_item_playability_tier(a.item)
                        .cmp(&self.home_item_playability_tier(b.item))
                        .then_with(|| az_ord(a.letter, b.letter))
                        .then_with(|| na.to_lowercase().cmp(&nb.to_lowercase()))
                });
            } else {
                rows.sort_by_key(|r| self.home_item_playability_tier(r.item));
            }
            return rows;
        }

        let mut scored: Vec<((u8, u8), HomeListRow<'_>)> = Vec::new();
        for item in base {
            let play_tier = self.home_item_playability_tier(item);
            match item {
                HomeItem::Installed(pkg) => {
                    let cached = self.redesign.search.home_index.get(pkg.id());
                    let owned;
                    let entry = match cached {
                        Some(e) => e,
                        None => {
                            owned = self.build_home_entry(pkg);
                            &owned
                        }
                    };
                    if let Some(m) = match_entry(entry, query, is_t9) {
                        scored.push((
                            (m.tier, play_tier),
                            HomeListRow { item, letter: entry.letter, match_kind: Some(m.kind) },
                        ));
                    }
                }
                HomeItem::Downloading(job, _) => {
                    let summary = self.store.summary_for_job(job);
                    let name = summary.map_or(job.name.as_str(), |s| s.name_for(lc));
                    let entry = match summary {
                        Some(s) => DenseListSearchState::build_store_entry(s, self.lang()),
                        None => SearchEntry::build(&job.id, &job.repo, name, [job.name.as_str()], []),
                    };
                    if let Some(m) = match_entry(&entry, query, is_t9) {
                        scored.push((
                            (m.tier, play_tier),
                            HomeListRow { item, letter: entry.letter, match_kind: Some(m.kind) },
                        ));
                    }
                }
                HomeItem::Unpacking(pending, _) => {
                    let name = pending.name_for(lc);
                    let aliases: Vec<&str> = pending.names.values().map(String::as_str).collect();
                    let entry = SearchEntry::build(&pending.id, "", name, aliases, []);
                    if let Some(m) = match_entry(&entry, query, is_t9) {
                        scored.push((
                            (m.tier, play_tier),
                            HomeListRow { item, letter: entry.letter, match_kind: Some(m.kind) },
                        ));
                    }
                }
            }
        }
        scored.sort_by_key(|(key, _)| *key);
        scored.into_iter().map(|(_, row)| row).collect()
    }

    /// Dynamic platforms available across all currently playable ROM games (`None` = All),
    /// ordered by canonical platform order for the `L2`/`R2` filter bar.
    pub fn roms_list_platforms(&self) -> Vec<Option<String>> {
        let mut plat_set: Vec<String> = Vec::new();
        for g in &self.roms.all_playable_games {
            let key = g.platform.as_deref().unwrap_or("other");
            if !plat_set.iter().any(|p| p.eq_ignore_ascii_case(key)) {
                plat_set.push(key.to_owned());
            }
        }
        plat_set.sort_by(|a, b| {
            super::roms::canonical_platform_order(a)
                .cmp(&super::roms::canonical_platform_order(b))
                .then_with(|| a.cmp(b))
        });
        let mut out = Vec::with_capacity(plat_set.len() + 1);
        out.push(None);
        out.extend(plat_set.into_iter().map(Some));
        out
    }

    /// Rows rendered in My ROMs' `Select` quick-search list: covers ALL currently
    /// playable games across all mounted online cards (filtered by the `L2`/`R2`
    /// platform bar when a specific platform is picked) so the user can search and
    /// launch any playable ROM/port directly.
    pub fn roms_list_rows(&self) -> Vec<RomsListRow<'_>> {
        let lc = self.lang_code();
        let table = PinyinTable::global();
        let query = self.redesign.search.roms_query.trim();
        let is_t9 = self.redesign.search.roms_input_mode == SearchInputMode::T9;
        let active_plat = self.redesign.search.roms_platform.as_deref();
        let matches_plat = |g: &RomGameRow| match active_plat {
            None => true,
            Some(p) => g.platform.as_deref().unwrap_or("other").eq_ignore_ascii_case(p),
        };

        if query.is_empty() {
            let mut rows: Vec<RomsListRow<'_>> = self
                .roms
                .all_playable_games
                .iter()
                .filter(|g| matches_plat(g))
                .map(|g| {
                    let letter = self
                        .redesign
                        .search
                        .roms_index
                        .get(&g.id)
                        .map_or_else(|| table.initial_letter(g.name_for(lc)), |e| e.letter);
                    RomsListRow { game: g, letter, match_kind: None }
                })
                .collect();
            if self.redesign.search.roms_az_sort {
                rows.sort_by(|a, b| {
                    az_ord(a.letter, b.letter)
                        .then_with(|| a.game.name_for(lc).to_lowercase().cmp(&b.game.name_for(lc).to_lowercase()))
                        .then_with(|| a.game.id.cmp(&b.game.id))
                });
            } else {
                rows.sort_by(|a, b| {
                    a.game
                        .state
                        .cmp(&b.game.state)
                        .then_with(|| a.game.name_for(lc).to_lowercase().cmp(&b.game.name_for(lc).to_lowercase()))
                        .then_with(|| a.game.id.cmp(&b.game.id))
                });
            }
            return rows;
        }

        let mut scored: Vec<((u8, gizlet_packages::rom_catalog::RomGameState), RomsListRow<'_>)> = Vec::new();
        for g in self.roms.all_playable_games.iter().filter(|g| matches_plat(g)) {
            let cached = self.redesign.search.roms_index.get(&g.id);
            let owned;
            let entry = match cached {
                Some(e) => e,
                None => {
                    owned = self.build_roms_entry(g);
                    &owned
                }
            };
            if let Some(m) = match_entry(entry, query, is_t9) {
                scored.push((
                    (m.tier, g.state),
                    RomsListRow { game: g, letter: entry.letter, match_kind: Some(m.kind) },
                ));
            }
        }
        scored.sort_by_key(|(key, _)| *key);
        scored.into_iter().map(|(_, row)| row).collect()
    }

    pub fn store_all_rows(&self) -> Vec<StoreListRow<'_>> {
        self.redesign.search.store_rows(self.store.browse_display_items(), self.lang())
    }

    pub fn picker_list_rows(&self) -> Vec<PickerListRow<'_>> {
        let Some(picker) = self.roms.picker.as_ref() else {
            return Vec::new();
        };
        let query = self.redesign.search.picker_query.trim();
        if query.is_empty() {
            return picker
                .candidates
                .iter()
                .map(|c| PickerListRow {
                    candidate: c,
                    match_kind: None,
                })
                .collect();
        }
        let mut scored: Vec<((bool, u8), PickerListRow<'_>)> = Vec::new();
        for c in &picker.candidates {
            let cached = self.redesign.search.picker_index.get(&c.id);
            let owned;
            let entry = match cached {
                Some(e) => e,
                None => {
                    owned = Self::build_picker_entry(c, self.lang());
                    &owned
                }
            };
            if let Some(m) = match_entry(entry, query, false) {
                scored.push((
                    (!c.recommended, m.tier),
                    PickerListRow {
                        candidate: c,
                        match_kind: Some(m.kind),
                    },
                ));
            }
        }
        scored.sort_by_key(|(key, _)| *key);
        scored.into_iter().map(|(_, row)| row).collect()
    }

    pub fn rom_match_picker_input(&mut self, actions: &[Action]) {
        self.sync_search_indices();
        for &a in actions {
            match a {
                Action::B => {
                    self.roms.picker = None;
                    if self.pages.len() > 1 {
                        self.pages.pop();
                    }
                    self.ui_sound(Sfx::Back);
                    return;
                }
                Action::X | Action::Select => {
                    self.redesign.drawer = Drawer::Search;
                    self.redesign.search.focus_list = false;
                    self.revision += 1;
                    self.ui_sound(Sfx::Confirm);
                    return;
                }
                Action::Up | Action::Down => {
                    let n = self.picker_list_rows().len();
                    if n == 0 {
                        continue;
                    }
                    let cur = self.redesign.search.picker_list_sel.min(n - 1);
                    let next = if a == Action::Up {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(n - 1)
                    };
                    if next != cur {
                        self.redesign.search.picker_list_sel = next;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::A | Action::Start => {
                    self.confirm_rom_match_picker();
                    return;
                }
                _ => {}
            }
        }
    }

    pub fn dense_list_row_count(&self) -> usize {
        if self.in_rom_match_picker() {
            self.picker_list_rows().len()
        } else if self.in_store_all_list() {
            self.store_all_rows().len()
        } else if self.in_roms_list() {
            self.roms_list_rows().len()
        } else {
            self.home_list_rows().len()
        }
    }

    fn activate_roms_list_row(&mut self) {
        let rows = self.roms_list_rows();
        if rows.is_empty() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let sel = self.redesign.search.roms_list_sel.min(rows.len() - 1);
        let game = rows[sel].game.clone();
        self.activate_rom_game(game);
    }

    fn open_roms_list_detail(&mut self) {
        let rows = self.roms_list_rows();
        if rows.is_empty() {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let sel = self.redesign.search.roms_list_sel.min(rows.len() - 1);
        let game = rows[sel].game.clone();
        self.open_rom_game_detail(&game);
    }

    pub fn home_list_focused_id(&self) -> Option<String> {
        let rows = self.home_list_rows();
        rows.get(self.redesign.search.home_list_sel.min(rows.len().saturating_sub(1)))
            .map(|r| r.item.id().to_owned())
    }

    pub fn refocus_home_list(&mut self, id: Option<&str>) {
        let rows = self.home_list_rows();
        if rows.is_empty() {
            self.redesign.search.home_list_sel = 0;
            return;
        }
        self.redesign.search.home_list_sel = id
            .and_then(|want| rows.iter().position(|r| r.item.id() == want))
            .unwrap_or_else(|| self.redesign.search.home_list_sel.min(rows.len() - 1));
    }

    fn launch_store_all_row(&mut self) {
        let rows = self.store_all_rows();
        let sel = self.store.store_sel.min(rows.len().saturating_sub(1));
        let card = match rows.get(sel) {
            Some(StoreListRow::Item { summary, .. }) => *summary,
            Some(StoreListRow::Direct(target)) => {
                let Some(card) = target.matched_index.and_then(|idx| self.store.browse_items().get(idx)) else {
                    // Unresolved links have no known app ID. Only A can resolve them.
                    self.toast(self.t(if target.ready { T::SearchDirectReady } else { T::SearchDirectMore }));
                    return self.ui_sound(Sfx::Edge);
                };
                card
            }
            None => return self.ui_sound(Sfx::Edge),
        };
        let card = card.clone();
        self.launch_store_summary(&card);
    }

    pub(super) fn activate_store_all_row(&mut self) {
        let rows = self.store_all_rows();
        if rows.is_empty() {
            let failed_no_network = match self.store.browse_status() {
                crate::storefront::CatalogStatus::Failed(err) => Some(self.store_error_is_no_network(err)),
                _ => None,
            };
            match failed_no_network {
                Some(true) => self.open_settings_cat_focus(super::Category::Wifi, true),
                Some(false) => self.store.ensure_browse(true),
                None => {}
            }
            return;
        }
        let sel = self.store.store_sel.min(rows.len() - 1);
        match rows[sel].clone() {
            StoreListRow::Direct(target) => {
                if let Some(idx) = target.matched_index {
                    if let Some(card) = self.store.browse_items().get(idx).cloned() {
                        self.open_store_card(card);
                        return;
                    }
                }
                if target.ready {
                    self.store.resolve(target.resolve_link);
                    self.toast(self.t(T::StoreOpening));
                    self.revision += 1;
                } else {
                    self.open_drawer(Drawer::Search);
                    self.toast(self.t(T::SearchDirectMore));
                }
            }
            StoreListRow::Item { summary, .. } => {
                let card = summary.clone();
                self.open_store_card(card);
            }
        }
    }

    fn step_home_list_letter(&mut self, delta: i32) {
        if self.redesign.search.home_query.trim().is_empty() {
            self.redesign.search.home_az_sort = true;
        }
        let rows = self.home_list_rows();
        if rows.is_empty() {
            return;
        }
        // Group consecutive `(playability_tier, letter)` runs so A–Z jumping walks cleanly
        // through playable A–Z and then unplayable A–Z without skipping repeated letters.
        let mut stops: Vec<((u8, char), usize)> = Vec::new();
        for (idx, r) in rows.iter().enumerate() {
            let key = (self.home_item_playability_tier(r.item), r.letter);
            if stops.last().map(|(k, _)| *k) != Some(key) && !stops.iter().any(|(k, _)| *k == key) {
                stops.push((key, idx));
            }
        }
        if stops.is_empty() {
            return;
        }
        let cur_row = &rows[self.redesign.search.home_list_sel.min(rows.len() - 1)];
        let cur_key = (self.home_item_playability_tier(cur_row.item), cur_row.letter);
        let pos = stops.iter().position(|(k, _)| *k == cur_key).unwrap_or(0) as i32;
        let ((_, next_letter), next_idx) = stops[(pos + delta).rem_euclid(stops.len() as i32) as usize];
        self.pending_install_focus = None;
        self.redesign.search.home_list_sel = next_idx;
        self.redesign.search.az_flash = Some((next_letter, self.time));
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    fn step_store_all_letter(&mut self, delta: i32) {
        if self.redesign.search.store_query.trim().is_empty() {
            self.redesign.search.store_az_sort = true;
        }
        let rows = self.store_all_rows();
        if rows.is_empty() {
            return;
        }
        let mut letters: Vec<char> = Vec::new();
        for r in &rows {
            if let StoreListRow::Item { letter, .. } = r {
                if !letters.contains(letter) {
                    letters.push(*letter);
                }
            }
        }
        if letters.is_empty() {
            return;
        }
        let cur = match rows.get(self.store.store_sel.min(rows.len() - 1)) {
            Some(StoreListRow::Item { letter, .. }) => *letter,
            _ => letters[0],
        };
        let pos = letters.iter().position(|&c| c == cur).unwrap_or(0) as i32;
        let next_letter = letters[(pos + delta).rem_euclid(letters.len() as i32) as usize];
        if let Some(idx) = rows
            .iter()
            .position(|r| matches!(r, StoreListRow::Item { letter, .. } if *letter == next_letter))
        {
            self.store.store_sel = idx;
            self.redesign.search.az_flash = Some((next_letter, self.time));
            self.revision += 1;
            self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
        }
    }

    pub(super) fn step_home_list_sort(&mut self, delta: i32) {
        let cur = self.redesign.home_filter.sort.min(2) as i32;
        let next = (cur + delta).rem_euclid(3) as u8;
        self.redesign.home_filter.sort = next;
        self.redesign.search.home_az_sort = false;
        self.redesign.search.az_flash = None;
        self.redesign.search.home_list_sel = 0;
        self.redesign.drawer_moved = self.time;
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    pub(super) fn step_roms_list_platform(&mut self, delta: i32) {
        let plats = self.roms_list_platforms();
        if plats.len() <= 1 {
            self.ui_sound(Sfx::Edge);
            return;
        }
        let cur = plats
            .iter()
            .position(|p| match (p.as_deref(), self.redesign.search.roms_platform.as_deref()) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => false,
            })
            .unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(plats.len() as i32) as usize;
        self.redesign.search.roms_platform = plats[next].clone();
        self.redesign.search.roms_az_sort = false;
        self.redesign.search.az_flash = None;
        self.redesign.search.roms_list_sel = 0;
        self.redesign.drawer_moved = self.time;
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    fn step_roms_list_letter(&mut self, delta: i32) {
        if self.redesign.search.roms_query.trim().is_empty() {
            self.redesign.search.roms_az_sort = true;
        }
        let rows = self.roms_list_rows();
        if rows.is_empty() {
            return;
        }
        let mut letters: Vec<char> = Vec::new();
        for r in &rows {
            if !letters.contains(&r.letter) {
                letters.push(r.letter);
            }
        }
        if letters.is_empty() {
            return;
        }
        let cur = rows[self.redesign.search.roms_list_sel.min(rows.len() - 1)].letter;
        let pos = letters.iter().position(|&c| c == cur).unwrap_or(0) as i32;
        let next_letter = letters[(pos + delta).rem_euclid(letters.len() as i32) as usize];
        if let Some(idx) = rows.iter().position(|r| r.letter == next_letter) {
            self.redesign.search.roms_list_sel = idx;
            self.redesign.search.az_flash = Some((next_letter, self.time));
            self.revision += 1;
            self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
        }
    }

    pub(super) fn roms_list_input(&mut self, actions: &[Action]) {
        self.sync_search_indices();
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 => self.step_roms_list_platform(-1),
                Action::R2 => self.step_roms_list_platform(1),
                Action::X => {
                    if self.roms_can_filter() {
                        self.exit_quick_list(false);
                        return self.open_drawer(Drawer::RomsFilter);
                    }
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::B => {}
                Action::Up | Action::Down => {
                    let n = self.roms_list_rows().len();
                    if n == 0 {
                        continue;
                    }
                    let cur = self.redesign.search.roms_list_sel.min(n - 1);
                    let next = if a == Action::Up {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(n - 1)
                    };
                    if next != cur {
                        self.redesign.search.roms_list_sel = next;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::Left => self.step_roms_list_letter(-1),
                Action::Right => self.step_roms_list_letter(1),
                Action::A => {
                    self.open_roms_list_detail();
                    return;
                }
                Action::Start => {
                    self.activate_roms_list_row();
                    return;
                }
                _ => {}
            }
        }
    }

    pub(super) fn step_store_all_sort(&mut self, delta: i32) {
        let sorts = StoreSection::LIST_SORTS;
        let cur = sorts.iter().position(|&s| s == self.store.section).unwrap_or(0) as i32;
        let next = sorts[(cur + delta).rem_euclid(sorts.len() as i32) as usize];
        self.redesign.search.store_az_sort = false;
        self.redesign.search.az_flash = None;
        self.store.select_section(next, false);
        self.store.store_sel = 0;
        self.redesign.drawer_moved = self.time;
        self.sync_search_indices();
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    pub(super) fn home_list_input(&mut self, actions: &[Action]) {
        self.sync_search_indices();
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 => self.step_home_list_sort(-1),
                Action::R2 => self.step_home_list_sort(1),
                Action::X => {
                    if self.home_can_filter() {
                        self.exit_quick_list(false);
                        return self.open_drawer(Drawer::HomeFilter);
                    }
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::Y => {
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::B => {}
                Action::Up | Action::Down => {
                    let n = self.home_list_rows().len();
                    if n == 0 {
                        continue;
                    }
                    let cur = self.redesign.search.home_list_sel.min(n - 1);
                    let next = if a == Action::Up {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(n - 1)
                    };
                    if next != cur {
                        self.pending_install_focus = None;
                        self.redesign.search.home_list_sel = next;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::Left => self.step_home_list_letter(-1),
                Action::Right => self.step_home_list_letter(1),
                Action::A => {
                    self.activate_home_list_row(true);
                    return;
                }
                Action::Start => {
                    self.activate_home_list_row(false);
                    return;
                }
                _ => {}
            }
        }
    }

    pub(super) fn store_all_list_input(&mut self, actions: &[Action]) {
        self.sync_search_indices();
        let has_sort_bar = self.store.section.is_list();
        let has_cat_bar = self.store.section.is_primary();
        let has_top_bar = has_sort_bar || has_cat_bar;
        if !has_top_bar {
            self.redesign.sub_nav_focused = false;
        }
        for &a in actions {
            match a {
                Action::L => return self.switch_module(-1),
                Action::R => return self.switch_module(1),
                Action::L2 if has_sort_bar => self.step_store_all_sort(-1),
                Action::R2 if has_sort_bar => self.step_store_all_sort(1),
                Action::L2 if has_cat_bar => {
                    self.store.step_primary_section(-1);
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Tab, -0.4);
                }
                Action::R2 if has_cat_bar => {
                    self.store.step_primary_section(1);
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Tab, 0.4);
                }
                Action::X => {
                    let can_filter = self.redesign.pre_search_store.map_or(
                        self.store.can_filter(),
                        |(sec, _, _, _, _)| {
                            !matches!(
                                sec,
                                StoreSection::Featured
                                    | StoreSection::Updates
                                    | StoreSection::Launchers
                            )
                        },
                    );
                    if can_filter {
                        self.exit_quick_list(false);
                        return self.open_drawer(Drawer::StoreFilter);
                    }
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::Y => {
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::B => {}
                Action::Up | Action::Down => {
                    let n = self.store_all_rows().len();
                    if n == 0 {
                        if a == Action::Up && has_top_bar {
                            self.enter_sub_or_top_nav();
                            return;
                        } else if a == Action::Down {
                            self.store.ensure_browse(false);
                        }
                        continue;
                    }
                    let cur = self.store.store_sel.min(n - 1);
                    if a == Action::Up && cur == 0 && has_top_bar {
                        self.enter_sub_or_top_nav();
                        return;
                    }
                    let next = if a == Action::Up {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(n - 1)
                    };
                    if next != cur {
                        self.store.store_sel = next;
                        self.store.maybe_load_more_browse(1);
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        if a == Action::Down {
                            self.store.ensure_browse(false);
                        }
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::Left => self.step_store_all_letter(-1),
                Action::Right => self.step_store_all_letter(1),
                Action::A => return self.activate_store_all_row(),
                Action::Start => return self.launch_store_all_row(),
                _ => {}
            }
        }
    }

    fn reset_active_list_sel(&mut self) {
        match self.page() {
            Page::Store => self.store.store_sel = 0,
            Page::Roms => self.redesign.search.roms_list_sel = 0,
            Page::RomMatchPicker => self.redesign.search.picker_list_sel = 0,
            _ => self.redesign.search.home_list_sel = 0,
        }
    }

    pub fn search_ime_active(&self) -> bool {
        self.redesign.drawer == Drawer::Search && !self.redesign.search.focus_list
            && self.active_search_input_mode() == SearchInputMode::Qwerty
            && (self.page() != Page::Store || self.redesign.search.prefix_mode == SearchPrefixMode::Auto)
    }

    fn search_field(&mut self) -> (&mut Ime, &mut String) {
        let page = self.page();
        let search = &mut self.redesign.search;
        let query = match page {
            Page::Store => &mut search.store_query,
            Page::Roms => &mut search.roms_query,
            Page::RomMatchPicker => &mut search.picker_query,
            _ => &mut search.home_query,
        };
        (&mut search.ime, query)
    }

    fn push_search_char(&mut self, ch: char) {
        let (ime, query) = self.search_field();
        let before = query.len();
        let inserted = ime.input(query, MAX_QUERY_LEN, ch);
        if query.len() != before {
            self.reset_active_list_sel();
        }
        self.revision += 1;
        if inserted {
            self.ui_sound_at(Sfx::Confirm, 0.45);
        } else {
            self.ui_sound(Sfx::Edge);
        }
    }

    fn pop_search_char(&mut self) -> bool {
        let (ime, query) = self.search_field();
        let before = query.len();
        let popped = ime.backspace(query);
        if query.len() != before {
            self.reset_active_list_sel();
        }
        if popped {
            self.revision += 1;
            self.ui_sound(Sfx::Back);
        }
        popped
    }

    fn search_prefix_index(&self) -> usize {
        match self.redesign.search.prefix_mode {
            SearchPrefixMode::Auto => 0,
            SearchPrefixMode::Gizlet => 1,
            SearchPrefixMode::Github => 2,
        }
    }

    pub(super) fn search_drawer_input(
        &mut self,
        actions: &[Action],
        _repeated: &[Action],
        text_events: &[TextInput],
    ) {
        self.sync_search_indices();
        let is_store = self.page() == Page::Store;
        let is_roms = self.page() == Page::Roms;
        let is_picker = self.page() == Page::RomMatchPicker;
        // Always stay in QWERTY mode (T9 removed).
        *self.active_search_input_mode_mut() = SearchInputMode::Qwerty;
        let mut text_consumed = false;
        for ev in text_events {
            match *ev {
                TextInput::Char(c) if !c.is_control() => {
                    text_consumed = true;
                    self.redesign.search.focus_list = false;
                    self.redesign.search.zone = SearchFocusZone::Keypad;
                    self.push_search_char(c);
                }
                TextInput::Char(_) => {}
                TextInput::Backspace => {
                    text_consumed = true;
                    self.pop_search_char();
                }
                TextInput::Submit if self.redesign.search.ime.composing() => {
                    self.push_search_char(' ');
                    return;
                }
                TextInput::Submit => {
                    let n = self.dense_list_row_count();
                    let direct_ready = is_store
                        && matches!(
                            self.store_all_rows().first(),
                            Some(StoreListRow::Direct(t)) if t.ready
                        );
                    if self.redesign.search.focus_list || n == 1 || direct_ready {
                        self.redesign.drawer = Drawer::None;
                        if is_picker {
                            self.confirm_rom_match_picker();
                        } else if is_store {
                            self.activate_store_all_row();
                        } else if is_roms {
                            self.open_roms_list_detail();
                        } else {
                            self.activate_home_list_row(true);
                        }
                        if self.launching.is_none()
                            && matches!(self.page(), Page::Home | Page::Library | Page::Roms | Page::Store)
                            && self.redesign.quick_list
                        {
                            self.redesign.drawer = Drawer::Search;
                        }
                    } else if n > 0 {
                        self.redesign.search.focus_list = true;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                    return;
                }
                TextInput::Cancel if self.redesign.search.ime.composing() => {
                    self.redesign.search.ime.cancel();
                    self.revision += 1;
                    return;
                }
                TextInput::Cancel => {
                    if is_picker {
                        self.redesign.drawer = Drawer::None;
                        self.roms.picker = None;
                        if self.pages.len() > 1 {
                            self.pages.pop();
                        }
                        self.ui_sound(Sfx::Back);
                    } else {
                        self.exit_quick_list(true);
                    }
                    return;
                }
            }
        }
        if text_consumed {
            return;
        }

        for &a in actions {
            if self.search_ime_active() && self.redesign.search.ime.composing() {
                if let Some(ime_action) =
                    crate::ime::action(a).filter(|ia| *ia != crate::ime::ImeAction::CycleLanguage)
                {
                    if self.redesign.search.ime.control(ime_action) {
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    continue;
                }
            }
            match a {
                Action::Y | Action::Start if self.redesign.search.ime.composing() => {
                    self.push_search_char(' ');
                    continue;
                }
                Action::X => {
                    if is_picker {
                        self.redesign.search.focus_list = !self.redesign.search.focus_list;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    } else if is_roms {
                        if self.roms_can_filter() {
                            self.exit_quick_list(false);
                            self.open_drawer(Drawer::RomsFilter);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    } else if is_store {
                        let can_filter = self
                            .redesign
                            .pre_search_store
                            .map_or(self.store.can_filter(), |(sec, _, _, _, _)| sec != StoreSection::Updates);
                        if can_filter {
                            self.exit_quick_list(false);
                            self.open_drawer(Drawer::StoreFilter);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    } else if self.home_can_filter() {
                        self.exit_quick_list(false);
                        self.open_drawer(Drawer::HomeFilter);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                    return;
                }
                Action::Y => {
                    self.ui_sound(Sfx::Edge);
                    return;
                }
                Action::L | Action::R => {
                    if is_store {
                        let d = if a == Action::L { -1 } else { 1 };
                        self.redesign.search.ime = Ime::default();
                        self.redesign.search.prefix_mode = self.redesign.search.prefix_mode.step(d);
                        self.reset_active_list_sel();
                        self.redesign.drawer_moved = self.time;
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Tab, d as f32 * 0.4);
                    }
                    continue;
                }
                Action::L2 | Action::R2 => {
                    if is_picker {
                        continue;
                    }
                    let d = if a == Action::L2 { -1 } else { 1 };
                    if is_store {
                        self.step_store_all_sort(d);
                    } else if is_roms {
                        self.step_roms_list_platform(d);
                    } else {
                        self.step_home_list_sort(d);
                    }
                    continue;
                }
                _ => {}
            }

            if self.redesign.search.focus_list {
                match a {
                    Action::Right => {
                        self.redesign.search.focus_list = false;
                        self.redesign.drawer_moved = self.time;
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, 0.4);
                    }
                    Action::B => {
                        if is_picker {
                            self.redesign.drawer = Drawer::None;
                            self.roms.picker = None;
                            if self.pages.len() > 1 {
                                self.pages.pop();
                            }
                            self.ui_sound(Sfx::Back);
                            return;
                        }
                    }
                    Action::Up | Action::Down => {
                        let n = self.dense_list_row_count();
                        if n == 0 {
                            continue;
                        }
                        let sel = if is_picker {
                            &mut self.redesign.search.picker_list_sel
                        } else if is_store {
                            &mut self.store.store_sel
                        } else if is_roms {
                            &mut self.redesign.search.roms_list_sel
                        } else {
                            &mut self.redesign.search.home_list_sel
                        };
                        let cur = (*sel).min(n - 1);
                        let next = if a == Action::Up { cur.saturating_sub(1) } else { (cur + 1).min(n - 1) };
                        if next != cur {
                            *sel = next;
                            if is_store {
                                self.store.maybe_load_more_browse(1);
                            }
                            self.revision += 1;
                            self.ui_sound(Sfx::Move);
                        } else {
                            self.ui_sound(Sfx::Edge);
                        }
                    }
                    Action::A => {
                        self.redesign.drawer = Drawer::None;
                        if is_picker {
                            self.confirm_rom_match_picker();
                        } else if is_store {
                            self.activate_store_all_row();
                        } else if is_roms {
                            self.open_roms_list_detail();
                        } else {
                            self.activate_home_list_row(true);
                        }
                        // Keep fixed search sidebar open if activating did not navigate away or launch.
                        if self.launching.is_none()
                            && matches!(self.page(), Page::Home | Page::Library | Page::Roms | Page::Store)
                            && self.redesign.quick_list
                        {
                            self.redesign.drawer = Drawer::Search;
                        }
                        return;
                    }
                    Action::Start => {
                        if is_picker {
                            self.redesign.drawer = Drawer::None;
                            self.confirm_rom_match_picker();
                        } else if is_store {
                            self.launch_store_all_row();
                        } else if is_roms {
                            self.redesign.drawer = Drawer::None;
                            self.activate_roms_list_row();
                            if self.launching.is_none() && self.page() == Page::Roms && self.redesign.quick_list {
                                self.redesign.drawer = Drawer::Search;
                            }
                        } else {
                            self.activate_home_list_row(false);
                        }
                        return;
                    }
                    _ => {}
                }
                continue;
            }

            // Focus inside right drawer: Store prefix bar or QWERTY keypad.
            // While IME is composing, the candidate strip replaces the Store prefix chips.
            if (!is_store || self.redesign.search.ime.composing())
                && matches!(self.redesign.search.zone, SearchFocusZone::Prefix(_))
            {
                self.redesign.search.zone = SearchFocusZone::Keypad;
            }
            match a {
                Action::B => {
                    if !self.pop_search_char() {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::Up | Action::Down | Action::Left | Action::Right => match self.redesign.search.zone {
                    SearchFocusZone::Prefix(col) => {
                        let c = col.min(2);
                        match a {
                            Action::Up => self.ui_sound(Sfx::Edge),
                            Action::Down => {
                                self.redesign.search.kb_row = 0;
                                self.redesign.search.zone = SearchFocusZone::Keypad;
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                            }
                            Action::Left if c == 0 => {
                                if self.dense_list_row_count() > 0 {
                                    self.redesign.search.focus_list = true;
                                    self.redesign.drawer_moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound_at(Sfx::Move, -0.45);
                                } else {
                                    self.ui_sound(Sfx::Edge);
                                }
                            }
                            Action::Left => {
                                self.redesign.search.zone = SearchFocusZone::Prefix(c - 1);
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound_at(Sfx::Move, -0.2);
                            }
                            Action::Right if c < 2 => {
                                self.redesign.search.zone = SearchFocusZone::Prefix(c + 1);
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound_at(Sfx::Move, 0.2);
                            }
                            Action::Right => self.ui_sound(Sfx::Edge),
                            _ => {}
                        }
                    }
                    SearchFocusZone::Keypad => {
                        let r = self.redesign.search.kb_row.min(SEARCH_KB_ROWS.len() - 1);
                        let row_len = SEARCH_KB_ROWS[r].len();
                        let c = self.redesign.search.kb_col.min(row_len - 1);
                        match a {
                            // Don't hand an unconfirmed spelling to the results list.
                            Action::Left if c == 0 && !self.redesign.search.ime.composing() => {
                                if self.dense_list_row_count() > 0 {
                                    self.redesign.search.focus_list = true;
                                    self.redesign.drawer_moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound_at(Sfx::Move, -0.45);
                                } else {
                                    self.ui_sound(Sfx::Edge);
                                }
                            }
                            Action::Left => {
                                self.redesign.search.kb_col = (c + row_len - 1) % row_len;
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound_at(Sfx::Move, -0.2);
                            }
                            Action::Right => {
                                self.redesign.search.kb_col = (c + 1) % row_len;
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound_at(Sfx::Move, 0.2);
                            }
                            Action::Up if r == 0 => {
                                if is_store && !self.redesign.search.ime.composing() {
                                    self.redesign.search.zone = SearchFocusZone::Prefix(self.search_prefix_index());
                                    self.redesign.drawer_moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound(Sfx::Move);
                                } else {
                                    self.ui_sound(Sfx::Edge);
                                }
                            }
                            Action::Down if r + 1 >= SEARCH_KB_ROWS.len() => {
                                self.ui_sound(Sfx::Edge);
                            }
                            Action::Up | Action::Down => {
                                let nr = if a == Action::Up { r - 1 } else { r + 1 };
                                let old_x = key_center_x(SEARCH_KB_ROWS[r], c);
                                let nc = nearest_key_col(SEARCH_KB_ROWS[nr], old_x);
                                self.redesign.search.kb_row = nr;
                                self.redesign.search.kb_col = nc;
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound(Sfx::Move);
                            }
                            _ => {}
                        }
                    }
                },
                Action::A | Action::Start => match self.redesign.search.zone {
                    SearchFocusZone::Prefix(col) => {
                        let next = match col {
                            1 => SearchPrefixMode::Gizlet,
                            2 => SearchPrefixMode::Github,
                            _ => SearchPrefixMode::Auto,
                        };
                        if next != SearchPrefixMode::Auto {
                            self.redesign.search.ime = Ime::default();
                        }
                        self.redesign.search.prefix_mode = next;
                        self.reset_active_list_sel();
                        self.redesign.drawer_moved = self.time;
                        self.revision += 1;
                        self.ui_sound(Sfx::Confirm);
                    }
                    SearchFocusZone::Keypad => {
                        let r = self.redesign.search.kb_row.min(SEARCH_KB_ROWS.len() - 1);
                        let c = self.redesign.search.kb_col.min(SEARCH_KB_ROWS[r].len() - 1);
                        match SEARCH_KB_ROWS[r][c] {
                            SearchKey::Char(ch) => self.push_search_char(ch),
                            SearchKey::Language => {
                                if is_store && self.redesign.search.prefix_mode != SearchPrefixMode::Auto {
                                    self.redesign.search.prefix_mode = SearchPrefixMode::Auto;
                                }
                                self.redesign.search.ime.control(crate::ime::ImeAction::CycleLanguage);
                                self.redesign.drawer_moved = self.time;
                                self.revision += 1;
                                self.ui_sound(Sfx::Tab);
                            }
                            SearchKey::Space => self.push_search_char(' '),
                            SearchKey::Backspace => {
                                if !self.pop_search_char() {
                                    self.ui_sound(Sfx::Edge);
                                }
                            }
                            SearchKey::Clear => {
                                self.redesign.search.ime.cancel();
                                self.active_search_query_mut().clear();
                                self.redesign.search.prefix_mode = SearchPrefixMode::Auto;
                                self.reset_active_list_sel();
                                self.revision += 1;
                                self.ui_sound(Sfx::Back);
                            }
                            SearchKey::Done if self.redesign.search.ime.composing() => self.push_search_char(' '),
                            SearchKey::Done => {
                                if self.dense_list_row_count() > 0 {
                                    self.redesign.search.focus_list = true;
                                    self.redesign.drawer_moved = self.time;
                                    self.revision += 1;
                                    self.ui_sound_at(Sfx::Move, -0.45);
                                } else {
                                    self.ui_sound(Sfx::Edge);
                                }
                                return;
                            }
                        }
                    }
                },
                _ => {}
            }
        }
    }
}

fn az_ord(a: char, b: char) -> std::cmp::Ordering {
    match (a == '#', b == '#') {
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => a.cmp(&b),
    }
}

fn key_center_x(row: &[SearchKey], col: usize) -> f32 {
    let mut x = 0.0;
    for (i, &k) in row.iter().enumerate() {
        let w = k.width();
        if i == col {
            return x + w * 0.5;
        }
        x += w;
    }
    x
}

fn nearest_key_col(row: &[SearchKey], target_x: f32) -> usize {
    let mut x = 0.0;
    let mut best = 0;
    let mut best_dist = f32::INFINITY;
    for (i, &k) in row.iter().enumerate() {
        let w = k.width();
        let d = (x + w * 0.5 - target_x).abs();
        if d < best_dist {
            best_dist = d;
            best = i;
        }
        x += w;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::HomeView;
    use gizlet_packages::store::Summary;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn test_app(name: &str) -> (App, PathBuf) {
        let prefix = std::env::temp_dir().join(format!("gizlet-search-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.go_module(crate::app::NavModule::Home, 0.0);
        app.apps.clear();
        (app, prefix)
    }

    fn mk_pkg(id: &str, en: &str, zh: &str, platform: Option<&str>, category: &str) -> apps::App {
        mk_pkg_assets(id, en, zh, platform, category, false)
    }

    fn mk_pkg_assets(
        id: &str,
        en: &str,
        zh: &str,
        platform: Option<&str>,
        category: &str,
        requires_local_assets: bool,
    ) -> apps::App {
        let plat_json = platform
            .map(|p| format!(r#","platform":"{p}""#))
            .unwrap_or_default();
        let (schema, assets_json) = if requires_local_assets {
            (
                5,
                r#","assets":[{"name":"rom","kind":"file","mount":"rom/game.bin","download":false,"required":true}]"#,
            )
        } else {
            (3, "")
        };
        let raw = format!(
            r#"{{"schema":{schema},"kind":"app","id":"{id}","name":"{en}","names":{{"zh-CN":"{zh}"}},"category":"{category}","version":"1.0.0","runtime":1,"tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"bin/run"{plat_json}{assets_json}}}"#
        );
        let manifest: apps::Manifest = serde_json::from_str(&raw).unwrap();
        apps::App {
            dir: PathBuf::from(format!("/tmp/{id}")),
            manifest,
            installed: SystemTime::UNIX_EPOCH,
            icon_path: None,
            icon_stamp: None,
            volume_key: "system".to_string(),
            volume_label: String::new(),
            pending_gzl: None,
            pending_gzl_stamp: None,
        }
    }

    fn mk_summary(id: &str, repo: &str, en: &str, zh: &str, platform: Option<&str>, tags: &[&str]) -> Summary {
        let plat_json = platform
            .map(|p| format!(r#","platform":"{p}""#))
            .unwrap_or_default();
        let tags_json = serde_json::to_string(tags).unwrap();
        let raw = format!(
            r#"{{"repo":"{repo}","id":"{id}","name":"{en}","names":{{"zh-CN":"{zh}"}},"kind":"app","category":"game","tags":{tags_json},"device_icon_url":"https://example.invalid/icon.png","device_cover_url":"https://example.invalid/cover.png","version":"1.0.0","downloads":100,"fame":10,"awesome":true,"marks":[]{plat_json}}}"#
        );
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn home_view_cycles_with_l2_r2_and_roundtrips_return_state() {
        let (mut app, prefix) = test_app("home-cycle");
        app.apps.push(mk_pkg("io.g.a", "Overeaten", "自助大胃王", Some("native"), "game"));
        app.apps.push(mk_pkg("io.g.app", "Music Player", "音乐播放器", Some("native"), "app"));
        let mut lpkg = mk_pkg("io.g.launch", "ES-DE", "ES-DE", Some("native"), "app");
        lpkg.manifest.tags = vec!["launcher".into()];
        app.apps.push(lpkg);
        app.apps.push(mk_pkg_assets("io.g.b", "Pokemon Emerald", "宝可梦 绿宝石", Some("gba"), "game", true));
        app.apps_revision += 1;

        // Order: Shelf (最近使用) -> Games (游戏) -> Apps (应用) -> Services (服务) -> Launchers (启动器) -> Updates (可更新) -> Shelf.
        assert_eq!(app.redesign.home_view, HomeView::Shelf);
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Games);
        assert_eq!(app.home_filtered_apps().iter().map(|a| a.id()).collect::<Vec<_>>(), vec!["io.g.a"]);
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Apps);
        assert_eq!(app.home_filtered_apps().iter().map(|a| a.id()).collect::<Vec<_>>(), vec!["io.g.app"]);
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Services);
        assert!(!app.home_can_filter());
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Launchers);
        assert_eq!(app.home_filtered_apps().iter().map(|a| a.id()).collect::<Vec<_>>(), vec!["io.g.launch"]);
        assert!(!app.home_can_filter());
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Screenshots);
        assert!(!app.home_can_filter());
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Updates);
        app.switch_subview(1);
        assert_eq!(app.redesign.home_view, HomeView::Shelf);

        app.redesign.home_view = HomeView::List;
        let saved = app.return_redesign();
        let json = serde_json::to_string(&saved).unwrap();
        let loaded: crate::app::redesign::ReturnRedesign = serde_json::from_str(&json).unwrap();
        app.redesign.home_view = HomeView::Shelf;

        app.restore_redesign(loaded);
        assert_eq!(app.redesign.home_view, HomeView::List);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn ime_drawer_only_filters_on_commit_and_keeps_shortcuts_out_of_the_draft() {
        use crate::input::Input;
        let (mut app, prefix) = test_app("ime-drawer");
        let press = |app: &mut App, key| {
            app.handle_input(&Input { pressed: vec![key], ..Input::default() }, 0.016);
        };
        let cycle_ime = |app: &mut App| {
            app.redesign.search.zone = SearchFocusZone::Keypad;
            app.redesign.search.kb_row = 4;
            app.redesign.search.kb_col = 0; // SearchKey::Language
            app.handle_input(&Input { pressed: vec![Action::A], ..Input::default() }, 0.016);
        };
        let type_text = |app: &mut App, text: &str| {
            app.search_drawer_input(&[], &[], &text.chars().map(TextInput::Char).collect::<Vec<_>>());
        };
        app.apps = vec![
            mk_pkg("dev.cn", "Game", "游戏", None, "game"),
            mk_pkg("dev.jp", "Study", "日本語", None, "app"),
        ];
        app.apps_revision += 1;
        // Select opens the fixed right-side search sidebar on Home.
        press(&mut app, Action::Select);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        cycle_ime(&mut app); // ABC -> 拼音
        type_text(&mut app, "youxi");
        assert_eq!(app.home_list_rows().len(), 2);
        press(&mut app, Action::Left);
        assert!(!app.redesign.search.focus_list);
        press(&mut app, Action::Y);
        assert_eq!(app.active_search_query(), "游戏");
        assert_eq!(app.home_list_rows().len(), 1);
        press(&mut app, Action::B);
        press(&mut app, Action::B);
        cycle_ime(&mut app); // 拼音 -> かな
        type_text(&mut app, "nihongo");
        press(&mut app, Action::R);
        press(&mut app, Action::R);
        app.search_drawer_input(&[], &[], &[TextInput::Submit]);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.active_search_query(), "日本語");
        assert_eq!(app.home_list_rows()[0].item.id(), "dev.jp");
        // Select still closes the search sidebar cleanly.
        press(&mut app, Action::Select);
        assert_eq!(app.redesign.drawer, Drawer::None);

        app.pages.push(Page::Store);
        app.open_store_search_drawer(SearchPrefixMode::Auto);
        cycle_ime(&mut app); // ABC -> 拼音
        type_text(&mut app, "shi");
        press(&mut app, Action::R2);
        press(&mut app, Action::L);
        assert_eq!(app.redesign.search.ime.selected(), 4);
        assert_eq!(app.active_search_input_mode(), SearchInputMode::Qwerty);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);
        // X cancels the draft while composing instead of opening StoreFilter.
        press(&mut app, Action::X);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert!(app.active_search_query().is_empty());
        // Once not composing, R switches Store prefix and resets IME to Latin.
        press(&mut app, Action::R);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Gizlet);
        type_text(&mut app, "abc");
        assert_eq!(app.active_search_query(), "abc");
        assert!(app.redesign.search.home_query.is_empty());
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn home_dense_list_search_supports_pinyin_polyphone_handoff_l2_r2_sort_and_xy_select_exclusivity() {
        let (mut app, prefix) = test_app("home-search");
        app.apps = vec![
            mk_pkg("io.g.overeaten", "Overeaten", "自助大胃王", Some("native"), "game"),
            mk_pkg("io.g.emerald", "Pokemon Emerald", "宝可梦 绿宝石", Some("native"), "game"),
            mk_pkg("io.g.metalmax", "Metal Max", "重装机兵", Some("native"), "game"),
            mk_pkg("io.g.gtasa", "GTA: San Andreas", "GTA: San Andreas", Some("native"), "game"),
            mk_pkg_assets("io.g.nes-contra", "Contra", "魂斗罗", Some("nes"), "game", true),
            mk_pkg_assets("io.g.port-pal", "Sword and Fairy", "仙剑奇侠传四合一", Some("port"), "game", true),
        ];
        app.apps_revision += 1;
        // Even while Home is scoped to a single bucket, Select searches ALL Home-visible
        // apps (excluding local-asset ROM & port apps, which live in My ROMs).
        app.redesign.home_view = HomeView::Platforms;
        app.redesign.home_platform = Some("native");
        app.enter_quick_list();
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert!(app.redesign.quick_list);
        assert!(!app.redesign.search.focus_list);
        assert_eq!(app.home_list_rows().len(), 4);
        assert!(!app.home_list_rows().iter().any(|r| r.item.id() == "io.g.nes-contra"));
        assert!(!app.home_list_rows().iter().any(|r| r.item.id() == "io.g.port-pal"));

        // L2/R2 cycles Home sort across 0 (Installed) -> 1 (Recent) -> 2 (Name) -> 0.
        assert_eq!(app.redesign.home_filter.sort, 0);
        app.search_drawer_input(&[Action::R2], &[], &[]);
        assert_eq!(app.redesign.home_filter.sort, 1);
        app.search_drawer_input(&[Action::R2], &[], &[]);
        assert_eq!(app.redesign.home_filter.sort, 2);
        app.search_drawer_input(&[Action::L2], &[], &[]);
        assert_eq!(app.redesign.home_filter.sort, 1);

        // Typing pinyin initials "zzd" filters to 自助大胃王.
        app.search_drawer_input(
            &[],
            &[],
            &[TextInput::Char('z'), TextInput::Char('z'), TextInput::Char('d')],
        );
        let rows = app.home_list_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item.id(), "io.g.overeaten");

        // B in keyboard backspaces one char at a time and NEVER closes Select even when empty.
        app.search_drawer_input(&[Action::B, Action::B, Action::B, Action::B], &[], &[]);
        assert!(app.redesign.search.home_query.is_empty());
        assert!(app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::Search);

        // Polyphone: "czjb" matches 重装机兵 (chong/zhong).
        app.redesign.search.home_query = "czjb".to_string();
        let rows = app.home_list_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item.id(), "io.g.metalmax");

        // Mid-title initials: "lbs" matches 宝可梦 绿宝石.
        app.redesign.search.home_query = "lbs".to_string();
        let rows = app.home_list_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item.id(), "io.g.emerald");

        // Multi-word AND: "native bkm" matches 宝可梦 绿宝石.
        app.redesign.search.home_query = "native bkm".to_string();
        assert_eq!(app.home_list_rows().len(), 1);

        // Seamless ← from col 0 hands focus to left list; B in left list does NOT close Select; → returns to keyboard.
        app.redesign.search.kb_col = 0;
        app.search_drawer_input(&[Action::Left], &[], &[]);
        assert!(app.redesign.search.focus_list);
        app.search_drawer_input(&[Action::B], &[], &[]);
        assert!(app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        app.search_drawer_input(&[Action::Right], &[], &[]);
        assert!(!app.redesign.search.focus_list);

        // X/Select mutual exclusion: X switches directly to HomeFilter; B does NOT close HomeFilter;
        // Y no longer opens HomeNav on Home; X closes HomeFilter back to normal view.
        app.search_drawer_input(&[Action::X], &[], &[]);
        assert!(!app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::HomeFilter);
        app.drawer_input(&[Action::B]);
        assert_eq!(app.redesign.drawer, Drawer::HomeFilter);
        app.drawer_input(&[Action::Y]);
        assert_eq!(app.redesign.drawer, Drawer::HomeFilter);
        app.drawer_input(&[Action::X]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        let _ = std::fs::remove_dir_all(prefix);
    }

    fn paginated_card(name: &str, fame: u64) -> Summary {
        let mut card = mk_summary(&format!("dev.example.{name}"), &format!("github.com/example/{name}"), name, name, None, &[]);
        card.fame = fame;
        card
    }

    fn displayed_repo(app: &App) -> String {
        match &app.store_all_rows()[app.store.store_sel] {
            StoreListRow::Item { summary, .. } => summary.repo.clone(),
            StoreListRow::Direct(_) => "direct".into(),
        }
    }

    #[test]
    fn store_all_pagination_keeps_the_alphabetically_selected_repo() {
        let (mut app, prefix) = test_app("page-az");
        app.pages = vec![Page::Home, Page::Store];
        app.store.section = StoreSection::All;
        app.store.seed_browse_for_test(vec![paginated_card("Zebra", 30), paginated_card("Alpha", 20), paginated_card("Beta", 10)]);
        app.redesign.search.store_az_sort = true;
        app.sync_search_indices();
        assert_eq!(displayed_repo(&app), "github.com/example/Alpha");
        app.store.queue_browse_page_for_test(vec![paginated_card("Gamma", 40)], 2);
        app.update_store();
        assert_eq!(app.store.browse_items()[0].name, "Gamma");
        assert_eq!(displayed_repo(&app), "github.com/example/Alpha");
        app.store.queue_browse_page_for_test(vec![paginated_card("Aardvark", 5)], 1);
        app.update_store();
        assert_eq!(app.store.store_sel, 1);
        assert_eq!(displayed_repo(&app), "github.com/example/Alpha");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_all_pagination_keeps_filtered_results_and_the_pinned_direct_row() {
        let (mut app, prefix) = test_app("page-filter");
        app.pages = vec![Page::Home, Page::Store];
        app.store.section = StoreSection::All;
        app.store.seed_browse_for_test(vec![paginated_card("Zebra", 30), paginated_card("Alpine", 20), paginated_card("Alpha", 10)]);
        app.redesign.search.store_query = "alp".into();
        app.sync_search_indices();
        app.store.store_sel = 1;
        assert_eq!(displayed_repo(&app), "github.com/example/Alpha");
        app.store.queue_browse_page_for_test(vec![paginated_card("Gamma", 40)], 2);
        app.update_store();
        assert_eq!(displayed_repo(&app), "github.com/example/Alpha");
        // New matches can move the selected row. Keep the same item even if the
        // user has opened its detail page while the catalog was loading.
        app.pages.push(Page::StoreDetail);
        app.store.queue_browse_page_for_test(vec![paginated_card("Alps", 50)], 2);
        app.update_store();
        app.pages.pop();
        assert_eq!(app.store.store_sel, 2);
        assert_eq!(displayed_repo(&app), "github.com/example/Alpha");
        app.redesign.search.prefix_mode = SearchPrefixMode::Gizlet;
        app.store.store_sel = 0;
        assert_eq!(displayed_repo(&app), "direct");
        app.store.queue_browse_page_for_test(vec![paginated_card("Alpaca", 60)], 2);
        app.update_store();
        assert_eq!(displayed_repo(&app), "direct");
        app.store.store_sel = 1;
        assert_eq!(displayed_repo(&app), "github.com/example/Alpaca");
        app.store.queue_browse_page_for_test(vec![paginated_card("Alpenglow", 70)], 2);
        app.update_store();
        assert_eq!(app.store.store_sel, 2);
        assert_eq!(displayed_repo(&app), "github.com/example/Alpaca");
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_all_dense_list_skips_icon_downloads_and_resolves_direct_github_and_id() {
        let (mut app, prefix) = test_app("store-all");
        app.go_module(crate::app::NavModule::Store, 0.0);
        app.store.select_section(StoreSection::Games, false);
        app.enter_quick_list();
        assert_eq!(app.store.section, StoreSection::All);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        let items = vec![
            mk_summary(
                "dev.example.star",
                "github.com/gizlet/star-drift",
                "Star Drift",
                "星际漂流",
                Some("native"),
                &["shooter"],
            ),
            mk_summary(
                "dev.example.zelda",
                "github.com/gizlet/zelda-mc",
                "Minish Cap",
                "塞尔达传说 缩小帽",
                Some("gba"),
                &["adventure", "rpg"],
            ),
        ];
        app.store.seed_browse_for_test(items);
        app.sync_search_indices();

        // Store · All search MUST queue zero browse icon/cover URLs.
        assert!(app.store.visible_art_urls_for_test().is_empty());

        // L/R cycles Auto -> Gizlet -> Github inside fixed Search sidebar.
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);
        app.search_drawer_input(&[Action::R], &[], &[]);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Gizlet);
        app.search_drawer_input(&[Action::R], &[], &[]);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Github);

        // Typing cached GitHub owner/repo recognizes the production `github.com/owner/repo` entry offline.
        app.redesign.search.store_query = "gizlet/star-drift".to_string();
        let rows = app.store_all_rows();
        match rows.first() {
            Some(StoreListRow::Direct(t)) => {
                assert_eq!(t.kind, crate::search_index::DirectResolveKind::Github);
                assert!(t.ready);
                assert_eq!(t.matched_index, Some(0));
            }
            _ => panic!("expected cached Direct GitHub row at index 0"),
        }

        // Typing unlisted owner/repo pins Direct GitHub target at row 0.
        app.redesign.search.store_query = "idy/pocket-synth".to_string();
        let rows = app.store_all_rows();
        match rows.first() {
            Some(StoreListRow::Direct(t)) => {
                assert_eq!(t.kind, crate::search_index::DirectResolveKind::Github);
                assert!(t.ready);
                assert_eq!(t.resolve_link, "https://github.com/idy/pocket-synth");
            }
            _ => panic!("expected pinned Direct GitHub row at index 0"),
        }

        app.redesign.search.focus_list = true;
        app.search_drawer_input(&[Action::Start], &[], &[]);
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some(app.t(T::SearchDirectReady)));

        // Exact cached ID matches catalog item directly and opens StoreDetail on A.
        app.redesign.search.prefix_mode = SearchPrefixMode::Auto;
        app.redesign.search.store_query = "dev.example.star".to_string();
        let rows = app.store_all_rows();
        match rows.first() {
            Some(StoreListRow::Direct(t)) => {
                assert_eq!(t.kind, crate::search_index::DirectResolveKind::ExactId);
                assert_eq!(t.matched_index, Some(0));
            }
            _ => panic!("expected exact ID direct row"),
        }
        app.search_drawer_input(&[Action::A], &[], &[]);
        assert_eq!(app.page(), Page::StoreDetail);

        // Returning and pressing Select exits Select all-search and restores Games untouched;
        // Y no longer opens StoreNav, while L2/R2 cycles all 6 tabs (Games -> Apps -> Services -> Launchers -> Updates -> Featured -> Games).
        app.pages.pop();
        app.exit_quick_list(true);
        assert!(!app.redesign.quick_list);
        assert!(app.redesign.search.store_query.is_empty());
        assert_eq!(app.store.section, StoreSection::Games);
        app.redesigned_store_input(&[Action::Y]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        for want in [
            StoreSection::Apps,
            StoreSection::Services,
            StoreSection::Launchers,
            StoreSection::Updates,
            StoreSection::Featured,
            StoreSection::Games,
        ] {
            app.redesigned_store_input(&[Action::R2]);
            assert_eq!(app.store.section, want);
        }

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_all_sort_bar_cycles_five_sorts_and_restores_previous_section() {
        let (mut app, prefix) = test_app("store-sort-bar");
        app.go_module(crate::app::NavModule::Store, 0.0);
        app.store.select_section(StoreSection::Games, false);

        // Primary Store L2/R2 switches across Featured -> Games -> Apps -> Services -> Launchers -> Updates -> Featured.
        app.store.select_section(StoreSection::Featured, false);
        assert_eq!(app.store.section, StoreSection::Featured);
        app.redesigned_store_input(&[Action::R2]);
        assert_eq!(app.store.section, StoreSection::Games);
        app.redesigned_store_input(&[Action::R2]);
        assert_eq!(app.store.section, StoreSection::Apps);
        app.redesigned_store_input(&[Action::R2]);
        assert_eq!(app.store.section, StoreSection::Services);
        app.redesigned_store_input(&[Action::R2]);
        assert_eq!(app.store.section, StoreSection::Launchers);
        app.redesigned_store_input(&[Action::R2]);
        assert_eq!(app.store.section, StoreSection::Updates);
        app.redesigned_store_input(&[Action::R2]);
        assert_eq!(app.store.section, StoreSection::Featured);
        app.redesigned_store_input(&[Action::L2]);
        assert_eq!(app.store.section, StoreSection::Updates);
        app.redesigned_store_input(&[Action::L2]);
        assert_eq!(app.store.section, StoreSection::Launchers);

        // Entering Select from Launchers opens All Search with fixed QWERTY sidebar,
        // resets store_kind to All for searching everything, and L2/R2 cycles all 5 sorts!
        app.enter_quick_list();
        assert_eq!(app.store.section, StoreSection::All);
        assert_eq!(app.store.store_kind, StoreKind::All);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        for expected in [
            StoreSection::Downloads,
            StoreSection::Fame,
            StoreSection::Updated,
            StoreSection::Newest,
            StoreSection::All,
        ] {
            app.search_drawer_input(&[Action::R2], &[], &[]);
            assert_eq!(app.store.section, expected);
            assert!(app.in_store_all_list());
        }
        app.search_drawer_input(&[Action::L2], &[], &[]);
        assert_eq!(app.store.section, StoreSection::Newest);

        // D-pad Up from QWERTY row 0 reaches Prefix (Auto/Gizlet/Github); Up from Prefix stays at Prefix (no T9).
        app.redesign.search.kb_row = 0;
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);
        app.search_drawer_input(&[Action::Up], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Prefix(0));
        app.search_drawer_input(&[Action::Right, Action::Right, Action::A], &[], &[]);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Github);
        app.search_drawer_input(&[Action::Up], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Prefix(2));
        app.search_drawer_input(&[Action::Down], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);

        // Exiting Select restores Launchers untouched!
        app.exit_quick_list(false);
        assert_eq!(app.store.section, StoreSection::Launchers);
        assert_eq!(app.redesign.drawer, Drawer::None);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_search_composition_blocks_hidden_prefix_focus_and_edge_fallthrough() {
        let (mut app, prefix) = test_app("store-search-ime-prefix-guard");
        app.go_module(crate::app::NavModule::Store, 0.0);
        app.store.select_section(StoreSection::Games, false);
        app.enter_quick_list();
        app.store.seed_browse_for_test(vec![mk_summary(
            "dev.example.star",
            "github.com/gizlet/star-drift",
            "Star Drift",
            "你好世界",
            Some("native"),
            &["shooter"],
        )]);
        app.sync_search_indices();

        // Switch Store search IME to Pinyin and start composing "ni".
        app.redesign.search.ime.set_mode(crate::ime::Mode::Pinyin);
        app.search_drawer_input(&[], &[], &[TextInput::Char('n'), TextInput::Char('i')]);
        assert!(app.redesign.search.ime.composing());
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);

        // Up from keypad row 0 must NOT enter the hidden Store Prefix zone while composing,
        // so Right + A cannot activate Gizlet prefix and Up + Left cannot jump to results list.
        app.redesign.search.kb_row = 0;
        app.redesign.search.kb_col = 0;
        app.search_drawer_input(&[Action::Up], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);
        app.search_drawer_input(&[Action::Right], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);
        assert!(app.redesign.search.ime.composing());

        // Reset to col 0 and verify Up + Left keeps focus on keypad (never hands unconfirmed draft to list).
        app.redesign.search.kb_row = 0;
        app.redesign.search.kb_col = 0;
        app.search_drawer_input(&[Action::Up, Action::Left], &[], &[]);
        assert!(!app.redesign.search.focus_list);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);

        // Even if focus somehow started in Prefix while composing, input clamps it back to Keypad.
        app.redesign.search.zone = SearchFocusZone::Prefix(1);
        app.search_drawer_input(&[Action::Up], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Keypad);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);

        // Pressing L/L2 at the candidate edge must stay in IME instead of cycling Store prefix/sort.
        let sort_before = app.store.section;
        app.search_drawer_input(&[Action::L, Action::L, Action::L2], &[], &[]);
        assert_eq!(app.redesign.search.prefix_mode, SearchPrefixMode::Auto);
        assert_eq!(app.store.section, sort_before);
        assert!(app.redesign.search.ime.composing());

        // Once the draft is cancelled, Up from row 0 reaches Prefix normally again.
        app.search_drawer_input(&[Action::X], &[], &[]);
        assert!(!app.redesign.search.ime.composing());
        app.redesign.search.kb_row = 0;
        app.search_drawer_input(&[Action::Up], &[], &[]);
        assert_eq!(app.redesign.search.zone, SearchFocusZone::Prefix(0));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn local_asset_apps_are_excluded_from_home_shelves_grids_lists_and_launchers() {
        let (mut app, prefix) = test_app("home-excludes-local-assets");
        let write_pkg = |id: &str, name: &str, platform: &str, tags: &[&str], perms: &[&str], local_asset: bool| {
            let dir = prefix.join("device/packages/apps").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = if local_asset {
                serde_json::json!({
                    "schema": 5, "kind": "app", "id": id, "name": name, "version": "1.0.0",
                    "target": apps::device_target(), "tier": "lite", "entry": "bin/run",
                    "platform": platform, "tags": tags, "permissions": perms,
                    "assets": [{"name": "data", "kind": "dir", "mount": "data", "download": false, "required": true}],
                })
            } else {
                serde_json::json!({
                    "schema": 3, "kind": "app", "id": id, "name": name, "version": "1.0.0",
                    "target": apps::device_target(), "tier": "lite", "entry": "bin/run",
                    "platform": platform, "tags": tags, "permissions": perms,
                })
            };
            std::fs::write(dir.join(apps::MANIFEST), manifest.to_string()).unwrap();
        };
        write_pkg("io.gizlet.normal-game", "Normal Game", "native", &["action"], &[], false);
        write_pkg("io.gizlet.legacy-pm", "Legacy PM", "portmaster", &["rpg"], &["apps.read", "apps.launch", "assets.scan", "store.install"], true);
        write_pkg("io.gizlet.self-contained-port", "Open Port", "port", &["rpg"], &[], false);
        app.apps = app.library.scan();
        app.apps_revision += 1;

        assert_eq!(app.apps.len(), 3, "local-asset ports remain in app.apps for My ROMs/Settings");
        // Excluded from Home shelf, grid, list, platform cards, and launcher candidates.
        let shelf_ids: Vec<&str> = app.home_shelf_items().into_iter().map(|i| i.id()).collect();
        assert!(!shelf_ids.contains(&"io.gizlet.legacy-pm"), "local-asset port/portmaster apps belong in My ROMs");
        assert!(shelf_ids.contains(&"io.gizlet.normal-game"));
        assert!(shelf_ids.contains(&"io.gizlet.self-contained-port"), "self-contained ports stay visible on Home");

        let grid_ids: Vec<&str> = app.home_grid_items().into_iter().map(|i| i.id()).collect();
        assert!(!grid_ids.contains(&"io.gizlet.legacy-pm"));
        assert!(grid_ids.contains(&"io.gizlet.normal-game"));
        assert!(grid_ids.contains(&"io.gizlet.self-contained-port"));

        app.sync_search_indices();
        let list_ids: Vec<&str> = app.home_list_rows().into_iter().map(|r| r.item.id()).collect();
        assert!(!list_ids.contains(&"io.gizlet.legacy-pm"));
        assert!(list_ids.contains(&"io.gizlet.normal-game"));
        assert!(list_ids.contains(&"io.gizlet.self-contained-port"));

        let plat_keys: Vec<&str> = app
            .home_installed_platform_indices()
            .into_iter()
            .map(|i| crate::assets::HOME_PLATFORMS[i].key)
            .collect();
        assert!(!plat_keys.contains(&"portmaster"));

        let pm_pkg = app.apps.iter().find(|a| a.id() == "io.gizlet.legacy-pm").unwrap();
        assert!(!app.is_launcher_candidate(pm_pkg), "local-asset app must not be a launcher candidate");
        assert!(app.launcher_candidates().is_empty());

        // AppDetails for a local-asset app exposes Permissions switches but never Set/Try Launcher rows.
        app.open_details("io.gizlet.legacy-pm".into(), gizlet_packages::apps::Kind::App);
        let detail_items = app.app_items();
        assert!(detail_items.iter().any(|i| i.id == crate::app::ItemId::Permission("io.gizlet.legacy-pm".into(), "assets.scan")));
        assert!(!detail_items.iter().any(|i| matches!(i.id, crate::app::ItemId::LauncherSet(_) | crate::app::ItemId::LauncherTry(_))));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_apps_filter_omits_launcher_chip_while_all_keeps_it() {
        use crate::app::redesign::store_genre_rows_for_section;
        use crate::app::CANONICAL_TAGS;
        use crate::assets::LAUNCHER_CARD;

        let launcher_idx = CANONICAL_TAGS
            .iter()
            .position(|t| t.id == LAUNCHER_CARD)
            .expect("launcher canonical tag");
        for lang in [Language::ZhCn, Language::En] {
            let apps_rows = store_genre_rows_for_section(StoreSection::Apps, StoreKind::App, lang);
            assert!(
                !apps_rows.iter().flatten().any(|&idx| idx == launcher_idx),
                "Store -> Apps X filter must omit the ineffective Launchers chip ({lang:?})"
            );
            assert!(!apps_rows.is_empty());
            let all_rows = store_genre_rows_for_section(StoreSection::All, StoreKind::App, lang);
            assert!(
                all_rows.iter().flatten().any(|&idx| idx == launcher_idx),
                "Store -> All X filter keeps the Launchers chip ({lang:?})"
            );
        }
    }

    #[test]
    fn roms_select_opens_playable_search_list_and_never_opens_nav_drawer() {
        use gizlet_packages::rom_catalog::{RomGameRow, RomGameState};
        use std::collections::BTreeMap;

        let (mut app, prefix) = test_app("roms-select-search");
        app.welcome = None;

        // Select on Settings must NOT open Drawer::Nav anymore.
        app.go_module(crate::app::NavModule::Settings, 1.0);
        app.update(
            &crate::input::Input { pressed: vec![Action::Select], ..Default::default() },
            0.016,
        );
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert!(!app.redesign.quick_list);

        // Prepare My ROMs with playable + unplayable games across cards & platforms.
        let mk_rom = |id: &str, en: &str, zh: &str, plat: &str, tags: &[&str], state: RomGameState, card: &str, online: bool| {
            let mut names = BTreeMap::new();
            names.insert("zh-CN".to_string(), zh.to_string());
            RomGameRow {
                repo: format!("github.com/gizlet/{id}"),
                id: id.to_string(),
                platform: Some(plat.to_string()),
                name: en.to_string(),
                names,
                tags: tags.iter().map(|s| (*s).to_string()).collect(),
                color: None,
                device_icon_url: None,
                runner: Some("runtime-retroarch".to_string()),
                runner_id: None,
                runtimes: Vec::new(),
                args: Vec::new(),
                entry: None,
                can_direct_launch: true,
                slots: std::sync::Arc::from([]),
                state,
                installed: state == RomGameState::ReadyInstalled,
                runtime_installed: true,
                matched_slots: 1,
                required_slots: 1,
                missing_slot_names: Vec::new(),
                volume_keys: vec![card.to_string()],
                primary_card_name: card.to_string(),
                primary_path: format!("roms/{plat}/{en}.zip"),
                online,
                generic_source: None,
                exact_source: None,
                manual_source: None,
                local_media: None,
            }
        };

        app.apps.push(mk_pkg("io.g.contra", "Contra", "魂斗罗", Some("nes"), "game"));
        app.apps_revision += 1;
        app.roms.loaded = true;
        app.go_module(crate::app::NavModule::Roms, -1.0);
        // Even if the main Roms view is scoped to a single card / empty platform filter,
        // `all_playable_games` holds every playable game across all mounted cards.
        let candidates = vec![
            mk_rom("io.g.contra", "Contra", "魂斗罗", "nes", &["action", "shooter"], RomGameState::ReadyInstalled, "TF2", true),
            mk_rom("io.g.metalmax", "Metal Max", "重装机兵", "nes", &["rpg"], RomGameState::ReadyDirectLaunch, "TF2", true),
            mk_rom("io.g.emerald", "Pokemon Emerald", "宝可梦 绿宝石", "gba", &["rpg", "adventure"], RomGameState::NeedPrepare, "TF1", true),
            mk_rom("io.g.offline-mario", "Super Mario", "超级马力欧", "nes", &["platformer"], RomGameState::CardOffline, "TF3", false),
            mk_rom("io.g.missing-ff", "Final Fantasy", "最终幻想", "psp", &["rpg"], RomGameState::MissingSlots, "TF2", true),
        ];
        app.roms.all_playable_games = candidates.into_iter().filter(RomGameRow::is_playable).collect();
        app.roms.games.clear();
        app.roms.revision += 1;

        assert_eq!(app.roms.all_playable_games.len(), 3);
        assert!(!app.roms.all_playable_games.iter().any(|g| g.id == "io.g.offline-mario"));
        assert!(!app.roms.all_playable_games.iter().any(|g| g.id == "io.g.missing-ff"));

        // Pressing Select on Page::Roms opens quick_list + Drawer::Search (NEVER Drawer::Nav).
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Select], ..Default::default() },
            0.016,
        );
        assert_eq!(app.page(), Page::Roms);
        assert!(app.redesign.quick_list);
        assert!(app.in_roms_list());
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert_eq!(app.roms_list_rows().len(), 3);

        // Y inside Page::Roms search never opens Home/Store drawers; X switches directly to Drawer::RomsFilter.
        app.search_drawer_input(&[Action::Y], &[], &[]);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        app.search_drawer_input(&[Action::X], &[], &[]);
        assert_eq!(app.redesign.drawer, Drawer::RomsFilter);
        assert!(!app.redesign.quick_list);
        app.drawer_input(&[Action::X]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        // Re-open Select search to verify platform L2/R2 + pinyin search.
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Select], ..Default::default() },
            0.016,
        );
        assert_eq!(app.redesign.drawer, Drawer::Search);

        // L2/R2 directly switches playable platforms: All -> NES -> GBA -> All.
        assert_eq!(
            app.roms_list_platforms(),
            vec![None, Some("nes".to_string()), Some("gba".to_string())]
        );
        assert_eq!(app.redesign.search.roms_platform, None);
        assert_eq!(app.roms_list_rows().len(), 3);
        app.search_drawer_input(&[Action::R2], &[], &[]);
        assert_eq!(app.redesign.search.roms_platform.as_deref(), Some("nes"));
        assert_eq!(app.roms_list_rows().len(), 2);
        app.search_drawer_input(&[Action::R2], &[], &[]);
        assert_eq!(app.redesign.search.roms_platform.as_deref(), Some("gba"));
        assert_eq!(app.roms_list_rows().len(), 1);
        assert_eq!(app.roms_list_rows()[0].game.id, "io.g.emerald");
        app.search_drawer_input(&[Action::R2], &[], &[]);
        assert_eq!(app.redesign.search.roms_platform, None);
        assert_eq!(app.roms_list_rows().len(), 3);
        app.search_drawer_input(&[Action::L2], &[], &[]);
        assert_eq!(app.redesign.search.roms_platform.as_deref(), Some("gba"));
        app.search_drawer_input(&[Action::R2], &[], &[]);
        assert_eq!(app.redesign.search.roms_platform, None);

        // Pinyin initials ("hdl" -> 魂斗罗), polyphone ("czjb" -> 重装机兵), platform ("gba" -> 绿宝石).
        app.search_drawer_input(&[], &[], &[TextInput::Char('h'), TextInput::Char('d'), TextInput::Char('l')]);
        let rows = app.roms_list_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].game.id, "io.g.contra");

        app.redesign.search.roms_query = "czjb".to_string();
        assert_eq!(app.roms_list_rows().len(), 1);
        assert_eq!(app.roms_list_rows()[0].game.id, "io.g.metalmax");

        app.redesign.search.roms_query = "gba".to_string();
        assert_eq!(app.roms_list_rows().len(), 1);
        assert_eq!(app.roms_list_rows()[0].game.id, "io.g.emerald");

        // Focusing left list on Contra: A opens AppDetails (B returns with Search restored), Start launches directly.
        app.redesign.search.roms_query = "hdl".to_string();
        app.redesign.search.roms_list_sel = 0;
        app.redesign.search.focus_list = true;
        app.search_drawer_input(&[Action::A], &[], &[]);
        assert_eq!(app.page(), Page::AppDetails);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::B], ..Default::default() },
            0.016,
        );
        assert_eq!(app.page(), Page::Roms);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert!(app.redesign.search.focus_list);
        app.search_drawer_input(&[Action::Start], &[], &[]);
        assert!(app.is_launching(), "pressing Start on a ready game in My ROMs Select list launches directly");
        app.launching = None;

        // Pressing Select again exits quick_list cleanly back to Page::Roms.
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Select], ..Default::default() },
            0.016,
        );
        assert!(!app.redesign.quick_list);
        assert_eq!(app.redesign.drawer, Drawer::None);
        assert!(app.redesign.search.roms_query.is_empty());

        // Main Page::Roms grid: Right/Left navigate across columns (Left on col 0 returns to sidebar),
        // X opens Drawer::RomsFilter (tag filter + 3/4/5 cols + reset), A opens detail, Start launches, Y does NOT trigger a scan.
        app.roms.scope_games = app.roms.all_playable_games.clone();
        app.roms.games = app.roms.all_playable_games.clone();
        app.roms.grid_cols.set(3);
        app.roms.in_content = true;
        app.roms.game_sel = 0;

        // X opens RomsFilter; row 0 col 0 toggles "action" (keeps only Contra).
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::X], ..Default::default() },
            0.016,
        );
        assert_eq!(app.redesign.drawer, Drawer::RomsFilter);
        app.drawer_input(&[Action::A]);
        assert_ne!(app.roms.filter_tags, 0);
        assert_eq!(app.roms.games.len(), 1);
        assert_eq!(app.roms.games[0].id, "io.g.contra");
        // Navigate down to Columns row and switch 3 -> 4 cols, then down to Reset.
        let genre_rows = crate::app::redesign::store_genre_rows_for(crate::storefront::StoreKind::Game, app.lang()).len();
        for _ in 0..genre_rows {
            app.drawer_input(&[Action::Down]);
        }
        app.drawer_input(&[Action::Right]);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.roms.cols_pref, 4);
        assert_eq!(app.roms.grid_cols.get(), 4);
        // Reset cols back to 3, then press Reset filter button and close with X.
        app.drawer_input(&[Action::Left]);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.roms.cols_pref, 3);
        app.drawer_input(&[Action::Down]);
        app.drawer_input(&[Action::A]);
        assert_eq!(app.roms.filter_tags, 0);
        assert_eq!(app.roms.games.len(), 3);
        app.drawer_input(&[Action::X]);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Right], ..Default::default() },
            0.016,
        );
        assert_eq!(app.roms.game_sel, 1);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Left], ..Default::default() },
            0.016,
        );
        assert_eq!(app.roms.game_sel, 0);
        assert!(app.roms.in_content);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Left], ..Default::default() },
            0.016,
        );
        assert!(!app.roms.in_content, "Left on col 0 returns focus to the left sidebar");
        app.roms.in_content = true;
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Y], ..Default::default() },
            0.016,
        );
        assert!(!app.roms.busy(), "Y must not start a ROM scan");
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::A], ..Default::default() },
            0.016,
        );
        assert_eq!(app.page(), Page::AppDetails);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::B], ..Default::default() },
            0.016,
        );
        assert_eq!(app.page(), Page::Roms);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Start], ..Default::default() },
            0.016,
        );
        assert!(app.is_launching(), "Start on Page::Roms launches the focused game");
        app.launching = None;

        // Uninstalled ROM game opens local-first offline-safe AppDetails on A (never blocks on StoreDetail).
        app.roms.game_sel = 1; // io.g.metalmax (not installed, ReadyDirectLaunch)
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::A], ..Default::default() },
            0.016,
        );
        assert_eq!(app.page(), Page::AppDetails);
        assert_eq!(app.selected_pending_rom().map(|g| g.id.as_str()), Some("io.g.metalmax"));
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::B], ..Default::default() },
            0.016,
        );
        assert_eq!(app.page(), Page::Roms);

        // Left sidebar starts with AllCards (全部 ROM) at index 0, cards next, and Tools last.
        let sb = app.roms.sidebar_items();
        assert_eq!(sb.first(), Some(&crate::app::roms::RomsSidebarItem::AllCards));
        assert_eq!(sb.last(), Some(&crate::app::roms::RomsSidebarItem::Tools));
        // Entering My ROMs must never trigger automatic network SyncRules.
        assert_eq!(app.roms.active_job, None);
        assert!(!app.roms.synced_once);
        // Right-pane grid with >1 platform steps vertically: Grid -> Level-2 platform bar -> Level-1 top nav -> Level-2 -> Grid.
        app.roms.platforms = vec![None, Some("nes".into()), Some("gba".into())];
        app.roms.platform_idx = 0;
        app.roms.in_content = true;
        app.roms.sidebar_sel = 0;
        app.roms.game_sel = 0;
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016);
        assert!(app.redesign.sub_nav_focused, "Up from My ROMs grid row 0 focuses platform bar");
        assert!(!app.redesign.top_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Right], ..Default::default() }, 0.016);
        assert!(app.redesign.sub_nav_focused, "Right on platform bar switches platform and keeps focus");
        assert_eq!(app.roms.platform_idx, 1);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Left], ..Default::default() }, 0.016);
        assert_eq!(app.roms.platform_idx, 0);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016);
        assert!(app.redesign.top_nav_focused, "Second Up from platform bar focuses Level-1 top nav");
        assert!(!app.redesign.sub_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016);
        assert!(app.redesign.sub_nav_focused, "Down from Level-1 returns to platform bar first");
        assert!(!app.redesign.top_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016);
        assert!(!app.redesign.sub_nav_focused, "Second Down enters grid");
        assert!(!app.redesign.top_nav_focused);
        app.roms.in_content = false;
        let tools_idx = sb.len() - 1;
        app.roms.sidebar_sel = tools_idx;
        assert!(app.roms.showing_tools_pane());
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::A], ..Default::default() },
            0.016,
        );
        assert!(app.roms.in_content);
        assert_eq!(app.roms.focused_tool_action(), crate::app::roms::RomsToolAction::UpdateIndex);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Down], ..Default::default() },
            0.016,
        );
        assert_eq!(app.roms.focused_tool_action(), crate::app::roms::RomsToolAction::FastScan);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Down], ..Default::default() },
            0.016,
        );
        assert_eq!(app.roms.focused_tool_action(), crate::app::roms::RomsToolAction::DeepScan);
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::Left], ..Default::default() },
            0.016,
        );
        assert!(!app.roms.in_content);
        assert!(app.roms.showing_tools_pane());
        // X is disabled on the Tools pane.
        app.handle_input(
            &crate::input::Input { pressed: vec![Action::X], ..Default::default() },
            0.016,
        );
        assert_eq!(app.redesign.drawer, Drawer::None);

        // Updates grid (Home & Store): cell 0 is the "Update All" grid tile (Right moves to app 0, Left returns to 0).
        app.store.app_update_cards = vec![
            mk_summary("io.g.u1", "github.com/gizlet/u1", "Update One", "更新一", None, &[]),
            mk_summary("io.g.u2", "github.com/gizlet/u2", "Update Two", "更新二", None, &[]),
        ];
        app.go_module(crate::app::NavModule::Home, -1.0);
        app.redesign.home_view = crate::app::HomeView::Updates;
        app.redesign.home_grid_sel = 0;
        app.handle_input(&crate::input::Input { pressed: vec![Action::Right], ..Default::default() }, 0.016);
        assert_eq!(app.redesign.home_grid_sel, 1, "Right from Update All tile moves to first updatable app");
        app.handle_input(&crate::input::Input { pressed: vec![Action::Left], ..Default::default() }, 0.016);
        assert_eq!(app.redesign.home_grid_sel, 0, "Left from first updatable app returns to Update All tile");
        // Up from row 0 of Updates grid focuses Level-2 subview bar first, then Level-1 top nav on second Up.
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016);
        assert!(app.redesign.sub_nav_focused, "First Up from row 0 of Updates grid focuses Level-2 subview bar");
        assert!(!app.redesign.top_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016);
        assert!(app.redesign.top_nav_focused, "Second Up focuses Level-1 top nav");
        assert!(!app.redesign.sub_nav_focused);
        // Down steps cleanly back: Level-1 -> Level-2 -> content.
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016);
        assert!(app.redesign.sub_nav_focused);
        assert!(!app.redesign.top_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016);
        assert!(!app.redesign.sub_nav_focused);
        assert!(!app.redesign.top_nav_focused);

        app.go_module(crate::app::NavModule::Store, 1.0);
        app.store.select_section(StoreSection::Updates, false);
        app.store.store_sel = 0;
        assert!(app.store.browse_update_all_focused());
        app.handle_input(&crate::input::Input { pressed: vec![Action::Right], ..Default::default() }, 0.016);
        assert_eq!(app.store.store_sel, 1, "Store Updates Right from Update All tile moves to first app");
        assert!(!app.store.browse_update_all_focused());
        app.handle_input(&crate::input::Input { pressed: vec![Action::Left], ..Default::default() }, 0.016);
        assert_eq!(app.store.store_sel, 0);
        assert!(app.store.browse_update_all_focused());

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn roms_all_cards_sorts_by_played_and_installed_descending() {
        use gizlet_packages::rom_catalog::{RomCard, RomRuleEntry, RomRulesCache, VolumeMatchCache};
        use std::time::{Duration, SystemTime};

        let (mut app, prefix) = test_app("roms-desc-sort");
        let mk_rule = |id: &str, name: &str| -> RomRuleEntry {
            serde_json::from_value(serde_json::json!({
                "repo": format!("github.com/gizlet/{id}"),
                "id": id,
                "name": name,
                "platform": "nes",
                "asset": "rom",
                "required": true,
                "can_direct_launch": true
            }))
            .unwrap()
        };
        app.roms.rules = RomRulesCache {
            schema: 1,
            epoch: 1,
            rev: 1,
            updated_at: String::new(),
            entries: vec![
                mk_rule("io.g.alpha", "Alpha"),
                mk_rule("io.g.beta", "Beta"),
                mk_rule("io.g.gamma", "Gamma"),
            ],
            shard_revs: BTreeMap::new(),
        };
        app.roms.cards = vec![RomCard {
            volume_key: "tf2".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            mount_root: Some(prefix.join("tf2")),
            online: true,
            indexed: true,
            indexed_at: Some("2026-01-01T00:00:00Z".into()),
            scan_mode: None,
            files_count: 3,
            zips_count: 0,
            matched_games: 3,
        }];
        let cache: VolumeMatchCache = serde_json::from_value(serde_json::json!({
            "schema": 1,
            "volume_key": "tf2",
            "label": "TF2",
            "indexed_at": "2026-01-01T00:00:00Z",
            "rules_epoch": 1,
            "rules_rev": 1,
            "results": [
                {
                    "id": "io.g.alpha",
                    "repo": "github.com/gizlet/io.g.alpha",
                    "asset": "rom",
                    "required": true,
                    "matches": [{"volume": "tf2", "label": "TF2", "display_path": "alpha.nes"}]
                },
                {
                    "id": "io.g.beta",
                    "repo": "github.com/gizlet/io.g.beta",
                    "asset": "rom",
                    "required": true,
                    "matches": [{"volume": "tf2", "label": "TF2", "display_path": "beta.nes"}]
                },
                {
                    "id": "io.g.gamma",
                    "repo": "github.com/gizlet/io.g.gamma",
                    "asset": "rom",
                    "required": true,
                    "matches": [{"volume": "tf2", "label": "TF2", "display_path": "gamma.nes"}]
                }
            ]
        }))
        .unwrap();
        app.roms.match_caches.insert("tf2".into(), cache);
        // Gamma installed more recently than Alpha; Beta played most recently of all.
        let mut a_pkg = mk_pkg("io.g.alpha", "Alpha", "Alpha", Some("nes"), "game");
        a_pkg.installed = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut g_pkg = mk_pkg("io.g.gamma", "Gamma", "Gamma", Some("nes"), "game");
        g_pkg.installed = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000);
        app.apps = vec![a_pkg, g_pkg];
        app.roms.played_times.insert("io.g.beta".into(), 3_000);

        app.rebuild_roms_games(None);
        let ids: Vec<&str> = app.roms.games.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, vec!["io.g.beta", "io.g.gamma", "io.g.alpha"]);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn roms_enter_never_auto_matches_and_empty_state_exposes_auto_init_and_clear_filter() {
        use crate::app::roms::RomsEmptyAction;
        use gizlet_packages::rom_catalog::{RomCard, RomRulesCache};

        let prefix = std::env::temp_dir().join(format!(
            "gizlet-roms-no-auto-match-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();

        let mut app = App::with_prefix(prefix.clone(), None);
        app.roms.loaded = true;
        // Indexed online card with rules present but NO match cache (previously triggered
        // background rematch automatically on every entry to Page::Roms).
        app.roms.rules = serde_json::from_value::<RomRulesCache>(serde_json::json!({
            "schema": 1,
            "epoch": 1,
            "rev": 5,
            "entries": [{
                "id": "io.g.nes1",
                "repo": "github.com/gizlet/io.g.nes1",
                "name": "NES One",
                "platform": "nes",
                "asset": "rom",
                "required": true
            }]
        }))
        .unwrap();
        app.roms.cards = vec![
            RomCard {
                volume_key: "tf2".into(),
                label: "TF2".into(),
                display_name: "TF2".into(),
                online: true,
                indexed: true,
                indexed_at: Some("2026-01-01T00:00:00Z".into()),
                scan_mode: None,
                files_count: 100,
                zips_count: 2,
                mount_root: None,
                matched_games: 0,
            },
            RomCard {
                volume_key: "tf3".into(),
                label: "TF3".into(),
                display_name: "TF3".into(),
                online: false,
                indexed: true,
                indexed_at: None,
                scan_mode: None,
                files_count: 0,
                zips_count: 0,
                mount_root: None,
                matched_games: 0,
            },
        ];
        app.rebuild_roms_games(None);

        // Entering Page::Roms must NOT trigger any automatic rematch, scan, or sync job.
        app.go_module(crate::app::NavModule::Roms, 1.0);
        assert_eq!(app.page(), Page::Roms);
        assert_eq!(app.roms.active_job, None, "entering My ROMs must never auto-rematch or auto-scan");
        assert!(!app.roms.synced_once);
        assert_eq!(app.roms_empty_action(), Some(RomsEmptyAction::AutoInit));
        assert!(app.roms.in_content, "empty-state AutoInit button should be focused immediately");

        // Left returns focus to sidebar; Right focuses the AutoInit button again.
        app.handle_input(&crate::input::Input { pressed: vec![Action::Left], ..Default::default() }, 0.016);
        assert!(!app.roms.in_content);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Right], ..Default::default() }, 0.016);
        assert!(app.roms.in_content);

        // Switching to the offline card exposes RemoveOfflineCard (never AutoInit).
        app.handle_input(&crate::input::Input { pressed: vec![Action::Left], ..Default::default() }, 0.016);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016); // tf2
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016); // tf3 (offline)
        assert_eq!(app.roms_empty_action(), Some(RomsEmptyAction::RemoveOfflineCard));
        assert!(app.roms_can_remove_offline_card());

        // Tag filter hiding all games exposes ClearFilter and pressing A clears it cleanly.
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016); // AllCards
        app.roms.filter_tags = 1 << 0;
        app.apply_roms_platform_filter(None);
        assert_eq!(app.roms_empty_action(), Some(RomsEmptyAction::ClearFilter));
        app.handle_input(&crate::input::Input { pressed: vec![Action::Right], ..Default::default() }, 0.016);
        assert!(app.roms.in_content);
        app.handle_input(&crate::input::Input { pressed: vec![Action::A], ..Default::default() }, 0.016);
        assert_eq!(app.roms.filter_tags, 0);
        assert_eq!(app.roms.active_job, None);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn welcome_covers_for_uninitialized_roms_and_empty_pocket_work_without_subnav() {
        use gizlet_packages::rom_catalog::RomCard;

        let (mut app, prefix) = test_app("welcome-covers");
        // Empty My Pocket shows full-stage welcome cover (no subnav, no X filter) and A jumps to Store Featured.
        app.go_module(crate::app::NavModule::Home, -1.0);
        assert_eq!(app.page(), Page::Home);
        assert!(app.home_shows_welcome_cover());
        assert!(!app.has_sub_nav());
        assert!(!app.home_can_filter());
        app.handle_input(&crate::input::Input { pressed: vec![Action::A], ..Default::default() }, 0.016);
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.store.section, StoreSection::Featured);

        // First-time uninitialized My ROMs (0 indexed cards, 0 matched games) shows sidebar-free full-stage cover.
        app.roms.loaded = true;
        app.roms.cards = vec![RomCard {
            volume_key: "tf2".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: false,
            indexed_at: None,
            scan_mode: None,
            files_count: 0,
            zips_count: 0,
            mount_root: None,
            matched_games: 0,
        }];
        app.rebuild_roms_games(None);
        app.go_module(crate::app::NavModule::Roms, 1.0);
        assert_eq!(app.page(), Page::Roms);
        assert!(app.roms_in_welcome_cover());
        assert!(!app.has_sub_nav());
        assert!(!app.roms_can_filter());
        assert_eq!(app.roms.active_job, None);

        // Up enters Level-1 top nav directly; B from welcome cover returns to My Pocket.
        app.handle_input(&crate::input::Input { pressed: vec![Action::Up], ..Default::default() }, 0.016);
        assert!(app.redesign.top_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::Down], ..Default::default() }, 0.016);
        assert!(!app.redesign.top_nav_focused);
        app.handle_input(&crate::input::Input { pressed: vec![Action::B], ..Default::default() }, 0.016);
        assert_eq!(app.page(), Page::Home);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn async_direct_resolve_from_store_search_closes_search_drawer_and_b_returns() {
        use crate::input::Input;

        let (mut app, prefix) = test_app("async-direct-resolve-drawer");
        app.store.set_offline_api_for_test();
        app.go_module(crate::app::NavModule::Store, 0.0);
        app.store.select_section(StoreSection::Games, false);
        app.enter_quick_list();
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.redesign.drawer, Drawer::Search);

        app.store.seed_browse_for_test(vec![mk_summary(
            "dev.example.star",
            "github.com/gizlet/star-drift",
            "Star Drift",
            "星际漂流",
            Some("native"),
            &["shooter"],
        )]);
        app.sync_search_indices();

        // Enter an unlisted China-mirror gizlet.cc link and verify direct target normalization.
        app.redesign.search.store_query = "https://gizlet.cc/rocket".to_string();
        let rows = app.store_all_rows();
        match rows.first() {
            Some(StoreListRow::Direct(target)) => {
                assert_eq!(target.kind, crate::search_index::DirectResolveKind::Gizlet);
                assert_eq!(target.resolve_link, "gizlet.io/rocket");
                assert!(target.ready);
                assert_eq!(target.matched_index, None);
            }
            _ => panic!("expected unlisted Direct Gizlet row at index 0"),
        }

        // Focus list and press A -> launches async resolve while staying on Page::Store with Drawer::Search.
        app.redesign.search.focus_list = true;
        app.handle_input(&Input { pressed: vec![Action::A], ..Input::default() }, 0.016);
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.redesign.drawer, Drawer::Search);

        // Deliver Done::Resolved -> Note::Open -> Page::StoreDetail must close Drawer::Search!
        app.store
            .finish_resolve_for_test(Ok("gizlet.io/idy/rocket-snail".to_string()));
        app.update_store();
        assert_eq!(app.page(), Page::StoreDetail);
        assert_eq!(
            app.redesign.drawer,
            Drawer::None,
            "Drawer::Search must close when async direct resolve opens StoreDetail"
        );

        // Pressing B returns cleanly from Page::StoreDetail to Page::Store with Drawer::Search restored.
        app.handle_input(&Input { pressed: vec![Action::B], ..Input::default() }, 0.016);
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.redesign.drawer, Drawer::Search);
        assert!(app.redesign.search.focus_list);

        // Also verify direct entry helpers (open_store_card, open_downloading_job) close Drawer::Search.
        let card = mk_summary(
            "dev.example.star",
            "github.com/gizlet/star-drift",
            "Star Drift",
            "星际漂流",
            Some("native"),
            &["shooter"],
        );
        app.open_store_card(card);
        assert_eq!(app.page(), Page::StoreDetail);
        assert_eq!(app.redesign.drawer, Drawer::None);
        app.handle_input(&Input { pressed: vec![Action::B], ..Input::default() }, 0.016);
        assert_eq!(app.page(), Page::Store);
        assert_eq!(app.redesign.drawer, Drawer::Search);

        app.open_downloading_job("github.com/gizlet/star-drift".into(), "dev.example.star".into());
        assert_eq!(app.page(), Page::StoreDetail);
        assert_eq!(app.redesign.drawer, Drawer::None);

        let _ = std::fs::remove_dir_all(prefix);
    }
}
