//! Zero-icon pure-text ultra-dense list views (`HomeView::List` and
//! `StoreSection::All`) and the shared right-side live search drawer
//! (`Drawer::Search`).
//!
//! Designed for `640×480` (`ZOOM = 1.5`) with zero per-row texture uploads
//! (`prepare_art_us = 0 ms`), minimal vertex count (~620v list + ~350v drawer),
//! 12 full rows per screen, an A–Z quick-jump rail, and real-time filtering as
//! you type in QWERTY or T9 mode.

use super::chrome::{self, SIDE, TOP_H};
use super::glyphs::{
    draw_prohibit_icon, draw_sd_card_icon, ease_out, glyph as draw_glyph, hairline, pop_at, tight_ring, tone, Glyph,
    UnplayableOverlayKind, BLACK, BLUE, BODY, CAPTION, GREEN, ORANGE, RED, SMALL, TEAL, TITLE, WHITE,
};
use super::{approach, ime, Ui};
use crate::app::{
    search::SearchFocusZone, App, Drawer, HomeItem, SearchInputMode, SearchKey, StoreListRow, SEARCH_KB_ROWS,
};
use crate::assets::platform;
use crate::i18n::T;
use crate::search_index::{DirectResolveKind, MatchKind, SearchPrefixMode};
use crate::storefront::{CatalogStatus, JobStatus, StoreSection};
use gizlet_packages::rom_catalog::RomGameState;
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};

pub const HINT_BAR_H: f32 = 34.0;
pub(super) const SUBBAR_TOP_PAD: f32 = 8.0;
pub(super) const SORT_BAR_H: f32 = 30.0;
pub(super) const SORT_BAR_GAP: f32 = 6.0;
pub(super) const SUBBAR_H: f32 = SUBBAR_TOP_PAD + SORT_BAR_H + SORT_BAR_GAP;
const ROW_H: f32 = 31.0;
const ROW_GAP: f32 = 2.0;
const ROW_STRIDE: f32 = ROW_H + ROW_GAP;
const DIRECT_H: f32 = 34.0;
const RAIL_W: f32 = 20.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 8.0;
const AZ_FLASH_SEC: f64 = 0.65;

const AZ_COMPACT: &[char] = &[
    'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'R', 'S', 'T', 'W', 'X', 'Z',
];
const AZ_FULL: &[char] = &[
    'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V',
    'W', 'X', 'Y', 'Z',
];

pub fn search_drawer_width(screen_w: f32, mode: SearchInputMode) -> f32 {
    let wide = screen_w >= 760.0;
    match (mode, wide) {
        (SearchInputMode::Qwerty, true) => 392.0,
        (SearchInputMode::Qwerty, false) => 356.0,
        (SearchInputMode::T9, true) => 274.0,
        (SearchInputMode::T9, false) => 256.0,
    }
}

pub fn az_flash_active(app: &App) -> bool {
    app.redesign
        .search
        .az_flash
        .is_some_and(|(_, at)| app.time >= at && app.time - at < AZ_FLASH_SEC)
}

/// Prewarms dense list and search drawer glyphs before `Painter::begin_frame()`.
pub fn prewarm(p: &mut Painter, app: &App) {
    let l = app.lang();
    let lc = app.lang_code();
    p.prewarm_text("ABCDEFGHIJKLMNOPQRSTUVWXYZ#0123456789/.-_·", SMALL, Weight::Bold);
    p.prewarm_text("0123456789/.-_qwertyuiopasdfghjklzxcvbnm", CAPTION, Weight::Bold);
    for tok in [
        T::HintSearch,
        T::HintClear,
        T::HintLetter,
        T::HintViews,
        T::HintNav,
        T::HintView,
        T::HintDetails,
        T::HintLaunch,
        T::HintOpen,
        T::Store,
        T::StoreNoMatch,
        T::StoreLoadingList,
        T::StoreRefreshing,
        T::StoreRetry,
        T::StoreKindAll,
        T::StoreKindGame,
        T::StoreKindApp,
        T::StoreKindService,
        T::SearchDrawerTitle,
        T::SearchQwerty,
        T::SearchT9,
        T::SearchPrefixAuto,
        T::SearchInputHintHome,
        T::SearchInputHintRoms,
        T::SearchInputHintStore,
        T::SearchInputHintT9,
        T::SearchHomeListHint,
        T::SearchRomsListHint,
        T::SearchStoreAllHint,
        T::StoreSortBarHint,
        T::StoreRankAll,
        T::StoreSecDownloads,
        T::StoreRankHot,
        T::StoreSecUpdated,
        T::StoreSecNewest,
        T::SortInstalled,
        T::SortRecent,
        T::SortName,
        T::RomsActionPlay,
        T::RomsStateReady,
        T::RomsStateDirect,
        T::RomsStatePrepare,
        T::RomsStateInstalling,
        T::RomsSearchEmpty,
        T::RomsSearchEmptyHint,
        T::SearchListEmpty,
        T::Close,
        T::SearchKeyClear,
        T::SearchKeySpace,
        T::SearchKeyBack,
        T::SearchKeyDone,
        T::SearchPickLeft,
        T::SearchBackKb,
        T::SearchDirectGithub,
        T::SearchDirectGizlet,
        T::SearchDirectExact,
        T::SearchDirectReady,
        T::SearchDirectMore,
        T::SearchEmptyHint,
        T::SearchMatchPinyin,
        T::SearchMatchPoly,
        T::SearchMatchT9,
        T::ServicesInstalled,
        T::StoreSecUpdates,
        T::StoreUpdateCount,
        T::BadgeNeedCard,
        T::BadgeMissingAsset,
        T::RomsMatchPickerEmpty,
        T::RomsMatchRecommended,
        T::RomsMatchStore,
    ] {
        p.prewarm_text(tok.get(l), SMALL, Weight::Bold);
        p.prewarm_text(tok.get(l), CAPTION, Weight::Bold);
    }
    if app.in_rom_match_picker() {
        for row in app.picker_list_rows().iter().take(24) {
            p.prewarm_text(&row.candidate.display_name, CAPTION, Weight::Regular);
            p.prewarm_text(&row.candidate.display_name, CAPTION, Weight::Bold);
        }
    } else if app.in_home_list() {
        for row in app.home_list_rows().iter().take(24) {
            let name = match row.item {
                HomeItem::Installed(pkg) => pkg.manifest.name_for(lc),
                HomeItem::Downloading(job, _) => app
                    .store
                    .summary_for_job(job)
                    .map_or(job.name.as_str(), |s| s.name_for(lc)),
                HomeItem::Unpacking(item, _) => item.name_for(lc),
            };
            p.prewarm_text(name, CAPTION, Weight::Regular);
            p.prewarm_text(name, CAPTION, Weight::Bold);
        }
    } else if app.in_roms_list() {
        for plat in app.roms_list_platforms() {
            let (_, lbl) = roms_platform_pill_visual(app, plat.as_deref());
            p.prewarm_text(lbl, SMALL, Weight::Bold);
        }
        for row in app.roms_list_rows().iter().take(24) {
            let name = row.game.name_for(lc);
            p.prewarm_text(name, CAPTION, Weight::Regular);
            p.prewarm_text(name, CAPTION, Weight::Bold);
        }
    } else if app.in_store_all_list() {
        for row in app.store_all_rows().iter().take(24) {
            if let StoreListRow::Item { summary, .. } = row {
                let name = summary.name_for(lc);
                p.prewarm_text(name, CAPTION, Weight::Regular);
                p.prewarm_text(name, CAPTION, Weight::Bold);
            }
        }
    }
    if app.search_ime_active() {
        ime::prewarm(p, &app.redesign.search.ime, true);
    }
    let q = app.active_search_query();
    if !q.is_empty() {
        p.prewarm_text(q, CAPTION, Weight::Bold);
        p.prewarm_text(q, SMALL, Weight::Bold);
    }
}

fn match_badge_text(kind: MatchKind, l: gizlet_base::settings::Language) -> Option<&'static str> {
    match kind {
        MatchKind::PinyinInitials | MatchKind::PinyinFull | MatchKind::PinyinMixed => {
            Some(T::SearchMatchPinyin.get(l))
        }
        MatchKind::Polyphone => Some(T::SearchMatchPoly.get(l)),
        MatchKind::T9 => Some(T::SearchMatchT9.get(l)),
        _ => None,
    }
}

fn draw_mini_pill(p: &mut Painter, text: &str, x: f32, cy: f32, bg: Color, fg: Color) -> f32 {
    let h = 18.0;
    let w = p.measure(text, SMALL, Weight::Bold) + 10.0;
    p.rect(x, cy - h * 0.5, w, h, 4.0, bg);
    p.text_center(text, x + w * 0.5, cy, SMALL, Weight::Bold, fg);
    w
}

fn platform_visual(app: &App, key: Option<&str>, is_service: bool, is_game: bool) -> (Color, &'static str) {
    let l = app.lang();
    if is_service {
        (rgb(0x22a397), T::StoreKindService.get(l))
    } else if let Some(pl) = key.and_then(platform) {
        (rgb(pl.hue), pl.display_name(l))
    } else if is_game {
        (rgb(0x16a2a0), "Gizlet")
    } else {
        (rgb(0x3b82f6), T::StoreKindApp.get(l))
    }
}

fn compute_scroll(cur: f32, target: &mut f32, sel: usize, count: usize, room: f32, dt: f32, first_extra: f32) -> f32 {
    if count == 0 {
        *target = 0.0;
        return 0.0;
    }
    let row_y = |i: usize| -> f32 {
        if i == 0 {
            0.0
        } else {
            first_extra + i as f32 * ROW_STRIDE
        }
    };
    let row_h = |i: usize| -> f32 {
        if i == 0 && first_extra > 0.0 {
            DIRECT_H
        } else {
            ROW_H
        }
    };
    let total_h = first_extra + count as f32 * ROW_STRIDE - ROW_GAP;
    let max_scroll = (total_h - room).max(0.0);
    let fy = row_y(sel);
    let fh = row_h(sel);
    if fy < *target {
        *target = fy;
    }
    if fy + fh > *target + room {
        *target = fy + fh - room;
    }
    *target = (*target).clamp(0.0, max_scroll);
    approach(cur.min(max_scroll), *target, 18.0, dt)
}

fn draw_az_rail(p: &mut Painter, x: f32, top: f32, height: f32, present: &[char], active: Option<char>) {
    let pal = p.colors();
    let letters = if height >= 460.0 { AZ_FULL } else { AZ_COMPACT };
    p.rect(x, top, RAIL_W, height, 6.0, alpha(pal.on_surface, 0.05));
    let step = (height - 6.0) / letters.len() as f32;
    for (i, &ch) in letters.iter().enumerate() {
        let cy = top + 3.0 + (i as f32 + 0.5) * step;
        let is_cur = active == Some(ch);
        let has = present.contains(&ch);
        if is_cur {
            p.rect(x + 2.0, cy - (step * 0.48).min(8.5), RAIL_W - 4.0, (step * 0.96).min(17.0), 4.0, pal.primary);
        }
        let fg = if is_cur {
            pal.on_primary
        } else if has {
            pal.on_surface_variant
        } else {
            alpha(pal.faint, 0.55)
        };
        let mut buf = [0u8; 4];
        p.text_center(ch.encode_utf8(&mut buf), x + RAIL_W * 0.5, cy, SMALL * 0.78, Weight::Bold, fg);
    }
}

fn draw_az_bubble(p: &mut Painter, app: &App, area_w: f32) {
    let Some((ch, at)) = app.redesign.search.az_flash else { return };
    let age = app.time - at;
    if !(0.0..AZ_FLASH_SEC).contains(&age) {
        return;
    }
    let fade = if age > AZ_FLASH_SEC - 0.18 {
        ((AZ_FLASH_SEC - age) / 0.18).clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    let pal = p.colors();
    let s = 56.0;
    let cx = area_w * 0.5;
    let cy = TOP_H + (p.h - TOP_H - HINT_BAR_H) * 0.46;
    let before = p.opacity;
    p.opacity *= fade;
    p.rect(cx - s * 0.5, cy - s * 0.5, s, s, 14.0, pal.primary);
    let mut buf = [0u8; 4];
    p.text_center(ch.encode_utf8(&mut buf), cx, cy, TITLE, Weight::Bold, pal.on_primary);
    p.opacity = before;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DenseListMode {
    Home,
    Roms,
    Store,
    Picker,
}

fn draw_compact_hints(p: &mut Painter, app: &App, sel: usize, count: usize, mode: DenseListMode) {
    let pal = p.colors();
    let l = app.lang();
    let is_store = mode == DenseListMode::Store;
    let is_roms = mode == DenseListMode::Roms;
    let is_picker = mode == DenseListMode::Picker;
    let top = p.h - HINT_BAR_H;
    let cy = top + HINT_BAR_H * 0.5;
    let bar_bg = if pal.dark {
        alpha(pal.background_bottom, 0.80)
    } else {
        alpha(pal.background_bottom, 0.78)
    };
    p.rect(0.0, top, p.w, HINT_BAR_H, 0.0, bar_bg);
    p.rect(0.0, top, p.w, 1.0, 0.0, hairline(p));

    // Left: counter + contextual cue
    let counter = if count > 0 { format!("{} / {count}", sel + 1) } else { "0 / 0".to_string() };
    let mut lx = PAD_X + 2.0;
    lx += p.text_mid(&counter, lx, cy, SMALL, Weight::Bold, pal.on_surface) + 10.0;
    if is_store && app.store.browse_loading_more() {
        rayui::icons::spinner(p, lx + 7.0, cy, 7.0, 2.0, pal.primary);
        lx += 24.0;
    }
    let cue = if app.redesign.drawer == Drawer::Search {
        if app.redesign.search.focus_list {
            T::SearchBackKb.get(l)
        } else if let Some(hint) = super::ime::hint(&app.redesign.search.ime).filter(|_| app.search_ime_active()) {
            hint.get(l)
        } else if is_store {
            T::SearchInputHintStore.get(l)
        } else if is_roms {
            T::SearchInputHintRoms.get(l)
        } else {
            T::SearchInputHintHome.get(l)
        }
    } else if is_store && app.redesign.sub_nav_focused {
        T::StoreSortBarHint.get(l)
    } else if is_store {
        T::SearchStoreAllHint.get(l)
    } else if is_roms {
        T::SearchRomsListHint.get(l)
    } else {
        T::SearchHomeListHint.get(l)
    };

    // Right: compact keycap + label hints (`Select` closes; `B` is Backspace in keyboard only)
    let mut items: Vec<(&str, &str, bool)> = Vec::new();
    let composing = app.redesign.drawer == Drawer::Search && app.redesign.search.ime.composing();
    if composing {
        items.push(("X", T::Cancel.get(l), true));
        items.push(("L/R", T::KbCandidates.get(l), false));
        items.push(("Y", T::KbCommit.get(l), false));
        items.push(("B", T::SearchKeyBack.get(l), false));
    } else if is_picker {
        items.push(("B", T::Back.get(l), false));
        items.push(("X", T::HintSearch.get(l), false));
        if app.redesign.drawer == Drawer::Search && !app.redesign.search.focus_list {
            items.push(("B", T::SearchKeyBack.get(l), false));
        } else if count > 0 {
            items.push(("A", T::Ok.get(l), true));
        }
    } else {
        items.push(("Select", T::Close.get(l), true));
        if app.redesign.drawer == Drawer::Search && !app.redesign.search.focus_list {
            items.push(("B", T::SearchKeyBack.get(l), false));
        } else if count > 0 {
            if is_roms {
                items.push(("Start", T::RomsActionPlay.get(l), false));
                items.push(("A", T::HintDetails.get(l), false));
            } else {
                items.push(("Start", T::HintLaunch.get(l), false));
                items.push(("A", T::HintDetails.get(l), false));
            }
        }
    }

    let mut rx = p.w - PAD_X - 2.0;
    for &(key, lbl, pri) in items.iter().rev() {
        let key = chrome::glyph(app, key);
        let lw = p.measure(lbl, SMALL, Weight::Regular);
        rx -= lw;
        p.text_mid(lbl, rx, cy, SMALL, Weight::Regular, pal.on_surface_variant);
        rx -= 5.0;
        let kw = (p.measure(key, SMALL * 0.85, Weight::Bold) + 10.0).max(18.0);
        rx -= kw;
        let bg = if pri { pal.primary } else { alpha(pal.on_surface, 0.84) };
        let fg = if pri { pal.on_primary } else { pal.surface };
        p.rect(rx, cy - 8.5, kw, 17.0, 8.5, bg);
        p.text_center(key, rx + kw * 0.5, cy, SMALL * 0.85, Weight::Bold, fg);
        rx -= 10.0;
    }

    let cue_room = (rx - lx - 10.0).max(0.0);
    if cue_room >= 60.0 {
        let fitted = p.fit(cue, cue_room, SMALL, Weight::Regular);
        p.text_mid(&fitted, lx, cy, SMALL, Weight::Regular, pal.faint);
    }
}

/// Draws Home's zero-icon ultra-dense pure-text list (`HomeView::List`).
pub fn draw_home_list(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let rows = app.home_list_rows();
    let count = rows.len();
    let sel = if count > 0 { app.redesign.search.home_list_sel.min(count - 1) } else { 0 };

    let drawer_t = ui.panels.search_t();
    let drawer_w = search_drawer_width(p.w, SearchInputMode::Qwerty) * drawer_t;
    let avail_w = (p.w - drawer_w).max(160.0);
    let compact_width = avail_w < 430.0;
    let show_rail = !compact_width && count > 0;
    let list_x = PAD_X;
    let list_w = (avail_w - PAD_X * 2.0 - if show_rail { RAIL_W + 6.0 } else { 0.0 }).max(120.0);
    let sort_y = TOP_H + SUBBAR_TOP_PAD;
    let top = TOP_H + SUBBAR_H;
    let bottom = p.h - HINT_BAR_H - PAD_Y;
    let room = (bottom - top).max(1.0);
    let draw_subbar = |p: &mut Painter| {
        draw_store_subbar_bg(p, 0.0, TOP_H, p.w, SUBBAR_H);
        draw_home_sort_bar(p, app, SIDE, sort_y, (p.w - 2.0 * SIDE).max(120.0));
    };

    let scroll = compute_scroll(
        ui.scene.home_list_y,
        &mut ui.scene.home_list_target,
        sel,
        count,
        room,
        dt,
        0.0,
    );
    ui.scene.home_list_y = scroll;

    let list_has_focus = app.redesign.drawer == Drawer::None
        || (app.redesign.drawer == Drawer::Search && app.redesign.search.focus_list);

    if count == 0 {
        let cy = top + room * 0.48;
        let has_q = !app.redesign.search.home_query.trim().is_empty();
        let title = if has_q { T::StoreNoMatch.get(l) } else { T::SearchListEmpty.get(l) };
        let hint = if has_q { T::SearchEmptyHint.get(l) } else { T::NoInstalledAppsBody.get(l) };
        let tf = p.fit(title, list_w - 16.0, BODY, Weight::Bold);
        let hf = p.fit(hint, list_w - 16.0, CAPTION, Weight::Regular);
        p.text_center(&tf, list_x + list_w * 0.5, cy - 14.0, BODY, Weight::Bold, pal.on_surface);
        p.text_center(&hf, list_x + list_w * 0.5, cy + 16.0, CAPTION, Weight::Regular, pal.on_surface_variant);
    } else {
        let clip_y = top - 2.0;
        p.push_clip(rayui::geom::Rect::new(0.0, clip_y, avail_w, (p.h - clip_y - HINT_BAR_H).max(1.0)));
        let first_vis = ((scroll - ROW_H) / ROW_STRIDE).floor().max(0.0) as usize;
        let last_vis = (((scroll + room) / ROW_STRIDE).ceil() as usize + 1).min(count);

        for (i, row) in rows.iter().enumerate().take(last_vis).skip(first_vis) {
            let y = top + i as f32 * ROW_STRIDE - scroll;
            let cy = y + ROW_H * 0.5;
            let is_sel = i == sel;

            // Row fill (pure rect, zero texture, zero per-row outline bloat)
            let bg = if is_sel && list_has_focus {
                pal.surface_variant
            } else if is_sel {
                alpha(pal.primary, if pal.dark { 0.16 } else { 0.12 })
            } else if i % 2 == 1 {
                alpha(pal.on_surface, if pal.dark { 0.045 } else { 0.035 })
            } else {
                alpha(pal.on_surface, if pal.dark { 0.02 } else { 0.015 })
            };
            p.rect(list_x, y, list_w, ROW_H, 6.0, bg);

            // Extract metadata without loading any icon texture!
            let (name, plat_key, is_game, status_opt, meta_right, unplayable) = match row.item {
                HomeItem::Installed(pkg) => {
                    let act = app.package_activity_status(pkg.id());
                    let unplayable = if act.is_some() {
                        None
                    } else {
                        match app.app_playability(pkg.id()) {
                            gizlet_packages::local_assets::AppPlayability::Missing { .. } => {
                                Some(UnplayableOverlayKind::MissingAsset)
                            }
                            gizlet_packages::local_assets::AppPlayability::Offline { .. } => {
                                Some(UnplayableOverlayKind::OfflineCard)
                            }
                            gizlet_packages::local_assets::AppPlayability::Ready => app
                                .dropped_gzl_missing_runtime
                                .contains_key(pkg.id())
                                .then_some(UnplayableOverlayKind::MissingRuntime),
                        }
                    };
                    let status = if let Some(st) = act {
                        Some((st.label(l), rgb(if st.is_unpacking() { TEAL } else { BLUE })))
                    } else if let Some(kind) = unplayable {
                        match kind {
                            UnplayableOverlayKind::MissingAsset => {
                                Some((T::BadgeMissingAsset.get(l).to_string(), rgb(RED)))
                            }
                            UnplayableOverlayKind::OfflineCard => {
                                Some((T::BadgeNeedCard.get(l).to_string(), rgb(ORANGE)))
                            }
                            UnplayableOverlayKind::MissingRuntime => {
                                Some((T::DroppedGzlMissingRuntimeTitle.get(l).to_string(), rgb(ORANGE)))
                            }
                        }
                    } else if app.needs_update(pkg).is_some() {
                        Some((T::NeedsUpdate.get(l).to_string(), rgb(super::home::NEEDS_UPDATE_RED)))
                    } else if app.store.update_for(pkg.id()).is_some() {
                        Some((T::StoreSecUpdates.get(l).to_string(), rgb(ORANGE)))
                    } else {
                        None
                    };
                    let meta = if !pkg.volume_label.is_empty() && pkg.volume_key != "system" {
                        format!("{} · v{}", pkg.volume_label, pkg.manifest.version)
                    } else if !pkg.manifest.version.is_empty() {
                        format!("v{}", pkg.manifest.version)
                    } else {
                        String::new()
                    };
                    (pkg.manifest.name_for(lc), app.package_platform(pkg), app.is_game(pkg), status, meta, unplayable)
                }
                HomeItem::Downloading(job, status) => {
                    let summary = app.store.summary_for_job(job);
                    let name = summary.map_or(job.name.as_str(), |s| s.name_for(lc));
                    let pkey = summary.and_then(|s| s.platform.as_deref());
                    let is_game = summary.is_some_and(|s| s.category.as_deref() == Some("game"));
                    let meta = match status {
                        JobStatus::Downloading(b, t) if t > 0 => format!("{}%", JobStatus::percent(b, t)),
                        _ => status.label(l),
                    };
                    (name, pkey, is_game, Some((status.label(l), rgb(BLUE))), meta, None)
                }
                HomeItem::Unpacking(item, status) => {
                    let name = item.name_for(lc);
                    let pkey = item.platform.as_deref();
                    let is_game = item.category.as_deref() == Some("game");
                    let meta = match status {
                        JobStatus::Unpacking(b, t) if t > 0 => format!("{}%", JobStatus::percent(b, t)),
                        _ => status.label(l),
                    };
                    (name, pkey, is_game, Some((status.label(l), rgb(TEAL))), meta, None)
                }
            };

            let (plat_color, plat_label) = platform_visual(app, plat_key, false, is_game);
            let bar_color = if unplayable.is_some() {
                alpha(pal.on_surface_variant, 0.35)
            } else {
                plat_color
            };
            // 3 px pure-vector platform accent bar
            p.rect(list_x + 6.0, cy - 8.5, 3.0, 17.0, 1.5, bar_color);

            // Right side: meta text (hidden when narrow drawer covers right)
            let mut right_edge = list_x + list_w - 8.0;
            if !compact_width && !meta_right.is_empty() {
                // Leave room for the game name and badges even with a long volume or build ID.
                let meta_right = super::fit_line(p, &meta_right, list_w * 0.30, SMALL, Weight::Regular);
                let mw = p.measure(&meta_right, SMALL, Weight::Regular);
                right_edge -= mw;
                p.text_mid(
                    &meta_right,
                    right_edge,
                    cy,
                    SMALL,
                    Weight::Regular,
                    alpha(pal.on_surface_variant, if unplayable.is_some() { 0.55 } else { 1.0 }),
                );
                right_edge -= 8.0;
            }

            // Optional status badge on right (before meta)
            if !compact_width {
                if let Some((st_lbl, st_col)) = &status_opt {
                    let sw = p.measure(st_lbl, SMALL, Weight::Bold) + 10.0;
                    if right_edge - sw > list_x + 120.0 {
                        right_edge -= sw;
                        draw_mini_pill(p, st_lbl, right_edge, cy, alpha(*st_col, 0.18), tone(p, *st_col));
                        right_edge -= 6.0;
                    }
                }
            }

            // Platform pill
            let pw = p.measure(plat_label, SMALL, Weight::Bold) + 10.0;
            if right_edge - pw > list_x + 90.0 {
                right_edge -= pw;
                let (pill_bg, pill_fg) = if unplayable.is_some() {
                    (alpha(pal.on_surface_variant, 0.12), alpha(pal.on_surface_variant, 0.65))
                } else {
                    (alpha(plat_color, 0.20), tone(p, plat_color))
                };
                draw_mini_pill(p, plat_label, right_edge, cy, pill_bg, pill_fg);
                right_edge -= 6.0;
            }

            // Match kind indicator pill (e.g. PY / PY+ / T9) when filtering
            if let Some(mk) = row.match_kind.and_then(|k| match_badge_text(k, l)) {
                let mw = p.measure(mk, SMALL, Weight::Bold) + 10.0;
                if right_edge - mw > list_x + 80.0 {
                    right_edge -= mw;
                    let col = rgb(0x8a62e8);
                    draw_mini_pill(p, mk, right_edge, cy, alpha(col, 0.20), tone(p, col));
                    right_edge -= 6.0;
                }
            }

            // Title text (with persistent leading prohibition / SD card icon when unplayable)
            let mut tx = list_x + 15.0;
            if let Some(kind) = unplayable {
                let icx = tx + 7.5;
                match kind {
                    UnplayableOverlayKind::MissingAsset => {
                        draw_prohibit_icon(p, icx, cy, 15.0, tone(p, rgb(RED)));
                    }
                    UnplayableOverlayKind::OfflineCard => {
                        draw_sd_card_icon(p, icx, cy, 15.0, tone(p, rgb(ORANGE)), pal.surface);
                    }
                    UnplayableOverlayKind::MissingRuntime => {
                        draw_prohibit_icon(p, icx, cy, 15.0, tone(p, rgb(ORANGE)));
                    }
                }
                tx += 20.0;
            }
            let title_room = (right_edge - tx).max(40.0);
            let weight = if is_sel { Weight::Bold } else { Weight::Regular };
            let title_col = if unplayable.is_some() {
                alpha(pal.on_surface_variant, if is_sel { 0.88 } else { 0.62 })
            } else {
                pal.on_surface
            };
            let fitted = super::fit_line(p, name, title_room, CAPTION, weight);
            p.text_mid(&fitted, tx, cy, CAPTION, weight, title_col);

            // Single focus outline only on the focused row
            if is_sel {
                let ring_col = if list_has_focus { pal.primary } else { alpha(pal.primary, 0.45) };
                p.outline(list_x, y, list_w, ROW_H, 6.0, if list_has_focus { 2.0 } else { 1.0 }, ring_col);
            }
        }
        p.pop_clip();

        if show_rail {
            let present: Vec<char> = rows.iter().map(|r| r.letter).collect();
            let active = rows.get(sel).map(|r| r.letter);
            draw_az_rail(p, list_x + list_w + 6.0, top, room, &present, active);
        }
        draw_az_bubble(p, app, avail_w);
    }

    draw_subbar(p);
    draw_compact_hints(p, app, sel, count, DenseListMode::Home);
}

/// Draws My ROMs' zero-icon ultra-dense playable-games list (`Select` overlay):
/// lists ALL playable games across every mounted online storage card & platform
/// so users can live-search and launch immediately with `A` or `Start`.
pub fn draw_roms_list(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let rows = app.roms_list_rows();
    let count = rows.len();
    let sel = if count > 0 { app.redesign.search.roms_list_sel.min(count - 1) } else { 0 };

    let drawer_t = ui.panels.search_t();
    let drawer_w = search_drawer_width(p.w, SearchInputMode::Qwerty) * drawer_t;
    let avail_w = (p.w - drawer_w).max(160.0);
    let compact_width = avail_w < 430.0;
    let show_rail = !compact_width && count > 0;
    let list_x = PAD_X;
    let list_w = (avail_w - PAD_X * 2.0 - if show_rail { RAIL_W + 6.0 } else { 0.0 }).max(120.0);
    let sort_y = TOP_H + SUBBAR_TOP_PAD;
    let top = TOP_H + SUBBAR_H;
    let bottom = p.h - HINT_BAR_H - PAD_Y;
    let room = (bottom - top).max(1.0);
    let draw_subbar = |p: &mut Painter| {
        draw_store_subbar_bg(p, 0.0, TOP_H, p.w, SUBBAR_H);
        draw_roms_platform_bar(p, app, SIDE, sort_y, (p.w - 2.0 * SIDE).max(120.0));
    };

    let scroll = compute_scroll(
        ui.roms_ui.dense_list_y,
        &mut ui.roms_ui.dense_list_target,
        sel,
        count,
        room,
        dt,
        0.0,
    );
    ui.roms_ui.dense_list_y = scroll;

    let list_has_focus = app.redesign.drawer == Drawer::None
        || (app.redesign.drawer == Drawer::Search && app.redesign.search.focus_list);

    if count == 0 {
        let cy = top + room * 0.48;
        let has_q = !app.redesign.search.roms_query.trim().is_empty();
        let title = if has_q { T::StoreNoMatch.get(l) } else { T::RomsSearchEmpty.get(l) };
        let hint = if has_q { T::SearchEmptyHint.get(l) } else { T::RomsSearchEmptyHint.get(l) };
        let tf = p.fit(title, list_w - 16.0, BODY, Weight::Bold);
        let hf = p.fit(hint, list_w - 16.0, CAPTION, Weight::Regular);
        p.text_center(&tf, list_x + list_w * 0.5, cy - 14.0, BODY, Weight::Bold, pal.on_surface);
        p.text_center(&hf, list_x + list_w * 0.5, cy + 16.0, CAPTION, Weight::Regular, pal.on_surface_variant);
    } else {
        let clip_y = top - 2.0;
        p.push_clip(rayui::geom::Rect::new(0.0, clip_y, avail_w, (p.h - clip_y - HINT_BAR_H).max(1.0)));
        let first_vis = ((scroll - ROW_H) / ROW_STRIDE).floor().max(0.0) as usize;
        let last_vis = (((scroll + room) / ROW_STRIDE).ceil() as usize + 1).min(count);

        for (i, row) in rows.iter().enumerate().take(last_vis).skip(first_vis) {
            let y = top + i as f32 * ROW_STRIDE - scroll;
            let cy = y + ROW_H * 0.5;
            let is_sel = i == sel;
            let game = row.game;

            let bg = if is_sel && list_has_focus {
                pal.surface_variant
            } else if is_sel {
                alpha(pal.primary, if pal.dark { 0.16 } else { 0.12 })
            } else if i % 2 == 1 {
                alpha(pal.on_surface, if pal.dark { 0.045 } else { 0.035 })
            } else {
                alpha(pal.on_surface, if pal.dark { 0.02 } else { 0.015 })
            };
            p.rect(list_x, y, list_w, ROW_H, 6.0, bg);

            let (plat_color, plat_label) = platform_visual(app, game.platform.as_deref(), false, true);
            p.rect(list_x + 6.0, cy - 8.5, 3.0, 17.0, 1.5, plat_color);

            let mut right_edge = list_x + list_w - 8.0;
            if !compact_width && !game.primary_card_name.is_empty() {
                let card_fit = super::fit_line(p, &game.primary_card_name, list_w * 0.24, SMALL, Weight::Regular);
                let cw = p.measure(&card_fit, SMALL, Weight::Regular);
                right_edge -= cw;
                p.text_mid(&card_fit, right_edge, cy, SMALL, Weight::Regular, pal.on_surface_variant);
                right_edge -= 8.0;
            }

            // Status pill (`已就绪` / `可直启` / `需准备` / `准备中 xx%`)
            if !compact_width {
                let job_status = app.store.job_for_id(&game.id);
                let (st_lbl, st_col): (std::borrow::Cow<'_, str>, Color) = if let Some((_, st)) = job_status {
                    (std::borrow::Cow::Owned(st.label(l)), rgb(BLUE))
                } else {
                    match game.state {
                        RomGameState::Installing => (std::borrow::Cow::Borrowed(T::RomsStateInstalling.get(l)), rgb(BLUE)),
                        RomGameState::ReadyInstalled => (std::borrow::Cow::Borrowed(T::RomsStateReady.get(l)), rgb(GREEN)),
                        RomGameState::ReadyDirectLaunch => (std::borrow::Cow::Borrowed(T::RomsStateDirect.get(l)), rgb(TEAL)),
                        RomGameState::NeedPrepare => (std::borrow::Cow::Borrowed(T::RomsStatePrepare.get(l)), rgb(0x3b82f6)),
                        RomGameState::CardOffline => (std::borrow::Cow::Borrowed(T::RomsStateOffline.get(l)), rgb(ORANGE)),
                        RomGameState::MissingSlots => (std::borrow::Cow::Borrowed(T::RomsStateMissing.get(l)), rgb(RED)),
                    }
                };
                let sw = p.measure(&st_lbl, SMALL, Weight::Bold) + 10.0;
                if right_edge - sw > list_x + 120.0 {
                    right_edge -= sw;
                    draw_mini_pill(p, &st_lbl, right_edge, cy, alpha(st_col, 0.18), tone(p, st_col));
                    right_edge -= 6.0;
                }
            }

            // Platform pill
            let pw = p.measure(plat_label, SMALL, Weight::Bold) + 10.0;
            if right_edge - pw > list_x + 90.0 {
                right_edge -= pw;
                draw_mini_pill(p, plat_label, right_edge, cy, alpha(plat_color, 0.20), tone(p, plat_color));
                right_edge -= 6.0;
            }

            // Match kind pill (`拼音` / `多音`)
            if let Some(mk) = row.match_kind.and_then(|k| match_badge_text(k, l)) {
                let mw = p.measure(mk, SMALL, Weight::Bold) + 10.0;
                if right_edge - mw > list_x + 80.0 {
                    right_edge -= mw;
                    let col = rgb(0x8a62e8);
                    draw_mini_pill(p, mk, right_edge, cy, alpha(col, 0.20), tone(p, col));
                    right_edge -= 6.0;
                }
            }

            let tx = list_x + 15.0;
            let title_room = (right_edge - tx).max(40.0);
            let weight = if is_sel { Weight::Bold } else { Weight::Regular };
            let fitted = super::fit_line(p, game.name_for(lc), title_room, CAPTION, weight);
            p.text_mid(&fitted, tx, cy, CAPTION, weight, pal.on_surface);

            if is_sel {
                let ring_col = if list_has_focus { pal.primary } else { alpha(pal.primary, 0.45) };
                p.outline(list_x, y, list_w, ROW_H, 6.0, if list_has_focus { 2.0 } else { 1.0 }, ring_col);
            }
        }
        p.pop_clip();

        if show_rail {
            let present: Vec<char> = rows.iter().map(|r| r.letter).collect();
            let active = rows.get(sel).map(|r| r.letter);
            draw_az_rail(p, list_x + list_w + 6.0, top, room, &present, active);
        }
        draw_az_bubble(p, app, avail_w);
    }

    draw_subbar(p);
    draw_compact_hints(p, app, sel, count, DenseListMode::Roms);
}

/// Draws `Page::RomMatchPicker`'s zero-icon same-platform unclaimed Store shell selector
/// paired with the shared right-side live pinyin search drawer (`Drawer::Search`).
pub fn draw_rom_match_picker(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let l = app.lang();
    let rows = app.picker_list_rows();
    let count = rows.len();
    let sel = if count > 0 {
        app.redesign.search.picker_list_sel.min(count - 1)
    } else {
        0
    };

    let drawer_t = ui.panels.search_t();
    let drawer_w = search_drawer_width(p.w, SearchInputMode::Qwerty) * drawer_t;
    let avail_w = (p.w - drawer_w).max(160.0);
    let list_x = PAD_X;
    let list_w = (avail_w - PAD_X * 2.0).max(120.0);

    // Source ROM context bar right under Top Bar.
    let ctx_h = 28.0f32;
    let ctx_y = TOP_H + 6.0;
    let source_name = app
        .roms
        .picker
        .as_ref()
        .map(|pk| {
            let file = pk
                .display_path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&pk.display_path);
            let title = pk.current_title.trim();
            if title.is_empty() || title.eq_ignore_ascii_case(file) {
                file.to_owned()
            } else {
                format!("{title} · {file}")
            }
        })
        .unwrap_or_default();
    p.rect(list_x, ctx_y, list_w, ctx_h, 6.0, alpha(pal.on_surface, 0.06));
    let cnt_lbl = T::ShelfCount.fmt(l, &[&count.to_string()]);
    let cw = p.measure(&cnt_lbl, SMALL, Weight::Bold);
    p.text_right(&cnt_lbl, list_x + list_w - 8.0, ctx_y + ctx_h * 0.5, SMALL, Weight::Bold, pal.faint);
    let src_fit = super::fit_line(p, &source_name, (list_w - cw - 24.0).max(40.0), SMALL, Weight::Bold);
    p.text_mid(&src_fit, list_x + 8.0, ctx_y + ctx_h * 0.5, SMALL, Weight::Bold, pal.on_surface);

    let top = ctx_y + ctx_h + 6.0;
    let bottom = p.h - HINT_BAR_H - PAD_Y;
    let room = (bottom - top).max(1.0);
    let scroll = compute_scroll(
        ui.roms_ui.picker_list_y,
        &mut ui.roms_ui.picker_list_target,
        sel,
        count,
        room,
        dt,
        0.0,
    );
    ui.roms_ui.picker_list_y = scroll;

    let list_has_focus = app.redesign.drawer == Drawer::None
        || (app.redesign.drawer == Drawer::Search && app.redesign.search.focus_list);

    if count == 0 {
        let cy = top + room * 0.48;
        let has_q = !app.redesign.search.picker_query.trim().is_empty();
        let title = if has_q {
            T::StoreNoMatch.get(l)
        } else {
            T::RomsMatchPickerEmpty.get(l)
        };
        let tf = p.fit(title, list_w - 16.0, BODY, Weight::Bold);
        p.text_center(&tf, list_x + list_w * 0.5, cy, BODY, Weight::Bold, pal.on_surface);
    } else {
        let clip_y = top - 2.0;
        p.push_clip(rayui::geom::Rect::new(0.0, clip_y, avail_w, (p.h - clip_y - HINT_BAR_H).max(1.0)));
        let first_vis = ((scroll - ROW_H) / ROW_STRIDE).floor().max(0.0) as usize;
        let last_vis = (((scroll + room) / ROW_STRIDE).ceil() as usize + 1).min(count);

        for (i, row) in rows.iter().enumerate().take(last_vis).skip(first_vis) {
            let y = top + i as f32 * ROW_STRIDE - scroll;
            let cy = y + ROW_H * 0.5;
            let is_sel = i == sel;
            let cand = row.candidate;

            let bg = if is_sel && list_has_focus {
                pal.surface_variant
            } else if is_sel {
                alpha(pal.primary, if pal.dark { 0.16 } else { 0.12 })
            } else if i % 2 == 1 {
                alpha(pal.on_surface, if pal.dark { 0.045 } else { 0.035 })
            } else {
                alpha(pal.on_surface, if pal.dark { 0.02 } else { 0.015 })
            };
            p.rect(list_x, y, list_w, ROW_H, 6.0, bg);

            let (plat_color, _) = roms_platform_pill_visual(app, Some(&cand.platform));
            p.rect(list_x + 6.0, cy - 8.5, 3.0, 17.0, 1.5, plat_color);

            let mut right_edge = list_x + list_w - 8.0;
            if cand.recommended {
                let lbl = T::RomsMatchRecommended.get(l);
                let rw = p.measure(lbl, SMALL, Weight::Bold) + 10.0;
                if right_edge - rw > list_x + 80.0 {
                    right_edge -= rw;
                    draw_mini_pill(p, lbl, right_edge, cy, alpha(rgb(TEAL), 0.22), tone(p, rgb(TEAL)));
                    right_edge -= 5.0;
                }
            }
            if cand.installed {
                let lbl = T::ServicesInstalled.get(l);
                let rw = p.measure(lbl, SMALL, Weight::Bold) + 10.0;
                if right_edge - rw > list_x + 80.0 {
                    right_edge -= rw;
                    draw_mini_pill(p, lbl, right_edge, cy, alpha(rgb(BLUE), 0.22), tone(p, rgb(BLUE)));
                    right_edge -= 5.0;
                }
            }
            if let Some(mk) = row.match_kind.and_then(|k| match_badge_text(k, l)) {
                let mw = p.measure(mk, SMALL, Weight::Bold) + 10.0;
                if right_edge - mw > list_x + 80.0 {
                    right_edge -= mw;
                    let col = rgb(0x8a62e8);
                    draw_mini_pill(p, mk, right_edge, cy, alpha(col, 0.20), tone(p, col));
                    right_edge -= 5.0;
                }
            }

            let tx = list_x + 15.0;
            let title_room = (right_edge - tx).max(40.0);
            let weight = if is_sel { Weight::Bold } else { Weight::Regular };
            let fitted = super::fit_line(p, &cand.display_name, title_room, CAPTION, weight);
            p.text_mid(&fitted, tx, cy, CAPTION, weight, pal.on_surface);

            if is_sel {
                let ring_col = if list_has_focus { pal.primary } else { alpha(pal.primary, 0.45) };
                p.outline(list_x, y, list_w, ROW_H, 6.0, if list_has_focus { 2.0 } else { 1.0 }, ring_col);
            }
        }
        p.pop_clip();
    }

    draw_compact_hints(p, app, sel, count, DenseListMode::Picker);
}

fn roms_platform_pill_visual(app: &App, key: Option<&str>) -> (Color, &'static str) {
    let l = app.lang();
    match key {
        None => (rgb(TEAL), T::StoreKindAll.get(l)),
        Some(k) => match platform(k) {
            Some(pl) => (rgb(pl.hue), pl.display_name(l)),
            None => (
                rgb(0x4f7bd9),
                match k {
                    "portmaster" => "PortMaster",
                    "other" => if l == gizlet_base::settings::Language::En { "Other" } else { "其他" },
                    _ => "ROM",
                },
            ),
        },
    }
}

fn draw_roms_platform_bar(p: &mut Painter, app: &App, x: f32, y: f32, w: f32) {
    let pal = p.colors();
    let plats = app.roms_list_platforms();
    let gap = 6.0;
    let multi_plat = plats.len() > 1;
    let show_triggers = multi_plat && w >= 320.0;
    let l2_lbl = chrome::glyph(app, "L2");
    let r2_lbl = chrome::glyph(app, "R2");
    let trig_h = 20.0;
    let l2_w = if show_triggers { (p.measure(l2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let r2_w = if show_triggers { (p.measure(r2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let pills_x = if show_triggers { x + l2_w + gap } else { x };
    let pills_max_w = if show_triggers { (w - l2_w - r2_w - gap * 2.0).max(120.0) } else { w };

    let active_idx = plats
        .iter()
        .position(|opt| match (opt.as_deref(), app.redesign.search.roms_platform.as_deref()) {
            (None, None) => true,
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        })
        .unwrap_or(0);

    let pad_x = 12.0;
    let items: Vec<(Color, &str, f32)> = plats
        .iter()
        .map(|opt| {
            let (col, lbl) = roms_platform_pill_visual(app, opt.as_deref());
            let pw = (p.measure(lbl, SMALL, Weight::Bold) + pad_x * 2.0).max(38.0);
            (col, lbl, pw)
        })
        .collect();

    // Compute exact horizontal positions and auto-scroll so the active platform pill stays visible.
    let mut offsets: Vec<f32> = Vec::with_capacity(items.len());
    let mut cur_x = 0.0f32;
    for (idx, (_, _, pw)) in items.iter().enumerate() {
        if idx > 0 {
            cur_x += gap;
        }
        offsets.push(cur_x);
        cur_x += *pw;
    }
    let total_w = cur_x;
    let scroll_x = if total_w > pills_max_w {
        let ax = offsets[active_idx];
        let aw = items[active_idx].2;
        let ideal = ax + aw * 0.5 - pills_max_w * 0.5;
        ideal.clamp(0.0, total_w - pills_max_w)
    } else {
        0.0
    };

    let cy = y + SORT_BAR_H * 0.5;
    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(x, cy - trig_h * 0.5, l2_w, trig_h, 6.0, tbg);
        p.text_center(l2_lbl, x + l2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    p.push_clip(rayui::geom::Rect::new(pills_x, y - 1.0, pills_max_w, SORT_BAR_H + 2.0));
    for (idx, &(hue, lbl, pw)) in items.iter().enumerate() {
        let px = pills_x + offsets[idx] - scroll_x;
        if px + pw < pills_x || px > pills_x + pills_max_w {
            continue;
        }
        let active = idx == active_idx;
        let (bg, fg) = if active {
            let fill = if idx == 0 { pal.primary } else { hue };
            (fill, if idx == 0 { pal.on_primary } else { super::glyphs::ink_on(fill) })
        } else {
            (
                alpha(pal.on_surface, if pal.dark { 0.12 } else { 0.09 }),
                pal.on_surface_variant,
            )
        };
        p.rect(px, y, pw, SORT_BAR_H, SORT_BAR_H * 0.5, bg);
        let fitted = p.fit(lbl, (pw - 8.0).max(16.0), SMALL, Weight::Bold);
        p.text_center(&fitted, px + pw * 0.5, cy, SMALL, Weight::Bold, fg);
    }
    p.pop_clip();

    if show_triggers {
        let r2_x = pills_x + total_w.min(pills_max_w) + gap;
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(r2_x, cy - trig_h * 0.5, r2_w, trig_h, 6.0, tbg);
        p.text_center(r2_lbl, r2_x + r2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }
}

/// Full-width `L2`/`R2` subview pill bar for My Pocket (`Recent`, `Games`, `Apps`, `Services`, `Launchers`, `Updates`).
pub(super) fn draw_home_subview_bar(p: &mut Painter, app: &App, x: f32, y: f32, w: f32) {
    use crate::app::HomeNavItem;
    use crate::assets::PLATFORMS;

    let pal = p.colors();
    let l = app.lang();
    let nav_items = app.home_nav_items();
    if nav_items.is_empty() {
        return;
    }
    let gap = 6.0;
    let multi = nav_items.len() > 1;
    let show_triggers = multi && w >= 320.0;
    let l2_lbl = chrome::glyph(app, "L2");
    let r2_lbl = chrome::glyph(app, "R2");
    let trig_h = 20.0;
    let l2_w = if show_triggers { (p.measure(l2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let r2_w = if show_triggers { (p.measure(r2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let pills_x = if show_triggers { x + l2_w + gap } else { x };
    let pills_max_w = if show_triggers { (w - l2_w - r2_w - gap * 2.0).max(120.0) } else { w };

    let active_idx = nav_items
        .iter()
        .position(|item| item.matches_state(app.redesign.home_view, app.redesign.home_platform))
        .unwrap_or(0);
    let ups = app.store.app_updates_count();

    let pad_x = 11.0;
    let mut pills: Vec<(HomeNavItem, String, f32)> = nav_items
        .into_iter()
        .map(|item| {
            let label = match item {
                HomeNavItem::Shelf => T::HomeTabRecent.get(l).to_string(),
                HomeNavItem::Games => T::StoreKindGame.get(l).to_string(),
                HomeNavItem::Apps => T::StoreKindApp.get(l).to_string(),
                HomeNavItem::Services => T::StoreKindService.get(l).to_string(),
                HomeNavItem::Launchers => T::TagLauncher.get(l).to_string(),
                HomeNavItem::Screenshots => T::HomeTabScreenshots.get(l).to_string(),
                HomeNavItem::All => T::StoreKindAll.get(l).to_string(),
                HomeNavItem::Platform(pi) => PLATFORMS[pi].display_name(l).to_string(),
                HomeNavItem::Updates => {
                    if ups > 0 {
                        format!("{} {ups}", T::HomeTabUpdates.get(l))
                    } else {
                        T::HomeTabUpdates.get(l).to_string()
                    }
                }
            };
            let pw = (p.measure(&label, SMALL, Weight::Bold) + pad_x * 2.0).max(40.0);
            (item, label, pw)
        })
        .collect();

    let raw_total: f32 = pills.iter().map(|(_, _, pw)| *pw).sum::<f32>()
        + gap * (pills.len().saturating_sub(1) as f32);
    if raw_total > pills_max_w {
        let usable = (pills_max_w - gap * (pills.len().saturating_sub(1) as f32)).max(60.0);
        let raw_sum: f32 = pills.iter().map(|(_, _, pw)| *pw).sum::<f32>().max(1.0);
        for (_, _, pw) in &mut pills {
            *pw = (*pw / raw_sum) * usable;
        }
    }

    let focused = app.redesign.drawer == Drawer::None && app.redesign.sub_nav_focused && !app.redesign.top_nav_focused;
    let pop = pop_at(app.time, app.redesign.sub_nav_moved);
    let cy = y + SORT_BAR_H * 0.5;
    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(x, cy - trig_h * 0.5, l2_w, trig_h, 6.0, tbg);
        p.text_center(l2_lbl, x + l2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    let oc = rgb(ORANGE);
    let mut px = pills_x;
    let mut focus_rect = None;
    let mut texts: Vec<(&str, f32, f32, Color)> = Vec::with_capacity(pills.len());
    for (idx, (item, lbl, pw)) in pills.iter().enumerate() {
        let active = idx == active_idx;
        let is_upd_alert = *item == HomeNavItem::Updates && ups > 0;
        let (bg, fg) = if active {
            if is_upd_alert {
                (oc, super::glyphs::ink_on(oc))
            } else {
                (pal.primary, pal.on_primary)
            }
        } else if is_upd_alert {
            (alpha(oc, if pal.dark { 0.24 } else { 0.16 }), tone(p, oc))
        } else {
            (
                alpha(pal.on_surface, if pal.dark { 0.12 } else { 0.09 }),
                pal.on_surface_variant,
            )
        };
        p.rect(px, y, *pw, SORT_BAR_H, SORT_BAR_H * 0.5, bg);
        if active && focused {
            focus_rect = Some((px, y, *pw, SORT_BAR_H));
        }
        texts.push((lbl.as_str(), px, *pw, fg));
        px += *pw + gap;
    }

    if show_triggers {
        let r2_x = px;
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(r2_x, cy - trig_h * 0.5, r2_w, trig_h, 6.0, tbg);
        p.text_center(r2_lbl, r2_x + r2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    if let Some((fx, fy, fw, fh)) = focus_rect {
        let r = fh * 0.5;
        let out = 2.5 + pop * 1.2;
        p.outline(fx - out, fy - out, fw + out * 2.0, fh + out * 2.0, r + out, 2.2, pal.primary);
        p.outline(fx - 1.0, fy - 1.0, fw + 2.0, fh + 2.0, r + 1.0, 1.5, pal.surface);
    }

    for (lbl, tx, tw, fg) in texts {
        let fitted = p.fit(lbl, (tw - 8.0).max(16.0), SMALL, Weight::Bold);
        p.text_center(&fitted, tx + tw * 0.5, cy, SMALL, Weight::Bold, fg);
    }
}

fn draw_home_sort_bar(p: &mut Painter, app: &App, x: f32, y: f32, w: f32) {
    let pal = p.colors();
    let l = app.lang();
    let labels: [&str; 3] = [T::SortInstalled.get(l), T::SortRecent.get(l), T::SortName.get(l)];
    let gap = 6.0;
    let show_triggers = w >= 320.0;
    let l2_lbl = chrome::glyph(app, "L2");
    let r2_lbl = chrome::glyph(app, "R2");
    let trig_h = 20.0;
    let l2_w = if show_triggers { (p.measure(l2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let r2_w = if show_triggers { (p.measure(r2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let pills_x = if show_triggers { x + l2_w + gap } else { x };
    let pills_max_w = if show_triggers { (w - l2_w - r2_w - gap * 2.0).max(120.0) } else { w };

    let pad_x = 16.0;
    let mut widths: [f32; 3] = labels.map(|lbl| p.measure(lbl, SMALL, Weight::Bold) + pad_x * 2.0);
    let total_w: f32 = widths.iter().sum::<f32>() + gap * 2.0;
    if total_w > pills_max_w {
        let usable = (pills_max_w - gap * 2.0).max(60.0);
        let raw_sum: f32 = widths.iter().sum::<f32>().max(1.0);
        for pw in &mut widths {
            *pw = (*pw / raw_sum) * usable;
        }
    }

    let cy = y + SORT_BAR_H * 0.5;
    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(x, cy - trig_h * 0.5, l2_w, trig_h, 6.0, tbg);
        p.text_center(l2_lbl, x + l2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    let active_sort = app.redesign.home_filter.sort.min(2) as usize;
    let mut px = pills_x;
    for (idx, (&lbl, &pw)) in labels.iter().zip(widths.iter()).enumerate() {
        let active = active_sort == idx && !app.redesign.search.home_az_sort;
        let bg = if active {
            pal.primary
        } else {
            alpha(pal.on_surface, if pal.dark { 0.12 } else { 0.09 })
        };
        let fg = if active { pal.on_primary } else { pal.on_surface_variant };
        p.rect(px, y, pw, SORT_BAR_H, SORT_BAR_H * 0.5, bg);
        let fitted = p.fit(lbl, (pw - 8.0).max(16.0), SMALL, Weight::Bold);
        p.text_center(&fitted, px + pw * 0.5, cy, SMALL, Weight::Bold, fg);
        px += pw + gap;
    }

    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(px, cy - trig_h * 0.5, r2_w, trig_h, 6.0, tbg);
        p.text_center(r2_lbl, px + r2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }
}

fn format_compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{}K", n / 1_000)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn short_iso_date(raw: Option<&str>) -> Option<&str> {
    let s = raw?.trim();
    if s.len() >= 10 && s.is_char_boundary(10) {
        Some(&s[..10])
    } else if !s.is_empty() {
        Some(s)
    } else {
        None
    }
}

/// Translucent glass strip backing the Store `L2`/`R2` secondary bar (`All` 5-chart bar
/// or `Gizlets` kind bar) so scrolling tiles and list rows glide softly behind it at zero FBO cost.
pub(super) fn draw_store_subbar_bg(p: &mut Painter, x: f32, y: f32, w: f32, h: f32) {
    let pal = p.colors();
    p.rect(x, y, w, h, 0.0, alpha(pal.background_bottom, if pal.dark { 0.78 } else { 0.76 }));
    p.rect(x, y + h - 1.0, w, 1.0, 0.0, hairline(p));
    p.gradient_v(
        x,
        y + h,
        w,
        6.0,
        alpha(pal.background_bottom, if pal.dark { 0.22 } else { 0.16 }),
        alpha(pal.background_bottom, 0.0),
    );
}

pub(super) fn draw_store_sort_bar(p: &mut Painter, app: &App, x: f32, y: f32, w: f32, compact: bool) {
    let pal = p.colors();
    let sorts = StoreSection::LIST_SORTS;
    let labels: [&str; 5] = sorts.map(|s| app.t(s.list_sort_label()));
    let gap = 6.0;
    let show_triggers = !compact && w >= 420.0;
    let l2_lbl = chrome::glyph(app, "L2");
    let r2_lbl = chrome::glyph(app, "R2");
    let trig_h = 20.0;
    let l2_w = if show_triggers { (p.measure(l2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let r2_w = if show_triggers { (p.measure(r2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let pills_x = if show_triggers { x + l2_w + gap } else { x };
    let pills_max_w = if show_triggers { (w - l2_w - r2_w - gap * 2.0).max(120.0) } else { w };

    let pad_x = if compact { 8.0 } else { 13.0 };
    let font_sz = if compact { SMALL * 0.90 } else { SMALL };
    let mut widths: [f32; 5] = labels.map(|lbl| p.measure(lbl, font_sz, Weight::Bold) + pad_x * 2.0);
    let total_w: f32 = widths.iter().sum::<f32>() + gap * (sorts.len().saturating_sub(1) as f32);
    if total_w > pills_max_w {
        let usable = (pills_max_w - gap * (sorts.len().saturating_sub(1) as f32)).max(60.0);
        let raw_sum: f32 = widths.iter().sum::<f32>().max(1.0);
        for pw in &mut widths {
            *pw = (*pw / raw_sum) * usable;
        }
    }

    let focused = app.redesign.drawer == Drawer::None && app.redesign.sub_nav_focused && !app.redesign.top_nav_focused;
    let pop = pop_at(app.time, app.redesign.sub_nav_moved);
    let cy = y + SORT_BAR_H * 0.5;
    let mut px = pills_x;
    let mut focus_rect = None;
    let mut texts: [(&str, f32, f32, bool); 5] = [("", 0.0, 0.0, false); 5];

    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(x, cy - trig_h * 0.5, l2_w, trig_h, 6.0, tbg);
        p.text_center(l2_lbl, x + l2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    for (idx, (&sec, (&lbl, &pw))) in sorts.iter().zip(labels.iter().zip(widths.iter())).enumerate() {
        let active = app.store.section == sec;
        let bg = if active {
            pal.primary
        } else {
            alpha(pal.on_surface, if pal.dark { 0.12 } else { 0.09 })
        };
        p.rect(px, y, pw, SORT_BAR_H, SORT_BAR_H * 0.5, bg);
        if active && focused {
            focus_rect = Some((px, y, pw, SORT_BAR_H));
        }
        texts[idx] = (lbl, px, pw, active);
        px += pw + gap;
    }

    let rx = px;
    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(rx, cy - trig_h * 0.5, r2_w, trig_h, 6.0, tbg);
        p.text_center(r2_lbl, rx + r2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    if let Some((fx, fy, fw, fh)) = focus_rect {
        let r = fh * 0.5;
        let out = 2.5 + pop * 1.2;
        p.outline(fx - out, fy - out, fw + out * 2.0, fh + out * 2.0, r + out, 2.2, pal.primary);
        p.outline(fx - 1.0, fy - 1.0, fw + 2.0, fh + 2.0, r + 1.0, 1.5, pal.surface);
    }

    for (lbl, tx, tw, active) in texts {
        let fg = if active { pal.on_primary } else { pal.on_surface_variant };
        let fitted = p.fit(lbl, (tw - 8.0).max(16.0), font_sz, Weight::Bold);
        p.text_center(&fitted, tx + tw * 0.5, cy, font_sz, Weight::Bold, fg);
    }

    let used_right = if show_triggers { rx + r2_w } else { px - gap };
    draw_store_refresh_pill(p, app, used_right, x + w, y);
}

fn draw_store_refresh_pill(p: &mut Painter, app: &App, min_x: f32, right_x: f32, y: f32) {
    if app.redesign.quick_list || !app.store.is_manual_refreshing() {
        return;
    }
    let pal = p.colors();
    let lbl = app.t(T::StoreRefreshing);
    let h = SORT_BAR_H - 4.0;
    let cy = y + SORT_BAR_H * 0.5;
    let py = cy - h * 0.5;
    let spin_r = 6.0;
    let tw = p.measure(lbl, SMALL, Weight::Bold);
    let full_w = 10.0 + spin_r * 2.0 + 7.0 + tw + 10.0;
    let bg = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
    let border = alpha(pal.primary, 0.45);
    if right_x - full_w >= min_x + 8.0 {
        let px = right_x - full_w;
        p.rect(px, py, full_w, h, h * 0.5, bg);
        p.outline(px, py, full_w, h, h * 0.5, 1.0, border);
        icons::spinner(p, px + 10.0 + spin_r, cy, spin_r, 2.0, pal.primary);
        p.text_mid(lbl, px + 10.0 + spin_r * 2.0 + 7.0, cy, SMALL, Weight::Bold, tone(p, pal.primary));
    } else {
        let compact_w = h + 2.0;
        if right_x - compact_w >= min_x + 6.0 {
            let px = right_x - compact_w;
            p.rect(px, py, compact_w, h, h * 0.5, bg);
            p.outline(px, py, compact_w, h, h * 0.5, 1.0, border);
            icons::spinner(p, px + compact_w * 0.5, cy, spin_r, 2.0, pal.primary);
        }
    }
}

pub(super) fn draw_store_kind_bar(p: &mut Painter, app: &App, x: f32, y: f32, w: f32, compact: bool) {
    let pal = p.colors();
    let sections = StoreSection::PRIMARY;
    let upd_count = app.store.app_updates_count();
    let labels: [String; 6] = sections.map(|s| {
        if s == StoreSection::Updates && upd_count > 0 {
            format!("{} {upd_count}", app.t(s.primary_label()))
        } else {
            app.t(s.primary_label()).to_owned()
        }
    });
    let gap = 6.0;
    let show_triggers = !compact && w >= 360.0;
    let l2_lbl = chrome::glyph(app, "L2");
    let r2_lbl = chrome::glyph(app, "R2");
    let trig_h = 20.0;
    let l2_w = if show_triggers { (p.measure(l2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let r2_w = if show_triggers { (p.measure(r2_lbl, SMALL * 0.85, Weight::Bold) + 12.0).max(24.0) } else { 0.0 };
    let pills_x = if show_triggers { x + l2_w + gap } else { x };
    let pills_max_w = if show_triggers { (w - l2_w - r2_w - gap * 2.0).max(120.0) } else { w };

    let pad_x = if compact { 7.0 } else { 11.0 };
    let font_sz = if compact { SMALL * 0.86 } else { SMALL };
    let mut widths: [f32; 6] = std::array::from_fn(|i| p.measure(&labels[i], font_sz, Weight::Bold) + pad_x * 2.0);
    let total_w: f32 = widths.iter().sum::<f32>() + gap * (sections.len().saturating_sub(1) as f32);
    if total_w > pills_max_w {
        let usable = (pills_max_w - gap * (sections.len().saturating_sub(1) as f32)).max(60.0);
        let raw_sum: f32 = widths.iter().sum::<f32>().max(1.0);
        for pw in &mut widths {
            *pw = (*pw / raw_sum) * usable;
        }
    }

    let focused = app.redesign.drawer == Drawer::None && app.redesign.sub_nav_focused && !app.redesign.top_nav_focused;
    let pop = pop_at(app.time, app.redesign.sub_nav_moved);
    let cy = y + SORT_BAR_H * 0.5;
    let mut px = pills_x;
    let mut focus_rect = None;
    let mut texts: [(&str, f32, f32, bool, bool); 6] = [("", 0.0, 0.0, false, false); 6];
    let oc = rgb(ORANGE);

    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(x, cy - trig_h * 0.5, l2_w, trig_h, 6.0, tbg);
        p.text_center(l2_lbl, x + l2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    for (idx, (&sec, (lbl, &pw))) in sections.iter().zip(labels.iter().zip(widths.iter())).enumerate() {
        let active = app.store.section == sec;
        let is_upd_alert = sec == StoreSection::Updates && upd_count > 0;
        let bg = if active {
            if is_upd_alert { oc } else { pal.primary }
        } else if is_upd_alert {
            alpha(oc, if pal.dark { 0.24 } else { 0.16 })
        } else {
            alpha(pal.on_surface, if pal.dark { 0.12 } else { 0.09 })
        };
        p.rect(px, y, pw, SORT_BAR_H, SORT_BAR_H * 0.5, bg);
        if active && focused {
            focus_rect = Some((px, y, pw, SORT_BAR_H));
        }
        texts[idx] = (lbl.as_str(), px, pw, active, is_upd_alert);
        px += pw + gap;
    }

    let rx = px;
    if show_triggers {
        let tbg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let tfg = if pal.dark { pal.on_surface } else { pal.surface };
        p.rect(rx, cy - trig_h * 0.5, r2_w, trig_h, 6.0, tbg);
        p.text_center(r2_lbl, rx + r2_w * 0.5, cy, SMALL * 0.85, Weight::Bold, tfg);
    }

    if let Some((fx, fy, fw, fh)) = focus_rect {
        let r = fh * 0.5;
        let out = 2.5 + pop * 1.2;
        p.outline(fx - out, fy - out, fw + out * 2.0, fh + out * 2.0, r + out, 2.2, pal.primary);
        p.outline(fx - 1.0, fy - 1.0, fw + 2.0, fh + 2.0, r + 1.0, 1.5, pal.surface);
    }

    for (lbl, tx, tw, active, is_upd_alert) in texts {
        let fg = if active {
            if is_upd_alert { WHITE } else { pal.on_primary }
        } else if is_upd_alert {
            tone(p, oc)
        } else {
            pal.on_surface_variant
        };
        let fitted = p.fit(lbl, (tw - 8.0).max(16.0), font_sz, Weight::Bold);
        p.text_center(&fitted, tx + tw * 0.5, cy, font_sz, Weight::Bold, fg);
    }

    let used_right = if show_triggers { rx + r2_w } else { px - gap };
    draw_store_refresh_pill(p, app, used_right, x + w, y);
}

/// Draws Store's zero-icon ultra-dense pure-text list (`ViewMode::List` or active search),
/// including the top 5-option sort bar on `All` or 4-kind filter bar on `Gizlets`.
pub fn draw_store_all_list(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let rows = app.store_all_rows();
    let count = rows.len();
    let sel = if count > 0 { app.store.store_sel.min(count - 1) } else { 0 };

    let drawer_t = ui.panels.search_t();
    let drawer_w = search_drawer_width(p.w, SearchInputMode::Qwerty) * drawer_t;
    let avail_w = (p.w - drawer_w).max(160.0);
    let compact_width = avail_w < 430.0;
    let show_rail = !compact_width && count > 0;
    let list_x = PAD_X;
    let list_w = (avail_w - PAD_X * 2.0 - if show_rail { RAIL_W + 6.0 } else { 0.0 }).max(120.0);
    let has_sort_bar = app.store.section.is_list();
    let has_kind_bar = app.store.section.is_primary();
    let has_top_bar = has_sort_bar || has_kind_bar;
    let sort_y = TOP_H + SUBBAR_TOP_PAD;
    let top = if has_top_bar { TOP_H + SUBBAR_H } else { TOP_H + PAD_Y };
    let bottom = p.h - HINT_BAR_H - PAD_Y;
    let room = (bottom - top).max(1.0);
    let draw_subbar = |p: &mut Painter| {
        if has_top_bar {
            draw_store_subbar_bg(p, 0.0, TOP_H, p.w, SUBBAR_H);
            let full_w = (p.w - 2.0 * SIDE).max(120.0);
            if has_sort_bar {
                draw_store_sort_bar(p, app, SIDE, sort_y, full_w, false);
            } else if has_kind_bar {
                draw_store_kind_bar(p, app, SIDE, sort_y, full_w, false);
            }
        }
    };

    let has_direct = matches!(rows.first(), Some(StoreListRow::Direct(_)));
    let first_extra = if has_direct { DIRECT_H - ROW_H + 2.0 } else { 0.0 };

    let scroll = compute_scroll(
        ui.scene.store_list_y,
        &mut ui.scene.store_list_target,
        sel,
        count,
        room,
        dt,
        first_extra,
    );
    ui.scene.store_list_y = scroll;

    let list_has_focus = (app.redesign.drawer == Drawer::None && !app.redesign.top_nav_focused && !app.redesign.sub_nav_focused)
        || (app.redesign.drawer == Drawer::Search && app.redesign.search.focus_list);

    let show_rank = app.redesign.search.store_query.trim().is_empty()
        && !app.redesign.search.store_az_sort
        && matches!(app.store.section, StoreSection::Downloads | StoreSection::Fame);

    if count == 0 {
        let cy = top + room * 0.48;
        let has_q = !app.redesign.search.store_query.trim().is_empty();
        if !has_q {
            match app.store.browse_status() {
                CatalogStatus::Loading => {
                    icons::spinner(p, list_x + list_w * 0.5, cy - 16.0, 14.0, 3.0, pal.primary);
                    let lbl = p.fit(app.t(T::StoreLoadingList), list_w - 20.0, CAPTION, Weight::Regular);
                    p.text_center(&lbl, list_x + list_w * 0.5, cy + 18.0, CAPTION, Weight::Regular, pal.on_surface_variant);
                    draw_subbar(p);
                    draw_compact_hints(p, app, 0, 0, DenseListMode::Store);
                    return;
                }
                CatalogStatus::Failed(err) => {
                    let msg = app.store_error_text(err);
                    let action = if app.store_error_is_no_network(err) { T::StoreWifi } else { T::StoreRetry };
                    let mf = p.fit(&msg, list_w - 20.0, BODY, Weight::Bold);
                    let hf = p.fit(app.t(action), list_w - 20.0, CAPTION, Weight::Regular);
                    p.text_center(&mf, list_x + list_w * 0.5, cy - 14.0, BODY, Weight::Bold, pal.on_surface);
                    p.text_center(&hf, list_x + list_w * 0.5, cy + 16.0, CAPTION, Weight::Regular, pal.on_surface_variant);
                    draw_subbar(p);
                    draw_compact_hints(p, app, 0, 0, DenseListMode::Store);
                    return;
                }
                CatalogStatus::Ready { .. } => {}
            }
        }
        let title = p.fit(T::StoreNoMatch.get(l), list_w - 16.0, BODY, Weight::Bold);
        let hint = p.fit(T::SearchEmptyHint.get(l), list_w - 16.0, CAPTION, Weight::Regular);
        p.text_center(&title, list_x + list_w * 0.5, cy - 14.0, BODY, Weight::Bold, pal.on_surface);
        p.text_center(&hint, list_x + list_w * 0.5, cy + 16.0, CAPTION, Weight::Regular, pal.on_surface_variant);
        draw_subbar(p);
    } else {
        let clip_y = top - 2.0;
        p.push_clip(rayui::geom::Rect::new(0.0, clip_y, avail_w, (p.h - clip_y - HINT_BAR_H).max(1.0)));
        let first_vis = ((scroll - DIRECT_H) / ROW_STRIDE).floor().max(0.0) as usize;
        let last_vis = (((scroll + room) / ROW_STRIDE).ceil() as usize + 2).min(count);

        for (i, row) in rows.iter().enumerate().take(last_vis).skip(first_vis) {
            let y = top
                + if i == 0 {
                    0.0
                } else {
                    first_extra + i as f32 * ROW_STRIDE
                }
                - scroll;
            let is_sel = i == sel;

            match row {
                StoreListRow::Direct(target) => {
                    let cy = y + DIRECT_H * 0.5;
                    let accent = if target.kind == DirectResolveKind::Github {
                        rgb(0x8a62e8)
                    } else {
                        pal.primary
                    };
                    p.rect(list_x, y, list_w, DIRECT_H, 7.0, alpha(accent, if is_sel { 0.24 } else { 0.15 }));
                    let badge = match target.kind {
                        DirectResolveKind::Github => T::SearchDirectGithub.get(l),
                        DirectResolveKind::Gizlet => T::SearchDirectGizlet.get(l),
                        DirectResolveKind::ExactId => T::SearchDirectExact.get(l),
                    };
                    let mut tx = list_x + 8.0;
                    tx += draw_mini_pill(p, badge, tx, cy, accent, super::glyphs::ink_on(accent)) + 8.0;

                    let mut right_edge = list_x + list_w - 8.0;
                    if !compact_width {
                        let cta = if target.ready {
                            T::SearchDirectReady.get(l)
                        } else {
                            T::SearchDirectMore.get(l)
                        };
                        let cw = p.measure(cta, SMALL, Weight::Bold);
                        right_edge -= cw;
                        p.text_mid(cta, right_edge, cy, SMALL, Weight::Bold, tone(p, accent));
                        right_edge -= 8.0;
                    }
                    let room_t = (right_edge - tx).max(40.0);
                    let display_txt = if compact_width {
                        target
                            .display_url
                            .strip_prefix("github.com/")
                            .or_else(|| target.display_url.strip_prefix("gizlet.io/"))
                            .unwrap_or(&target.display_url)
                    } else {
                        target.display_url.as_str()
                    };
                    let fitted = p.fit(display_txt, room_t, CAPTION, Weight::Bold);
                    p.text_mid(&fitted, tx, cy, CAPTION, Weight::Bold, pal.on_surface);

                    let ring_col = if is_sel && list_has_focus {
                        pal.primary
                    } else {
                        alpha(accent, 0.55)
                    };
                    p.outline(list_x, y, list_w, DIRECT_H, 7.0, if is_sel && list_has_focus { 2.0 } else { 1.0 }, ring_col);
                }
                StoreListRow::Item { summary, match_kind, .. } => {
                    let cy = y + ROW_H * 0.5;
                    let bg = if is_sel && list_has_focus {
                        pal.surface_variant
                    } else if is_sel {
                        alpha(pal.primary, if pal.dark { 0.16 } else { 0.12 })
                    } else if i % 2 == 1 {
                        alpha(pal.on_surface, if pal.dark { 0.045 } else { 0.035 })
                    } else {
                        alpha(pal.on_surface, if pal.dark { 0.02 } else { 0.015 })
                    };
                    p.rect(list_x, y, list_w, ROW_H, 6.0, bg);

                    let (plat_color, plat_label) = platform_visual(
                        app,
                        summary.platform.as_deref(),
                        summary.kind == "service",
                        summary.category.as_deref() == Some("game"),
                    );
                    p.rect(list_x + 6.0, cy - 8.5, 3.0, 17.0, 1.5, plat_color);

                    let mut right_edge = list_x + list_w - 8.0;
                    if !compact_width {
                        let (meta_txt, meta_col, meta_w) = match app.store.section {
                            StoreSection::Downloads => (
                                format_compact_count(summary.downloads),
                                tone(p, rgb(BLUE)),
                                Weight::Bold,
                            ),
                            StoreSection::Fame => (
                                format_compact_count(summary.fame),
                                tone(p, rgb(ORANGE)),
                                Weight::Bold,
                            ),
                            StoreSection::Updated => (
                                short_iso_date(summary.updated_at.as_deref()).unwrap_or("").to_string(),
                                pal.on_surface_variant,
                                Weight::Regular,
                            ),
                            StoreSection::Newest => (
                                short_iso_date(summary.created_at.as_deref()).unwrap_or("").to_string(),
                                pal.on_surface_variant,
                                Weight::Regular,
                            ),
                            _ => {
                                let repo_short = summary
                                    .repo
                                    .strip_prefix("github.com/")
                                    .unwrap_or(&summary.repo);
                                let repo_room = if p.w >= 760.0 { 160.0 } else { 116.0 };
                                (p.fit(repo_short, repo_room, SMALL, Weight::Regular), pal.faint, Weight::Regular)
                            }
                        };
                        if !meta_txt.is_empty() {
                            let rw = p.measure(&meta_txt, SMALL, meta_w);
                            right_edge -= rw;
                            p.text_mid(&meta_txt, right_edge, cy, SMALL, meta_w, meta_col);
                            right_edge -= 8.0;
                        }
                    }

                    // Installed / Update / Downloading badge
                    let status = if let Some((_, st)) = app.store.download_job_for(&summary.repo, &summary.id) {
                        Some((st.label(l), rgb(BLUE)))
                    } else if app.store.update_for(&summary.id).is_some() {
                        Some((T::StoreSecUpdates.get(l).to_string(), rgb(ORANGE)))
                    } else if app.installed_package(&summary.id).is_some() {
                        Some((T::ServicesInstalled.get(l).to_string(), rgb(GREEN)))
                    } else {
                        None
                    };
                    if !compact_width {
                        if let Some((st_lbl, st_col)) = &status {
                            let sw = p.measure(st_lbl, SMALL, Weight::Bold) + 10.0;
                            if right_edge - sw > list_x + 120.0 {
                                right_edge -= sw;
                                draw_mini_pill(p, st_lbl, right_edge, cy, alpha(*st_col, 0.18), tone(p, *st_col));
                                right_edge -= 6.0;
                            }
                        }
                    }

                    let pw = p.measure(plat_label, SMALL, Weight::Bold) + 10.0;
                    if right_edge - pw > list_x + 90.0 {
                        right_edge -= pw;
                        draw_mini_pill(p, plat_label, right_edge, cy, alpha(plat_color, 0.20), tone(p, plat_color));
                        right_edge -= 6.0;
                    }

                    if let Some(mk) = match_kind.and_then(|k| match_badge_text(k, l)) {
                        let mw = p.measure(mk, SMALL, Weight::Bold) + 10.0;
                        if right_edge - mw > list_x + 80.0 {
                            right_edge -= mw;
                            let col = rgb(0x8a62e8);
                            draw_mini_pill(p, mk, right_edge, cy, alpha(col, 0.20), tone(p, col));
                            right_edge -= 6.0;
                        }
                    }

                    let mut tx = list_x + 15.0;
                    if show_rank {
                        let rank_str = format!("{}", i + 1);
                        let rank_col = match i {
                            0 => tone(p, rgb(0xd97706)),
                            1 => tone(p, rgb(0x64748b)),
                            2 => tone(p, rgb(0xb45309)),
                            _ => pal.faint,
                        };
                        p.text_center(&rank_str, tx + 11.0, cy, SMALL, Weight::Bold, rank_col);
                        tx += 26.0;
                    }
                    let title_room = (right_edge - tx).max(40.0);
                    let weight = if is_sel { Weight::Bold } else { Weight::Regular };
                    let fitted = super::fit_line(p, summary.name_for(lc), title_room, CAPTION, weight);
                    p.text_mid(&fitted, tx, cy, CAPTION, weight, pal.on_surface);

                    if is_sel {
                        let ring_col = if list_has_focus { pal.primary } else { alpha(pal.primary, 0.45) };
                        p.outline(list_x, y, list_w, ROW_H, 6.0, if list_has_focus { 2.0 } else { 1.0 }, ring_col);
                    }
                }
            }
        }
        p.pop_clip();
        draw_subbar(p);

        if show_rail {
            let present: Vec<char> = rows
                .iter()
                .filter_map(|r| match r {
                    StoreListRow::Item { letter, .. } => Some(*letter),
                    StoreListRow::Direct(_) => None,
                })
                .collect();
            let active = match rows.get(sel) {
                Some(StoreListRow::Item { letter, .. }) => Some(*letter),
                _ => None,
            };
            draw_az_rail(p, list_x + list_w + 6.0, top, room, &present, active);
        }
        draw_az_bubble(p, app, avail_w);
    }

    draw_compact_hints(p, app, sel, count, DenseListMode::Store);
}

/// Draws the fixed right-side QWERTY live search sidebar (`Drawer::Search`)
/// below the full-width `L2/R2` sort bar without blurring the left results list.
pub fn draw_search_drawer(p: &mut Painter, app: &App, t: f32) {
    let t = ease_out(t);
    if t <= 0.005 {
        return;
    }
    let pal = p.colors();
    let l = app.lang();
    let is_store = app.page() == crate::app::Page::Store;
    let kb_focused = app.redesign.drawer == Drawer::Search && !app.redesign.search.focus_list;
    let w = search_drawer_width(p.w, SearchInputMode::Qwerty);
    let x0 = p.w - w * t;
    let y0 = TOP_H + SUBBAR_H;
    let h = (p.h - y0 - HINT_BAR_H).max(1.0);
    let pop = pop_at(app.time, app.redesign.drawer_moved);

    // Subtle edge shadow + crisp opaque-tinted sheet (zero FBO blur cost).
    for i in 0..6 {
        let sx = x0 - (i + 1) as f32 * 2.0;
        p.rect(sx, y0, 2.0, h, 0.0, alpha(BLACK, 0.16 * (1.0 - i as f32 / 6.0)));
    }
    let sheet_bg = if pal.dark {
        alpha(pal.surface, 0.96)
    } else {
        alpha(pal.surface, 0.97)
    };
    p.rect(x0, y0, w, h, 0.0, sheet_bg);
    p.rect(x0, y0, 1.0, h, 0.0, hairline(p));

    let pad = 10.0;
    let ix = x0 + pad;
    let iw = w - pad * 2.0;
    let mut y = y0 + 8.0;
    let zone = app.redesign.search.zone;

    let ime = &app.redesign.search.ime;
    let ime_active = app.search_ime_active();
    let composing = ime_active && ime.composing();
    let ime_mode_badge = (ime_active && ime.mode() != crate::ime::Mode::Latin).then(|| ime.label());

    // Live input field directly at the top (no "Search · N" header, no T9 tabs)
    let box_h = 34.0;
    let box_cy = y + box_h * 0.5;
    let box_bg = if pal.dark { pal.background_bottom } else { WHITE };
    p.rect(ix, y, iw, box_h, 8.0, box_bg);
    p.outline(
        ix,
        y,
        iw,
        box_h,
        8.0,
        if kb_focused { 1.8 } else { 1.0 },
        if kb_focused { pal.primary } else { alpha(pal.outline, 0.8) },
    );

    let mut cur_x = ix + 8.0;
    if is_store && app.redesign.search.prefix_mode != SearchPrefixMode::Auto {
        let (plbl, pcol) = match app.redesign.search.prefix_mode {
            SearchPrefixMode::Github => ("github.com/", rgb(0x8a62e8)),
            SearchPrefixMode::Gizlet => ("gizlet.io/", pal.primary),
            SearchPrefixMode::Auto => ("", pal.primary),
        };
        cur_x += draw_mini_pill(p, plbl, cur_x, box_cy, alpha(pcol, 0.22), tone(p, pcol)) + 6.0;
    }

    let badge_reserve = if let Some(lbl) = ime_mode_badge {
        let bw = p.measure(lbl, SMALL, Weight::Bold) + 10.0;
        draw_mini_pill(p, lbl, ix + iw - 6.0 - bw, box_cy, pal.primary, pal.on_primary);
        bw + 12.0
    } else {
        10.0
    };

    let query = app.active_search_query();
    let text_room = (ix + iw - badge_reserve - cur_x).max(30.0);
    if composing {
        ime::draft(p, query, ime, cur_x, box_cy, text_room, CAPTION);
    } else if query.is_empty() {
        let hint = if let Some(token) = ime::hint(ime).filter(|_| ime_active) {
            token.get(l)
        } else if is_store {
            T::SearchInputHintStore.get(l)
        } else if matches!(app.page(), crate::app::Page::Roms | crate::app::Page::RomMatchPicker) {
            T::SearchInputHintRoms.get(l)
        } else {
            T::SearchInputHintHome.get(l)
        };
        let fitted = p.fit(hint, text_room, SMALL, Weight::Regular);
        p.text_mid(&fitted, cur_x, box_cy, SMALL, Weight::Regular, pal.faint);
    } else {
        // The cursor is always at the end. Keep newly inserted words visible.
        let tw = p.measure(query, CAPTION, Weight::Bold);
        let scroll = (tw + 4.0 - text_room).max(0.0);
        if scroll > 0.0 {
            p.push_clip(rayui::geom::Rect::new(cur_x, y, text_room, box_h));
        }
        p.text_mid(query, cur_x - scroll, box_cy, CAPTION, Weight::Bold, pal.on_surface);
        if kb_focused {
            p.rect(cur_x + tw - scroll + 2.0, box_cy - 9.0, 2.0, 18.0, 1.0, pal.primary);
        }
        if scroll > 0.0 {
            p.pop_clip();
        }
    }
    y += box_h + 6.0;

    // L/R selects a candidate instead of changing the Store prefix while composing.
    if composing {
        ime::candidates(p, app, ime, ix, y + 13.0, iw, true);
        y += 32.0;
    } else if !is_store && ime::hint(ime).is_some() {
        // Reserve the same height between words so the focused key stays put.
        p.text_mid(T::KbKeepReading.get(l), ix + 6.0, y + 13.0, SMALL, Weight::Regular, pal.on_surface_variant);
        y += 32.0;
    } else if is_store {
        let ph = 24.0;
        let gap = 4.0;
        let cw = (iw - gap * 2.0) / 3.0;
        let pcy = y + ph * 0.5;
        let narrow = cw < 92.0;
        let chips = [
            (SearchPrefixMode::Auto, T::SearchPrefixAuto.get(l), pal.primary),
            (SearchPrefixMode::Gizlet, if narrow { "gizlet" } else { "gizlet.io/" }, pal.primary),
            (SearchPrefixMode::Github, if narrow { "GitHub" } else { "github.com/" }, rgb(0x8a62e8)),
        ];
        let mut prefix_focus_rect: Option<(f32, f32, f32, f32)> = None;
        for (idx, (pm, lbl, col)) in chips.into_iter().enumerate() {
            let cx = ix + idx as f32 * (cw + gap);
            let on = app.redesign.search.prefix_mode == pm;
            let is_f = kb_focused && zone == SearchFocusZone::Prefix(idx);
            let bg = if on { alpha(col, 0.22) } else { alpha(pal.on_surface, 0.07) };
            let fg = if on { tone(p, col) } else { pal.on_surface_variant };
            p.rect(cx, y, cw, ph, 6.0, bg);
            let fitted = p.fit(lbl, cw - 6.0, SMALL, Weight::Bold);
            p.text_center(&fitted, cx + cw * 0.5, pcy, SMALL, Weight::Bold, fg);
            if is_f {
                prefix_focus_rect = Some((cx, y, cw, ph));
            }
        }
        if let Some((fx, fy, fw, fh)) = prefix_focus_rect {
            tight_ring(p, fx, fy, fw, fh, 6.0, pop);
        }
        y += ph + 8.0;
    }

    // 5-row QWERTY keypad area (leaves bottom 32 px for handoff cue)
    let foot_h = 26.0;
    let foot_y = y0 + h - foot_h - 6.0;
    let pad_room = (foot_y - y - 6.0).max(120.0);

    let gap_x = 4.0;
    let gap_y = 5.0;
    let key_h = ((pad_room - 4.0 * gap_y) / 5.0).clamp(28.0, 48.0);
    let grid_h = 5.0 * key_h + 4.0 * gap_y;
    let kb_y0 = y + ((pad_room - grid_h) * 0.5).max(0.0);
    let sel_r = app.redesign.search.kb_row.min(SEARCH_KB_ROWS.len() - 1);
    let sel_c = app.redesign.search.kb_col.min(SEARCH_KB_ROWS[sel_r].len() - 1);
    let mut focus_rect: Option<(f32, f32, f32, f32)> = None;

    for (ri, row) in SEARCH_KB_ROWS.iter().enumerate() {
        let ry = kb_y0 + ri as f32 * (key_h + gap_y);
        let total_u: f32 = row.iter().map(|k| k.width()).sum();
        let usable_w = iw - gap_x * (row.len().saturating_sub(1) as f32);
        let mut kx = ix;
        for (ci, &key) in row.iter().enumerate() {
            let kw = usable_w * (key.width() / total_u);
            let is_f = kb_focused && zone == SearchFocusZone::Keypad && ri == sel_r && ci == sel_c;
            let is_slash = key == SearchKey::Char('/');
            let is_done = key == SearchKey::Done;
            let is_lang_on = key == SearchKey::Language && ime.mode() != crate::ime::Mode::Latin;
            let bg = if is_f {
                p.focus_color()
            } else if is_done || is_lang_on {
                alpha(pal.primary, 0.22)
            } else if is_slash {
                alpha(rgb(0x8a62e8), 0.22)
            } else {
                pal.surface_variant
            };
            p.rect(kx, ry, kw, key_h, 6.0, bg);
            if is_f {
                focus_rect = Some((kx, ry, kw, key_h));
            }
            let fg = if is_f {
                pal.on_focus
            } else if is_done || is_lang_on {
                tone(p, pal.primary)
            } else if is_slash {
                tone(p, rgb(0x8a62e8))
            } else {
                pal.on_surface
            };
            let mut cbuf = [0u8; 4];
            let (lbl, size) = match key {
                SearchKey::Char(ch) => (ch.encode_utf8(&mut cbuf) as &str, CAPTION),
                SearchKey::Language => (ime.label(), SMALL),
                SearchKey::Clear => (T::SearchKeyClear.get(l), SMALL),
                SearchKey::Space => (if composing { T::KbCommit } else { T::SearchKeySpace }.get(l), SMALL),
                SearchKey::Backspace => (T::SearchKeyBack.get(l), SMALL),
                SearchKey::Done => (if composing { T::KbCommit } else { T::SearchKeyDone }.get(l), SMALL),
            };
            p.text_center(lbl, kx + kw * 0.5, ry + key_h * 0.5, size, Weight::Bold, fg);
            kx += kw + gap_x;
        }
    }
    if let Some((fx, fy, fw, fh)) = focus_rect {
        tight_ring(p, fx, fy, fw, fh, 6.0, pop);
    }

    // Bottom handoff cue pill
    let cue_bg = alpha(pal.primary, if kb_focused { 0.15 } else { 0.24 });
    let cue_lbl = if composing {
        if ime.choices().len() > crate::ime::PAGE_SIZE { T::KbSkipCandidates } else { T::KbKeepReading }.get(l)
    } else if kb_focused {
        T::SearchPickLeft.get(l)
    } else {
        T::SearchBackKb.get(l)
    };
    p.rect(ix, foot_y, iw, foot_h, 7.0, cue_bg);
    let fitted = p.fit(cue_lbl, iw - 12.0, SMALL, Weight::Bold);
    p.text_center(&fitted, ix + iw * 0.5, foot_y + foot_h * 0.5, SMALL, Weight::Bold, tone(p, pal.primary));
}

fn top_bar_search_pill_text(app: &App) -> Option<String> {
    if !app.in_dense_list() || app.redesign.drawer == Drawer::Search {
        return None;
    }
    let query = app.active_search_query().trim();
    if query.is_empty() {
        return None;
    }
    let count = app.dense_list_row_count();
    let mode_pfx = if app.active_search_input_mode() == SearchInputMode::T9 {
        "T9:"
    } else if app.in_store_all_list() {
        match app.redesign.search.prefix_mode {
            SearchPrefixMode::Github => "GH/",
            SearchPrefixMode::Gizlet => "ID/",
            SearchPrefixMode::Auto => "",
        }
    } else {
        ""
    };
    Some(format!("{mode_pfx}{query} · {count}"))
}

const SEARCH_TEXT_X: f32 = 24.0;

/// Fit the query once so the clock and the pill use the same text width.
pub(super) fn top_bar_search_pill(p: &mut Painter, app: &App, max_w: f32) -> Option<(String, f32)> {
    let raw = top_bar_search_pill_text(app)?;
    let inset = SEARCH_TEXT_X + 10.0;
    let label = super::fit_line(p, &raw, max_w - inset, SMALL, Weight::Bold);
    if label.is_empty() {
        return None;
    }
    let width = inset + p.measure(&label, SMALL, Weight::Bold);
    Some((label.into_owned(), width))
}

pub(super) fn draw_top_bar_search_pill(p: &mut Painter, label: &str, x: f32, cy: f32, pw: f32) {
    let pal = p.colors();
    let ph = 24.0;
    let accent = tone(p, pal.primary);
    p.rect(x, cy - ph * 0.5, pw, ph, ph * 0.5, alpha(pal.primary, if pal.dark { 0.24 } else { 0.14 }));
    p.outline(x, cy - ph * 0.5, pw, ph, ph * 0.5, 1.0, alpha(pal.primary, 0.52));
    if p.fonts.has_phosphor() {
        p.phosphor(Glyph::Search.phosphor(), x + 15.0, cy, 15.0, Weight::Bold, accent);
    } else {
        draw_glyph(p, Glyph::Search, x + 15.0, cy, 13.0, accent, pal.surface);
    }
    p.text_mid(label, x + SEARCH_TEXT_X, cy, SMALL, Weight::Bold, accent);
}
