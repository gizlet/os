//! Switch-style split-pane `我的 ROM` (`Page::Roms`) UI for 640×480 (`ZOOM = 1.5`):
//! - Left sidebar (`176 px`): multi-card list (online `●` + offline `○` cards with
//!   matched counts) and global Tools (`快速扫描`, `深度扫描`, `同步规则`).
//! - Right pane (`463 px`): `L2`/`R2` platform filter bar, optional live scan/sync
//!   banner, and either the large-font game list (`A` = details, `Start` = play)
//!   or the full Rules Library catalog when `同步规则` is selected.

use super::art::Shape;
use super::chrome::{self, TOP_H};
use super::glyphs::{
    card, draw_scrollbar, glyph as draw_glyph, hairline, ink_on, pop_at, rounded_gradient,
    tight_ring, tone, Glyph, BLACK, BLUE, CAPTION, GREEN, LABEL, ORANGE, RED, SMALL, TEAL, WHITE,
};
use super::{approach, fit_line, initial_font_size, Ui};
use crate::app::roms::{RomRuleGameSummary, RomsJobKind, RomsSidebarItem};
use crate::app::{App, Drawer};
use crate::assets::platform;
use crate::i18n::T;
use crate::storefront::JobStatus;
use gizlet_launcher::rom_catalog::{RomGameRow, RomGameState};
use rayui::ffi::{Color, Texture2D};
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const LEFT_W: f32 = 176.0;
const LEFT_ROW_H: f32 = 38.0;
const LEFT_GROUP_H: f32 = 24.0;
const SUBBAR_H: f32 = 40.0;
const BANNER_H: f32 = 32.0;
const LIST_PAD_X: f32 = 14.0;
const LIST_PAD_Y: f32 = 10.0;
const ROW_H: f32 = 54.0;
const FOCUSED_ROW_H: f32 = 76.0;
const RULES_SYNC_CARD_H: f32 = 74.0;
const ROW_GAP: f32 = 6.0;
const ICON_IDLE: f32 = 40.0;
const ICON_FOCUSED: f32 = 52.0;

#[derive(Default)]
pub struct RomsUi {
    pub sidebar_scroll: f32,
    pub list_scroll: f32,
    pub list_target: f32,
    pub dense_list_y: f32,
    pub dense_list_target: f32,
    last_scope: Option<String>,
    last_platform_idx: usize,
    last_showing_rules: bool,
    last_rule_platform_idx: usize,
    last_moved: f64,
}

impl RomsUi {
    pub fn moving(&self, now: f64, app: &App) -> bool {
        if app.in_roms_list() {
            (self.dense_list_y - self.dense_list_target).abs() > 0.25
                || app.roms.busy()
                || app.roms.is_loading_disk()
        } else {
            (self.list_scroll - self.list_target).abs() > 0.25
                || now - app.roms.moved < 0.24
                || app.roms.busy()
                || app.roms.is_loading_disk()
        }
    }
}

pub fn prewarm(p: &mut Painter, app: &App) {
    let l = app.lang();
    let lc = app.lang_code();
    p.prewarm_text("0123456789/·rL2R2ABXY", SMALL, Weight::Bold);
    for tok in [
        T::RomsGroupCards,
        T::RomsGroupTools,
        T::RomsCardUnindexed,
        T::RomsStateReady,
        T::RomsStateDirect,
        T::RomsStatePrepare,
        T::RomsStateInstalling,
        T::RomsStateOffline,
        T::RomsStateMissing,
        T::RomsActionPlay,
        T::RomsActionPrepare,
        T::RomsActionInsertCard,
        T::StoreKindAll,
    ] {
        p.prewarm_text(tok.get(l), SMALL, Weight::Bold);
    }
    for tok in [
        T::RomsAllCards,
        T::RomsToolFastScan,
        T::RomsToolDeepScan,
        T::RomsToolSyncRules,
    ] {
        p.prewarm_text(tok.get(l), CAPTION, Weight::Bold);
    }
    if app.roms.showing_rules_pane() {
        p.prewarm_text(T::RomsRulesSyncNow.get(l), LABEL, Weight::Bold);
        p.prewarm_text(T::RomsRulesSyncBtn.get(l), SMALL, Weight::Bold);
        p.prewarm_text(T::RomsRulesDirectTag.get(l), SMALL, Weight::Bold);
        p.prewarm_text(T::RomsRulesMatchedTag.get(l), SMALL, Weight::Bold);
        let focus = app.roms.rule_sel.saturating_sub(1);
        let start = focus.saturating_sub(1);
        let end = (focus + 7).min(app.roms.rule_games.len());
        for (idx, g) in app.roms.rule_games[start..end].iter().enumerate() {
            let name = g.name_for(lc);
            let sz = if start + idx == focus { LABEL } else { CAPTION };
            p.prewarm_text(name, sz, Weight::Bold);
        }
    } else if app.roms.games.is_empty() {
        for tok in [
            T::RomsEmptyUnindexedTitle,
            T::RomsEmptyNoRulesTitle,
            T::RomsEmptyNoMatchesTitle,
        ] {
            p.prewarm_text(tok.get(l), LABEL, Weight::Bold);
        }
    } else {
        let start = app.roms.game_sel.saturating_sub(1);
        let end = (app.roms.game_sel + 7).min(app.roms.games.len());
        for (idx, g) in app.roms.games[start..end].iter().enumerate() {
            let name = g.name_for(lc);
            let sz = if start + idx == app.roms.game_sel { LABEL } else { CAPTION };
            p.prewarm_text(name, sz, Weight::Bold);
        }
    }
}

fn platform_label(app: &App, key: Option<&str>) -> (&'static str, Color) {
    let l = app.lang();
    match key {
        None => (T::StoreKindAll.get(l), rgb(TEAL)),
        Some(k) => match platform(k) {
            Some(pl) => (pl.display_name(l), rgb(pl.hue)),
            None => (
                match k {
                    "portmaster" => "PortMaster",
                    "other" => if l == crate::settings::Language::En { "Other" } else { "其他" },
                    _ => "ROM",
                },
                rgb(0x4f7bd9),
            ),
        },
    }
}

fn game_accent(game: &RomGameRow) -> Color {
    if let Some([r, g, b]) = game.rgb() {
        return Color { r, g, b, a: 255 };
    }
    if let Some(pl) = game.platform.as_deref().and_then(platform) {
        return rgb(pl.hue);
    }
    rgb(TEAL)
}

fn state_badge(state: RomGameState, l: crate::settings::Language) -> (&'static str, Color) {
    match state {
        RomGameState::Installing => (T::RomsStateInstalling.get(l), rgb(BLUE)),
        RomGameState::ReadyInstalled => (T::RomsStateReady.get(l), rgb(GREEN)),
        RomGameState::ReadyDirectLaunch => (T::RomsStateDirect.get(l), rgb(TEAL)),
        RomGameState::NeedPrepare => (T::RomsStatePrepare.get(l), rgb(0x3b82f6)),
        RomGameState::CardOffline => (T::RomsStateOffline.get(l), rgb(ORANGE)),
        RomGameState::MissingSlots => (T::RomsStateMissing.get(l), rgb(RED)),
    }
}

fn initial_char(name: &str) -> String {
    name.chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "R".into())
}

fn row_metrics(index: usize, focused_idx: Option<usize>) -> (f32, f32) {
    let mut y = 0.0f32;
    for i in 0..index {
        let h = if focused_idx == Some(i) { FOCUSED_ROW_H } else { ROW_H };
        y += h + ROW_GAP;
    }
    let h = if focused_idx == Some(index) { FOCUSED_ROW_H } else { ROW_H };
    (y, h)
}

fn total_list_height(count: usize, focused_idx: Option<usize>) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let mut h = 0.0f32;
    for i in 0..count {
        h += if focused_idx == Some(i) { FOCUSED_ROW_H } else { ROW_H };
        if i + 1 < count {
            h += ROW_GAP;
        }
    }
    h
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    if app.in_roms_list() {
        super::dense_list::draw_roms_list(ui, p, app, dt);
        return;
    }
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let (w, h) = (p.w, p.h);
    let body_h = (h - TOP_H).max(1.0);
    let panel_none = app.redesign.drawer == Drawer::None && !app.redesign.top_nav_focused;
    let in_pane = app.roms.in_content;
    let pop = pop_at(app.time, app.roms.moved);

    let showing_rules = app.roms.showing_rules_pane();
    if ui.roms_ui.last_scope != app.roms.active_card_volume
        || ui.roms_ui.last_platform_idx != app.roms.platform_idx
        || ui.roms_ui.last_showing_rules != showing_rules
        || ui.roms_ui.last_rule_platform_idx != app.roms.rule_platform_idx
    {
        ui.roms_ui.last_scope = app.roms.active_card_volume.clone();
        ui.roms_ui.last_platform_idx = app.roms.platform_idx;
        ui.roms_ui.last_showing_rules = showing_rules;
        ui.roms_ui.last_rule_platform_idx = app.roms.rule_platform_idx;
        ui.roms_ui.list_scroll = 0.0;
        ui.roms_ui.list_target = 0.0;
    }
    ui.roms_ui.last_moved = app.roms.moved;

    // -------------------------------------------------------------------------
    // 1. Left Sidebar (Cards + Tools)
    // -------------------------------------------------------------------------
    let rail_bg = if pal.dark { alpha(WHITE, 0.03) } else { alpha(BLACK, 0.028) };
    p.rect(0.0, TOP_H, LEFT_W, body_h, 0.0, rail_bg);
    p.rect(LEFT_W, TOP_H, 1.0, body_h, 0.0, hairline(p));

    let sidebar_items = app.roms.sidebar_items();
    let card_item_count = 1 + app.roms.cards.len();
    let mut left_focus_y = 8.0f32;
    let mut left_total = 8.0f32 + LEFT_GROUP_H;
    for (i, _) in sidebar_items.iter().enumerate() {
        if i == card_item_count {
            left_total += 8.0 + LEFT_GROUP_H;
        }
        if i == app.roms.sidebar_sel {
            left_focus_y = left_total;
        }
        left_total += LEFT_ROW_H;
    }
    left_total += 10.0;
    let lt = (left_focus_y - body_h * 0.38).clamp(0.0, (left_total - body_h).max(0.0));
    ui.roms_ui.sidebar_scroll = approach(
        ui.roms_ui.sidebar_scroll.min((left_total - body_h).max(0.0)),
        lt,
        14.0,
        dt,
    );

    p.push_clip(Rect::new(0.0, TOP_H, LEFT_W, body_h));
    let mut y = TOP_H + 8.0 - ui.roms_ui.sidebar_scroll;

    // Group 1 header: Cards
    p.text_mid(
        T::RomsGroupCards.get(l),
        14.0,
        y + LEFT_GROUP_H * 0.52,
        SMALL,
        Weight::Bold,
        pal.faint,
    );
    y += LEFT_GROUP_H;

    for (i, item) in sidebar_items.iter().copied().enumerate() {
        if i == card_item_count {
            p.rect(14.0, y + 4.0, LEFT_W - 28.0, 1.0, 0.0, alpha(pal.on_surface, 0.08));
            y += 8.0;
            p.text_mid(
                T::RomsGroupTools.get(l),
                14.0,
                y + LEFT_GROUP_H * 0.52,
                SMALL,
                Weight::Bold,
                pal.faint,
            );
            y += LEFT_GROUP_H;
        }

        let is_selected_scope = if showing_rules {
            item == RomsSidebarItem::SyncRules
        } else {
            match item {
                RomsSidebarItem::AllCards => app.roms.active_card_volume.is_none(),
                RomsSidebarItem::Card(ci) => app
                    .roms
                    .cards
                    .get(ci)
                    .is_some_and(|c| app.roms.active_card_volume.as_deref() == Some(c.volume_key.as_str())),
                _ => false,
            }
        };
        let focused = i == app.roms.sidebar_sel && !in_pane && panel_none;
        let active_bar = is_selected_scope && in_pane;
        let active_style = focused || active_bar || (i == app.roms.sidebar_sel && !in_pane);
        let (rx, ry, rw, rh) = (8.0, y + 2.0, LEFT_W - 16.0, LEFT_ROW_H - 4.0);
        let cy = y + LEFT_ROW_H * 0.5;

        if y + LEFT_ROW_H >= TOP_H && y <= h {
            if focused {
                p.rect(rx, ry, rw, rh, 9.0, pal.surface);
            } else if active_bar {
                p.rect(rx, ry, rw, rh, 9.0, alpha(pal.primary, 0.10));
                p.rect(rx + 2.0, ry + 7.0, 3.5, rh - 14.0, 1.75, pal.primary);
            } else if is_selected_scope {
                p.rect(rx, ry, rw, rh, 9.0, alpha(pal.primary, 0.07));
            }

            match item {
                RomsSidebarItem::AllCards => {
                    let ic = if active_style { pal.primary } else { tone(p, rgb(TEAL)) };
                    draw_glyph(p, Glyph::Storage, rx + 18.0, cy, 14.5, ic, pal.surface);
                    let count_str = app.roms.total_unique_games().to_string();
                    let cw = p.measure(&count_str, SMALL, Weight::Bold);
                    let lbl = fit_line(
                        p,
                        T::RomsAllCards.get(l),
                        (rw - 34.0 - cw - 12.0).max(32.0),
                        CAPTION,
                        if active_style { Weight::Bold } else { Weight::Regular },
                    );
                    p.text_mid(
                        &lbl,
                        rx + 32.0,
                        cy,
                        CAPTION,
                        if active_style { Weight::Bold } else { Weight::Regular },
                        if active_style { pal.primary } else { pal.on_surface },
                    );
                    p.text_right(
                        &count_str,
                        rx + rw - 8.0,
                        cy,
                        SMALL,
                        Weight::Bold,
                        if active_style { pal.primary } else { pal.faint },
                    );
                }
                RomsSidebarItem::Card(ci) => {
                    if let Some(card) = app.roms.cards.get(ci) {
                        // Online/offline/unindexed indicator dot.
                        let dot_x = rx + 16.0;
                        if card.online && card.indexed {
                            p.circle(dot_x, cy, 4.2, rgb(GREEN));
                        } else if card.online {
                            p.circle(dot_x, cy, 4.2, rgb(ORANGE));
                        } else {
                            p.ring(dot_x, cy, 2.4, 4.2, 0.0, 360.0, alpha(pal.on_surface, 0.36));
                        }

                        let right_text = if card.online && !card.indexed {
                            T::RomsCardUnindexed.get(l).to_string()
                        } else {
                            card.matched_games.to_string()
                        };
                        let right_col = if card.online && !card.indexed {
                            rgb(ORANGE)
                        } else if active_style {
                            pal.primary
                        } else {
                            pal.faint
                        };
                        let rw_txt = p.measure(&right_text, SMALL, Weight::Bold);
                        let wt = if active_style { Weight::Bold } else { Weight::Regular };
                        let tc = if active_style {
                            pal.primary
                        } else if card.online {
                            pal.on_surface
                        } else {
                            pal.on_surface_variant
                        };
                        let lbl = fit_line(
                            p,
                            &card.display_name,
                            (rw - 28.0 - rw_txt - 12.0).max(28.0),
                            CAPTION,
                            wt,
                        );
                        p.text_mid(&lbl, rx + 27.0, cy, CAPTION, wt, tc);
                        p.text_right(&right_text, rx + rw - 8.0, cy, SMALL, Weight::Bold, right_col);
                    }
                }
                RomsSidebarItem::FastScan | RomsSidebarItem::DeepScan | RomsSidebarItem::SyncRules => {
                    let (g_icon, hue, tok, spinning, right_tag) = match item {
                        RomsSidebarItem::FastScan => (
                            Glyph::Search,
                            0x2fae78,
                            T::RomsToolFastScan,
                            app.roms.active_job == Some(RomsJobKind::FastScan),
                            None,
                        ),
                        RomsSidebarItem::DeepScan => (
                            Glyph::Chip,
                            0x7b61d9,
                            T::RomsToolDeepScan,
                            app.roms.active_job == Some(RomsJobKind::DeepScan),
                            None,
                        ),
                        RomsSidebarItem::SyncRules => (
                            Glyph::Download,
                            0x2f8fe0,
                            T::RomsToolSyncRules,
                            app.roms.active_job == Some(RomsJobKind::SyncRules),
                            (app.roms.rules.rev > 0).then(|| format!("r{}", app.roms.rules.rev)),
                        ),
                        _ => unreachable!(),
                    };
                    let ic = if active_style { pal.primary } else { tone(p, rgb(hue)) };
                    if spinning {
                        icons::spinner(p, rx + 18.0, cy, 7.0, 2.0, pal.primary);
                    } else {
                        draw_glyph(p, g_icon, rx + 18.0, cy, 14.5, ic, pal.surface);
                    }
                    let right_w = right_tag
                        .as_deref()
                        .map_or(0.0, |t| p.measure(t, SMALL, Weight::Regular) + 8.0);
                    let wt = if active_style { Weight::Bold } else { Weight::Regular };
                    let lbl = fit_line(
                        p,
                        tok.get(l),
                        (rw - 34.0 - right_w - 6.0).max(32.0),
                        CAPTION,
                        wt,
                    );
                    p.text_mid(
                        &lbl,
                        rx + 32.0,
                        cy,
                        CAPTION,
                        wt,
                        if active_style { pal.primary } else { pal.on_surface },
                    );
                    if let Some(tag) = right_tag {
                        p.text_right(&tag, rx + rw - 8.0, cy, SMALL, Weight::Regular, pal.faint);
                    }
                }
            }

            if focused {
                tight_ring(p, rx, ry, rw, rh, 9.0, pop);
            }
        }
        y += LEFT_ROW_H;
    }
    p.pop_clip();
    draw_scrollbar(p, LEFT_W - 5.0, TOP_H + 6.0, body_h - 12.0, ui.roms_ui.sidebar_scroll, left_total);

    // -------------------------------------------------------------------------
    // 2. Right Pane: Rules Library (`同步规则`) OR Platform Subbar + Game List
    // -------------------------------------------------------------------------
    let pane_x = LEFT_W + 1.0;
    let pane_w = (w - pane_x).max(160.0);
    if showing_rules {
        draw_rules_pane(ui, p, app, dt, pane_x, pane_w, panel_none, in_pane, pop);
        return;
    }

    // 2a. Platform Filter Subbar (`L2`/`R2`).
    let sub_y = TOP_H;
    let sub_cy = sub_y + SUBBAR_H * 0.5;
    p.rect(
        pane_x,
        sub_y,
        pane_w,
        SUBBAR_H,
        0.0,
        alpha(pal.surface, if pal.dark { 0.45 } else { 0.58 }),
    );
    p.rect(pane_x, sub_y + SUBBAR_H - 1.0, pane_w, 1.0, 0.0, hairline(p));

    // Right-side summary count.
    let right_edge = pane_x + pane_w - LIST_PAD_X;
    let mut chips_right_limit = right_edge;
    if !app.roms.games.is_empty() {
        let count_lbl = T::ShelfCount.fmt(l, &[&app.roms.games.len().to_string()]);
        let cw = p.measure(&count_lbl, SMALL, Weight::Bold);
        p.text_right(&count_lbl, right_edge, sub_cy, SMALL, Weight::Bold, pal.faint);
        chips_right_limit = right_edge - cw - 8.0;
    }

    let mut cx = pane_x + LIST_PAD_X;
    let multi_plat = app.roms.platforms.len() > 1;
    if multi_plat {
        let l2_w = p.measure("L2", SMALL * 0.85, Weight::Bold) + 8.0;
        p.rect(cx, sub_cy - 9.0, l2_w, 18.0, 5.0, alpha(pal.on_surface, 0.12));
        p.text_center("L2", cx + l2_w * 0.5, sub_cy, SMALL * 0.82, Weight::Bold, pal.on_surface_variant);
        cx += l2_w + 6.0;
    }

    let r2_reserve = if multi_plat {
        p.measure("R2", SMALL * 0.85, Weight::Bold) + 14.0
    } else {
        0.0
    };
    let chip_avail_right = (chips_right_limit - r2_reserve).max(cx + 40.0);

    // Keep active platform pill visible by starting window near `platform_idx` when many platforms exist.
    let mut start_p = 0usize;
    if app.roms.platform_idx > 2 {
        start_p = app.roms.platform_idx.saturating_sub(2);
    }
    p.push_clip(Rect::new(cx, sub_y, (chip_avail_right - cx).max(0.0), SUBBAR_H));
    for pi in start_p..app.roms.platforms.len() {
        let key = app.roms.platforms[pi].as_deref();
        let (lbl, hue) = platform_label(app, key);
        let active = pi == app.roms.platform_idx;
        let pill_w = p.measure(lbl, SMALL, Weight::Bold) + 16.0;
        let pill_h = 24.0;
        if cx + pill_w > chip_avail_right + 1.0 && pi > app.roms.platform_idx {
            break;
        }
        let (bg, fg) = if active {
            (hue, ink_on(hue))
        } else {
            (alpha(pal.on_surface, 0.08), pal.on_surface_variant)
        };
        p.rect(cx, sub_cy - pill_h * 0.5, pill_w, pill_h, pill_h * 0.5, bg);
        p.text_center(lbl, cx + pill_w * 0.5, sub_cy, SMALL, Weight::Bold, fg);
        cx += pill_w + 6.0;
    }
    p.pop_clip();

    if multi_plat {
        let r2_w = p.measure("R2", SMALL * 0.85, Weight::Bold) + 8.0;
        let rx = cx.min(chip_avail_right + 2.0);
        if rx + r2_w <= chips_right_limit + 2.0 {
            p.rect(rx, sub_cy - 9.0, r2_w, 18.0, 5.0, alpha(pal.on_surface, 0.12));
            p.text_center("R2", rx + r2_w * 0.5, sub_cy, SMALL * 0.82, Weight::Bold, pal.on_surface_variant);
        }
    }

    // 2b. Optional active background job progress banner.
    let mut list_top = sub_y + SUBBAR_H;
    if let Some(job) = app.roms.active_job {
        let by = list_top;
        let bcy = by + BANNER_H * 0.5;
        p.rect(pane_x, by, pane_w, BANNER_H, 0.0, alpha(pal.primary, 0.12));
        p.rect(pane_x, by + BANNER_H - 1.0, pane_w, 1.0, 0.0, alpha(pal.primary, 0.25));
        icons::spinner(p, pane_x + LIST_PAD_X + 8.0, bcy, 6.5, 2.0, pal.primary);
        let msg = match job {
            RomsJobKind::SyncRules => T::RomsBannerSyncing.get(l).to_string(),
            RomsJobKind::Rematch => T::RomsBannerRematching.get(l).to_string(),
            RomsJobKind::FastScan | RomsJobKind::DeepScan => {
                if let Some(prog) = &app.roms.job_progress {
                    T::RomsBannerScanning.fmt(
                        l,
                        &[&prog.files_visited.to_string(), &prog.zips_inspected.to_string()],
                    )
                } else {
                    T::RomsFastScanStarted.get(l).to_string()
                }
            }
        };
        let fit = fit_line(p, &msg, (pane_w - LIST_PAD_X * 2.0 - 28.0).max(60.0), SMALL, Weight::Bold);
        p.text_mid(&fit, pane_x + LIST_PAD_X + 22.0, bcy, SMALL, Weight::Bold, pal.primary);
        list_top += BANNER_H;
    }

    // 2c. Scrollable Game List or Empty State (full height, no bottom hint bar).
    let list_bot = h.max(list_top + 1.0);
    let list_h = (list_bot - list_top).max(1.0);
    let card_x = pane_x + LIST_PAD_X;
    let card_w = (pane_w - LIST_PAD_X * 2.0).max(120.0);

    if app.roms.games.is_empty() {
        let cx = pane_x + pane_w * 0.5;
        let cy = list_top + list_h * 0.44;
        let unindexed = app
            .roms
            .active_card()
            .is_some_and(|c| c.online && !c.indexed)
            || (app.roms.active_card().is_none()
                && !app.roms.cards.is_empty()
                && app.roms.cards.iter().any(|c| c.online && !c.indexed));
        let (title_tok, hint_tok, icon) = if app.roms.rules.entries.is_empty() {
            (T::RomsEmptyNoRulesTitle, T::RomsEmptyNoRulesHint, Glyph::Download)
        } else if unindexed {
            (T::RomsEmptyUnindexedTitle, T::RomsEmptyUnindexedHint, Glyph::Storage)
        } else {
            (T::RomsEmptyNoMatchesTitle, T::RomsEmptyNoMatchesHint, Glyph::Search)
        };
        p.circle(cx, cy - 28.0, 26.0, alpha(pal.primary, 0.12));
        draw_glyph(p, icon, cx, cy - 28.0, 22.0, pal.primary, pal.surface);
        p.text_center(title_tok.get(l), cx, cy + 16.0, LABEL, Weight::Bold, pal.on_surface);
        let lines = p.wrap(hint_tok.get(l), (card_w - 24.0).max(120.0), CAPTION, Weight::Regular);
        for (li, line) in lines.iter().take(2).enumerate() {
            p.text_center(
                line,
                cx,
                cy + 46.0 + li as f32 * 22.0,
                CAPTION,
                Weight::Regular,
                pal.on_surface_variant,
            );
        }
    } else {
        let count = app.roms.games.len();
        let sel = app.roms.game_sel.min(count - 1);
        let focused_idx = (in_pane && panel_none).then_some(sel);
        let total_h = total_list_height(count, focused_idx) + LIST_PAD_Y * 2.0;
        let max_scroll = (total_h - list_h).max(0.0);
        if in_pane {
            let (fy, fh) = row_metrics(sel, focused_idx);
            let top = fy;
            let bot = fy + fh + LIST_PAD_Y * 2.0;
            if top < ui.roms_ui.list_target + 6.0 {
                ui.roms_ui.list_target = (top - 6.0).max(0.0);
            }
            if bot > ui.roms_ui.list_target + list_h - 6.0 {
                ui.roms_ui.list_target = (bot - list_h + 6.0).min(max_scroll);
            }
        }
        ui.roms_ui.list_target = ui.roms_ui.list_target.clamp(0.0, max_scroll);
        ui.roms_ui.list_scroll = approach(
            ui.roms_ui.list_scroll.min(max_scroll),
            ui.roms_ui.list_target,
            16.0,
            dt,
        );

        let mut batch_idle_color: Vec<(Texture2D, f32, f32)> = Vec::new();
        let mut batch_idle_gray: Vec<(Texture2D, f32, f32)> = Vec::new();
        let mut focused_tex: Option<(Texture2D, f32, f32, bool)> = None;
        let mut focus_ring_rect: Option<(f32, f32, f32, f32)> = None;

        p.push_clip(Rect::new(pane_x, list_top, pane_w, list_h));
        let mut ry = list_top + LIST_PAD_Y - ui.roms_ui.list_scroll;

        for (i, game) in app.roms.games.iter().enumerate() {
            let is_focused = focused_idx == Some(i);
            let rh = if is_focused { FOCUSED_ROW_H } else { ROW_H };
            if ry + rh < list_top - 4.0 {
                ry += rh + ROW_GAP;
                continue;
            }
            if ry > list_bot + 4.0 {
                break;
            }

            let is_offline = game.state == RomGameState::CardOffline;
            if is_focused {
                card(p, card_x, ry, card_w, rh, 12.0);
                focus_ring_rect = Some((card_x, ry, card_w, rh));
            } else {
                let row_bg = if pal.dark {
                    alpha(pal.surface, 0.72)
                } else {
                    alpha(pal.surface, 0.88)
                };
                p.rect(card_x, ry, card_w, rh, 10.0, row_bg);
            }

            // Icon lookup: prefer local installed icon, then Store art cache.
            let icon_s = if is_focused { ICON_FOCUSED } else { ICON_IDLE };
            let icon_r = if is_focused { 10.0 } else { 8.0 };
            let ix = card_x + 10.0;
            let iy = ry + (rh - icon_s) * 0.5;

            let local_tex = app
                .apps
                .iter()
                .find(|a| a.id() == game.id)
                .and_then(|pkg| pkg.icon_ref())
                .and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
            let tex = local_tex.or_else(|| {
                app.store
                    .art_path(game.device_icon_url.as_deref())
                    .and_then(|path| ui.art.get(path, Shape::Icon, app.time).map(|(t, _)| t))
            });

            if let Some(t) = tex {
                if is_focused {
                    focused_tex = Some((t, ix, iy, is_offline));
                } else if is_offline {
                    batch_idle_gray.push((t, ix, iy));
                } else {
                    batch_idle_color.push((t, ix, iy));
                }
            } else {
                let base = game_accent(game);
                let top = if is_offline {
                    super::glyphs::grayscale_color(mix(base, WHITE, 0.12))
                } else {
                    mix(base, WHITE, 0.14)
                };
                let bot = if is_offline {
                    super::glyphs::grayscale_color(mix(base, BLACK, 0.22))
                } else {
                    mix(base, BLACK, 0.20)
                };
                rounded_gradient(p, ix, iy, icon_s, icon_s, icon_r, top, bot);
                let init = initial_char(game.name_for(lc));
                p.text_center(
                    &init,
                    ix + icon_s * 0.5,
                    iy + icon_s * 0.5,
                    initial_font_size(icon_s),
                    Weight::Bold,
                    WHITE,
                );
            }

            let text_x = ix + icon_s + 12.0;
            let row_right = card_x + card_w - 12.0;
            let title = game.name_for(lc);
            let (plat_name, plat_col) = platform_label(app, game.platform.as_deref());
            let job_status = app.store.job_for_id(&game.id).map(|(_, st)| st);

            if is_focused {
                // Line 1: Bold title + crisp right-side action pill.
                let line1_y = ry + 26.0;
                let line2_y = ry + 54.0;
                let (action_lbl, action_bg, action_fg) = match game.state {
                    RomGameState::Installing => {
                        let pct = match job_status {
                            Some(JobStatus::Downloading(d, tot)) if tot > 0 => {
                                format!("{}%", JobStatus::percent(d, tot))
                            }
                            _ => T::RomsStateInstalling.get(l).to_string(),
                        };
                        (pct, rgb(BLUE), WHITE)
                    }
                    RomGameState::ReadyInstalled => (
                        format!("{} {}", chrome::glyph(app, "Start"), T::RomsActionPlay.get(l)),
                        rgb(GREEN),
                        WHITE,
                    ),
                    RomGameState::ReadyDirectLaunch => (
                        format!("{} {}", chrome::glyph(app, "Start"), T::RomsActionPlay.get(l)),
                        rgb(TEAL),
                        WHITE,
                    ),
                    RomGameState::NeedPrepare => (
                        format!("{} {}", chrome::glyph(app, "Start"), T::RomsActionPrepare.get(l)),
                        pal.primary,
                        pal.on_primary,
                    ),
                    RomGameState::CardOffline => (
                        T::RomsActionInsertCard.get(l).to_string(),
                        alpha(rgb(ORANGE), 0.18),
                        tone(p, rgb(ORANGE)),
                    ),
                    RomGameState::MissingSlots => (
                        T::RomsStateMissing.get(l).to_string(),
                        alpha(rgb(RED), 0.18),
                        tone(p, rgb(RED)),
                    ),
                };
                let pill_h = 24.0;
                let pill_w = p.measure(&action_lbl, SMALL, Weight::Bold) + 16.0;
                let pill_x = row_right - pill_w;
                p.rect(pill_x, line1_y - pill_h * 0.5, pill_w, pill_h, pill_h * 0.5, action_bg);
                p.text_center(&action_lbl, pill_x + pill_w * 0.5, line1_y, SMALL, Weight::Bold, action_fg);

                let title_room = (pill_x - text_x - 10.0).max(40.0);
                let title_fit = fit_line(p, title, title_room, LABEL, Weight::Bold);
                p.text_mid(&title_fit, text_x, line1_y, LABEL, Weight::Bold, pal.on_surface);

                // Line 2: platform pill + card name + relative path (or download progress bar).
                if let Some(status) = job_status {
                    let bar_w = (row_right - text_x).max(60.0);
                    let bar_h = 6.0;
                    p.rect(text_x, line2_y - bar_h * 0.5, bar_w, bar_h, 3.0, alpha(pal.on_surface, 0.12));
                    let frac = status.fraction().unwrap_or(0.25).clamp(0.05, 1.0);
                    p.rect(text_x, line2_y - bar_h * 0.5, bar_w * frac, bar_h, 3.0, pal.primary);
                } else {
                    let pw = p.measure(plat_name, SMALL * 0.88, Weight::Bold) + 10.0;
                    let ph = 18.0;
                    p.rect(text_x, line2_y - ph * 0.5, pw, ph, 4.0, alpha(plat_col, 0.16));
                    p.text_center(plat_name, text_x + pw * 0.5, line2_y, SMALL * 0.88, Weight::Bold, tone(p, plat_col));
                    let meta = if !game.missing_slot_names.is_empty() {
                        T::RomsMissingSlotsToast.fmt(l, &[&game.missing_slot_names.join(", ")])
                    } else if !game.primary_path.is_empty() {
                        format!("{} · {}", game.primary_card_name, game.primary_path)
                    } else {
                        game.primary_card_name.clone()
                    };
                    let mx = text_x + pw + 8.0;
                    let meta_fit = fit_line(p, &meta, (row_right - mx).max(40.0), SMALL, Weight::Regular);
                    p.text_mid(&meta_fit, mx, line2_y, SMALL, Weight::Regular, pal.on_surface_variant);
                }
            } else {
                // Compact unfocused row: title + short subline + right status chip.
                let (badge_txt, badge_col) = state_badge(game.state, l);
                let bw = p.measure(badge_txt, SMALL, Weight::Bold) + 14.0;
                let bh = 20.0;
                let bx = row_right - bw;
                let mid_y = ry + rh * 0.5;
                p.rect(bx, mid_y - bh * 0.5, bw, bh, bh * 0.5, alpha(badge_col, 0.15));
                p.text_center(badge_txt, bx + bw * 0.5, mid_y, SMALL, Weight::Bold, tone(p, badge_col));

                let room = (bx - text_x - 10.0).max(40.0);
                let title_fit = fit_line(p, title, room, CAPTION, Weight::Bold);
                p.text_mid(
                    &title_fit,
                    text_x,
                    ry + 20.0,
                    CAPTION,
                    Weight::Bold,
                    if is_offline { pal.on_surface_variant } else { pal.on_surface },
                );
                let sub = format!("{} · {}", plat_name, game.primary_card_name);
                let sub_fit = fit_line(p, &sub, room, SMALL, Weight::Regular);
                p.text_mid(&sub_fit, text_x, ry + 40.0, SMALL, Weight::Regular, pal.faint);
            }

            ry += rh + ROW_GAP;
        }

        // Batched GPU square icon passes (zero per-row shader thrash on Mali!).
        if !batch_idle_color.is_empty() {
            ui.art.draw_square_frames_batch(p, ICON_IDLE, 8.0, &batch_idle_color);
        }
        if !batch_idle_gray.is_empty() {
            ui.art.draw_square_frames_batch_styled(
                p,
                ICON_IDLE,
                8.0,
                &batch_idle_gray,
                0.85,
                Color { r: 220, g: 220, b: 220, a: 255 },
            );
        }
        if let Some((t, fx, fy, gray)) = focused_tex {
            ui.art.draw_square_frames_batch_styled(
                p,
                ICON_FOCUSED,
                10.0,
                &[(t, fx, fy)],
                if gray { 0.85 } else { 0.0 },
                if gray { Color { r: 220, g: 220, b: 220, a: 255 } } else { WHITE },
            );
        }
        if let Some((fx, fy, fw, fh)) = focus_ring_rect {
            tight_ring(p, fx, fy, fw, fh, 12.0, pop);
        }
        p.pop_clip();
        draw_scrollbar(p, w - 5.0, list_top + 6.0, list_h - 12.0, ui.roms_ui.list_scroll, total_h);
    }
}

fn rule_game_accent(game: &RomRuleGameSummary) -> Color {
    if let Some([r, g, b]) = game.rgb() {
        return Color { r, g, b, a: 255 };
    }
    if let Some(pl) = game.platform.as_deref().and_then(platform) {
        return rgb(pl.hue);
    }
    rgb(TEAL)
}

#[allow(clippy::too_many_arguments)]
fn draw_rules_pane(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    dt: f32,
    pane_x: f32,
    pane_w: f32,
    panel_none: bool,
    in_pane: bool,
    pop: f32,
) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let (w, h) = (p.w, p.h);

    // 1. Platform Filter Subbar (`L2`/`R2`) over all rulebook platforms.
    let sub_y = TOP_H;
    let sub_cy = sub_y + SUBBAR_H * 0.5;
    p.rect(
        pane_x,
        sub_y,
        pane_w,
        SUBBAR_H,
        0.0,
        alpha(pal.surface, if pal.dark { 0.45 } else { 0.58 }),
    );
    p.rect(pane_x, sub_y + SUBBAR_H - 1.0, pane_w, 1.0, 0.0, hairline(p));

    let right_edge = pane_x + pane_w - LIST_PAD_X;
    let mut chips_right_limit = right_edge;
    if !app.roms.rule_games.is_empty() {
        let count_lbl = T::ShelfCount.fmt(l, &[&app.roms.rule_games.len().to_string()]);
        let cw = p.measure(&count_lbl, SMALL, Weight::Bold);
        p.text_right(&count_lbl, right_edge, sub_cy, SMALL, Weight::Bold, pal.faint);
        chips_right_limit = right_edge - cw - 8.0;
    }

    let mut cx = pane_x + LIST_PAD_X;
    let multi_plat = app.roms.rule_platforms.len() > 1;
    if multi_plat {
        let l2_w = p.measure("L2", SMALL * 0.85, Weight::Bold) + 8.0;
        p.rect(cx, sub_cy - 9.0, l2_w, 18.0, 5.0, alpha(pal.on_surface, 0.12));
        p.text_center("L2", cx + l2_w * 0.5, sub_cy, SMALL * 0.82, Weight::Bold, pal.on_surface_variant);
        cx += l2_w + 6.0;
    }
    let r2_reserve = if multi_plat {
        p.measure("R2", SMALL * 0.85, Weight::Bold) + 14.0
    } else {
        0.0
    };
    let chip_avail_right = (chips_right_limit - r2_reserve).max(cx + 40.0);

    let start_p = app.roms.rule_platform_idx.saturating_sub(2);
    p.push_clip(Rect::new(cx, sub_y, (chip_avail_right - cx).max(0.0), SUBBAR_H));
    for pi in start_p..app.roms.rule_platforms.len() {
        let key = app.roms.rule_platforms[pi].as_deref();
        let (lbl, hue) = platform_label(app, key);
        let active = pi == app.roms.rule_platform_idx;
        let pill_w = p.measure(lbl, SMALL, Weight::Bold) + 16.0;
        let pill_h = 24.0;
        if cx + pill_w > chip_avail_right + 1.0 && pi > app.roms.rule_platform_idx {
            break;
        }
        let (bg, fg) = if active {
            (hue, ink_on(hue))
        } else {
            (alpha(pal.on_surface, 0.08), pal.on_surface_variant)
        };
        p.rect(cx, sub_cy - pill_h * 0.5, pill_w, pill_h, pill_h * 0.5, bg);
        p.text_center(lbl, cx + pill_w * 0.5, sub_cy, SMALL, Weight::Bold, fg);
        cx += pill_w + 6.0;
    }
    p.pop_clip();

    if multi_plat {
        let r2_w = p.measure("R2", SMALL * 0.85, Weight::Bold) + 8.0;
        let rx = cx.min(chip_avail_right + 2.0);
        if rx + r2_w <= chips_right_limit + 2.0 {
            p.rect(rx, sub_cy - 9.0, r2_w, 18.0, 5.0, alpha(pal.on_surface, 0.12));
            p.text_center("R2", rx + r2_w * 0.5, sub_cy, SMALL * 0.82, Weight::Bold, pal.on_surface_variant);
        }
    }

    // 2. Scrollable Rules Summary/Sync Card (Row 0) + Supported Games List (Rows 1..=N).
    let list_top = TOP_H + SUBBAR_H;
    let list_bot = h.max(list_top + 1.0);
    let list_h = (list_bot - list_top).max(1.0);
    let card_x = pane_x + LIST_PAD_X;
    let card_w = (pane_w - LIST_PAD_X * 2.0).max(120.0);

    let total_rows = 1 + app.roms.rule_games.len();
    let sel = app.roms.rule_sel.min(total_rows - 1);
    let focused_row = (in_pane && panel_none).then_some(sel);
    let row_h_of = |row_idx: usize| -> f32 {
        if row_idx == 0 {
            RULES_SYNC_CARD_H
        } else if focused_row == Some(row_idx) {
            FOCUSED_ROW_H
        } else {
            ROW_H
        }
    };
    let mut total_h = LIST_PAD_Y * 2.0;
    for i in 0..total_rows {
        total_h += row_h_of(i);
        if i + 1 < total_rows {
            total_h += ROW_GAP;
        }
    }
    let max_scroll = (total_h - list_h).max(0.0);
    if in_pane {
        let mut fy = 0.0f32;
        for i in 0..sel {
            fy += row_h_of(i) + ROW_GAP;
        }
        let fh = row_h_of(sel);
        let top = fy;
        let bot = fy + fh + LIST_PAD_Y * 2.0;
        if top < ui.roms_ui.list_target + 6.0 {
            ui.roms_ui.list_target = (top - 6.0).max(0.0);
        }
        if bot > ui.roms_ui.list_target + list_h - 6.0 {
            ui.roms_ui.list_target = (bot - list_h + 6.0).min(max_scroll);
        }
    }
    ui.roms_ui.list_target = ui.roms_ui.list_target.clamp(0.0, max_scroll);
    ui.roms_ui.list_scroll = approach(
        ui.roms_ui.list_scroll.min(max_scroll),
        ui.roms_ui.list_target,
        16.0,
        dt,
    );

    let mut batch_idle: Vec<(Texture2D, f32, f32)> = Vec::new();
    let mut focused_tex: Option<(Texture2D, f32, f32)> = None;
    let mut focus_ring_rect: Option<(f32, f32, f32, f32)> = None;

    p.push_clip(Rect::new(pane_x, list_top, pane_w, list_h));
    let mut ry = list_top + LIST_PAD_Y - ui.roms_ui.list_scroll;

    // Row 0: Rules Summary + Sync Now action card.
    {
        let rh = RULES_SYNC_CARD_H;
        let is_focused = focused_row == Some(0);
        if ry + rh >= list_top - 4.0 && ry <= list_bot + 4.0 {
            if is_focused {
                card(p, card_x, ry, card_w, rh, 12.0);
                focus_ring_rect = Some((card_x, ry, card_w, rh));
            } else {
                p.rect(
                    card_x,
                    ry,
                    card_w,
                    rh,
                    12.0,
                    if pal.dark { alpha(pal.primary, 0.12) } else { alpha(pal.primary, 0.08) },
                );
            }
            let syncing = app.roms.active_job == Some(RomsJobKind::SyncRules);
            let icon_cx = card_x + 28.0;
            let icon_cy = ry + rh * 0.5;
            p.circle(icon_cx, icon_cy, 18.0, alpha(pal.primary, 0.16));
            if syncing {
                icons::spinner(p, icon_cx, icon_cy, 9.0, 2.2, pal.primary);
            } else {
                draw_glyph(p, Glyph::Download, icon_cx, icon_cy, 17.0, pal.primary, pal.surface);
            }

            let btn_lbl = if syncing {
                T::RomsRulesSyncingBtn.get(l).to_string()
            } else {
                format!("{} {}", chrome::glyph(app, "A"), T::RomsRulesSyncBtn.get(l))
            };
            let btn_h = 26.0;
            let btn_w = p.measure(&btn_lbl, SMALL, Weight::Bold) + 18.0;
            let btn_x = card_x + card_w - 12.0 - btn_w;
            let line1_y = ry + 26.0;
            let line2_y = ry + 52.0;
            p.rect(
                btn_x,
                line1_y - btn_h * 0.5,
                btn_w,
                btn_h,
                btn_h * 0.5,
                if syncing { alpha(pal.primary, 0.25) } else { pal.primary },
            );
            p.text_center(
                &btn_lbl,
                btn_x + btn_w * 0.5,
                line1_y,
                SMALL,
                Weight::Bold,
                if syncing { pal.primary } else { pal.on_primary },
            );

            let tx = card_x + 56.0;
            let title_str = if app.roms.rules.rev > 0 {
                format!("{} · r{}", T::RomsRulesSyncNow.get(l), app.roms.rules.rev)
            } else {
                T::RomsRulesSyncNow.get(l).to_string()
            };
            let title_fit = fit_line(p, &title_str, (btn_x - tx - 10.0).max(40.0), LABEL, Weight::Bold);
            p.text_mid(&title_fit, tx, line1_y, LABEL, Weight::Bold, pal.on_surface);

            let summary = T::RomsRulesSummary.fmt(
                l,
                &[
                    &app.roms.rules.entries.len().to_string(),
                    &app.roms.rule_all_games.len().to_string(),
                    &app.roms.rule_direct_games.to_string(),
                ],
            );
            let sum_fit = fit_line(p, &summary, (card_x + card_w - 12.0 - tx).max(40.0), SMALL, Weight::Regular);
            p.text_mid(&sum_fit, tx, line2_y, SMALL, Weight::Regular, pal.on_surface_variant);
        }
        ry += rh + ROW_GAP;
    }

    if app.roms.rule_games.is_empty() {
        let cx = pane_x + pane_w * 0.5;
        let cy = (ry + 72.0).min(list_top + list_h * 0.65);
        p.text_center(T::RomsRulesEmpty.get(l), cx, cy, LABEL, Weight::Bold, pal.on_surface_variant);
    } else {
        for (gi, game) in app.roms.rule_games.iter().enumerate() {
            let row_idx = gi + 1;
            let is_focused = focused_row == Some(row_idx);
            let rh = if is_focused { FOCUSED_ROW_H } else { ROW_H };
            if ry + rh < list_top - 4.0 {
                ry += rh + ROW_GAP;
                continue;
            }
            if ry > list_bot + 4.0 {
                break;
            }
            if is_focused {
                card(p, card_x, ry, card_w, rh, 12.0);
                focus_ring_rect = Some((card_x, ry, card_w, rh));
            } else {
                p.rect(
                    card_x,
                    ry,
                    card_w,
                    rh,
                    10.0,
                    if pal.dark { alpha(pal.surface, 0.72) } else { alpha(pal.surface, 0.88) },
                );
            }

            let icon_s = if is_focused { ICON_FOCUSED } else { ICON_IDLE };
            let icon_r = if is_focused { 10.0 } else { 8.0 };
            let ix = card_x + 10.0;
            let iy = ry + (rh - icon_s) * 0.5;

            let local_tex = app
                .apps
                .iter()
                .find(|a| a.id() == game.id)
                .and_then(|pkg| pkg.icon_ref())
                .and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
            let tex = local_tex.or_else(|| {
                app.store
                    .art_path(game.device_icon_url.as_deref())
                    .and_then(|path| ui.art.get(path, Shape::Icon, app.time).map(|(t, _)| t))
            });
            if let Some(t) = tex {
                if is_focused {
                    focused_tex = Some((t, ix, iy));
                } else {
                    batch_idle.push((t, ix, iy));
                }
            } else {
                let base = rule_game_accent(game);
                rounded_gradient(p, ix, iy, icon_s, icon_s, icon_r, mix(base, WHITE, 0.14), mix(base, BLACK, 0.20));
                let init = initial_char(game.name_for(lc));
                p.text_center(
                    &init,
                    ix + icon_s * 0.5,
                    iy + icon_s * 0.5,
                    initial_font_size(icon_s),
                    Weight::Bold,
                    WHITE,
                );
            }

            let text_x = ix + icon_s + 12.0;
            let row_right = card_x + card_w - 12.0;
            let title = game.name_for(lc);
            let (plat_name, plat_col) = platform_label(app, game.platform.as_deref());
            let slots_lbl = T::RomsRulesSlots.fmt(l, &[&game.slot_count.to_string()]);

            let mut badge_right = row_right;
            if game.matched {
                let lbl = T::RomsRulesMatchedTag.get(l);
                let bw = p.measure(lbl, SMALL, Weight::Bold) + 14.0;
                let bh = 20.0;
                let bx = badge_right - bw;
                let by = if is_focused { ry + 26.0 } else { ry + rh * 0.5 };
                p.rect(bx, by - bh * 0.5, bw, bh, bh * 0.5, alpha(rgb(GREEN), 0.16));
                p.text_center(lbl, bx + bw * 0.5, by, SMALL, Weight::Bold, tone(p, rgb(GREEN)));
                badge_right = bx - 6.0;
            } else if game.can_direct_launch {
                let lbl = T::RomsRulesDirectTag.get(l);
                let bw = p.measure(lbl, SMALL, Weight::Bold) + 14.0;
                let bh = 20.0;
                let bx = badge_right - bw;
                let by = if is_focused { ry + 26.0 } else { ry + rh * 0.5 };
                p.rect(bx, by - bh * 0.5, bw, bh, bh * 0.5, alpha(rgb(TEAL), 0.15));
                p.text_center(lbl, bx + bw * 0.5, by, SMALL, Weight::Bold, tone(p, rgb(TEAL)));
                badge_right = bx - 6.0;
            }

            let room = (badge_right - text_x - 8.0).max(40.0);
            if is_focused {
                let line1_y = ry + 26.0;
                let line2_y = ry + 54.0;
                let title_fit = fit_line(p, title, room, LABEL, Weight::Bold);
                p.text_mid(&title_fit, text_x, line1_y, LABEL, Weight::Bold, pal.on_surface);

                let pw = p.measure(plat_name, SMALL * 0.88, Weight::Bold) + 10.0;
                let ph = 18.0;
                p.rect(text_x, line2_y - ph * 0.5, pw, ph, 4.0, alpha(plat_col, 0.16));
                p.text_center(plat_name, text_x + pw * 0.5, line2_y, SMALL * 0.88, Weight::Bold, tone(p, plat_col));
                let meta = if game.can_direct_launch {
                    format!("{slots_lbl} · {}", T::RomsRulesDirectTag.get(l))
                } else {
                    slots_lbl
                };
                let mx = text_x + pw + 8.0;
                let meta_fit = fit_line(p, &meta, (row_right - mx).max(40.0), SMALL, Weight::Regular);
                p.text_mid(&meta_fit, mx, line2_y, SMALL, Weight::Regular, pal.on_surface_variant);
            } else {
                let title_fit = fit_line(p, title, room, CAPTION, Weight::Bold);
                p.text_mid(&title_fit, text_x, ry + 20.0, CAPTION, Weight::Bold, pal.on_surface);
                let sub = format!("{plat_name} · {slots_lbl}");
                let sub_fit = fit_line(p, &sub, room, SMALL, Weight::Regular);
                p.text_mid(&sub_fit, text_x, ry + 40.0, SMALL, Weight::Regular, pal.faint);
            }

            ry += rh + ROW_GAP;
        }
    }

    if !batch_idle.is_empty() {
        ui.art.draw_square_frames_batch(p, ICON_IDLE, 8.0, &batch_idle);
    }
    if let Some((t, fx, fy)) = focused_tex {
        ui.art.draw_square_frames_batch(p, ICON_FOCUSED, 10.0, &[(t, fx, fy)]);
    }
    if let Some((fx, fy, fw, fh)) = focus_ring_rect {
        tight_ring(p, fx, fy, fw, fh, 12.0, pop);
    }
    p.pop_clip();
    draw_scrollbar(p, w - 5.0, list_top + 6.0, list_h - 12.0, ui.roms_ui.list_scroll, total_h);
}
