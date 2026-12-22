//! Switch-style split-pane `我的 ROM` (`Page::Roms`) UI for 640×480 (`ZOOM = 1.5`):
//! - Left sidebar (`176 px`): `最近游玩`, multi-card list (online `●` + offline `○`
//!   cards with matched counts), and a single `工具` (`Tools`) menu entry.
//! - Right pane (`463 px`):
//!   - Game scope (`最近游玩` / `全部存储卡` / card): `L2`/`R2` platform filter bar,
//!     optional live scan/sync banner, and clean cover-art icon grid (`A` = details,
//!     `Start` = play, zero redundant button-prompt text clutter).
//!   - `工具` menu: 3 big one-tap action cards (`快速扫描`, `深度扫描`, `同步规则`).

use super::art::Shape;
use super::chrome::TOP_H;
use super::glyphs::{
    card, draw_scrollbar, glyph as draw_glyph, hairline, ink_on, pop_at, rounded_gradient,
    tight_ring, tone, Glyph, BLACK, BLUE, CAPTION, GREEN, LABEL, ORANGE, RED, SMALL, TEAL, WHITE,
};
use super::{approach, fit_line, initial_font_size, Ui};
use crate::app::roms::{RomsJobKind, RomsScope, RomsSidebarItem, RomsToolAction};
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
const LIST_PAD_Y: f32 = 12.0;
const GRID_GAP_X: f32 = 12.0;
const GRID_GAP_Y: f32 = 12.0;
const GRID_TITLE_H: f32 = 26.0;
const TOOL_CARD_H: f32 = 78.0;
const TOOL_CARD_GAP: f32 = 10.0;

#[derive(Default)]
pub struct RomsUi {
    pub sidebar_scroll: f32,
    pub list_scroll: f32,
    pub list_target: f32,
    pub dense_list_y: f32,
    pub dense_list_target: f32,
    last_scope: RomsScope,
    last_platform_idx: usize,
    last_filter_tags: u32,
    last_showing_tools: bool,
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
    for tok in [T::RomsRecentTitle, T::RomsAllCards, T::RomsGroupTools] {
        p.prewarm_text(tok.get(l), CAPTION, Weight::Bold);
    }
    if app.roms.showing_tools_pane() {
        for tok in [
            T::RomsToolFastScan,
            T::RomsToolDeepScan,
            T::RomsToolSyncRules,
        ] {
            p.prewarm_text(tok.get(l), LABEL, Weight::Bold);
        }
        for tok in [T::RomsToolRunBtn, T::RomsRulesSyncBtn] {
            p.prewarm_text(tok.get(l), SMALL, Weight::Bold);
        }
    } else if app.roms.games.is_empty() {
        for tok in [
            T::StoreNoMatch,
            T::RomsEmptyRecentTitle,
            T::RomsEmptyUnindexedTitle,
            T::RomsEmptyNoRulesTitle,
            T::RomsEmptyNoMatchesTitle,
        ] {
            p.prewarm_text(tok.get(l), LABEL, Weight::Bold);
        }
    } else {
        let cols = app.roms.grid_cols.get().max(1);
        let start = ((app.roms.game_sel / cols) * cols).min(app.roms.games.len());
        let end = (start + cols * 2).min(app.roms.games.len());
        for g in &app.roms.games[start..end] {
            let name = g.name_for(lc);
            p.prewarm_text(name, CAPTION, Weight::Bold);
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

fn initial_char(name: &str) -> String {
    name.chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "R".into())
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

    let showing_tools = app.roms.showing_tools_pane();
    if ui.roms_ui.last_scope != app.roms.active_scope
        || ui.roms_ui.last_platform_idx != app.roms.platform_idx
        || ui.roms_ui.last_filter_tags != app.roms.filter_tags
        || ui.roms_ui.last_showing_tools != showing_tools
    {
        ui.roms_ui.last_scope = app.roms.active_scope.clone();
        ui.roms_ui.last_platform_idx = app.roms.platform_idx;
        ui.roms_ui.last_filter_tags = app.roms.filter_tags;
        ui.roms_ui.last_showing_tools = showing_tools;
        ui.roms_ui.list_scroll = 0.0;
        ui.roms_ui.list_target = 0.0;
    }
    ui.roms_ui.last_moved = app.roms.moved;

    // -------------------------------------------------------------------------
    // 1. Left Sidebar (Recent + Cards + single Tools menu)
    // -------------------------------------------------------------------------
    let rail_bg = if pal.dark { alpha(WHITE, 0.03) } else { alpha(BLACK, 0.028) };
    p.rect(0.0, TOP_H, LEFT_W, body_h, 0.0, rail_bg);
    p.rect(LEFT_W, TOP_H, 1.0, body_h, 0.0, hairline(p));

    let sidebar_items = app.roms.sidebar_items();
    let cards_start_idx = 1usize; // index 0 = Recent, index 1 = AllCards, 2.. = individual cards
    let tools_start_idx = 2 + app.roms.cards.len();
    let mut left_focus_y = 8.0f32;
    let mut left_total = 8.0f32;
    for (i, _) in sidebar_items.iter().enumerate() {
        if i == cards_start_idx {
            left_total += 8.0 + LEFT_GROUP_H;
        } else if i == tools_start_idx {
            left_total += 12.0;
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

    for (i, item) in sidebar_items.iter().copied().enumerate() {
        if i == cards_start_idx {
            p.rect(14.0, y + 4.0, LEFT_W - 28.0, 1.0, 0.0, alpha(pal.on_surface, 0.08));
            y += 8.0;
            p.text_mid(
                T::RomsGroupCards.get(l),
                14.0,
                y + LEFT_GROUP_H * 0.52,
                SMALL,
                Weight::Bold,
                pal.faint,
            );
            y += LEFT_GROUP_H;
        } else if i == tools_start_idx {
            p.rect(14.0, y + 6.0, LEFT_W - 28.0, 1.0, 0.0, alpha(pal.on_surface, 0.08));
            y += 12.0;
        }

        let is_selected_scope = if showing_tools {
            item == RomsSidebarItem::Tools
        } else {
            match item {
                RomsSidebarItem::Recent => app.roms.active_scope == RomsScope::Recent,
                RomsSidebarItem::AllCards => app.roms.active_scope == RomsScope::AllCards,
                RomsSidebarItem::Card(ci) => app
                    .roms
                    .cards
                    .get(ci)
                    .is_some_and(|c| app.roms.active_card_volume() == Some(c.volume_key.as_str())),
                RomsSidebarItem::Tools => false,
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
                RomsSidebarItem::Recent => {
                    let ic = if active_style { pal.primary } else { tone(p, rgb(ORANGE)) };
                    draw_glyph(p, Glyph::Clock, rx + 18.0, cy, 14.5, ic, pal.surface);
                    let count_str = app.roms.recent_games_count.to_string();
                    let cw = p.measure(&count_str, SMALL, Weight::Bold);
                    let lbl = fit_line(
                        p,
                        T::RomsRecentTitle.get(l),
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
                    if app.roms.recent_games_count > 0 {
                        p.text_right(
                            &count_str,
                            rx + rw - 8.0,
                            cy,
                            SMALL,
                            Weight::Bold,
                            if active_style { pal.primary } else { pal.faint },
                        );
                    }
                }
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
                RomsSidebarItem::Tools => {
                    let spinning = app.roms.busy();
                    let ic = if active_style { pal.primary } else { tone(p, rgb(0x2f8fe0)) };
                    if spinning {
                        icons::spinner(p, rx + 18.0, cy, 7.0, 2.0, pal.primary);
                    } else {
                        draw_glyph(p, Glyph::Gear, rx + 18.0, cy, 14.5, ic, pal.surface);
                    }
                    let right_tag = (app.roms.rules.rev > 0).then(|| format!("r{}", app.roms.rules.rev));
                    let right_w = right_tag
                        .as_deref()
                        .map_or(0.0, |t| p.measure(t, SMALL, Weight::Regular) + 8.0);
                    let wt = if active_style { Weight::Bold } else { Weight::Regular };
                    let lbl = fit_line(
                        p,
                        T::RomsGroupTools.get(l),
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
    // 2. Right Pane: Tools (`工具`) OR Platform Subbar + Game List
    // -------------------------------------------------------------------------
    let pane_x = LEFT_W + 1.0;
    let pane_w = (w - pane_x).max(160.0);
    if showing_tools {
        draw_tools_pane(p, app, pane_x, pane_w, panel_none, in_pane, pop);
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
    let list_top = draw_job_banner(p, app, pane_x, pane_w, sub_y + SUBBAR_H);

    // 2c. Scrollable Game List or Empty State (full height, no bottom hint bar).
    let list_bot = h.max(list_top + 1.0);
    let list_h = (list_bot - list_top).max(1.0);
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
        let (title_tok, hint_tok, icon) = if app.roms.filter_tags != 0 {
            (T::StoreNoMatch, T::HomeNoMatchHint, Glyph::Filter)
        } else if app.roms.active_scope == RomsScope::Recent {
            (T::RomsEmptyRecentTitle, T::RomsEmptyRecentHint, Glyph::Clock)
        } else if app.roms.rules.entries.is_empty() {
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
        let avail_w = (pane_w - LIST_PAD_X * 2.0).max(120.0);
        let cols = app.roms.cols_pref.clamp(3, 5);
        app.roms.grid_cols.set(cols);
        let gap_x = if cols >= 5 { 10.0 } else { GRID_GAP_X };
        let title_sz = if cols >= 5 { SMALL } else { CAPTION };
        let tile_s = ((avail_w - (cols - 1) as f32 * gap_x) / cols as f32).floor().max(64.0);
        let grid_w = cols as f32 * tile_s + (cols - 1) as f32 * gap_x;
        let x0 = pane_x + ((pane_w - grid_w) * 0.5).floor();
        let cell_h = tile_s + GRID_TITLE_H;
        let row_step = cell_h + GRID_GAP_Y;
        let total_rows = count.div_ceil(cols);
        let total_h = LIST_PAD_Y * 2.0 + total_rows as f32 * cell_h + total_rows.saturating_sub(1) as f32 * GRID_GAP_Y;
        let max_scroll = (total_h - list_h).max(0.0);

        let sel = app.roms.game_sel.min(count - 1);
        let focused_idx = (in_pane && panel_none).then_some(sel);
        if in_pane {
            let sel_row = sel / cols;
            let row_top = sel_row as f32 * row_step;
            let row_bot = row_top + cell_h + LIST_PAD_Y * 2.0;
            if row_top < ui.roms_ui.list_target + 6.0 {
                ui.roms_ui.list_target = (row_top - 6.0).max(0.0);
            }
            if row_bot > ui.roms_ui.list_target + list_h - 6.0 {
                ui.roms_ui.list_target = (row_bot - list_h + 6.0).min(max_scroll);
            }
        }
        ui.roms_ui.list_target = ui.roms_ui.list_target.clamp(0.0, max_scroll);
        ui.roms_ui.list_scroll = approach(
            ui.roms_ui.list_scroll.min(max_scroll),
            ui.roms_ui.list_target,
            16.0,
            dt,
        );

        let tile_r = (tile_s * 0.11).clamp(10.0, 16.0);
        let first_row = ((ui.roms_ui.list_scroll - LIST_PAD_Y) / row_step).floor().max(0.0) as usize;
        let vis_rows = (list_h / row_step).ceil() as usize + 2;
        let last_row = (first_row + vis_rows).min(total_rows);

        let mut batch_color: Vec<(Texture2D, f32, f32)> = Vec::new();
        let mut batch_gray: Vec<(Texture2D, f32, f32)> = Vec::new();
        let mut focused_tex: Option<(Texture2D, f32, f32, f32, f32, bool)> = None;
        let mut badges: Vec<(f32, f32, f32, RomGameState, Option<JobStatus>)> = Vec::new();
        let mut focus_ring_rect: Option<(f32, f32, f32, f32, f32)> = None;

        p.push_clip(Rect::new(pane_x, list_top, pane_w, list_h));

        for row in first_row..last_row {
            let row_y = list_top + LIST_PAD_Y + row as f32 * row_step - ui.roms_ui.list_scroll;
            if row_y + cell_h < list_top - 8.0 || row_y > list_bot + 8.0 {
                continue;
            }
            for col in 0..cols {
                let i = row * cols + col;
                if i >= count {
                    break;
                }
                let game = &app.roms.games[i];
                let is_focused = focused_idx == Some(i);
                let is_offline = game.state == RomGameState::CardOffline;
                let grow = if is_focused { pop * 3.0 } else { 0.0 };
                let s = tile_s + grow * 2.0;
                let tx = x0 + col as f32 * (tile_s + gap_x) - grow;
                let ty = row_y - grow;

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
                    if is_focused && grow > 0.1 {
                        focused_tex = Some((t, tx, ty, s, tile_r + grow * 0.15, is_offline));
                    } else if is_offline {
                        batch_gray.push((t, tx, ty));
                    } else {
                        batch_color.push((t, tx, ty));
                    }
                } else {
                    let base = game_accent(game);
                    let top_c = if is_offline {
                        super::glyphs::grayscale_color(mix(base, WHITE, 0.12))
                    } else {
                        mix(base, WHITE, 0.14)
                    };
                    let bot_c = if is_offline {
                        super::glyphs::grayscale_color(mix(base, BLACK, 0.22))
                    } else {
                        mix(base, BLACK, 0.20)
                    };
                    rounded_gradient(p, tx, ty, s, s, tile_r, top_c, bot_c);
                    let init = initial_char(game.name_for(lc));
                    p.text_center(
                        &init,
                        tx + s * 0.5,
                        ty + s * 0.5,
                        initial_font_size(s),
                        Weight::Bold,
                        WHITE,
                    );
                }

                let job_status = app.store.job_for_id(&game.id).map(|(_, st)| st);
                if game.state != RomGameState::ReadyInstalled || job_status.is_some() {
                    badges.push((tx, ty, s, game.state, job_status));
                }

                let title = game.name_for(lc);
                let wt = if is_focused { Weight::Bold } else { Weight::Regular };
                let title_fit = fit_line(p, title, tile_s + 4.0, title_sz, wt);
                let title_col = if is_focused {
                    pal.on_surface
                } else if is_offline {
                    pal.faint
                } else {
                    pal.on_surface_variant
                };
                p.text_center(
                    &title_fit,
                    x0 + col as f32 * (tile_s + gap_x) + tile_s * 0.5,
                    row_y + tile_s + 15.0,
                    title_sz,
                    wt,
                    title_col,
                );

                if is_focused {
                    focus_ring_rect = Some((tx, ty, s, s, tile_r + grow * 0.15));
                }
            }
        }

        // Batched GPU square icon passes (zero per-tile shader thrash on Mali!).
        if !batch_color.is_empty() {
            ui.art.draw_square_frames_batch(p, tile_s, tile_r, &batch_color);
        }
        if !batch_gray.is_empty() {
            ui.art.draw_square_frames_batch_styled(
                p,
                tile_s,
                tile_r,
                &batch_gray,
                0.85,
                Color { r: 220, g: 220, b: 220, a: 255 },
            );
        }
        if let Some((t, fx, fy, fs, fr, gray)) = focused_tex {
            ui.art.draw_square_frames_batch_styled(
                p,
                fs,
                fr,
                &[(t, fx, fy)],
                if gray { 0.85 } else { 0.0 },
                if gray { Color { r: 220, g: 220, b: 220, a: 255 } } else { WHITE },
            );
        }

        // Minimal corner overlays only for non-ready states (no Start/A button clutter).
        for (tx, ty, s, state, job_status) in badges {
            if let Some(status) = job_status {
                let pad = 8.0;
                let bar_h = 6.0;
                let bar_w = (s - pad * 2.0).max(24.0);
                let by = ty + s - pad - bar_h;
                p.rect(tx + pad, by, bar_w, bar_h, 3.0, alpha(BLACK, 0.55));
                let frac = status.fraction().unwrap_or(0.25).clamp(0.08, 1.0);
                p.rect(tx + pad, by, bar_w * frac, bar_h, 3.0, rgb(BLUE));
            } else {
                match state {
                    RomGameState::NeedPrepare => {
                        let r = 11.0;
                        let cx = tx + s - r - 6.0;
                        let cy = ty + s - r - 6.0;
                        p.circle(cx, cy, r, alpha(BLACK, 0.62));
                        draw_glyph(p, Glyph::Download, cx, cy, 12.5, WHITE, BLACK);
                    }
                    RomGameState::ReadyDirectLaunch => {
                        let lbl = T::RomsStateDirect.get(l);
                        let ph = 18.0;
                        let pw = p.measure(lbl, SMALL * 0.84, Weight::Bold) + 10.0;
                        let bx = tx + s - pw - 6.0;
                        let by = ty + s - ph - 6.0;
                        p.rect(bx, by, pw, ph, ph * 0.5, alpha(BLACK, 0.64));
                        p.text_center(lbl, bx + pw * 0.5, by + ph * 0.5, SMALL * 0.84, Weight::Bold, rgb(0x5eead4));
                    }
                    RomGameState::CardOffline => {
                        let lbl = T::RomsStateOffline.get(l);
                        let ph = 18.0;
                        let pw = p.measure(lbl, SMALL * 0.84, Weight::Bold) + 10.0;
                        let bx = tx + s - pw - 6.0;
                        let by = ty + s - ph - 6.0;
                        p.rect(bx, by, pw, ph, ph * 0.5, alpha(BLACK, 0.68));
                        p.text_center(lbl, bx + pw * 0.5, by + ph * 0.5, SMALL * 0.84, Weight::Bold, rgb(ORANGE));
                    }
                    RomGameState::MissingSlots => {
                        let lbl = T::RomsStateMissing.get(l);
                        let ph = 18.0;
                        let pw = p.measure(lbl, SMALL * 0.84, Weight::Bold) + 10.0;
                        let bx = tx + s - pw - 6.0;
                        let by = ty + s - ph - 6.0;
                        p.rect(bx, by, pw, ph, ph * 0.5, alpha(BLACK, 0.68));
                        p.text_center(lbl, bx + pw * 0.5, by + ph * 0.5, SMALL * 0.84, Weight::Bold, rgb(RED));
                    }
                    RomGameState::Installing => {
                        let r = 11.0;
                        let cx = tx + s - r - 6.0;
                        let cy = ty + s - r - 6.0;
                        p.circle(cx, cy, r, alpha(BLACK, 0.62));
                        icons::spinner(p, cx, cy, 5.5, 1.8, WHITE);
                    }
                    RomGameState::ReadyInstalled => {}
                }
            }
        }

        if let Some((fx, fy, fw, fh, fr)) = focus_ring_rect {
            tight_ring(p, fx, fy, fw, fh, fr, pop);
        }
        p.pop_clip();
        draw_scrollbar(p, w - 5.0, list_top + 6.0, list_h - 12.0, ui.roms_ui.list_scroll, total_h);
    }
}

fn draw_job_banner(p: &mut Painter, app: &App, pane_x: f32, pane_w: f32, top_y: f32) -> f32 {
    let Some(job) = app.roms.active_job else {
        return top_y;
    };
    let pal = p.colors();
    let l = app.lang();
    let bcy = top_y + BANNER_H * 0.5;
    p.rect(pane_x, top_y, pane_w, BANNER_H, 0.0, alpha(pal.primary, 0.12));
    p.rect(pane_x, top_y + BANNER_H - 1.0, pane_w, 1.0, 0.0, alpha(pal.primary, 0.25));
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
            } else if job == RomsJobKind::DeepScan {
                T::RomsDeepScanStarted.get(l).to_string()
            } else {
                T::RomsFastScanStarted.get(l).to_string()
            }
        }
    };
    let fit = fit_line(p, &msg, (pane_w - LIST_PAD_X * 2.0 - 28.0).max(60.0), SMALL, Weight::Bold);
    p.text_mid(&fit, pane_x + LIST_PAD_X + 22.0, bcy, SMALL, Weight::Bold, pal.primary);
    top_y + BANNER_H
}

fn draw_tools_pane(
    p: &mut Painter,
    app: &App,
    pane_x: f32,
    pane_w: f32,
    panel_none: bool,
    in_pane: bool,
    pop: f32,
) {
    let pal = p.colors();
    let l = app.lang();

    // 1. Header bar (`工具`).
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
    p.text_mid(
        T::RomsGroupTools.get(l),
        pane_x + LIST_PAD_X,
        sub_cy,
        CAPTION,
        Weight::Bold,
        pal.on_surface,
    );
    if app.roms.rules.rev > 0 {
        let rev_lbl = format!("r{}", app.roms.rules.rev);
        p.text_right(
            &rev_lbl,
            pane_x + pane_w - LIST_PAD_X,
            sub_cy,
            SMALL,
            Weight::Bold,
            pal.faint,
        );
    }

    // 2. Optional active background job progress banner.
    let content_top = draw_job_banner(p, app, pane_x, pane_w, sub_y + SUBBAR_H);

    // 3. Three one-tap action cards (`快速扫描`, `深度扫描`, `同步规则`).
    let card_x = pane_x + LIST_PAD_X;
    let card_w = (pane_w - LIST_PAD_X * 2.0).max(140.0);
    let mut ry = content_top + LIST_PAD_Y + 4.0;

    let rules_desc = if app.roms.rules.entries.is_empty() {
        T::RomsToolSyncRulesEmptyDesc.get(l).to_string()
    } else {
        T::RomsToolSyncRulesDesc.fmt(
            l,
            &[
                &app.roms.rules.entries.len().to_string(),
                &app.roms.rule_unique_games.to_string(),
                &app.roms.rules.rev.to_string(),
            ],
        )
    };

    let sel = app.roms.tool_sel.min(RomsToolAction::ALL.len() - 1);
    for (idx, action) in RomsToolAction::ALL.iter().copied().enumerate() {
        let is_focused = in_pane && panel_none && idx == sel;
        let rh = TOOL_CARD_H;
        let (icon, hue, title, desc, running, idle_btn, busy_btn) = match action {
            RomsToolAction::FastScan => (
                Glyph::Search,
                0x2fae78,
                T::RomsToolFastScan.get(l),
                T::RomsToolFastScanDesc.get(l).to_string(),
                app.roms.active_job == Some(RomsJobKind::FastScan),
                T::RomsToolRunBtn.get(l),
                T::RomsToolRunningBtn.get(l),
            ),
            RomsToolAction::DeepScan => (
                Glyph::Chip,
                0x7b61d9,
                T::RomsToolDeepScan.get(l),
                T::RomsToolDeepScanDesc.get(l).to_string(),
                app.roms.active_job == Some(RomsJobKind::DeepScan),
                T::RomsToolRunBtn.get(l),
                T::RomsToolRunningBtn.get(l),
            ),
            RomsToolAction::SyncRules => (
                Glyph::Download,
                0x2f8fe0,
                T::RomsToolSyncRules.get(l),
                rules_desc.clone(),
                app.roms.active_job == Some(RomsJobKind::SyncRules),
                T::RomsRulesSyncBtn.get(l),
                T::RomsRulesSyncingBtn.get(l),
            ),
        };

        if is_focused {
            card(p, card_x, ry, card_w, rh, 12.0);
        } else {
            p.rect(
                card_x,
                ry,
                card_w,
                rh,
                12.0,
                if pal.dark { alpha(pal.surface, 0.78) } else { alpha(pal.surface, 0.90) },
            );
        }

        let accent = rgb(hue);
        let icon_cx = card_x + 30.0;
        let icon_cy = ry + rh * 0.5;
        p.circle(icon_cx, icon_cy, 19.0, alpha(accent, 0.16));
        if running {
            icons::spinner(p, icon_cx, icon_cy, 9.0, 2.2, tone(p, accent));
        } else {
            draw_glyph(p, icon, icon_cx, icon_cy, 17.5, tone(p, accent), pal.surface);
        }

        let btn_lbl = if running { busy_btn } else { idle_btn };
        let btn_h = 26.0;
        let btn_w = p.measure(btn_lbl, SMALL, Weight::Bold) + 18.0;
        let btn_x = card_x + card_w - 12.0 - btn_w;
        let line1_y = ry + 27.0;
        let line2_y = ry + 54.0;
        let (btn_bg, btn_fg) = if running {
            (alpha(accent, 0.22), tone(p, accent))
        } else if is_focused {
            (accent, ink_on(accent))
        } else {
            (alpha(pal.on_surface, 0.08), pal.on_surface_variant)
        };
        p.rect(btn_x, line1_y - btn_h * 0.5, btn_w, btn_h, btn_h * 0.5, btn_bg);
        p.text_center(btn_lbl, btn_x + btn_w * 0.5, line1_y, SMALL, Weight::Bold, btn_fg);

        let tx = card_x + 60.0;
        let title_fit = fit_line(p, title, (btn_x - tx - 10.0).max(40.0), LABEL, Weight::Bold);
        p.text_mid(&title_fit, tx, line1_y, LABEL, Weight::Bold, pal.on_surface);

        let desc_fit = fit_line(p, &desc, (card_x + card_w - 12.0 - tx).max(40.0), SMALL, Weight::Regular);
        p.text_mid(&desc_fit, tx, line2_y, SMALL, Weight::Regular, pal.on_surface_variant);

        if is_focused {
            tight_ring(p, card_x, ry, card_w, rh, 12.0, pop);
        }
        ry += rh + TOOL_CARD_GAP;
    }
}
