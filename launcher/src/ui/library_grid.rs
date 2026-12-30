//! Unified 4-column grid for `Page::Library` (games & apps merged, ordered by recent play)
//! and `Page::Services`, with a dynamic single-row installed platform bar (`L`/`R`) and a
//! right slide-out `X` Tag filter drawer.

use super::carousel::{self, FocusAnchor};
use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::home::{empty_card, scroll_indicator};
use super::tile::Tile;
use super::{approach, ease_out, initial_font_size, Ui};
use crate::app::{tag_label, App, Page, PlatformFilter, GRID_COLUMNS, GRID_PAGE_SIZE};
use crate::i18n::T;
use gizlet_packages::apps::{App as Package, Kind};
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::ops::Range;

const WHITE: Color = rgb(0xffffff);
const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };

const GRID_TILE: f32 = 124.0;
const GRID_STEP_MAX: f32 = 200.0;
const LIB_CELL_H: f32 = GRID_TILE + 36.0;
const LIB_ROW: f32 = LIB_CELL_H + 24.0;
const SVC_CELL_H: f32 = GRID_TILE + 54.0;
const SVC_ROW: f32 = SVC_CELL_H + 22.0;

const PLAT_BAR_Y: f32 = TOP_H - 6.0;
const PLAT_BAR_H: f32 = 36.0;

const DRAWER_W_MAX: f32 = 276.0;
const DRAWER_ROW_H: f32 = 44.0;
const DRAWER_ROW_STRIDE: f32 = 48.0;

#[derive(Clone, Copy, Debug)]
struct GridLayout {
    bar_y: Option<f32>,
    shown_top: f32,
    top: f32,
    cell_h: f32,
    row: f32,
}

fn grid_layout(services: bool, has_platform_bar: bool) -> GridLayout {
    if services {
        let shown_top = TOP_H - 4.0;
        GridLayout {
            bar_y: None,
            shown_top,
            top: shown_top + 20.0,
            cell_h: SVC_CELL_H,
            row: SVC_ROW,
        }
    } else if has_platform_bar {
        let shown_top = PLAT_BAR_Y + PLAT_BAR_H;
        GridLayout {
            bar_y: Some(PLAT_BAR_Y),
            shown_top,
            top: shown_top + 26.0,
            cell_h: LIB_CELL_H,
            row: LIB_ROW,
        }
    } else {
        let shown_top = TOP_H - 4.0;
        GridLayout {
            bar_y: None,
            shown_top,
            top: shown_top + 20.0,
            cell_h: LIB_CELL_H,
            row: LIB_ROW,
        }
    }
}

fn visible_slots(count: usize, top: f32, cell_h: f32, row: f32, shown: (f32, f32)) -> Range<usize> {
    if count == 0 || shown.1 <= shown.0 {
        return 0..0;
    }
    let first = ((shown.0 - top - cell_h) / row).ceil().max(0.0) as usize;
    let last = ((shown.1 - top + 20.0) / row).floor();
    let end = (last + 1.0).max(0.0) as usize;
    first.saturating_mul(GRID_COLUMNS).min(count)..end.saturating_mul(GRID_COLUMNS).min(count)
}

/// Draws `Page::Library` or `Page::Services`, including the optional single-row installed
/// platform bar, 4-column scrollable tile grid, active tag header pill, and `X` Tag drawer.
pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let page = app.page();
    let services = page == Page::Services;
    let pal = p.colors();

    let title_key = if services { T::Services } else { T::Library };
    let title_str = app.t(title_key);
    let status_left = chrome::status(p, app);
    chrome::page_title(p, title_str, status_left);

    let platforms = if services { Vec::new() } else { app.installed_library_platforms() };
    let active_platform = app.effective_library_platform();
    let active_tag = app.active_tag_on(page);
    let available_tags = app.available_tags_on(page);
    let packages: Vec<&Package> = app.grid_packages().collect();
    let count = packages.len();
    let focused = if count > 0 { app.grid_tile.min(count - 1) } else { 0 };

    // Header count capsule + optional active tag pill on the same title row (zero extra height).
    let header_cy = TOP_H * 0.5 + 1.0;
    let pill_h = 26.0;
    let pill_y = header_cy - pill_h * 0.5;
    let mut header_x = MARGIN + p.measure(title_str, 26.0, Weight::Display) + 14.0;
    if count > 0 || active_tag.is_some() {
        let count_label = if count > 0 {
            format!("{} / {count}", focused + 1)
        } else {
            "0".to_string()
        };
        let counter_w = p.measure(&count_label, 16.0, Weight::Bold) + 20.0;
        if header_x + counter_w < status_left - 12.0 {
            p.rect(header_x, pill_y, counter_w, pill_h, pill_h * 0.5, pal.surface);
            p.text_center(&count_label, header_x + counter_w * 0.5, header_cy, 16.0, Weight::Bold, pal.on_surface_variant);
            header_x += counter_w + 10.0;
        }
    }
    if let Some(tag_id) = active_tag {
        let label = tag_label(tag_id).map_or(tag_id, |k| app.t(k));
        let pill_text = format!("{} {} · {count}", chrome::glyph(app, "X"), label);
        let max_w = (status_left - 16.0 - header_x).max(0.0);
        if max_w >= 64.0 {
            let fitted = p.fit(&pill_text, max_w - 20.0, 16.0, Weight::Bold);
            let pw = (p.measure(&fitted, 16.0, Weight::Bold) + 20.0).min(max_w);
            let fill = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
            p.rect(header_x, pill_y, pw, pill_h, pill_h * 0.5, fill);
            p.outline(header_x, pill_y, pw, pill_h, pill_h * 0.5, 1.5, alpha(pal.primary, 0.55));
            p.text_center(&fitted, header_x + pw * 0.5, header_cy, 16.0, Weight::Bold, pal.primary);
        }
    }

    let layout = grid_layout(services, !platforms.is_empty());
    let view_key = Some((page, active_platform, active_tag));
    let view_switched = ui.library_view != view_key;
    if view_switched {
        ui.library_view = view_key;
        ui.art.clear_low_priority();
    }

    if let Some(bar_y) = layout.bar_y {
        platform_bar(p, app, &platforms, active_platform, bar_y);
    }

    let bottom = p.h - BOTTOM_H - 8.0;
    let room = (bottom - layout.top).max(1.0);
    let shown = (layout.shown_top, p.h - BOTTOM_H);

    if count == 0 {
        ui.library_grid_anchor = None;
        ui.library_grid_y = (0.0, 0.0);
        match (services, &app.services.list) {
            (true, None) => {
                icons::spinner(p, p.w * 0.5, layout.top + 80.0, 18.0, 4.0, pal.primary);
                p.text_center(app.t(T::ServicesReading), p.w * 0.5, layout.top + 142.0, 26.0, Weight::Display, pal.on_surface);
            }
            (true, Some(Err(error))) => {
                p.text_center(app.t(T::ServicesUnavailable), p.w * 0.5, layout.top + 80.0, 26.0, Weight::Display, pal.on_surface);
                for (index, line) in p.wrap(error, p.w - MARGIN * 2.0, 21.0, Weight::Regular).iter().take(4).enumerate() {
                    p.text_center(line, p.w * 0.5, layout.top + 125.0 + index as f32 * 26.0, 21.0, Weight::Regular, pal.on_surface_variant);
                }
            }
            (true, _) => empty_card(p, app, T::NoServices, T::NoServicesBody, icons::chip),
            (false, _) => empty_card(p, app, T::NoInstalledApps, T::NoInstalledAppsBody, icons::gamepad),
        }
    } else {
        let rows = count.div_ceil(GRID_COLUMNS);
        let max_scroll = (rows.saturating_sub(1) as f32 * layout.row + layout.cell_h - room).max(0.0);
        let focus_top = (focused / GRID_COLUMNS) as f32 * layout.row;
        let target = ui
            .library_grid_y
            .0
            .max(focus_top + layout.cell_h - room)
            .min(focus_top)
            .clamp(0.0, max_scroll);
        ui.library_grid_y.0 = target;
        ui.library_grid_y.1 = if view_switched {
            target
        } else {
            approach(ui.library_grid_y.1, target, 18.0, dt)
        };
        let scroll = ui.library_grid_y.1;

        let pop_group = if services { 21 } else { 20 };
        let pop = if app.tag_drawer_open {
            0.0
        } else {
            ui.tile_pop.update((pop_group, focused), dt)
        };

        let slots = visible_slots(count, layout.top - scroll, layout.cell_h, layout.row, shown);
        let step = ((p.w - MARGIN * 2.0 - GRID_TILE) / (GRID_COLUMNS - 1) as f32).min(GRID_STEP_MAX);
        let grid_w = GRID_TILE + step * (GRID_COLUMNS - 1) as f32;
        let start_x = ((p.w - grid_w) * 0.5).max(MARGIN);
        let mask: Option<super::tile::TileMask> = None;
        let lang = app.lang_code();

        p.push_clip(rayui::geom::Rect::new(0.0, shown.0, p.w, shown.1 - shown.0));
        for slot in slots.clone() {
            let package = packages[slot];
            let col = slot % GRID_COLUMNS;
            let row = slot / GRID_COLUMNS;
            let x = start_x + col as f32 * step;
            let ty = layout.top - scroll + row as f32 * layout.row;
            let on = !app.tag_drawer_open && slot == focused;
            let shape = Tile { x, y: ty, size: GRID_TILE };

            let base_rgb = package.manifest.rgb();
            let base = base_rgb.map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 });
            let overhang = if on { 14.0 } else { 8.0 };
            let tile_visible = ty - overhang < shown.1 && ty + GRID_TILE + 12.0 > shown.0;

            if tile_visible {
                let icon_tex = package
                    .icon_ref()
                    .and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
                if let Some(m) = mask {
                    m.background(p, &shape, base);
                } else {
                    shape.background(p, base);
                }
                if let Some(tex) = icon_tex {
                    p.texture(tex, x, ty, GRID_TILE, GRID_TILE, WHITE);
                } else {
                    let luma = 0.299 * base.r as f32 + 0.587 * base.g as f32 + 0.114 * base.b as f32;
                    let fg = if luma < 165.0 { WHITE } else { pal.on_surface };
                    if package.manifest.kind() == Kind::Service {
                        icons::chip(p, x + GRID_TILE * 0.5, ty + GRID_TILE * 0.5, GRID_TILE * 0.48, fg, base);
                    } else {
                        let initial: String = package.manifest.name_for(lang).chars().take(1).collect();
                        p.text_center(
                            &initial,
                            x + GRID_TILE * 0.5,
                            ty + GRID_TILE * 0.5,
                            initial_font_size(GRID_TILE),
                            Weight::Display,
                            fg,
                        );
                    }
                }
                let play_badge = if !services {
                    match app.app_playability(package.id()) {
                        gizlet_packages::local_assets::AppPlayability::Ready => None,
                        gizlet_packages::local_assets::AppPlayability::Offline { .. } => {
                            Some((carousel::AssetBadgeKind::Offline, app.t(T::BadgeNeedCard)))
                        }
                        gizlet_packages::local_assets::AppPlayability::Missing { .. } => {
                            Some((carousel::AssetBadgeKind::Missing, app.t(T::BadgeMissingAsset)))
                        }
                    }
                } else {
                    None
                };
                if play_badge.is_some() {
                    if let Some(m) = mask {
                        m.shade(p, &shape, alpha(BLACK, 0.36));
                    } else {
                        shape.shade(p, alpha(BLACK, 0.36));
                    }
                }
                if let Some(m) = mask {
                    m.border(p, &shape);
                } else {
                    shape.border(p);
                }
                if let Some((kind, label)) = play_badge {
                    let (bcx, bcy) = shape.badge_center(10.5);
                    let right = bcx + 10.5;
                    let max_w = (2.0 * (right - (x + GRID_TILE * 0.5))).max(21.0);
                    carousel::playability_badge(
                        p,
                        kind,
                        label,
                        right,
                        bcy - 10.5,
                        max_w,
                    );
                }
                if app.follows_dev(package.id()) {
                    shape.label_badge(p, "DEV");
                }
                if app.needs_update(package).is_some() {
                    carousel::needs_update_badge(
                        p,
                        app.t(T::NeedsUpdate),
                        x + GRID_TILE * 0.5,
                        ty + GRID_TILE - 10.0,
                        88.0,
                    );
                }
                if on {
                    if let Some(m) = mask {
                        m.focus(p, &shape, pop);
                    } else {
                        shape.focus(p, pop);
                    }
                }
            }

            if slot == focused {
                ui.library_grid_anchor = Some(FocusAnchor {
                    rect: (x, ty, GRID_TILE, GRID_TILE),
                    radius: GRID_TILE * 0.23,
                    base,
                });
            }

            let weight = if on { Weight::Bold } else { Weight::Regular };
            let label_c = if on { pal.on_surface } else { pal.on_surface_variant };
            let tile_cx = x + GRID_TILE * 0.5;
            let edge_w = 2.0 * (tile_cx - 8.0).min(p.w - 8.0 - tile_cx);
            let label_max = (step - 6.0).min(edge_w).max(40.0);
            let name = p.fit(package.manifest.name_for(lang), label_max, 21.0, weight);
            p.text_center(&name, tile_cx, ty + GRID_TILE + 24.0, 21.0, weight, label_c);

            if services {
                if let Some(svc) = app.installed_services().iter().find(|s| s.id() == package.id()) {
                    let (_, dot, status) = carousel::service_state_info(app, svc, &pal);
                    let max_sub_w = (step - 20.0).min((edge_w - 14.0).max(40.0)).max(40.0);
                    let sub = p.fit(&status, max_sub_w, 17.0, Weight::Regular);
                    let sub_w = p.measure(&sub, 17.0, Weight::Regular);
                    let sub_y = ty + GRID_TILE + 45.0;
                    let total_w = 12.0 + sub_w;
                    let sx = tile_cx - total_w * 0.5;
                    p.circle(sx + 4.0, sub_y, 4.0, dot);
                    p.text_mid(&sub, sx + 12.0, sub_y, 17.0, Weight::Regular, pal.on_surface_variant);
                }
            }
        }
        p.pop_clip();

        // Low-priority prefetch for ±1 row outside the visible window.
        let pre_start = slots.start.saturating_sub(GRID_COLUMNS);
        let pre_end = (slots.end + GRID_COLUMNS).min(count);
        for &pkg in &packages[pre_start..slots.start] {
            if let Some((path, stamp)) = pkg.icon_ref() {
                let _ = ui.art.request_icon(path, stamp, false, app.time);
            }
        }
        for &pkg in &packages[slots.end..pre_end] {
            if let Some((path, stamp)) = pkg.icon_ref() {
                let _ = ui.art.request_icon(path, stamp, false, app.time);
            }
        }

        if max_scroll > 0.0 {
            scroll_indicator(p, layout.top, room, scroll, max_scroll + room);
        }
    }

    // Animated right slide-out Tag filter drawer (`X` key), snapping within 0.002 for 0 FPS idle.
    let drawer_target = if app.tag_drawer_open { 1.0 } else { 0.0 };
    let next_t = ui.tag_drawer_t + (drawer_target - ui.tag_drawer_t) * (1.0 - (-20.0 * dt).exp());
    ui.tag_drawer_t = if (next_t - drawer_target).abs() < 0.002 { drawer_target } else { next_t };
    if ui.tag_drawer_t > 0.002 {
        draw_tag_drawer(ui, p, app, page, active_platform, active_tag, &available_tags, dt);
    } else {
        ui.tag_drawer_scroll = 0.0;
    }

    // Bottom button hints.
    if app.tag_drawer_open {
        let mut hints = vec![("B", app.t(T::Close))];
        if active_tag.is_some() {
            hints.push(("Y", app.t(T::ClearFilter)));
        }
        hints.push(("A", app.t(T::Select)));
        chrome::hints(p, app, &hints);
    } else {
        let mut hints = vec![("B", app.t(T::Back))];
        if !platforms.is_empty() {
            hints.push(("L/R", app.t(T::FilterPlatform)));
        } else if count > GRID_PAGE_SIZE {
            hints.push(("L/R", app.t(T::ChangePage)));
        }
        if count > 0 || !available_tags.is_empty() || active_tag.is_some() {
            hints.push(("X", app.t(T::Tags)));
        }
        if count > 0 {
            hints.push(("Y", app.t(T::StoreDetails)));
            hints.push(("A", app.t(if services { T::StoreManage } else { T::Open })));
        }
        chrome::hints(p, app, &hints);
    }
}

/// Dynamic single-row installed platform bar (`L`/`R`), shown only when `>= 2` platforms exist.
fn platform_bar(p: &mut Painter, app: &App, platforms: &[PlatformFilter], active: PlatformFilter, y: f32) {
    let pal = p.colors();
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);
    let cy = y + PLAT_BAR_H * 0.5;
    let (lg, rg) = (chrome::glyph(app, "L").to_string(), chrome::glyph(app, "R").to_string());
    let (lw, rw) = (icons::pill_width(p, &lg, 24.0), icons::pill_width(p, &rg, 24.0));
    let left = MARGIN + lw + 14.0;
    let right = p.w - MARGIN - rw - 14.0;
    let labels: Vec<&'static str> = platforms.iter().map(|f| app.t(f.label())).collect();
    let widths: Vec<f32> = labels
        .iter()
        .map(|l| (p.measure(l, 19.0, Weight::Bold) + 26.0).min(right - left))
        .collect();
    let gap = 6.0;
    let selected = platforms.iter().position(|&f| f == active).unwrap_or(0);
    let end = widths[..=selected].iter().sum::<f32>() + gap * selected as f32;
    let mut x = left - (end - (right - left)).max(0.0);

    p.push_clip(rayui::geom::Rect::new(left, y, (right - left).max(0.0), PLAT_BAR_H));
    for (index, (label, width)) in labels.iter().zip(widths).enumerate() {
        let on = index == selected;
        if on {
            p.rect(x, y + 2.0, width, PLAT_BAR_H - 4.0, (PLAT_BAR_H - 4.0) * 0.5, pal.on_surface);
        }
        let fitted = p.fit(label, width - 20.0, 19.0, Weight::Bold);
        p.text_center(
            &fitted,
            x + width * 0.5,
            cy,
            19.0,
            Weight::Bold,
            if on { pal.background_bottom } else { pal.on_surface_variant },
        );
        x += width + gap;
    }
    p.pop_clip();

    let first = selected == 0;
    let last = selected + 1 >= platforms.len();
    icons::pill_glyph(p, &lg, MARGIN + lw * 0.5, cy, 24.0, alpha(pal.on_surface_variant, if first { 0.35 } else { 0.9 }), hole);
    icons::pill_glyph(p, &rg, p.w - MARGIN - rw * 0.5, cy, 24.0, alpha(pal.on_surface_variant, if last { 0.35 } else { 0.9 }), hole);
}

#[allow(clippy::too_many_arguments)]
fn draw_tag_drawer(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    page: Page,
    active_platform: PlatformFilter,
    active_tag: Option<&'static str>,
    tags: &[(&'static str, usize)],
    dt: f32,
) {
    let pal = p.colors();
    let t = ease_out(ui.tag_drawer_t);
    let drawer_h = p.h - BOTTOM_H;
    let drawer_w = DRAWER_W_MAX.min(p.w * 0.44);
    let drawer_x = p.w - drawer_w * t;

    // Dimmed backdrop over the grid & header (leaving bottom hints crisp).
    p.rect(0.0, 0.0, p.w, drawer_h, 0.0, alpha(BLACK, 0.48 * t));

    // Drawer surface: left rounded corners (`r = 22.0`), right edge flush with viewport.
    let radius = 22.0;
    let bg = alpha(pal.surface, if pal.dark { 0.97 } else { 0.98 });
    p.shadow(drawer_x, 0.0, drawer_w + radius, drawer_h, radius, 16.0, 0.45 * t);
    p.rect(drawer_x, 0.0, drawer_w + radius, drawer_h, radius, bg);
    p.outline(drawer_x, 0.0, drawer_w + radius, drawer_h, radius, 1.5, alpha(pal.outline, 0.9));

    let pad_x = 18.0;
    let inner_w = drawer_w - pad_x * 2.0;
    let title = p.fit(app.t(T::FilterByTag), inner_w, 24.0, Weight::Display);
    p.text_mid(&title, drawer_x + pad_x, 34.0, 24.0, Weight::Display, pal.on_surface);

    let scope = if page == Page::Services {
        app.t(T::TagScopeServices).to_string()
    } else {
        T::TagScopePlatform.fmt(app.lang(), &[app.t(active_platform.label())])
    };
    let scope = p.fit(&scope, inner_w, 16.0, Weight::Regular);
    p.text_mid(&scope, drawer_x + pad_x, 62.0, 16.0, Weight::Regular, pal.on_surface_variant);
    p.rect(drawer_x + pad_x, 80.0, inner_w, 1.5, 0.0, alpha(pal.outline, 0.7));

    let list_top = 92.0;
    let list_bottom = drawer_h - 14.0;
    let view_h = (list_bottom - list_top).max(1.0);
    let total_rows = 1 + tags.len();
    let total_h = total_rows as f32 * DRAWER_ROW_STRIDE - (DRAWER_ROW_STRIDE - DRAWER_ROW_H);
    let max_scroll = (total_h - view_h).max(0.0);
    let focus_row = app.tag_drawer_focus.min(total_rows.saturating_sub(1));
    let focus_top = focus_row as f32 * DRAWER_ROW_STRIDE;
    let target_scroll = ui
        .tag_drawer_scroll
        .max(focus_top + DRAWER_ROW_H - view_h)
        .min(focus_top)
        .clamp(0.0, max_scroll);
    ui.tag_drawer_scroll = approach(ui.tag_drawer_scroll, target_scroll, 20.0, dt);

    let pop = if app.tag_drawer_open {
        ui.list_pop.update((42, focus_row), dt)
    } else {
        0.0
    };
    let pool_total = app.platform_pool_count_on(page);

    p.push_clip(rayui::geom::Rect::new(drawer_x, list_top - 4.0, drawer_w, view_h + 8.0));
    for row_idx in 0..total_rows {
        let ry = list_top + row_idx as f32 * DRAWER_ROW_STRIDE - ui.tag_drawer_scroll;
        if ry + DRAWER_ROW_H < list_top - 4.0 || ry > list_bottom + 4.0 {
            continue;
        }
        let (label, count, is_active) = if row_idx == 0 {
            (app.t(T::PlatformAll), pool_total, active_tag.is_none())
        } else {
            let (tag_id, c) = tags[row_idx - 1];
            (tag_label(tag_id).map_or(tag_id, |k| app.t(k)), c, active_tag == Some(tag_id))
        };
        let focused = app.tag_drawer_open && row_idx == focus_row;
        let rx = drawer_x + pad_x;
        let rw = inner_w - if max_scroll > 0.0 { 10.0 } else { 0.0 };
        let rcy = ry + DRAWER_ROW_H * 0.5;

        if focused {
            let fill = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
            p.rect(rx, ry, rw, DRAWER_ROW_H, 12.0, fill);
            let ring_c = mix(p.focus_color(), WHITE, (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0) * 0.3);
            p.outline(rx, ry, rw, DRAWER_ROW_H, 12.0, 2.5, ring_c);
        } else if is_active {
            p.rect(rx, ry, rw, DRAWER_ROW_H, 12.0, alpha(pal.surface_variant, 0.85));
        }

        // Active indicator dot on the left.
        let text_x = if is_active {
            p.circle(rx + 14.0, rcy, 4.5, pal.primary);
            rx + 28.0
        } else {
            rx + 14.0
        };

        // Right-aligned count capsule.
        let count_str = count.to_string();
        let count_w = (p.measure(&count_str, 15.0, Weight::Bold) + 16.0).max(28.0);
        let count_h = 24.0;
        let cx = rx + rw - count_w - 10.0;
        let count_bg = if focused || is_active {
            alpha(pal.primary, if pal.dark { 0.26 } else { 0.16 })
        } else {
            alpha(pal.outline, 0.55)
        };
        let count_fg = if focused || is_active { pal.primary } else { pal.on_surface_variant };
        p.rect(cx, rcy - count_h * 0.5, count_w, count_h, count_h * 0.5, count_bg);
        p.text_center(&count_str, cx + count_w * 0.5, rcy, 15.0, Weight::Bold, count_fg);

        let max_label_w = (cx - 10.0 - text_x).max(40.0);
        let weight = if focused || is_active { Weight::Bold } else { Weight::Regular };
        let fg = if focused {
            pal.on_surface
        } else if is_active {
            pal.primary
        } else {
            pal.on_surface_variant
        };
        let fitted = p.fit(label, max_label_w, 19.0, weight);
        p.text_mid(&fitted, text_x, rcy, 19.0, weight, fg);
    }
    if tags.is_empty() {
        let note_y = list_top + DRAWER_ROW_STRIDE + 16.0;
        let rx = drawer_x + pad_x;
        if app.store.checking {
            icons::spinner(p, rx + 12.0, note_y + 10.0, 9.0, 2.5, pal.primary);
            let label = p.fit(app.t(T::SyncingTags), (inner_w - 30.0).max(40.0), 17.0, Weight::Regular);
            p.text_mid(&label, rx + 30.0, note_y + 10.0, 17.0, Weight::Regular, pal.on_surface_variant);
        } else {
            for (i, line) in p.wrap(app.t(T::NoTagsAvailable), (inner_w - 16.0).max(40.0), 17.0, Weight::Regular).iter().take(3).enumerate() {
                p.text_mid(line, rx + 8.0, note_y + 10.0 + i as f32 * 22.0, 17.0, Weight::Regular, pal.on_surface_variant);
            }
        }
    }
    p.pop_clip();

    if max_scroll > 0.0 {
        let sx = drawer_x + drawer_w - 8.0;
        let thumb = (view_h * view_h / total_h).max(20.0).min(view_h);
        let progress = (ui.tag_drawer_scroll / max_scroll).clamp(0.0, 1.0);
        p.rect(sx, list_top, 3.5, view_h, 1.75, alpha(pal.outline, 0.8));
        p.rect(sx, list_top + (view_h - thumb) * progress, 3.5, thumb, 1.75, pal.faint);
    }
}

/// Prewarms visible Library / Services grid titles, platform labels, and Tag drawer labels
/// before `Painter::begin_frame()` so opening the grid or sliding the drawer hits 0 font stalls.
pub(super) fn prewarm(p: &mut Painter, app: &App) {
    let page = app.page();
    let services = page == Page::Services;
    let lang = app.lang_code();
    let pal = p.colors();

    p.prewarm_text(app.t(if services { T::Services } else { T::Library }), 26.0, Weight::Display);
    p.prewarm_text("0123456789 / ·", 16.0, Weight::Bold);
    if !services {
        for plat in app.installed_library_platforms() {
            p.prewarm_text(app.t(plat.label()), 19.0, Weight::Bold);
        }
    }

    let packages: Vec<&Package> = app.grid_packages().collect();
    let focused = app.grid_tile.min(packages.len().saturating_sub(1));
    let start = (focused / GRID_COLUMNS).saturating_sub(1) * GRID_COLUMNS;
    let end = (start + 4 * GRID_COLUMNS).min(packages.len());
    for &pkg in &packages[start..end] {
        let name = pkg.manifest.name_for(lang);
        p.prewarm_text(name, 21.0, Weight::Regular);
        p.prewarm_text(name, 21.0, Weight::Bold);
        if let Some(first) = name.chars().next() {
            let mut buf = [0u8; 4];
            p.prewarm_text(first.encode_utf8(&mut buf), initial_font_size(GRID_TILE), Weight::Display);
        }
        if services {
            if let Some(svc) = app.installed_services().iter().find(|s| s.id() == pkg.id()) {
                let (_, _, status) = carousel::service_state_info(app, svc, &pal);
                p.prewarm_text(&status, 17.0, Weight::Regular);
            }
        }
    }

    if let Some(tag_id) = app.active_tag_on(page) {
        if let Some(key) = tag_label(tag_id) {
            p.prewarm_text(app.t(key), 16.0, Weight::Bold);
        }
    }
    if app.tag_drawer_open {
        p.prewarm_text(app.t(T::FilterByTag), 24.0, Weight::Display);
        p.prewarm_text(app.t(T::PlatformAll), 19.0, Weight::Regular);
        p.prewarm_text(app.t(T::PlatformAll), 19.0, Weight::Bold);
        p.prewarm_text(app.t(T::SyncingTags), 17.0, Weight::Regular);
        p.prewarm_text(app.t(T::NoTagsAvailable), 17.0, Weight::Regular);
        p.prewarm_text("0123456789", 15.0, Weight::Bold);
        for (tag_id, _) in app.available_tags_on(page) {
            if let Some(key) = tag_label(tag_id) {
                p.prewarm_text(app.t(key), 19.0, Weight::Regular);
                p.prewarm_text(app.t(key), 19.0, Weight::Bold);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r36s_layout_keeps_focus_clearance_and_two_full_rows() {
        // R36S 640x480 with ZOOM = 1.2 -> 800x600 logical viewport.
        let shown_bottom = 600.0 - BOTTOM_H;

        let lib_bar = grid_layout(false, true);
        assert!(lib_bar.bar_y.is_some());
        assert!(lib_bar.top - lib_bar.shown_top >= 20.0, "row 0 focus ring needs >= 14u + breathing room");
        let row1_label_bottom = lib_bar.top + lib_bar.row + GRID_TILE + 24.0 + 10.5;
        assert!(row1_label_bottom <= shown_bottom, "Library with platform bar must fit two full rows: {row1_label_bottom} > {shown_bottom}");

        let lib_plain = grid_layout(false, false);
        assert!(lib_plain.bar_y.is_none());
        assert!(lib_plain.top - lib_plain.shown_top >= 18.0);
        assert!(lib_plain.top + lib_plain.row + GRID_TILE + 35.0 <= shown_bottom);

        let svc = grid_layout(true, false);
        assert!(svc.bar_y.is_none());
        let svc_row1_sub_bottom = svc.top + svc.row + GRID_TILE + 45.0 + 8.5;
        assert!(svc_row1_sub_bottom <= shown_bottom, "Services grid must fit two full rows with status sublines: {svc_row1_sub_bottom} > {shown_bottom}");
    }

    #[test]
    fn visible_slots_keeps_partial_rows_and_clamps() {
        // Row 0 is 148..308, row 1 is 332..492, row 2 starts at 516 (peeks into 528 bottom).
        assert_eq!(visible_slots(11, 148.0, LIB_CELL_H, LIB_ROW, (122.0, 490.0)), 0..8);
        assert_eq!(visible_slots(11, 148.0, LIB_CELL_H, LIB_ROW, (122.0, 528.0)), 0..11);
        assert_eq!(visible_slots(11, -50.0, LIB_CELL_H, LIB_ROW, (122.0, 528.0)), 4..11);
        assert!(visible_slots(0, 148.0, LIB_CELL_H, LIB_ROW, (122.0, 528.0)).is_empty());
    }
}
