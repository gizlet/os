//! Switch-style split-pane `我的 ROM` (`Page::Roms`) UI for 640×480 (`ZOOM = 1.5`):
//! - Left sidebar (`176 px`): `最近游玩`, multi-card list (online `●` + offline `○`
//!   cards with matched counts), and a single `工具` (`Tools`) menu entry.
//! - Right pane (`463 px`):
//!   - Game scope (`最近游玩` / `全部存储卡` / card): `L2`/`R2` platform filter bar,
//!     optional live scan/sync banner, and clean cover-art icon grid (`A` = details,
//!     `Start` = play, zero redundant button-prompt text clutter).
//!   - `工具` menu: 3 big one-tap action cards (`快速扫描`, `深度扫描`, `同步规则`).

use super::art::FrameDraw;
use super::chrome::{self, BAND_H, TOP_H};
use super::glyphs::{
    badge, card, draw_download_overlay, draw_scrollbar, draw_unplayable_overlay, ease_out,
    ease_out_back, glyph as draw_glyph, grayscale_color, hairline, ink_on, pop_at, ring,
    rounded_gradient, tight_ring, tone, Badge, Glyph, UnplayableOverlayKind, BLACK, BLUE,
    CAPTION, GREEN, INK, LABEL, ORANGE, RED, SMALL, TEAL, TITLE, WHITE,
};
use super::{approach, fit_line, initial_font_size, Ui};
use crate::app::roms::{
    RomsEmptyAction, RomsJobKind, RomsJobStage, RomsScope, RomsSidebarItem, RomsToolAction,
    ROMS_CELEBRATE_HOLD, ROMS_REVEAL_DUR,
};
use crate::app::{App, Drawer, ResolvedRomArt};
use crate::assets::platform;
use crate::i18n::T;
use gizlet_base::settings::{Language, RomCoverSource};
use gizlet_packages::local_assets::{ScanPhase, ScanProgress};
use gizlet_packages::rom_catalog::{RomGameRow, RomGameState};
use gizlet_packages::rom_index::RomIndexSource;
use rayui::ffi::{Color, Texture2D};
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

/// Formats live two-phase scan progress (`IndexingFiles` -> `Matching`) consistently
/// across the welcome cover, empty hero, banner, and bottom caption.
pub(crate) fn format_scan_progress(prog: &ScanProgress, welcome: bool, l: Language) -> String {
    match prog.phase {
        ScanPhase::IndexingFiles => {
            let files = prog.files_visited.to_string();
            if welcome {
                T::RomsWelcomeScanStep.fmt(l, &[&files])
            } else {
                T::RomsBannerScanning.fmt(l, &[&files])
            }
        }
        ScanPhase::Matching => {
            let total = prog.files_total.max(prog.files_visited);
            let checked = prog.files_checked.min(total);
            let checked_s = checked.to_string();
            let total_s = total.to_string();
            let found_s = prog.matches_found.to_string();
            if welcome {
                T::RomsWelcomeMatchStep.fmt(l, &[&checked_s, &total_s, &found_s])
            } else {
                T::RomsBannerMatching.fmt(l, &[&checked_s, &total_s, &found_s])
            }
        }
    }
}

/// Formats the active ROM job's 4-stage status string consistently across the welcome cover,
/// empty-state hero, top job banner, and bottom scene caption.
pub(crate) fn format_active_job_status(app: &App, l: Language) -> String {
    format_active_job_status_for(app, false, l)
}

pub(crate) fn format_active_job_status_for(app: &App, welcome: bool, l: Language) -> String {
    if let Some(stage) = &app.roms.job_stage {
        return match stage {
            RomsJobStage::SyncIndex => {
                if welcome {
                    T::RomsStageSyncIndex.get(l).to_string()
                } else {
                    T::RomsBannerSyncIndex.get(l).to_string()
                }
            }
            RomsJobStage::ScanCard { files_visited } => {
                let f = files_visited.to_string();
                if welcome {
                    T::RomsStageScanCard.fmt(l, &[&f])
                } else {
                    T::RomsBannerScanning.fmt(l, &[&f])
                }
            }
            RomsJobStage::MatchRoms {
                checked,
                total,
                found,
            } => {
                let c = (*checked).min(*total).to_string();
                let t = total.to_string();
                let f = found.to_string();
                if welcome {
                    T::RomsStageMatchRoms.fmt(l, &[&c, &t, &f])
                } else {
                    T::RomsBannerMatching.fmt(l, &[&c, &t, &f])
                }
            }
            RomsJobStage::MaterializeShells { done, total } => {
                let d = (*done).min(*total).to_string();
                let t = total.to_string();
                if welcome {
                    T::RomsStageMaterialize.fmt(l, &[&d, &t])
                } else {
                    T::RomsBannerMaterialize.fmt(l, &[&d, &t])
                }
            }
        };
    }
    if let Some(prog) = &app.roms.job_progress {
        return format_scan_progress(prog, welcome, l);
    }
    match app.roms.active_job {
        Some(RomsJobKind::AutoInit) => T::RomsStageSyncIndex.get(l).to_string(),
        Some(RomsJobKind::UpdateIndex) => T::RomsBannerSyncIndex.get(l).to_string(),
        Some(RomsJobKind::DeepScan) => T::RomsDeepScanStarted.get(l).to_string(),
        Some(RomsJobKind::FastScan) => T::RomsFastScanStarted.get(l).to_string(),
        None => T::RomsToolRunningBtn.get(l).to_string(),
    }
}

const LEFT_W: f32 = 176.0;
const LEFT_ROW_H: f32 = 38.0;
const LEFT_GROUP_H: f32 = 24.0;
const SUBBAR_H: f32 = 40.0;
const BANNER_H: f32 = 32.0;
const LIST_PAD_X: f32 = 14.0;
const LIST_PAD_Y: f32 = 12.0;
const GRID_GAP: f32 = 6.0;
const TILE_R: f32 = 4.0;
const UNPLAYABLE_TINT: Color = rgb(0xb8b8b8);

/// Dwell duration (seconds) before starting muted local preview video on the focused ROM tile.
const VIDEO_DWELL_SECONDS: f64 = 0.55;

#[derive(Default)]
pub struct RomsUi {
    pub sidebar_scroll: f32,
    pub list_scroll: f32,
    pub list_target: f32,
    pub tools_scroll: f32,
    pub tools_target: f32,
    pub dense_list_y: f32,
    pub dense_list_target: f32,
    pub picker_list_y: f32,
    pub picker_list_target: f32,
    last_scope: RomsScope,
    last_platform_idx: usize,
    last_filter_tags: u32,
    last_showing_tools: bool,
    last_moved: f64,
    focus_dwell_id: Option<String>,
    focus_dwell_since: f64,
}

impl RomsUi {
    pub fn scrolling(&self) -> bool {
        (self.list_scroll - self.list_target).abs() > 2.0
            || (self.tools_scroll - self.tools_target).abs() > 2.0
    }

    pub fn moving(&self, now: f64, app: &App) -> bool {
        if app.in_rom_match_picker() {
            (self.picker_list_y - self.picker_list_target).abs() > 0.25
        } else if app.in_roms_list() {
            (self.dense_list_y - self.dense_list_target).abs() > 0.25
                || app.roms.busy()
                || app.roms.is_loading_disk()
        } else {
            let waiting_video_dwell = app.settings.rom_local_videos
                && app.roms.in_content
                && !app.roms.showing_tools_pane()
                && app.redesign.drawer == Drawer::None
                && app.dialog.is_none()
                && self.focus_dwell_id.is_some()
                && (now - self.focus_dwell_since) < (VIDEO_DWELL_SECONDS + 0.05)
                && app
                    .roms
                    .focused_game()
                    .is_some_and(|g| app.resolve_rom_video(g).is_some());
            (self.list_scroll - self.list_target).abs() > 0.25
                || (self.tools_scroll - self.tools_target).abs() > 0.25
                || now - app.roms.moved < 0.24
                || waiting_video_dwell
                || app.roms.busy()
                || app.roms.is_loading_disk()
                || app.roms_welcome_animating()
        }
    }
}

fn grid_tile_size(p_w: f32, cols: usize) -> f32 {
    let pane_w = (p_w - (LEFT_W + 1.0)).max(160.0);
    let avail_w = (pane_w - LIST_PAD_X * 2.0).max(120.0);
    let cols = cols.clamp(3, 5);
    ((avail_w - (cols - 1) as f32 * GRID_GAP) / cols as f32)
        .floor()
        .min(148.0)
        .max(64.0)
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
    for tok in [T::RomsAllCards, T::RomsManualTab, T::RomsGroupTools] {
        p.prewarm_text(tok.get(l), CAPTION, Weight::Bold);
    }
    if app.roms.showing_tools_pane() {
        for tok in [
            T::RomsToolUpdateIndex,
            T::RomsToolFastScan,
            T::RomsToolDeepScan,
            T::RomsToolImportSaves,
            T::RomsToolCoverSource,
            T::RomsToolLocalVideos,
            T::RomsToolClearOffline,
        ] {
            p.prewarm_text(tok.get(l), LABEL, Weight::Bold);
        }
    } else if app.roms_in_welcome_cover() || app.roms.games.is_empty() {
        p.prewarm_text(T::NavRoms.get(l), TITLE, Weight::Bold);
        p.prewarm_text("TF · ROM GIZLET A B", SMALL, Weight::Bold);
        for tok in [
            T::StoreNoMatch,
            T::RomsEmptyInitTitle,
            T::RomsEmptyOfflineTitle,
            T::RomsEmptyUnindexedTitle,
            T::RomsEmptyNoRulesTitle,
            T::RomsEmptyNoMatchesTitle,
            T::RomsManualEmptyTitle,
        ] {
            p.prewarm_text(tok.get(l), LABEL, Weight::Bold);
        }
        for tok in [
            T::RomsEmptyInitBtn,
            T::RomsEmptyScanCardBtn,
            T::RomsEmptyRescanBtn,
            T::RomsEmptyClearFilterBtn,
            T::RomsEmptyRemoveOfflineBtn,
            T::RomsManualAddTile,
            T::RomsManualEmptyDesc,
            T::RomsAutoInitSyncing,
            T::RomsEmptyCancelHint,
            T::RomsWelcomeSubtitle,
            T::RomsWelcomeSyncStep,
            T::RomsWelcomeScanStep,
            T::RomsWelcomeMatchStep,
            T::RomsBannerScanning,
            T::RomsBannerMatching,
            T::RomsWelcomeDoneBadge,
            T::RomsWelcomeDoneEmpty,
            T::RomsWelcomeCardInserted,
            T::RomsWelcomeFootHint,
        ] {
            p.prewarm_text(tok.get(l), CAPTION, Weight::Bold);
            p.prewarm_text(tok.get(l), SMALL, Weight::Bold);
            p.prewarm_text(tok.get(l), SMALL, Weight::Regular);
        }
    } else if !app.roms.games.is_empty() {
        // Prewarm visible placeholder initials at the exact tile font bucket so scrolling
        // while covers download never triggers cold glyph rebuilds (caption HEADLINE/LABEL
        // text is already prewarmed by `prewarm_visible_text`).
        let cols = app.roms.cols_pref.clamp(3, 5);
        let tile = grid_tile_size(p.w, cols);
        let init_sz = initial_font_size(tile);
        let len = app.roms.games.len();
        let sel = app.roms.game_sel.min(len - 1);
        let focus_row = sel / cols;
        let start = focus_row.saturating_sub(1) * cols;
        let end = ((focus_row + 4) * cols).min(len);
        for g in &app.roms.games[start..end] {
            if app.resolve_rom_art(g).is_none() {
                p.prewarm_text(&initial_char(g.name_for(lc)), init_sz, Weight::Bold);
            }
        }
    }
}

fn platform_label(app: &App, key: Option<&str>) -> (std::borrow::Cow<'static, str>, Color) {
    let l = app.lang();
    let lc = app.lang_code();
    match key {
        None => (std::borrow::Cow::Borrowed(T::StoreKindAll.get(l)), rgb(TEAL)),
        Some(k) => {
            let reg = gizlet_base::platforms::current();
            if let Some(entry) = reg.resolve(k) {
                let hue = entry
                    .color_hex()
                    .or_else(|| platform(k).map(|pl| pl.hue))
                    .unwrap_or(0x4f7bd9);
                return (std::borrow::Cow::Owned(entry.display_name(lc).to_owned()), rgb(hue));
            }
            if let Some(pl) = platform(k) {
                return (std::borrow::Cow::Borrowed(pl.display_name(l)), rgb(pl.hue));
            }
            (
                std::borrow::Cow::Borrowed(match k {
                    "portmaster" => "PortMaster",
                    "other" => {
                        if l == gizlet_base::settings::Language::En {
                            "Other"
                        } else {
                            "其他"
                        }
                    }
                    _ => "ROM",
                }),
                rgb(0x4f7bd9),
            )
        }
    }
}

fn game_accent(game: &RomGameRow) -> Color {
    if let Some([r, g, b]) = game.rgb() {
        return Color { r, g, b, a: 255 };
    }
    if let Some(plat) = game.platform.as_deref() {
        if let Some(hex) = gizlet_base::platforms::current().color_hex(plat) {
            return rgb(hex);
        }
        if let Some(pl) = platform(plat) {
            return rgb(pl.hue);
        }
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
    if app.roms_in_welcome_cover() {
        if let Some(cel) = app.roms_celebrate_elapsed().filter(|&e| e >= ROMS_CELEBRATE_HOLD) {
            // Beat 4: slide the split library in smoothly underneath while lifting & fading the cover.
            let t = ease_out(((cel - ROMS_CELEBRATE_HOLD) / ROMS_REVEAL_DUR).clamp(0.0, 1.0) as f32);
            draw_split_library(ui, p, app, dt, t);
            draw_welcome_cover(p, app, 1.0 - t, -24.0 * t);
        } else {
            draw_welcome_cover(p, app, 1.0, 0.0);
        }
        return;
    }
    draw_split_library(ui, p, app, dt, 1.0);
}

fn draw_split_library(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, reveal_t: f32) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let (w, h) = (p.w, p.h);
    let body_bot = (h - BAND_H).max(TOP_H + 1.0);
    let body_h = (body_bot - TOP_H).max(1.0);
    let panel_none = app.redesign.drawer == Drawer::None
        && !app.redesign.top_nav_focused
        && !app.redesign.sub_nav_focused;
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
        ui.art.clear_pending_remote();
    }
    ui.roms_ui.last_moved = app.roms.moved;

    // -------------------------------------------------------------------------
    // 1. Left Sidebar (`全部 ROM` + `存储卡` group + `工具`)
    // -------------------------------------------------------------------------
    let prev_ox = p.origin.0;
    let prev_op = p.opacity;
    p.origin.0 = prev_ox - LEFT_W * (1.0 - reveal_t);
    p.opacity = prev_op * reveal_t;
    let rail_bg = if pal.dark { alpha(WHITE, 0.03) } else { alpha(BLACK, 0.028) };
    p.rect(0.0, TOP_H, LEFT_W, h - TOP_H, 0.0, rail_bg);
    p.rect(LEFT_W, TOP_H, 1.0, h - TOP_H, 0.0, hairline(p));

    let sidebar_items = app.roms.sidebar_items();
    let has_cards = !app.roms.cards.is_empty();
    let cards_start_idx = 1usize; // 0 = All ROMs, 1.. = individual storage cards
    let manual_start_idx = 1 + app.roms.cards.len();
    let mut left_focus_y = 8.0f32;
    let mut left_total = 8.0f32;
    for (i, _) in sidebar_items.iter().enumerate() {
        if has_cards && i == cards_start_idx {
            left_total += 8.0 + LEFT_GROUP_H;
        } else if i == manual_start_idx {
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
        if has_cards && i == cards_start_idx {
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
        } else if i == manual_start_idx {
            p.rect(14.0, y + 6.0, LEFT_W - 28.0, 1.0, 0.0, alpha(pal.on_surface, 0.08));
            y += 12.0;
        }

        let is_selected_scope = if showing_tools {
            item == RomsSidebarItem::Tools
        } else {
            match item {
                RomsSidebarItem::AllCards => app.roms.active_scope == RomsScope::AllCards,
                RomsSidebarItem::Card(ci) => app
                    .roms
                    .cards
                    .get(ci)
                    .is_some_and(|c| app.roms.active_card_volume() == Some(c.volume_key.as_str())),
                RomsSidebarItem::Manual => app.roms.active_scope == RomsScope::Manual,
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
                RomsSidebarItem::AllCards => {
                    let ic = if active_style { pal.primary } else { tone(p, rgb(TEAL)) };
                    draw_glyph(p, Glyph::Gamepad, rx + 18.0, cy, 14.5, ic, pal.surface);
                    let count_str = app.roms.all_cards_games_count().to_string();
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

                        let card_count = app.roms.card_games_count(&card.volume_key);
                        let show_unindexed = card.online && !card.indexed && card_count == 0;
                        let right_text = if show_unindexed {
                            T::RomsCardUnindexed.get(l).to_string()
                        } else {
                            card_count.to_string()
                        };
                        let right_col = if show_unindexed {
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
                RomsSidebarItem::Manual => {
                    let ic = if active_style { pal.primary } else { tone(p, rgb(BLUE)) };
                    p.text_center("＋", rx + 18.0, cy - 0.5, CAPTION, Weight::Bold, ic);
                    let count_str = app.roms.manual_games_count().to_string();
                    let cw = p.measure(&count_str, SMALL, Weight::Bold);
                    let wt = if active_style { Weight::Bold } else { Weight::Regular };
                    let lbl = fit_line(
                        p,
                        T::RomsManualTab.get(l),
                        (rw - 34.0 - cw - 12.0).max(32.0),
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
                    p.text_right(
                        &count_str,
                        rx + rw - 8.0,
                        cy,
                        SMALL,
                        Weight::Bold,
                        if active_style { pal.primary } else { pal.faint },
                    );
                }
                RomsSidebarItem::Tools => {
                    let spinning = app.roms.busy();
                    let ic = if active_style { pal.primary } else { tone(p, rgb(0x2f8fe0)) };
                    if spinning {
                        icons::spinner(p, rx + 18.0, cy, 7.0, 2.0, pal.primary);
                    } else {
                        draw_glyph(p, Glyph::Gear, rx + 18.0, cy, 14.5, ic, pal.surface);
                    }
                    let right_tag = (!app.roms.index_version.is_empty())
                        .then(|| format!("v{}", app.roms.index_version));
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
    p.origin.0 = prev_ox;
    p.opacity = prev_op * reveal_t;

    // -------------------------------------------------------------------------
    // 2. Right Pane: Tools (`工具`) OR Platform Subbar + Game List
    // -------------------------------------------------------------------------
    let pane_x = LEFT_W + 1.0;
    let pane_w = (w - pane_x).max(160.0);
    if showing_tools {
        ui.video.stop();
        ui.roms_ui.focus_dwell_id = None;
        draw_tools_pane(ui, p, app, dt, pane_x, pane_w, panel_none, in_pane, pop);
        p.opacity = prev_op;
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
    let sub_focused = app.redesign.drawer == Drawer::None
        && app.redesign.sub_nav_focused
        && !app.redesign.top_nav_focused;
    let sub_pop = pop_at(app.time, app.redesign.sub_nav_moved);
    let mut sub_focus_rect: Option<(f32, f32, f32, f32)> = None;
    p.push_clip(Rect::new(cx, sub_y, (chip_avail_right - cx).max(0.0), SUBBAR_H));
    for pi in start_p..app.roms.platforms.len() {
        let key = app.roms.platforms[pi].as_deref();
        let (lbl, hue) = platform_label(app, key);
        let active = pi == app.roms.platform_idx;
        let pill_w = p.measure(&lbl, SMALL, Weight::Bold) + 16.0;
        let pill_h = 24.0;
        if cx + pill_w > chip_avail_right + 1.0 && pi > app.roms.platform_idx {
            break;
        }
        let (bg, fg) = if active {
            (hue, ink_on(hue))
        } else {
            (alpha(pal.on_surface, 0.08), pal.on_surface_variant)
        };
        let py = sub_cy - pill_h * 0.5;
        p.rect(cx, py, pill_w, pill_h, pill_h * 0.5, bg);
        if active && sub_focused {
            sub_focus_rect = Some((cx, py, pill_w, pill_h));
        }
        p.text_center(&lbl, cx + pill_w * 0.5, sub_cy, SMALL, Weight::Bold, fg);
        cx += pill_w + 6.0;
    }
    p.pop_clip();
    if let Some((fx, fy, fw, fh)) = sub_focus_rect {
        let r = fh * 0.5;
        let out = 2.5 + sub_pop * 1.2;
        p.outline(fx - out, fy - out, fw + out * 2.0, fh + out * 2.0, r + out, 2.2, pal.primary);
        p.outline(fx - 1.0, fy - 1.0, fw + 2.0, fh + 2.0, r + 1.0, 1.5, pal.surface);
    }

    if multi_plat {
        let r2_w = p.measure("R2", SMALL * 0.85, Weight::Bold) + 8.0;
        let rx = cx.min(chip_avail_right + 2.0);
        if rx + r2_w <= chips_right_limit + 2.0 {
            p.rect(rx, sub_cy - 9.0, r2_w, 18.0, 5.0, alpha(pal.on_surface, 0.12));
            p.text_center("R2", rx + r2_w * 0.5, sub_cy, SMALL * 0.82, Weight::Bold, pal.on_surface_variant);
        }
    }

    // 2b. Optional active background job progress banner, or offline-card removal hint
    // when browsing cached games on an unplugged card (omitted on empty-state hero cards
    // which render progress or the removal button inline without shifting layout).
    let list_top = if app.roms.games.is_empty() {
        sub_y + SUBBAR_H
    } else if app.roms.active_job.is_some() {
        draw_job_banner(p, app, pane_x, pane_w, sub_y + SUBBAR_H)
    } else {
        draw_offline_card_banner(p, app, pane_x, pane_w, sub_y + SUBBAR_H)
    };

    // 2c. Scrollable Icon Grid (matches Home & Store grids: pure square artwork, no labels
    // under tiles, focused tile info shown in the shared bottom frosted Caption Band).
    let list_bot = body_bot.max(list_top + 1.0);
    let list_h = (list_bot - list_top).max(1.0);

    if app.roms.games.is_empty() {
        ui.video.stop();
        ui.roms_ui.focus_dwell_id = None;
        draw_empty_hero(p, app, pane_x, pane_w, list_top, list_h, panel_none, in_pane, pop);
    } else {
        let has_add_tile = app.roms.showing_manual_scope();
        let tile_offset = usize::from(has_add_tile);
        let count = app.roms.grid_tile_count();
        let cols = app.roms.cols_pref.clamp(3, 5);
        app.roms.grid_cols.set(cols);
        let tile = grid_tile_size(w, cols);
        let init_sz = initial_font_size(tile);
        let stride = tile + GRID_GAP;
        let grid_w = cols as f32 * tile + (cols - 1) as f32 * GRID_GAP;
        let x0 = (pane_x + (pane_w - grid_w) * 0.5).round();
        let grid_top = list_top + LIST_PAD_Y;
        let bottom = list_bot - 16.0;
        let total_rows = count.div_ceil(cols);
        let total_end = grid_top + total_rows as f32 * tile + total_rows.saturating_sub(1) as f32 * GRID_GAP;
        let max_scroll = (total_end - bottom).max(0.0);

        let sel = app.roms.game_sel.min(count - 1);
        let show_ring = in_pane && panel_none;
        if in_pane {
            let sel_row = sel / cols;
            let fy = grid_top + sel_row as f32 * stride;
            if fy - ui.roms_ui.list_target < grid_top {
                ui.roms_ui.list_target = fy - grid_top;
            }
            if fy + tile - ui.roms_ui.list_target > bottom {
                ui.roms_ui.list_target = fy + tile - bottom;
            }
        }
        ui.roms_ui.list_target = ui.roms_ui.list_target.clamp(0.0, max_scroll);
        ui.roms_ui.list_scroll = approach(
            ui.roms_ui.list_scroll.min(max_scroll),
            ui.roms_ui.list_target,
            15.0,
            dt,
        );
        let scroll = ui.roms_ui.list_scroll;

        let draw_add_tile = |p: &mut Painter, x: f32, y: f32, s: f32, focused: bool| {
            let accent = rgb(BLUE);
            let bg = alpha(accent, if focused { 0.24 } else { 0.13 });
            p.rect(x, y, s, s, TILE_R, bg);
            p.outline(x, y, s, s, TILE_R, 1.8, alpha(accent, if focused { 0.9 } else { 0.55 }));
            p.text_center("＋", x + s * 0.5, y + s * 0.42, init_sz * 0.85, Weight::Bold, tone(p, accent));
            let lbl = fit_line(p, T::RomsManualAddTile.get(l), (s - 10.0).max(24.0), SMALL, Weight::Bold);
            p.text_center(&lbl, x + s * 0.5, y + s * 0.74, SMALL, Weight::Bold, pal.on_surface);
        };

        // Local-only artwork resolution: zero remote Store icon downloads in the ROM grid.
        let tile_art = |ui: &mut Ui, game: &RomGameRow, visible: bool| -> Option<(Texture2D, bool)> {
            match app.resolve_rom_art(game)? {
                ResolvedRomArt::LocalBoxArt { vol_root, path } => ui
                    .art
                    .request_rom_boxart(&vol_root, &path, visible, app.time)
                    .map(|t| (t, true)),
                ResolvedRomArt::AppIcon { path, stamp } => ui
                    .art
                    .request_icon(&path, stamp, visible, app.time)
                    .map(|t| (t, false)),
            }
        };

        let draw_placeholder = |p: &mut Painter, game: &RomGameRow, x: f32, y: f32, s: f32, gray: bool| {
            let base = if gray { grayscale_color(game_accent(game)) } else { game_accent(game) };
            let top_c = mix(base, WHITE, 0.14);
            let bot_c = mix(base, BLACK, 0.22);
            rounded_gradient(p, x, y, s, s, TILE_R, top_c, bot_c);
            let init = initial_char(game.name_for(lc));
            p.text_center(&init, x + s * 0.5, y + s * 0.5, init_sz, Weight::Bold, WHITE);
        };

        let draw_overlays = |p: &mut Painter, game: &RomGameRow, x: f32, y: f32, s: f32| {
            if let Some((_, status)) = app.store.job_for_id(&game.id) {
                draw_download_overlay(p, x, y, s, TILE_R, status);
                return;
            }
            match game.state {
                RomGameState::CardOffline => {
                    draw_unplayable_overlay(p, x, y, s, TILE_R, UnplayableOverlayKind::OfflineCard);
                }
                RomGameState::MissingSlots => {
                    draw_unplayable_overlay(p, x, y, s, TILE_R, UnplayableOverlayKind::MissingAsset);
                }
                RomGameState::NeedPrepare => {
                    let rim = if p.colors().dark { alpha(INK, 0.9) } else { WHITE };
                    let (cx, cy) = (x + s - 16.0, y + 16.0);
                    p.circle(cx, cy, 11.0, rim);
                    p.circle(cx, cy, 9.0, rgb(BLUE));
                    draw_glyph(p, Glyph::Download, cx, cy, 11.0, WHITE, rgb(BLUE));
                }
                RomGameState::Installing => {
                    let rim = if p.colors().dark { alpha(INK, 0.9) } else { WHITE };
                    let (cx, cy) = (x + s - 16.0, y + 16.0);
                    p.circle(cx, cy, 11.0, rim);
                    p.circle(cx, cy, 9.0, rgb(BLUE));
                    icons::spinner(p, cx, cy, 5.0, 1.8, WHITE);
                }
                RomGameState::ReadyInstalled => {
                    if app.store.update_for(&game.id).is_some() {
                        badge(p, x + s - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
                    }
                }
                RomGameState::ReadyDirectLaunch => {}
            }
        };

        struct VisibleRomTile {
            gi: usize,
            x: f32,
            y: f32,
            art: Option<(Texture2D, bool)>,
            unplayable: bool,
        }
        let mut batch_color: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(24);
        let mut batch_gray: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(8);
        let mut visible_unfocused: Vec<VisibleRomTile> = Vec::with_capacity(24);

        p.push_clip(Rect::new(pane_x, list_top, pane_w, (h - list_top).max(1.0)));

        // Visit only visible rows plus a 1-above / 2-below prefetch band instead of
        // scanning the entire library every frame.
        let vis_first_row = (((list_top + scroll - grid_top - tile) / stride).floor().max(0.0) as usize)
            .min(total_rows);
        let vis_last_row = (((h + scroll - grid_top) / stride).ceil().max(0.0) as usize).min(total_rows);
        let pref_first_row = vis_first_row.saturating_sub(1);
        let pref_last_row = (vis_last_row + 2).min(total_rows);
        let range_start = (pref_first_row * cols).min(count);
        let range_end = (pref_last_row * cols).min(count);

        for i in range_start..range_end {
            let x = x0 + (i % cols) as f32 * stride;
            let y = grid_top + (i / cols) as f32 * stride - scroll;
            if has_add_tile && i == 0 {
                if y < h && y + tile > list_top && !(show_ring && sel == 0) {
                    draw_add_tile(p, x, y, tile, false);
                }
                continue;
            }
            let gi = i - tile_offset;
            let game = &app.roms.games[gi];
            if y >= h || y + tile <= list_top {
                let _ = tile_art(ui, game, false);
                continue;
            }
            if show_ring && i == sel {
                continue;
            }
            let unplayable = matches!(game.state, RomGameState::CardOffline | RomGameState::MissingSlots)
                && app.store.job_for_id(&game.id).is_none();
            let art = tile_art(ui, game, true);
            if let Some((t, false)) = art.filter(|(t, _)| t.id != 0) {
                if unplayable {
                    batch_gray.push((t, x, y));
                } else {
                    batch_color.push((t, x, y));
                }
            }
            visible_unfocused.push(VisibleRomTile { gi, x, y, art, unplayable });
        }

        if !batch_color.is_empty() {
            ui.art.draw_square_frames_batch(p, tile, TILE_R, &batch_color);
        }
        if !batch_gray.is_empty() {
            ui.art.draw_square_frames_batch_styled(p, tile, TILE_R, &batch_gray, 1.0, UNPLAYABLE_TINT);
        }
        for VisibleRomTile { gi, x, y, art, unplayable } in visible_unfocused {
            let game = &app.roms.games[gi];
            match art {
                Some((t, true)) if t.id != 0 => {
                    ui.art.draw_box_art_tile(
                        p,
                        t,
                        x,
                        y,
                        tile,
                        TILE_R,
                        game_accent(game),
                        if unplayable { 1.0 } else { 0.0 },
                        if unplayable { UNPLAYABLE_TINT } else { WHITE },
                    );
                }
                Some((t, false)) if t.id != 0 => {}
                _ => {
                    draw_placeholder(p, game, x, y, tile, unplayable);
                }
            }
            draw_overlays(p, game, x, y, tile);
        }

        let mut video_active_this_frame = false;
        if show_ring {
            let grow = 8.0f32;
            let s = tile + grow;
            let x = x0 + (sel % cols) as f32 * stride - grow * 0.5;
            let y = grid_top + (sel / cols) as f32 * stride - grow * 0.5 - scroll;
            if has_add_tile && sel == 0 {
                ui.roms_ui.focus_dwell_id = None;
                if y <= h + 20.0 && y + s >= list_top - 20.0 {
                    draw_add_tile(p, x, y, s, true);
                    ring(p, x, y, s, s, TILE_R, pop);
                }
            } else if let Some(game) = app.roms.games.get(sel - tile_offset) {
                if ui.roms_ui.focus_dwell_id.as_deref() != Some(game.id.as_str()) {
                    ui.roms_ui.focus_dwell_id = Some(game.id.clone());
                    ui.roms_ui.focus_dwell_since = app.time;
                    ui.video.stop();
                }
                let dwell_video_tex = if app.settings.rom_local_videos
                    && !ui.roms_ui.scrolling()
                    && app.dialog.is_none()
                    && app.keyboard.is_none()
                    && (app.time - ui.roms_ui.focus_dwell_since) >= VIDEO_DWELL_SECONDS
                {
                    if let Some((vol_root, vpath)) = app.resolve_rom_video(game) {
                        video_active_this_frame = true;
                        ui.video.ensure_local(&vol_root, &vpath);
                        ui.video.texture_for(&vpath)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if y <= h + 20.0 && y + s >= list_top - 20.0 {
                    let unplayable = matches!(game.state, RomGameState::CardOffline | RomGameState::MissingSlots)
                        && app.store.job_for_id(&game.id).is_none();
                    let art = tile_art(ui, game, true);
                    let opaque = dwell_video_tex.is_some()
                        || art.is_none_or(|(t, is_box)| is_box || t.id == 0 || ui.art.is_opaque(t.id));
                    if opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    if let Some(vtex) = dwell_video_tex.filter(|t| t.id != 0) {
                        ui.art.draw_box_art_tile(
                            p,
                            vtex,
                            x,
                            y,
                            s,
                            TILE_R,
                            game_accent(game),
                            0.0,
                            WHITE,
                        );
                        // Subtle corner live-preview indicator dot.
                        p.circle(x + 12.0, y + 12.0, 5.5, alpha(BLACK, 0.55));
                        p.circle(x + 12.0, y + 12.0, 3.0, rgb(GREEN));
                    } else if let Some((t, true)) = art.filter(|(t, _)| t.id != 0) {
                        ui.art.draw_box_art_tile(
                            p,
                            t,
                            x,
                            y,
                            s,
                            TILE_R,
                            game_accent(game),
                            if unplayable { 1.0 } else { 0.0 },
                            if unplayable { UNPLAYABLE_TINT } else { WHITE },
                        );
                    } else if let Some((t, false)) = art.filter(|(t, _)| t.id != 0) {
                        let border = if pal.dark { (0.09, 1.0) } else { (0.08, 0.0) };
                        ui.art.draw_frame_styled(
                            p,
                            t,
                            FrameDraw {
                                x,
                                y,
                                w: s,
                                h: s,
                                radius: TILE_R,
                                scrim: false,
                                tint: if unplayable { UNPLAYABLE_TINT } else { WHITE },
                                window: None,
                                parallax_x: 0.0,
                                zoom: 1.0,
                                border: Some(border),
                            },
                            if unplayable { 1.0 } else { 0.0 },
                        );
                    } else {
                        draw_placeholder(p, game, x, y, s, unplayable);
                    }
                    draw_overlays(p, game, x, y, s);
                    ring(p, x, y, s, s, TILE_R, pop);
                }
            }
        } else {
            ui.roms_ui.focus_dwell_id = None;
        }
        if !video_active_this_frame {
            ui.video.stop();
        }
        p.pop_clip();
        draw_scrollbar(p, w - 6.0, list_top + 8.0, (list_h - 16.0).max(20.0), scroll, (total_end - list_top).max(1.0));
    }
    p.opacity = prev_op;
}

/// Full-stage (sidebar-free) Plan B welcome cover for first-time uninitialized `我的 ROM`.
/// Pure `ShapeAtlas` + 4-vertex SDF `ring` geometry (0 texture decodes, 0 FBO bakes, <0.2 ms/frame).
fn draw_welcome_cover(p: &mut Painter, app: &App, cover_alpha: f32, y_shift: f32) {
    if cover_alpha <= 0.01 {
        return;
    }
    let pal = p.colors();
    let l = app.lang();
    let now = app.time;
    let ent = ease_out(((now - app.roms.welcome_entered_at).max(0.0) as f32) / 0.42);
    let before_op = p.opacity;
    let before_oy = p.origin.1;
    p.opacity = before_op * cover_alpha * ent;
    p.origin.1 = before_oy + y_shift + (1.0 - ent) * 14.0;

    let cx = p.w * 0.5;
    let busy = app.roms.busy();
    let celebrate = app.roms_celebrate_elapsed();
    let focused = app.redesign.drawer == Drawer::None && !app.redesign.top_nav_focused;
    let pop = pop_at(now, app.roms.moved);

    // 1. Sculpted 3D TF / microSD card centerpiece with concentric SDF sonar ripples.
    let card_cy = TOP_H + 124.0;
    let halo_col = if celebrate.is_some() { rgb(GREEN) } else { pal.primary };
    p.circle_gradient(
        cx,
        card_cy,
        118.0,
        alpha(halo_col, if pal.dark { 0.22 } else { 0.14 }),
        alpha(halo_col, 0.0),
    );

    if busy {
        for i in 0..3 {
            let phase = ((now * 0.85 + i as f64 / 3.0).fract()) as f32;
            let r = 44.0 + phase * 94.0;
            let a = (1.0 - phase) * 0.44;
            p.ring(cx, card_cy, (r - 2.2).max(1.0), r, 0.0, 360.0, alpha(pal.primary, a));
        }
    } else if let Some(cel) = celebrate {
        let phase = (cel as f32 / 0.62).clamp(0.0, 1.0);
        if phase < 1.0 {
            let r = 48.0 + ease_out(phase) * 108.0;
            let a = (1.0 - phase) * 0.58;
            p.ring(cx, card_cy, (r - 2.6).max(1.0), r, 0.0, 360.0, alpha(rgb(GREEN), a));
        }
    } else {
        // Soft static pedestal rings + gentle breathing pulse while p.pulse > 0.
        let pulse = p.pulse;
        if pulse > 0.01 {
            for i in 0..2 {
                let phase = ((now * 0.32 + i as f64 * 0.5).fract()) as f32;
                let r = 46.0 + phase * 76.0;
                let a = (1.0 - phase) * 0.20 * pulse;
                p.ring(cx, card_cy, (r - 1.5).max(1.0), r, 0.0, 360.0, alpha(pal.primary, a));
            }
        }
        p.ring(cx, card_cy, 74.0, 75.4, 0.0, 360.0, alpha(pal.primary, 0.14));
    }

    let bob = if busy {
        ((now * 2.4).sin() as f32) * 3.0
    } else {
        ((now * 1.8).sin() as f32) * 2.5 * p.pulse
    };
    let cw = 94.0f32;
    let ch = 116.0f32;
    let cut = 24.0f32;
    let x = (cx - cw * 0.5).round();
    let y = (card_cy - ch * 0.5 + bob).round();
    let r = 12.0f32;

    // Soft drop shadow behind TF card.
    p.shadow(x + 2.0, y + 6.0, cw - 4.0, ch - 4.0, r, 16.0, 0.55);

    // Chamfered microSD body (upper-left block + full lower body + chamfer corner triangle).
    let body_top = rgb(0x31405e);
    let body_mid = rgb(0x212c42);
    let body_bot = rgb(0x131a29);
    rounded_gradient(p, x, y, cw - cut + r, cut + r, r, body_top, body_mid);
    rounded_gradient(p, x, y + cut - 2.0, cw, ch - cut + 2.0, r, body_mid, body_bot);
    p.triangle(
        (x + cw - cut, y),
        (x + cw - cut, y + cut + 1.0),
        (x + cw, y + cut + 1.0),
        body_top,
    );

    // 4 gleaming gold contact pins across the top face.
    let gold_top = rgb(0xffd873);
    let gold_bot = rgb(0xc98a22);
    for i in 0..4 {
        let px = x + 12.0 + i as f32 * 13.0;
        rounded_gradient(p, px, y + 10.0, 8.5, 23.0, 2.5, gold_top, gold_bot);
    }

    // Inner `TF · ROM` tech badge plate.
    let plate_x = x + 11.0;
    let plate_y = y + 46.0;
    let plate_w = cw - 22.0;
    let plate_h = 56.0;
    let plate_col = if celebrate.is_some() { rgb(GREEN) } else { rgb(BLUE) };
    p.rect(plate_x, plate_y, plate_w, plate_h, 8.0, alpha(plate_col, 0.16));
    p.outline(plate_x, plate_y, plate_w, plate_h, 8.0, 1.0, alpha(plate_col, 0.38));
    p.text_center("TF · ROM", cx, plate_y + 20.0, SMALL, Weight::Bold, mix(plate_col, WHITE, 0.45));
    p.text_center("GIZLET", cx, plate_y + 39.0, SMALL * 0.84, Weight::Bold, alpha(WHITE, 0.65));

    // Sweeping vertical cyan scan beam while initializing.
    if busy {
        let beam_p = ((now * 1.25).fract()) as f32;
        let beam_y = plate_y + beam_p * (plate_h - 14.0);
        p.gradient_v(plate_x + 2.0, beam_y, plate_w - 4.0, 7.0, alpha(pal.primary, 0.0), alpha(pal.primary, 0.48));
        p.gradient_v(plate_x + 2.0, beam_y + 7.0, plate_w - 4.0, 7.0, alpha(pal.primary, 0.48), alpha(pal.primary, 0.0));
    }

    // Specular edge glint on top-left edge + subtle outline.
    p.rect(x + 10.0, y + 1.5, cw - cut - 14.0, 1.5, 0.75, alpha(WHITE, 0.32));
    p.outline(x, y + cut, cw, ch - cut, r, 1.2, alpha(WHITE, 0.14));

    // 2. Bold Headline (`我的 ROM`).
    let title_y = TOP_H + 224.0;
    p.text_center(T::NavRoms.get(l), cx, title_y, TITLE, Weight::Bold, pal.on_surface);

    // 3. Context pills: discovered platforms during Beat 3 celebration, else mounted TF card badges.
    let pills_y = TOP_H + 258.0;
    if let Some(cel) = celebrate {
        let plats: Vec<(std::borrow::Cow<'static, str>, Color)> = app
            .roms
            .platforms
            .iter()
            .filter_map(|opt| opt.as_deref())
            .take(6)
            .map(|k| platform_label(app, Some(k)))
            .collect();
        if !plats.is_empty() {
            let gap = 6.0;
            let pill_h = 22.0;
            let widths: Vec<f32> = plats
                .iter()
                .map(|(lbl, _)| p.measure(lbl, SMALL, Weight::Bold) + 16.0)
                .collect();
            let total_w: f32 = widths.iter().sum::<f32>() + gap * (plats.len().saturating_sub(1) as f32);
            let mut px = cx - total_w * 0.5;
            for (idx, ((lbl, hue), pw)) in plats.iter().zip(widths.iter()).enumerate() {
                let st = ((cel as f32 - idx as f32 * 0.06) / 0.22).clamp(0.0, 1.0);
                let pop_s = ease_out_back(st);
                let dy = (1.0 - pop_s) * 8.0;
                p.rect(px, pills_y - pill_h * 0.5 + dy, *pw, pill_h, pill_h * 0.5, *hue);
                p.text_center(lbl, px + pw * 0.5, pills_y + dy, SMALL, Weight::Bold, ink_on(*hue));
                px += *pw + gap;
            }
        }
    } else {
        let online_cards: Vec<String> = app
            .roms
            .cards
            .iter()
            .filter(|c| c.online)
            .take(3)
            .map(|c| format!("{} · {}", c.display_name, T::RomsWelcomeCardInserted.get(l)))
            .collect();
        if !online_cards.is_empty() {
            let gap = 8.0;
            let pill_h = 24.0;
            let widths: Vec<f32> = online_cards
                .iter()
                .map(|lbl| p.measure(lbl, SMALL, Weight::Bold) + 26.0)
                .collect();
            let total_w: f32 = widths.iter().sum::<f32>() + gap * (online_cards.len().saturating_sub(1) as f32);
            let mut px = (cx - total_w * 0.5).max(20.0);
            for (idx, (lbl, pw)) in online_cards.iter().zip(widths.iter()).enumerate() {
                let dot = if idx == 0 { rgb(GREEN) } else { rgb(ORANGE) };
                p.rect(px, pills_y - pill_h * 0.5, *pw, pill_h, pill_h * 0.5, alpha(pal.on_surface, 0.08));
                p.circle(px + 11.0, pills_y, 3.6, dot);
                p.text_mid(lbl, px + 20.0, pills_y, SMALL, Weight::Bold, pal.on_surface_variant);
                px += *pw + gap;
            }
        }
        if !busy {
            let sub_max = p.w - 48.0;
            let sub_fit = fit_line(p, T::RomsWelcomeSubtitle.get(l), sub_max, SMALL, Weight::Regular);
            p.text_center(&sub_fit, cx, TOP_H + 288.0, SMALL, Weight::Regular, pal.faint);
        }
    }

    // 4. Primary Action Pill -> Beat 1-2 Morphing Progress Capsule -> Beat 3 Celebration Pill.
    let btn_cy = TOP_H + 336.0;
    let btn_h = 44.0;
    let btn_y = btn_cy - btn_h * 0.5;
    if let Some(cel) = celebrate {
        let count = app.roms.init_celebrate_count;
        let lbl = if count > 0 {
            T::RomsWelcomeDoneBadge.fmt(l, &[&count.to_string()])
        } else {
            T::RomsWelcomeDoneEmpty.get(l).to_string()
        };
        let cel_pop = ease_out_back((cel as f32 / 0.30).clamp(0.0, 1.0));
        let tw = p.measure(&lbl, CAPTION, Weight::Bold);
        let bw = ((tw + 58.0) * (0.94 + 0.06 * cel_pop)).clamp(220.0, p.w - 44.0);
        let bx = (cx - bw * 0.5).round();
        let ring_p = (cel as f32 / 0.52).clamp(0.0, 1.0);
        if ring_p < 1.0 {
            let pad_x = ring_p * 16.0;
            let pad_y = ring_p * 9.0;
            p.outline(
                bx - pad_x,
                btn_y - pad_y,
                bw + pad_x * 2.0,
                btn_h + pad_y * 2.0,
                btn_h * 0.5 + pad_y,
                2.2 * (1.0 - ring_p),
                alpha(rgb(GREEN), (1.0 - ring_p) * 0.72),
            );
        }
        p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, rgb(GREEN));
        p.circle(bx + 24.0, btn_cy, 10.5, alpha(BLACK, 0.16));
        icons::check(p, bx + 24.0, btn_cy + 0.5, 13.0, WHITE);
        let fit = fit_line(p, &lbl, bw - 54.0, CAPTION, Weight::Bold);
        p.text_mid(&fit, bx + 42.0, btn_cy, CAPTION, Weight::Bold, ink_on(rgb(GREEN)));
    } else if busy {
        let morph = ease_out(((now - app.roms.init_started_at).max(0.0) as f32) / 0.36);
        let status_txt = format_active_job_status_for(app, true, l);
        let target_w = (p.measure(&status_txt, SMALL, Weight::Bold) + 58.0).clamp(260.0, p.w - 48.0);
        let bw = 208.0 + (target_w - 208.0) * morph;
        let bx = (cx - bw * 0.5).round();
        p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, alpha(pal.primary, if pal.dark { 0.16 } else { 0.11 }));
        // 4-stage progress fill inside progress pill (Sync 0-15%, Scan 15-45%, Match 45-80%, Shells 80-98%).
        let fill_frac = match &app.roms.job_stage {
            Some(RomsJobStage::SyncIndex) => {
                0.08 + 0.07 * (((now * 1.8).sin() as f32) * 0.5 + 0.5)
            }
            Some(RomsJobStage::ScanCard { files_visited }) => {
                let f = *files_visited as f32;
                (0.16 + 0.29 * (f / (f + 420.0))).clamp(0.16, 0.45)
            }
            Some(RomsJobStage::MatchRoms { checked, total, .. }) => {
                let t = (*total).max(1) as f32;
                let ratio = (*checked as f32 / t).clamp(0.0, 1.0);
                0.45 + 0.35 * ratio
            }
            Some(RomsJobStage::MaterializeShells { done, total }) => {
                let t = (*total).max(1) as f32;
                let ratio = (*done as f32 / t).clamp(0.0, 1.0);
                0.80 + 0.18 * ratio
            }
            None => 0.14 + 0.10 * (((now * 1.8).sin() as f32) * 0.5 + 0.5),
        };
        p.rect(
            bx,
            btn_y,
            (bw * fill_frac).max(btn_h),
            btn_h,
            btn_h * 0.5,
            alpha(pal.primary, if pal.dark { 0.22 } else { 0.16 }),
        );
        p.outline(bx, btn_y, bw, btn_h, btn_h * 0.5, 1.4, alpha(pal.primary, 0.52));
        icons::spinner(p, bx + 23.0, btn_cy, 7.5, 2.2, pal.primary);
        let fit = fit_line(p, &status_txt, (bw - 52.0).max(60.0), SMALL, Weight::Bold);
        p.text_mid(&fit, bx + 40.0, btn_cy, SMALL, Weight::Bold, pal.on_surface);
    } else {
        let lbl = T::RomsEmptyInitBtn.get(l);
        let key_lbl = chrome::glyph(app, "A");
        let tw = p.measure(lbl, CAPTION, Weight::Bold);
        let bw = (tw + 74.0).clamp(196.0, 260.0);
        let bx = (cx - bw * 0.5).round();
        if focused {
            p.shadow(bx, btn_y, bw, btn_h, btn_h * 0.5, 14.0, 0.45);
        }
        let (bg, fg) = if focused {
            (pal.primary, pal.on_primary)
        } else {
            (alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 }), tone(p, pal.primary))
        };
        p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, bg);
        let key_cx = bx + 28.0;
        p.circle(key_cx, btn_cy, 11.0, alpha(fg, 0.20));
        p.text_center(key_lbl, key_cx, btn_cy, SMALL, Weight::Bold, fg);
        p.text_center(lbl, cx + 10.0, btn_cy, CAPTION, Weight::Bold, fg);
        if focused {
            ring(p, bx, btn_y, bw, btn_h, btn_h * 0.5, pop);
        }
    }

    // 5. Subtle bottom footnote.
    let foot = if busy {
        T::RomsEmptyCancelHint.get(l)
    } else {
        T::RomsWelcomeFootHint.get(l)
    };
    p.text_center(foot, cx, p.h - 22.0, SMALL, Weight::Regular, pal.faint);

    p.origin.1 = before_oy;
    p.opacity = before_op;
}

#[allow(clippy::too_many_arguments)]
fn draw_empty_hero(
    p: &mut Painter,
    app: &App,
    pane_x: f32,
    pane_w: f32,
    list_top: f32,
    list_h: f32,
    panel_none: bool,
    in_pane: bool,
    pop: f32,
) {
    let pal = p.colors();
    let l = app.lang();
    let cx = pane_x + pane_w * 0.5;
    let cy = list_top + list_h * 0.5;

    if app.roms.is_loading_disk() && !app.roms.loaded {
        icons::spinner(p, cx, cy - 14.0, 12.0, 2.6, pal.primary);
        p.text_center(
            T::RomsEmptyLoading.get(l),
            cx,
            cy + 20.0,
            CAPTION,
            Weight::Regular,
            pal.on_surface_variant,
        );
        return;
    }

    let active_card = app.roms.active_card();
    let offline_card = active_card.filter(|c| !c.online);
    let card_unindexed = active_card.is_some_and(|c| c.online && !c.indexed);
    let needs_init = app.roms_needs_init();
    let action = app.roms_empty_action();
    let busy = app.roms.busy();

    let (title, hint, icon, accent, btn_label): (String, String, Glyph, Color, Option<&str>) =
        if app.roms.filter_tags != 0 {
            (
                T::StoreNoMatch.get(l).into(),
                T::RomsEmptyFilterHint.get(l).into(),
                Glyph::Filter,
                rgb(0x7b61d9),
                Some(T::RomsEmptyClearFilterBtn.get(l)),
            )
        } else if app.roms.showing_manual_scope() {
            (
                T::RomsManualEmptyTitle.get(l).into(),
                T::RomsManualEmptyDesc.get(l).into(),
                Glyph::Gamepad,
                rgb(BLUE),
                Some(T::RomsManualAddTile.get(l)),
            )
        } else if let Some(off) = offline_card {
            (
                T::RomsEmptyOfflineTitle.get(l).into(),
                T::RomsEmptyOfflineHint.fmt(l, &[&off.display_name]),
                Glyph::Storage,
                rgb(ORANGE),
                Some(T::RomsEmptyRemoveOfflineBtn.get(l)),
            )
        } else if card_unindexed {
            (
                T::RomsEmptyUnindexedTitle.get(l).into(),
                T::RomsEmptyCardHint.get(l).into(),
                Glyph::Storage,
                rgb(TEAL),
                Some(T::RomsEmptyScanCardBtn.get(l)),
            )
        } else if needs_init {
            (
                T::RomsEmptyInitTitle.get(l).into(),
                T::RomsEmptyInitHint.get(l).into(),
                Glyph::Gamepad,
                pal.primary,
                Some(T::RomsEmptyInitBtn.get(l)),
            )
        } else {
            (
                T::RomsEmptyNoMatchesTitle.get(l).into(),
                T::RomsEmptyNoMatchesHint.get(l).into(),
                Glyph::Search,
                rgb(BLUE),
                Some(T::RomsEmptyRescanBtn.get(l)),
            )
        };

    let has_btn = action.is_some() && btn_label.is_some();
    let hero_w = (pane_w - 36.0).clamp(240.0, 412.0);
    let hero_h = if has_btn {
        (list_h - 24.0).clamp(206.0, 240.0)
    } else {
        (list_h - 48.0).clamp(164.0, 188.0)
    };
    let hx = (cx - hero_w * 0.5).round();
    let hy = (cy - hero_h * 0.5).round();

    // Elevated card shell with soft ambient accent bloom.
    card(p, hx, hy, hero_w, hero_h, 16.0);
    p.circle_gradient(
        cx,
        hy + 48.0,
        120.0,
        alpha(accent, if pal.dark { 0.16 } else { 0.11 }),
        alpha(accent, 0.0),
    );
    p.outline(hx, hy, hero_w, hero_h, 16.0, 1.0, alpha(pal.on_surface, 0.08));

    // Top circular emblem.
    let emblem_y = hy + 46.0;
    p.circle(cx, emblem_y, 30.0, alpha(accent, 0.09));
    p.circle(cx, emblem_y, 23.0, alpha(accent, 0.18));
    if busy {
        icons::spinner(p, cx, emblem_y, 11.0, 2.5, tone(p, accent));
    } else {
        draw_glyph(p, icon, cx, emblem_y, 21.0, tone(p, accent), pal.surface);
    }

    // Headline + 2-line descriptive subtitle.
    let title_fit = fit_line(p, &title, hero_w - 36.0, LABEL, Weight::Bold);
    p.text_center(&title_fit, cx, hy + 90.0, LABEL, Weight::Bold, pal.on_surface);

    let hint_lines = p.wrap(&hint, (hero_w - 44.0).max(140.0), SMALL, Weight::Regular);
    let hint_base = hy + 116.0;
    for (li, line) in hint_lines.iter().take(2).enumerate() {
        p.text_center(
            line,
            cx,
            hint_base + li as f32 * 20.0,
            SMALL,
            Weight::Regular,
            pal.on_surface_variant,
        );
    }

    // Primary focusable pill button (or live progress pill while initializing).
    if let (Some(act), Some(lbl)) = (action, btn_label) {
        let btn_h = 38.0;
        let btn_cy = hy + hero_h - 36.0;
        let btn_y = btn_cy - btn_h * 0.5;
        let btn_focused = in_pane && panel_none;

        if busy {
            let status_txt = format_active_job_status(app, l);
            let max_bw = hero_w - 36.0;
            let txt_fit = fit_line(p, &status_txt, (max_bw - 44.0).max(80.0), SMALL, Weight::Bold);
            let bw = (p.measure(&txt_fit, SMALL, Weight::Bold) + 46.0).clamp(164.0, max_bw);
            let bx = (cx - bw * 0.5).round();
            p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, alpha(pal.primary, 0.16));
            p.outline(bx, btn_y, bw, btn_h, btn_h * 0.5, 1.2, alpha(pal.primary, 0.42));
            icons::spinner(p, bx + 19.0, btn_cy, 6.5, 2.0, pal.primary);
            p.text_mid(&txt_fit, bx + 33.0, btn_cy, SMALL, Weight::Bold, tone(p, pal.primary));
            if btn_focused {
                tight_ring(p, bx, btn_y, bw, btn_h, btn_h * 0.5, pop);
            }
        } else {
            let max_bw = hero_w - 44.0;
            let lbl_fit = fit_line(p, lbl, (max_bw - 48.0).max(80.0), CAPTION, Weight::Bold);
            let tw = p.measure(&lbl_fit, CAPTION, Weight::Bold);
            let icon_space = 22.0;
            let bw = (tw + icon_space + 40.0).clamp(168.0, max_bw);
            let bx = (cx - bw * 0.5).round();
            let is_remove = act == RomsEmptyAction::RemoveOfflineCard;
            let btn_accent = if is_remove { rgb(RED) } else { pal.primary };
            let (bg, fg) = if btn_focused {
                (btn_accent, if is_remove { WHITE } else { pal.on_primary })
            } else {
                (
                    alpha(btn_accent, if pal.dark { 0.22 } else { 0.14 }),
                    tone(p, btn_accent),
                )
            };
            if btn_focused {
                p.shadow(bx, btn_y, bw, btn_h, btn_h * 0.5, 10.0, 0.45);
            }
            p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, bg);
            if !btn_focused {
                p.outline(bx, btn_y, bw, btn_h, btn_h * 0.5, 1.2, alpha(btn_accent, 0.36));
            }
            let content_w = icon_space + tw;
            let start_x = cx - content_w * 0.5;
            match act {
                RomsEmptyAction::ClearFilter => {
                    draw_glyph(p, Glyph::Filter, start_x + 7.5, btn_cy, 15.0, fg, bg);
                }
                RomsEmptyAction::AutoInit => {
                    draw_glyph(p, Glyph::Download, start_x + 7.5, btn_cy, 15.0, fg, bg);
                }
                RomsEmptyAction::AddManualGame => {
                    p.text_center("＋", start_x + 7.5, btn_cy - 0.5, LABEL, Weight::Bold, fg);
                }
                RomsEmptyAction::RemoveOfflineCard => {
                    icons::cross_circle(p, start_x + 7.5, btn_cy, 16.0, fg);
                }
            }
            p.text_mid(&lbl_fit, start_x + icon_space, btn_cy, CAPTION, Weight::Bold, fg);
            if btn_focused {
                ring(p, bx, btn_y, bw, btn_h, btn_h * 0.5, pop);
            }
        }
    }
}

fn draw_job_banner(p: &mut Painter, app: &App, pane_x: f32, pane_w: f32, top_y: f32) -> f32 {
    if app.roms.active_job.is_none() {
        return top_y;
    }
    let pal = p.colors();
    let l = app.lang();
    let bcy = top_y + BANNER_H * 0.5;
    p.rect(pane_x, top_y, pane_w, BANNER_H, 0.0, alpha(pal.primary, 0.12));
    p.rect(pane_x, top_y + BANNER_H - 1.0, pane_w, 1.0, 0.0, alpha(pal.primary, 0.25));
    icons::spinner(p, pane_x + LIST_PAD_X + 8.0, bcy, 6.5, 2.0, pal.primary);
    let msg = format_active_job_status(app, l);
    let fit = fit_line(p, &msg, (pane_w - LIST_PAD_X * 2.0 - 28.0).max(60.0), SMALL, Weight::Bold);
    p.text_mid(&fit, pane_x + LIST_PAD_X + 22.0, bcy, SMALL, Weight::Bold, pal.primary);
    top_y + BANNER_H
}

fn draw_offline_card_banner(p: &mut Painter, app: &App, pane_x: f32, pane_w: f32, top_y: f32) -> f32 {
    if !app.roms_can_remove_offline_card() {
        return top_y;
    }
    let pal = p.colors();
    let l = app.lang();
    let bcy = top_y + BANNER_H * 0.5;
    let accent = rgb(ORANGE);
    p.rect(pane_x, top_y, pane_w, BANNER_H, 0.0, alpha(accent, 0.12));
    p.rect(pane_x, top_y + BANNER_H - 1.0, pane_w, 1.0, 0.0, alpha(accent, 0.28));
    draw_glyph(p, Glyph::Storage, pane_x + LIST_PAD_X + 8.0, bcy, 13.5, tone(p, accent), pal.surface);
    let key_lbl = chrome::glyph(app, "Y");
    let msg = T::RomsOfflineBannerHint.fmt(l, &[key_lbl]);
    let fit = fit_line(p, &msg, (pane_w - LIST_PAD_X * 2.0 - 28.0).max(60.0), SMALL, Weight::Bold);
    p.text_mid(&fit, pane_x + LIST_PAD_X + 24.0, bcy, SMALL, Weight::Bold, tone(p, accent));
    top_y + BANNER_H
}

#[allow(clippy::too_many_arguments)]
fn draw_tools_pane(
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
    let body_bot = (p.h - BAND_H).max(TOP_H + 1.0);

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
    if !app.roms.index_version.is_empty() {
        let ver_lbl = format!("v{}", app.roms.index_version);
        p.text_right(
            &ver_lbl,
            pane_x + pane_w - LIST_PAD_X,
            sub_cy,
            SMALL,
            Weight::Bold,
            pal.faint,
        );
    }

    // 2. Optional active background job progress banner.
    let content_top = draw_job_banner(p, app, pane_x, pane_w, sub_y + SUBBAR_H);

    // 3. Scrollable one-tap action cards (`快速扫描`, `深度扫描`, `同步规则`, `导入旧存档`, plus `清理离线卡索引`).
    let actions = app.roms.tool_actions();
    let offline_count = app.roms.offline_cards_count();
    let card_x = pane_x + LIST_PAD_X;
    let card_w = (pane_w - LIST_PAD_X * 2.0 - 6.0).max(140.0);
    let gap = 7.0f32;
    let pad_top = 10.0f32;
    let card_h = 64.0f32;
    let stride = card_h + gap;
    let view_h = (body_bot - content_top).max(1.0);
    let total_h = pad_top + actions.len() as f32 * card_h + actions.len().saturating_sub(1) as f32 * gap + 12.0;
    let max_scroll = (total_h - view_h).max(0.0);
    let sel = app.roms.tool_sel.min(actions.len().saturating_sub(1));
    if in_pane {
        let fy = pad_top + sel as f32 * stride;
        if fy < ui.roms_ui.tools_target + 6.0 {
            ui.roms_ui.tools_target = (fy - 6.0).max(0.0);
        }
        if fy + card_h > ui.roms_ui.tools_target + view_h - 8.0 {
            ui.roms_ui.tools_target = (fy + card_h - view_h + 8.0).max(0.0);
        }
    }
    ui.roms_ui.tools_target = ui.roms_ui.tools_target.clamp(0.0, max_scroll);
    ui.roms_ui.tools_scroll = approach(
        ui.roms_ui.tools_scroll.min(max_scroll),
        ui.roms_ui.tools_target,
        15.0,
        dt,
    );
    let scroll = ui.roms_ui.tools_scroll;

    let index_source_lbl = match app.roms.index_source {
        RomIndexSource::ExternalSquashFs => T::RomsToolIndexSourceExternal.get(l),
        RomIndexSource::Builtin => T::RomsToolIndexSourceBuiltin.get(l),
    };
    let index_desc = T::RomsToolUpdateIndexDesc.fmt(
        l,
        &[
            &app.roms.index_version,
            index_source_lbl,
            &app.roms.rule_unique_games.to_string(),
        ],
    );
    let cover_mode_lbl = match app.settings.rom_cover_source {
        RomCoverSource::LocalFirst => T::RomsToolCoverSourceLocal.get(l),
        RomCoverSource::StoreFirst => T::RomsToolCoverSourceStore.get(l),
    };
    let videos_lbl = if app.settings.rom_local_videos {
        T::QuickOn.get(l)
    } else {
        T::QuickOff.get(l)
    };

    p.push_clip(Rect::new(pane_x, content_top, pane_w, view_h));
    let mut ry = content_top + pad_top - scroll;
    for (idx, action) in actions.iter().copied().enumerate() {
        let is_focused = in_pane && panel_none && idx == sel;
        let rh = card_h;
        let (icon, hue, title, desc, running, right_pill): (
            Option<Glyph>,
            u32,
            &str,
            String,
            bool,
            Option<&str>,
        ) = match action {
            RomsToolAction::UpdateIndex => (
                Some(Glyph::Download),
                0x2f8fe0,
                T::RomsToolUpdateIndex.get(l),
                index_desc.clone(),
                app.roms.active_job == Some(RomsJobKind::UpdateIndex),
                (app.roms.active_job == Some(RomsJobKind::UpdateIndex))
                    .then_some(T::RomsRulesSyncingBtn.get(l)),
            ),
            RomsToolAction::FastScan => (
                Some(Glyph::Search),
                0x2fae78,
                T::RomsToolFastScan.get(l),
                T::RomsToolFastScanDesc.get(l).to_string(),
                app.roms.active_job == Some(RomsJobKind::FastScan),
                (app.roms.active_job == Some(RomsJobKind::FastScan))
                    .then_some(T::RomsToolRunningBtn.get(l)),
            ),
            RomsToolAction::DeepScan => (
                Some(Glyph::Chip),
                0x7b61d9,
                T::RomsToolDeepScan.get(l),
                T::RomsToolDeepScanDesc.get(l).to_string(),
                app.roms.active_job == Some(RomsJobKind::DeepScan),
                (app.roms.active_job == Some(RomsJobKind::DeepScan))
                    .then_some(T::RomsToolRunningBtn.get(l)),
            ),
            RomsToolAction::ImportSaves => (
                Some(Glyph::Storage),
                TEAL,
                T::RomsToolImportSaves.get(l),
                T::RomsToolImportSavesDesc.get(l).to_string(),
                app.roms.busy() && app.roms.active_job.is_none(),
                (app.roms.busy() && app.roms.active_job.is_none())
                    .then_some(T::RomsToolRunningBtn.get(l)),
            ),
            RomsToolAction::CoverSource => (
                Some(Glyph::Layers),
                0x3f88d8,
                T::RomsToolCoverSource.get(l),
                T::RomsToolCoverSourceDesc.get(l).to_string(),
                false,
                Some(cover_mode_lbl),
            ),
            RomsToolAction::LocalVideos => (
                Some(Glyph::Spark),
                if app.settings.rom_local_videos { GREEN } else { 0x6b7280 },
                T::RomsToolLocalVideos.get(l),
                T::RomsToolLocalVideosDesc.get(l).to_string(),
                false,
                Some(videos_lbl),
            ),
            RomsToolAction::ClearOfflineCards => (
                None,
                RED,
                T::RomsToolClearOffline.get(l),
                T::RomsToolClearOfflineDesc.fmt(l, &[&offline_count.to_string()]),
                false,
                None,
            ),
        };

        if ry + rh >= content_top && ry <= body_bot {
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
            p.circle(icon_cx, icon_cy, 17.5, alpha(accent, 0.16));
            if running {
                icons::spinner(p, icon_cx, icon_cy, 9.0, 2.2, tone(p, accent));
            } else if let Some(g) = icon {
                draw_glyph(p, g, icon_cx, icon_cy, 17.0, tone(p, accent), pal.surface);
            } else {
                icons::cross_circle(p, icon_cx, icon_cy, 18.5, tone(p, accent));
            }

            let line1_y = ry + rh * 0.36;
            let line2_y = ry + rh * 0.72;
            let tx = card_x + 60.0;
            let title_right = if let Some(pill) = right_pill {
                let btn_h = 24.0;
                let btn_w = p.measure(pill, SMALL, Weight::Bold) + 18.0;
                let btn_x = card_x + card_w - 12.0 - btn_w;
                p.rect(btn_x, line1_y - btn_h * 0.5, btn_w, btn_h, btn_h * 0.5, alpha(accent, 0.22));
                p.text_center(pill, btn_x + btn_w * 0.5, line1_y, SMALL, Weight::Bold, tone(p, accent));
                btn_x - 10.0
            } else {
                card_x + card_w - 12.0
            };
            let title_fit = fit_line(p, title, (title_right - tx).max(40.0), LABEL, Weight::Bold);
            p.text_mid(&title_fit, tx, line1_y, LABEL, Weight::Bold, pal.on_surface);

            let desc_fit = fit_line(p, &desc, (card_x + card_w - 12.0 - tx).max(40.0), SMALL, Weight::Regular);
            p.text_mid(&desc_fit, tx, line2_y, SMALL, Weight::Regular, pal.on_surface_variant);

            if is_focused {
                tight_ring(p, card_x, ry, card_w, rh, 12.0, pop);
            }
        }
        ry += rh + gap;
    }
    p.pop_clip();
    draw_scrollbar(p, pane_x + pane_w - 6.0, content_top + 6.0, (view_h - 12.0).max(20.0), scroll, total_h);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_base::platforms::{PlatformEntry, PlatformRegistry};
    use std::collections::BTreeMap;

    struct ResetPlatforms;
    impl Drop for ResetPlatforms {
        fn drop(&mut self) {
            gizlet_base::platforms::update_current(PlatformRegistry::default_builtin());
        }
    }

    #[test]
    fn platform_label_and_accent_read_synced_platform_registry() {
        let _reset = ResetPlatforms;
        let prefix = std::env::temp_dir().join(format!("gizlet-ui-roms-plat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.settings.language = Language::ZhCn;

        let mut custom_names = BTreeMap::new();
        custom_names.insert("zh-CN".into(), "科莱科".into());
        let reg = PlatformRegistry::from_entries(
            vec![PlatformEntry {
                id: "coleco".into(),
                name: "ColecoVision".into(),
                names: custom_names,
                aliases: vec!["colecovision".into()],
                folder_hints: vec!["coleco".into()],
                color: "#12ab34".into(),
                sort_order: 410,
                enabled: true,
                system: false,
                preserves_rom_stem: None,
                save_import: Default::default(),
            }],
            Some("W/\"test\"".into()),
        );
        gizlet_base::platforms::update_current(reg);

        let (label_zh, color) = platform_label(&app, Some("colecovision"));
        assert_eq!(label_zh.as_ref(), "科莱科");
        assert_eq!((color.r, color.g, color.b), (0x12, 0xab, 0x34));

        app.settings.language = Language::En;
        let (label_en, _) = platform_label(&app, Some("coleco"));
        assert_eq!(label_en.as_ref(), "ColecoVision");

        let _ = std::fs::remove_dir_all(prefix);
    }
}
