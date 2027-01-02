//! Renders the `我的口袋 → 截图` (`HomeView::Screenshots`) thumbnail grid and
//! pure-black fullscreen lightbox viewer using `ArtCache(Shape::Frame)`.

use super::art::FrameDraw;
use super::chrome::{self, BAND_H, SIDE, TOP_H};
use super::glyphs::{
    approach_unit, draw_key, draw_scrollbar, glyph as draw_glyph, ink_on, key_w, pop_at, ring,
    tight_ring, Glyph, BLACK, BLUE, BODY, CAPTION, LABEL, RED, SMALL, WHITE,
};
use super::Ui;
use crate::app::screenshots::ShotAction;
use crate::app::App;
use crate::i18n::{human_size, T};
use gizlet_screenshots::{ExportTargetKind, ScreenshotSource};
use rayui::ffi::{self, Rectangle, Vector2};
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};

const FILTER_BAR_H: f32 = 30.0;
const CARD_GAP: f32 = 12.0;
const CARD_R: f32 = 10.0;

#[derive(Default)]
pub(super) struct ScreenshotsUi {
    scroll_y: f32,
    scroll_target: f32,
    pop_sel: usize,
    pop_since: f64,
}

impl ScreenshotsUi {
    pub fn scrolling(&self) -> bool {
        (self.scroll_y - self.scroll_target).abs() >= 0.5
    }
}

pub(super) fn fullscreen_viewer_open(app: &App) -> bool {
    app.screenshots_fullscreen_viewer_open()
}

pub(super) fn draw_home_screenshots(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, show_ring: bool) {
    let pal = p.colors();
    let subbar_h = super::dense_list::SUBBAR_H;
    let show_bar = !app.kids;
    if show_bar {
        super::dense_list::draw_store_subbar_bg(p, 0.0, TOP_H, p.w, subbar_h);
        super::dense_list::draw_home_subview_bar(
            p,
            app,
            SIDE,
            TOP_H + super::dense_list::SUBBAR_TOP_PAD,
            (p.w - 2.0 * SIDE).max(120.0),
        );
    }

    let base_top = if show_bar { TOP_H + subbar_h } else { TOP_H };
    let filtered = app.screenshots.filtered_indices();

    if app.screenshots.index.items.is_empty() {
        let cy = ((base_top + p.h - BAND_H) * 0.5).round();
        if !app.screenshots.loaded || app.screenshots.scanning {
            icons::spinner(p, p.w * 0.5, cy - 18.0, 14.0, 3.0, pal.primary);
            p.text_center(app.t(T::StoreLoadingList), p.w * 0.5, cy + 20.0, LABEL, Weight::Regular, pal.on_surface_variant);
        } else {
            draw_glyph(p, Glyph::Images, p.w * 0.5, cy - 34.0, 34.0, alpha(pal.on_surface_variant, 0.5), pal.surface);
            p.text_center(app.t(T::ScreenshotsEmptyTitle), p.w * 0.5, cy + 6.0, BODY, Weight::Bold, pal.on_surface);
            p.text_center(app.t(T::ScreenshotsEmptyBody), p.w * 0.5, cy + 34.0, CAPTION, Weight::Regular, pal.on_surface_variant);
        }
        return;
    }

    // Compact source filter chip bar (`全部 (N) | 系统截屏 (S) | App (K)`).
    let filter_y = base_top + 4.0;
    let filters = app.screenshots.available_filters(
        app.t(T::ScreenshotsFilterAll),
        app.t(T::ScreenshotsFilterSystem),
    );
    let mut fx = SIDE;
    let fmax = p.w - SIDE;
    let chip_h = 24.0;
    for (filt, name, count) in &filters {
        let active = *filt == app.screenshots.filter;
        let label = format!("{name} ({count})");
        let cw = (p.measure(&label, SMALL, Weight::Bold) + 18.0).min(180.0);
        if fx + cw > fmax && fx > SIDE {
            break;
        }
        let bg = if active { pal.primary } else { alpha(pal.on_surface, if pal.dark { 0.11 } else { 0.08 }) };
        let fg = if active { pal.on_primary } else { pal.on_surface_variant };
        p.rect(fx, filter_y + 2.0, cw, chip_h, chip_h * 0.5, bg);
        let fitted = p.fit(&label, cw - 12.0, SMALL, Weight::Bold);
        p.text_center(&fitted, fx + cw * 0.5, filter_y + 2.0 + chip_h * 0.5, SMALL, Weight::Bold, fg);
        fx += cw + 7.0;
    }

    if filtered.is_empty() {
        return;
    }

    let cols = app.display_cols();
    let grid_x0 = SIDE;
    let grid_w = (p.w - 2.0 * SIDE).max(200.0);
    let card_w = ((grid_w - (cols - 1) as f32 * CARD_GAP) / cols as f32).floor();
    let card_h = (card_w * 0.75).round();
    let top = base_top + FILTER_BAR_H + 6.0;
    let bottom = p.h - BAND_H - 12.0;
    let sel = app.screenshots.grid_sel.min(filtered.len() - 1);

    if ui.screenshots_ui.pop_sel != sel {
        ui.screenshots_ui.pop_sel = sel;
        ui.screenshots_ui.pop_since = app.time;
    }
    let pop = pop_at(app.time, ui.screenshots_ui.pop_since);

    let rows = filtered.len().div_ceil(cols);
    let total_h = rows as f32 * card_h + rows.saturating_sub(1) as f32 * CARD_GAP;
    let max_scroll = (total_h - (bottom - top)).max(0.0);
    let sel_row = sel / cols;
    let sel_y = sel_row as f32 * (card_h + CARD_GAP);
    let mut target = ui.screenshots_ui.scroll_target;
    if sel_y < target {
        target = sel_y;
    }
    if sel_y + card_h > target + (bottom - top) {
        target = sel_y + card_h - (bottom - top);
    }
    target = target.clamp(0.0, max_scroll);
    ui.screenshots_ui.scroll_target = target;
    let step = 1.0 - (-15.0 * dt).exp();
    ui.screenshots_ui.scroll_y = if (ui.screenshots_ui.scroll_y - target).abs() < 0.5 {
        target
    } else {
        (ui.screenshots_ui.scroll_y + (target - ui.screenshots_ui.scroll_y) * step).clamp(0.0, max_scroll)
    };
    let scroll = ui.screenshots_ui.scroll_y;

    p.push_clip(rayui::geom::Rect::new(0.0, top - 6.0, p.w, (bottom - top + 12.0).max(0.0)));

    let mut focused_rect: Option<(f32, f32)> = None;
    let profile_dir = app.screenshots.profile_dir.as_deref();
    for (vis_idx, &item_idx) in filtered.iter().enumerate() {
        let col = vis_idx % cols;
        let row = vis_idx / cols;
        let x = grid_x0 + col as f32 * (card_w + CARD_GAP);
        let y = top + row as f32 * (card_h + CARD_GAP) - scroll;
        let entry = &app.screenshots.index.items[item_idx];

        // Prefetch one row ahead/behind without drawing offscreen cards.
        if y >= bottom + card_h + CARD_GAP || y + card_h <= top - card_h - CARD_GAP {
            continue;
        }
        if y >= bottom || y + card_h <= top {
            if let Some(pdir) = profile_dir {
                ui.art.prefetch_screenshot(pdir, &entry.path, app.time);
            }
            continue;
        }

        let is_sel = vis_idx == sel;
        if is_sel {
            focused_rect = Some((x, y));
        }

        p.rect(x, y, card_w, card_h, CARD_R, alpha(pal.surface, 0.92));
        if let Some((tex, fade)) = profile_dir.and_then(|pdir| ui.art.get_screenshot(pdir, &entry.path, app.time)) {
            ui.art.draw_frame(
                p,
                tex,
                FrameDraw {
                    x,
                    y,
                    w: card_w,
                    h: card_h,
                    radius: CARD_R,
                    scrim: true,
                    tint: alpha(WHITE, fade),
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: None,
                },
            );
        } else {
            draw_glyph(
                p,
                Glyph::Images,
                x + card_w * 0.5,
                y + card_h * 0.46,
                26.0,
                alpha(pal.on_surface_variant, 0.45),
                pal.surface,
            );
        }

        // Top-left source badge (`系统` / `应用`).
        let badge = match entry.source {
            ScreenshotSource::System => app.t(T::ScreenshotsBadgeSystem),
            ScreenshotSource::App => app.t(T::ScreenshotsBadgeApp),
        };
        let bw = p.measure(badge, SMALL * 0.85, Weight::Bold) + 10.0;
        p.rect(x + 6.0, y + 6.0, bw, 18.0, 5.0, alpha(BLACK, 0.68));
        p.text_center(badge, x + 6.0 + bw * 0.5, y + 15.0, SMALL * 0.85, Weight::Bold, WHITE);

        // Bottom label strip.
        let label = if entry.app_id == gizlet_screenshots::store::SYSTEM_APP_ID {
            "Gizlet OS"
        } else {
            entry.app_name.as_str()
        };
        let fitted = p.fit(label, card_w - 14.0, SMALL, Weight::Bold);
        p.text_mid(&fitted, x + 7.0, y + card_h - 13.0, SMALL, Weight::Bold, WHITE);
    }

    if show_ring {
        if let Some((fx, fy)) = focused_rect {
            ring(p, fx, fy, card_w, card_h, CARD_R, pop);
        }
    }
    p.pop_clip();

    draw_scrollbar(p, p.w - 8.0, top, (bottom - top).max(1.0), scroll, total_h);
    let _ = approach_unit;
}

pub(super) fn draw_fullscreen(ui: &mut Ui, p: &mut Painter, app: &App, _dt: f32) {
    let pal = p.colors();
    p.rect(0.0, 0.0, p.w, p.h, 0.0, rgb(0x05060a));

    let filtered = app.screenshots.filtered_indices();
    if filtered.is_empty() {
        return;
    }
    let total = filtered.len();
    let cur = app.screenshots.grid_sel.min(total - 1);
    let entry = &app.screenshots.index.items[filtered[cur]];

    let profile_dir = app.screenshots.profile_dir.as_deref();
    // Prefetch adjacent neighbors for seamless L/R or Left/Right stepping.
    if total > 1 {
        if let Some(pdir) = profile_dir {
            let prev = &app.screenshots.index.items[filtered[(cur + total - 1) % total]];
            let next = &app.screenshots.index.items[filtered[(cur + 1) % total]];
            ui.art.prefetch_screenshot(pdir, &prev.path, app.time);
            ui.art.prefetch_screenshot(pdir, &next.path, app.time);
        }
    }

    if let Some((tex, fade)) = profile_dir.and_then(|pdir| ui.art.get_screenshot(pdir, &entry.path, app.time)) {
        if tex.id != 0 && tex.width > 0 && tex.height > 0 {
            let tw = tex.width as f32;
            let th = tex.height as f32;
            let scale = (p.w / tw).min(p.h / th);
            let dw = (tw * scale).round();
            let dh = (th * scale).round();
            let dx = ((p.w - dw) * 0.5).round();
            let dy = ((p.h - dh) * 0.5).round();
            let s = p.scale;
            let src = Rectangle { x: 0.0, y: 0.0, width: tw, height: th };
            let dst = Rectangle {
                x: (dx + p.origin.0) * s,
                y: (dy + p.origin.1) * s,
                width: dw * s,
                height: dh * s,
            };
            unsafe {
                ffi::DrawTexturePro(tex, src, dst, Vector2 { x: 0.0, y: 0.0 }, 0.0, alpha(WHITE, fade));
            }
        }
    } else {
        icons::spinner(p, p.w * 0.5, p.h * 0.5, 16.0, 3.0, rgb(BLUE));
    }

    if app.screenshots.hud_visible {
        // Top translucent metadata pill.
        let top_h = 36.0;
        p.rect(12.0, 10.0, p.w - 24.0, top_h, 10.0, alpha(rgb(0x0e121a), 0.80));
        let title = if entry.app_id == gizlet_screenshots::store::SYSTEM_APP_ID {
            "Gizlet OS"
        } else {
            entry.app_name.as_str()
        };
        let meta = format!(
            "{}×{} · {} · {} / {}",
            entry.width,
            entry.height,
            human_size(entry.size),
            cur + 1,
            total
        );
        let meta_w = p.measure(&meta, SMALL, Weight::Bold);
        let title_fit = p.fit(title, (p.w - 56.0 - meta_w).max(60.0), LABEL, Weight::Bold);
        p.text_mid(&title_fit, 24.0, 10.0 + top_h * 0.5, LABEL, Weight::Bold, WHITE);
        p.text_right(&meta, p.w - 24.0, 10.0 + top_h * 0.5, SMALL, Weight::Bold, alpha(WHITE, 0.78));

        // Bottom hint strip.
        let bot_h = 36.0;
        let bot_y = p.h - bot_h;
        p.rect(0.0, bot_y, p.w, bot_h, 0.0, alpha(rgb(0x06080d), 0.82));
        let hint = app.t(T::ScreenshotsHudHints);
        let cy = bot_y + bot_h * 0.5;
        let x_lbl = chrome::glyph(app, "X");
        let b_lbl = chrome::glyph(app, "B");
        let kw_x = key_w(p, x_lbl);
        let kw_b = key_w(p, b_lbl);
        let mut rx = p.w - 14.0;
        let back_txt = app.t(T::Back);
        let back_w = p.measure(back_txt, SMALL, Weight::Bold);
        p.text_right(back_txt, rx, cy, SMALL, Weight::Bold, alpha(WHITE, 0.88));
        rx -= back_w + 6.0 + kw_b;
        draw_key(p, b_lbl, rx, cy, false);
        rx -= 12.0;
        let act_txt = app.t(T::ScreenshotsActions);
        let act_w = p.measure(act_txt, SMALL, Weight::Bold);
        p.text_right(act_txt, rx, cy, SMALL, Weight::Bold, alpha(WHITE, 0.88));
        rx -= act_w + 6.0 + kw_x;
        draw_key(p, x_lbl, rx, cy, app.screenshots.action_sheet);
        let left_fit = p.fit(hint, (rx - 26.0).max(80.0), SMALL, Weight::Regular);
        p.text_mid(&left_fit, 14.0, cy, SMALL, Weight::Regular, alpha(WHITE, 0.76));
    }

    if app.screenshots.action_sheet {
        let actions = app.screenshots.fullscreen_actions(app.kids);
        let row_h = 36.0;
        let pad = 8.0;
        let sheet_w = 236.0;
        let sheet_h = actions.len() as f32 * row_h + pad * 2.0;
        let sx = p.w - sheet_w - 16.0;
        let sy = p.h - 46.0 - sheet_h;
        p.rect(sx - 1.0, sy - 1.0, sheet_w + 2.0, sheet_h + 2.0, 13.0, alpha(WHITE, 0.16));
        p.rect(sx, sy, sheet_w, sheet_h, 12.0, alpha(rgb(0x181c24), 0.96));
        for (idx, act) in actions.iter().enumerate() {
            let ry = sy + pad + idx as f32 * row_h;
            let focused = idx == app.screenshots.action_sel;
            let (label, fg) = match act {
                ShotAction::Export(t) => match t.kind {
                    ExportTargetKind::Tf2 => (app.t(T::ScreenshotsExportTf2), WHITE),
                    ExportTargetKind::Tf1 => (app.t(T::ScreenshotsExportTf1), WHITE),
                },
                ShotAction::Delete => (app.t(T::ScreenshotsDelete), rgb(RED)),
            };
            if focused {
                p.rect(sx + 6.0, ry + 2.0, sheet_w - 12.0, row_h - 4.0, 8.0, alpha(pal.primary, 0.22));
                tight_ring(p, sx + 6.0, ry + 2.0, sheet_w - 12.0, row_h - 4.0, 8.0, 0.0);
            }
            let fitted = p.fit(label, sheet_w - 28.0, CAPTION, Weight::Bold);
            p.text_mid(&fitted, sx + 16.0, ry + row_h * 0.5, CAPTION, Weight::Bold, fg);
        }
    }
    let _ = ink_on;
}
