//! Zero-icon pure-text ultra-dense list views (`HomeView::List` and
//! `StoreSection::All`) and the shared right-side live search drawer
//! (`Drawer::Search`).
//!
//! Designed for `640×480` (`ZOOM = 1.5`) with zero per-row texture uploads
//! (`prepare_art_us = 0 ms`), minimal vertex count (~620v list + ~350v drawer),
//! 12 full rows per screen, an A–Z quick-jump rail, and real-time filtering as
//! you type in QWERTY or T9 mode.

use super::chrome::{self, TOP_H};
use super::glyphs::{
    draw_prohibit_icon, draw_sd_card_icon, ease_out, glyph as draw_glyph, hairline, pop_at, tight_ring, tone, Glyph,
    UnplayableOverlayKind, BLACK, BLUE, BODY, CAPTION, GREEN, LABEL, ORANGE, RED, SMALL, TEAL, TITLE, WHITE,
};
use super::{approach, Ui};
use crate::app::{
    App, Drawer, HomeItem, SearchInputMode, SearchKey, StoreListRow, T9Key, SEARCH_KB_ROWS, SEARCH_T9_ROWS,
};
use crate::assets::platform;
use crate::i18n::T;
use crate::search_index::{DirectResolveKind, MatchKind, SearchPrefixMode};
use crate::storefront::{CatalogStatus, JobStatus};
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};

pub const HINT_BAR_H: f32 = 34.0;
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
        T::HintDetails,
        T::HintLaunch,
        T::HintOpen,
        T::Store,
        T::StoreNoMatch,
        T::StoreLoadingList,
        T::StoreRetry,
        T::StoreKindGame,
        T::StoreKindApp,
        T::StoreKindService,
        T::SearchDrawerTitle,
        T::SearchQwerty,
        T::SearchT9,
        T::SearchPrefixAuto,
        T::SearchInputHintHome,
        T::SearchInputHintStore,
        T::SearchInputHintT9,
        T::SearchHomeListHint,
        T::SearchStoreAllHint,
        T::SearchListEmpty,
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
        T::BadgeNeedCard,
        T::BadgeMissingAsset,
    ] {
        p.prewarm_text(tok.get(l), SMALL, Weight::Bold);
        p.prewarm_text(tok.get(l), CAPTION, Weight::Bold);
    }
    if app.in_home_list() {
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
    } else if app.in_store_all_list() {
        for row in app.store_all_rows().iter().take(24) {
            if let StoreListRow::Item { summary, .. } = row {
                let name = summary.name_for(lc);
                p.prewarm_text(name, CAPTION, Weight::Regular);
                p.prewarm_text(name, CAPTION, Weight::Bold);
            }
        }
    }
    let q = app.active_search_query();
    if !q.is_empty() {
        p.prewarm_text(q, CAPTION, Weight::Bold);
        p.prewarm_text(q, SMALL, Weight::Bold);
    }
}

fn match_badge_text(kind: MatchKind, l: crate::settings::Language) -> Option<&'static str> {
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

fn draw_compact_hints(p: &mut Painter, app: &App, sel: usize, count: usize, is_store: bool) {
    let pal = p.colors();
    let l = app.lang();
    let top = p.h - HINT_BAR_H;
    let cy = top + HINT_BAR_H * 0.5;
    let bar_bg = if pal.dark {
        alpha(pal.background_bottom, 0.86)
    } else {
        alpha(pal.background_top, 0.90)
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
        } else if is_store {
            T::SearchInputHintStore.get(l)
        } else {
            T::SearchInputHintHome.get(l)
        }
    } else if is_store {
        T::SearchStoreAllHint.get(l)
    } else {
        T::SearchHomeListHint.get(l)
    };

    // Right: compact keycap + label hints
    let has_query = !app.active_search_query().trim().is_empty();
    let mut items: Vec<(&str, &str, bool)> = Vec::new();
    if app.redesign.drawer == Drawer::Search {
        items.push(("X", T::SearchKeyDone.get(l), true));
        if app.redesign.search.focus_list {
            items.push(("Y", if is_store { T::Store.get(l) } else { T::HintViews.get(l) }, false));
            if count > 0 {
                items.push(("Start", T::HintLaunch.get(l), false));
                items.push(("A", T::HintDetails.get(l), false));
            }
        } else {
            items.push(("Y", if app.active_search_input_mode() == SearchInputMode::T9 { T::SearchQwerty.get(l) } else { T::SearchT9.get(l) }, false));
            items.push(("B", T::SearchKeyBack.get(l), false));
        }
    } else {
        items.push(("X", T::HintSearch.get(l), true));
        if has_query {
            items.push(("B", T::HintClear.get(l), false));
        }
        items.push(("Y", if is_store { T::Store.get(l) } else { T::HintViews.get(l) }, false));
        if count > 0 {
            items.push(("Start", T::HintLaunch.get(l), false));
            items.push(("A", T::HintDetails.get(l), false));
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
    let drawer_w = search_drawer_width(p.w, app.active_search_input_mode()) * drawer_t;
    let avail_w = (p.w - drawer_w).max(160.0);
    let compact_width = avail_w < 430.0;
    let show_rail = !compact_width && count > 0;
    let list_x = PAD_X;
    let list_w = (avail_w - PAD_X * 2.0 - if show_rail { RAIL_W + 6.0 } else { 0.0 }).max(120.0);
    let top = TOP_H + PAD_Y;
    let bottom = p.h - HINT_BAR_H - PAD_Y;
    let room = (bottom - top).max(1.0);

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
        p.push_clip(rayui::geom::Rect::new(0.0, TOP_H, avail_w, p.h - TOP_H - HINT_BAR_H));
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
                            gizlet_launcher::local_assets::AppPlayability::Missing { .. } => {
                                Some(UnplayableOverlayKind::MissingAsset)
                            }
                            gizlet_launcher::local_assets::AppPlayability::Offline { .. } => {
                                Some(UnplayableOverlayKind::OfflineCard)
                            }
                            gizlet_launcher::local_assets::AppPlayability::Ready => app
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

    draw_compact_hints(p, app, sel, count, false);
}

/// Draws Store · All's zero-icon ultra-dense pure-text list (`StoreSection::All`),
/// including the pinned row-0 direct Gizlet ID / GitHub `owner/repo` resolve row.
pub fn draw_store_all_list(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let rows = app.store_all_rows();
    let count = rows.len();
    let sel = if count > 0 { app.store.store_sel.min(count - 1) } else { 0 };

    let drawer_t = ui.panels.search_t();
    let drawer_w = search_drawer_width(p.w, app.active_search_input_mode()) * drawer_t;
    let avail_w = (p.w - drawer_w).max(160.0);
    let compact_width = avail_w < 430.0;
    let show_rail = !compact_width && count > 0;
    let list_x = PAD_X;
    let list_w = (avail_w - PAD_X * 2.0 - if show_rail { RAIL_W + 6.0 } else { 0.0 }).max(120.0);
    let top = TOP_H + PAD_Y;
    let bottom = p.h - HINT_BAR_H - PAD_Y;
    let room = (bottom - top).max(1.0);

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

    let list_has_focus = app.redesign.drawer == Drawer::None
        || (app.redesign.drawer == Drawer::Search && app.redesign.search.focus_list);

    if count == 0 {
        let cy = top + room * 0.48;
        let has_q = !app.redesign.search.store_query.trim().is_empty();
        if !has_q {
            match app.store.browse_status() {
                CatalogStatus::Loading => {
                    icons::spinner(p, list_x + list_w * 0.5, cy - 16.0, 14.0, 3.0, pal.primary);
                    let lbl = p.fit(app.t(T::StoreLoadingList), list_w - 20.0, CAPTION, Weight::Regular);
                    p.text_center(&lbl, list_x + list_w * 0.5, cy + 18.0, CAPTION, Weight::Regular, pal.on_surface_variant);
                    draw_compact_hints(p, app, 0, 0, true);
                    return;
                }
                CatalogStatus::Failed(err) => {
                    let msg = crate::app::store_error(l, err);
                    let mf = p.fit(&msg, list_w - 20.0, BODY, Weight::Bold);
                    let hf = p.fit(app.t(T::StoreRetry), list_w - 20.0, CAPTION, Weight::Regular);
                    p.text_center(&mf, list_x + list_w * 0.5, cy - 14.0, BODY, Weight::Bold, pal.on_surface);
                    p.text_center(&hf, list_x + list_w * 0.5, cy + 16.0, CAPTION, Weight::Regular, pal.on_surface_variant);
                    draw_compact_hints(p, app, 0, 0, true);
                    return;
                }
                CatalogStatus::Ready { .. } => {}
            }
        }
        let title = p.fit(T::StoreNoMatch.get(l), list_w - 16.0, BODY, Weight::Bold);
        let hint = p.fit(T::SearchEmptyHint.get(l), list_w - 16.0, CAPTION, Weight::Regular);
        p.text_center(&title, list_x + list_w * 0.5, cy - 14.0, BODY, Weight::Bold, pal.on_surface);
        p.text_center(&hint, list_x + list_w * 0.5, cy + 16.0, CAPTION, Weight::Regular, pal.on_surface_variant);
    } else {
        p.push_clip(rayui::geom::Rect::new(0.0, TOP_H, avail_w, p.h - TOP_H - HINT_BAR_H));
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
                        let repo_short = summary
                            .repo
                            .strip_prefix("github.com/")
                            .unwrap_or(&summary.repo);
                        let repo_room = if p.w >= 760.0 { 160.0 } else { 116.0 };
                        let repo_fit = p.fit(repo_short, repo_room, SMALL, Weight::Regular);
                        let rw = p.measure(&repo_fit, SMALL, Weight::Regular);
                        right_edge -= rw;
                        p.text_mid(&repo_fit, right_edge, cy, SMALL, Weight::Regular, pal.faint);
                        right_edge -= 8.0;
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

                    let tx = list_x + 15.0;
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

    draw_compact_hints(p, app, sel, count, true);
}

/// Draws the right-side live search drawer (`Drawer::Search`) without blurring
/// the live-filtered list on the left.
pub fn draw_search_drawer(p: &mut Painter, app: &App, t: f32) {
    let t = ease_out(t);
    if t <= 0.005 {
        return;
    }
    let pal = p.colors();
    let l = app.lang();
    let is_store = app.page() == crate::app::Page::Store;
    let mode = app.active_search_input_mode();
    let kb_focused = app.redesign.drawer == Drawer::Search && !app.redesign.search.focus_list;
    let w = search_drawer_width(p.w, mode);
    let x0 = p.w - w * t;
    let y0 = TOP_H;
    let h = (p.h - TOP_H - HINT_BAR_H).max(1.0);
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
    let mut y = y0 + 12.0;

    // Header row: title + hit count | [ABC] [T9] pills
    let count = app.dense_list_row_count();
    let header_cy = y + 12.0;
    let t9_lbl = T::SearchT9.get(l);
    let qw_lbl = T::SearchQwerty.get(l);
    let t9_w = p.measure(t9_lbl, SMALL, Weight::Bold) + 14.0;
    let qw_w = p.measure(qw_lbl, SMALL, Weight::Bold) + 14.0;
    let t9_x = ix + iw - t9_w;
    let qw_x = t9_x - 4.0 - qw_w;
    let hdr = format!("{} · {count}", T::SearchDrawerTitle.get(l));
    let hdr_fit = p.fit(&hdr, (qw_x - ix - 8.0).max(40.0), CAPTION, Weight::Bold);
    p.text_mid(&hdr_fit, ix, header_cy, CAPTION, Weight::Bold, pal.on_surface);
    let tab_h = 22.0;
    for (tx, tw, lbl, active) in [
        (qw_x, qw_w, qw_lbl, mode == SearchInputMode::Qwerty),
        (t9_x, t9_w, t9_lbl, mode == SearchInputMode::T9),
    ] {
        let bg = if active { pal.primary } else { alpha(pal.on_surface, 0.09) };
        let fg = if active { pal.on_primary } else { pal.on_surface_variant };
        p.rect(tx, header_cy - tab_h * 0.5, tw, tab_h, 5.0, bg);
        p.text_center(lbl, tx + tw * 0.5, header_cy, SMALL, Weight::Bold, fg);
    }
    y += 28.0;

    // Live input field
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

    let query = app.active_search_query();
    let text_room = (ix + iw - 10.0 - cur_x).max(30.0);
    if query.is_empty() {
        let hint = if mode == SearchInputMode::T9 {
            T::SearchInputHintT9.get(l)
        } else if is_store {
            T::SearchInputHintStore.get(l)
        } else {
            T::SearchInputHintHome.get(l)
        };
        let fitted = p.fit(hint, text_room, SMALL, Weight::Regular);
        p.text_mid(&fitted, cur_x, box_cy, SMALL, Weight::Regular, pal.faint);
    } else {
        let fitted = p.fit(query, text_room - 4.0, CAPTION, Weight::Bold);
        let tw = p.text_mid(&fitted, cur_x, box_cy, CAPTION, Weight::Bold, pal.on_surface);
        if kb_focused {
            p.rect(cur_x + tw + 2.0, box_cy - 9.0, 2.0, 18.0, 1.0, pal.primary);
        }
    }
    y += box_h + 6.0;

    // Store prefix mode chips (L/R cycles)
    if is_store {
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
        for (idx, (pm, lbl, col)) in chips.into_iter().enumerate() {
            let cx = ix + idx as f32 * (cw + gap);
            let on = app.redesign.search.prefix_mode == pm;
            let bg = if on { alpha(col, 0.22) } else { alpha(pal.on_surface, 0.07) };
            let fg = if on { tone(p, col) } else { pal.on_surface_variant };
            p.rect(cx, y, cw, ph, 6.0, bg);
            let fitted = p.fit(lbl, cw - 6.0, SMALL, Weight::Bold);
            p.text_center(&fitted, cx + cw * 0.5, pcy, SMALL, Weight::Bold, fg);
        }
        y += ph + 8.0;
    }

    // Keypad area (leaves bottom 34 px for footer cue)
    let foot_h = 28.0;
    let foot_y = y0 + h - foot_h - 8.0;
    let pad_room = (foot_y - y - 8.0).max(120.0);

    match mode {
        SearchInputMode::Qwerty => {
            let gap_x = 4.0;
            let gap_y = 6.0;
            let key_h = ((pad_room - 4.0 * gap_y) / 5.0).clamp(28.0, 56.0);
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
                    let is_f = kb_focused && ri == sel_r && ci == sel_c;
                    let is_slash = key == SearchKey::Char('/');
                    let is_done = key == SearchKey::Done;
                    let bg = if is_f {
                        pal.primary
                    } else if is_done {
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
                        pal.on_primary
                    } else if is_done {
                        tone(p, pal.primary)
                    } else if is_slash {
                        tone(p, rgb(0x8a62e8))
                    } else {
                        pal.on_surface
                    };
                    let mut cbuf = [0u8; 4];
                    let (lbl, size) = match key {
                        SearchKey::Char(ch) => (ch.encode_utf8(&mut cbuf) as &str, CAPTION),
                        SearchKey::Clear => (T::SearchKeyClear.get(l), SMALL),
                        SearchKey::Space => (T::SearchKeySpace.get(l), SMALL),
                        SearchKey::Backspace => (T::SearchKeyBack.get(l), SMALL),
                        SearchKey::Done => (T::SearchKeyDone.get(l), SMALL),
                    };
                    p.text_center(lbl, kx + kw * 0.5, ry + key_h * 0.5, size, Weight::Bold, fg);
                    kx += kw + gap_x;
                }
            }
            if let Some((fx, fy, fw, fh)) = focus_rect {
                tight_ring(p, fx, fy, fw, fh, 6.0, pop);
            }
        }
        SearchInputMode::T9 => {
            let gap = 6.0;
            let cw = (iw - gap * 2.0) / 3.0;
            let ch = ((pad_room - gap * 3.0) / 4.0).clamp(38.0, 64.0);
            let grid_h = 4.0 * ch + 3.0 * gap;
            let kb_y0 = y + ((pad_room - grid_h) * 0.5).max(0.0);
            let sel_r = app.redesign.search.t9_row.min(3);
            let sel_c = app.redesign.search.t9_col.min(2);
            let mut focus_rect: Option<(f32, f32, f32, f32)> = None;

            for (ri, row) in SEARCH_T9_ROWS.iter().enumerate() {
                let ry = kb_y0 + ri as f32 * (ch + gap);
                for (ci, &key) in row.iter().enumerate() {
                    let kx = ix + ci as f32 * (cw + gap);
                    let is_f = kb_focused && ri == sel_r && ci == sel_c;
                    let is_act = matches!(key, T9Key::Prefix | T9Key::Clear | T9Key::Backspace);
                    let bg = if is_f {
                        pal.primary
                    } else if is_act {
                        alpha(pal.primary, 0.16)
                    } else {
                        pal.surface_variant
                    };
                    p.rect(kx, ry, cw, ch, 8.0, bg);
                    if is_f {
                        focus_rect = Some((kx, ry, cw, ch));
                    }
                    let fg = if is_f {
                        pal.on_primary
                    } else if is_act {
                        tone(p, pal.primary)
                    } else {
                        pal.on_surface
                    };
                    let sub_fg = if is_f { alpha(pal.on_primary, 0.82) } else { pal.on_surface_variant };
                    let sub = key.sub_label(is_store);
                    if sub.is_empty() {
                        let lbl = match key {
                            T9Key::Clear => T::SearchKeyClear.get(l),
                            T9Key::Backspace => T::SearchKeyBack.get(l),
                            _ => key.primary_label(),
                        };
                        p.text_center(lbl, kx + cw * 0.5, ry + ch * 0.5, CAPTION, Weight::Bold, fg);
                    } else {
                        p.text_center(key.primary_label(), kx + cw * 0.5, ry + ch * 0.36, LABEL, Weight::Bold, fg);
                        p.text_center(sub, kx + cw * 0.5, ry + ch * 0.72, SMALL * 0.86, Weight::Bold, sub_fg);
                    }
                }
            }
            if let Some((fx, fy, fw, fh)) = focus_rect {
                tight_ring(p, fx, fy, fw, fh, 8.0, pop);
            }
        }
    }

    // Bottom handoff cue pill
    let cue_bg = alpha(pal.primary, if kb_focused { 0.15 } else { 0.24 });
    let cue_lbl = if kb_focused {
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

/// Measured width of the active top-bar search query pill (0 when hidden).
pub fn top_bar_search_pill_width(p: &mut Painter, app: &App, max_w: f32) -> f32 {
    if max_w < 44.0 {
        return 0.0;
    }
    let Some(raw) = top_bar_search_pill_text(app) else {
        return 0.0;
    };
    let icon_pad = 22.0;
    let fitted = p.fit(&raw, (max_w - icon_pad - 10.0).max(16.0), SMALL, Weight::Bold);
    (icon_pad + p.measure(&fitted, SMALL, Weight::Bold) + 12.0).min(max_w)
}

/// Optional zero-height active search query pill rendered in the 44 px top bar
/// when `Drawer::Search` is closed on `HomeView::List` or `StoreSection::All`.
pub fn draw_top_bar_search_pill(p: &mut Painter, app: &App, x: f32, cy: f32, max_w: f32) -> f32 {
    if max_w < 24.0 {
        return 0.0;
    }
    let Some(raw) = top_bar_search_pill_text(app) else {
        return 0.0;
    };
    let pal = p.colors();
    let icon_pad = 22.0;
    let fitted = p.fit(&raw, (max_w - icon_pad - 10.0).max(16.0), SMALL, Weight::Bold);
    let pw = (icon_pad + p.measure(&fitted, SMALL, Weight::Bold) + 12.0).min(max_w);
    let ph = 24.0;
    let accent = tone(p, pal.primary);
    p.rect(x, cy - ph * 0.5, pw, ph, ph * 0.5, alpha(pal.primary, if pal.dark { 0.24 } else { 0.14 }));
    p.outline(x, cy - ph * 0.5, pw, ph, ph * 0.5, 1.0, alpha(pal.primary, 0.52));
    if p.fonts.has_phosphor() {
        p.phosphor(Glyph::Search.phosphor(), x + 13.0, cy, 15.0, Weight::Bold, accent);
    } else {
        draw_glyph(p, Glyph::Search, x + 13.0, cy, 13.0, accent, pal.surface);
    }
    p.text_mid(&fitted, x + icon_pad, cy, SMALL, Weight::Bold, accent);
    pw
}
