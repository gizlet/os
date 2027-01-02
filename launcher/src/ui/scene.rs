//! Redesigned 640×480 (ZOOM = 1.5) page scenes between the 44 px top bar and
//! 88 px bottom caption band:
//! - `Home` (`Shelf` 3D coverflow of 196×196 cards + `查看全部` + optional `按平台`,
//!   `All` 4/5/6-col grid, `Platforms` 3D picker + single-platform grid)
//! - `Services` (`已安装` 5-col grid + 4 `系统服务` solid gradient tiles)
//! - `Power` (3 centered solid gradient tiles)
//! - `Store` (Gizlets carousel, full-width platform grids, sorted list and updates)
//! - `Kids` (3D coverflow without Dock)

use super::art::{ArtCache, FrameDraw, Shape};
use super::carousel;
use super::chrome::{Caption, BAND_H, SIDE, TOP_H};
use super::glyphs::{
    approach_unit, badge, chip, chip_w, cover, draw_download_overlay, draw_download_overlay_rect, draw_scrollbar,
    draw_unplayable_overlay, ease_out, ease_out_back, glyph, grayscale_color, hairline, pop_at, ring, rounded_gradient,
    Badge, Glyph, Spring, UnplayableOverlayKind, BLACK, BLUE, BODY, CAPTION, CARD_CORNER, GREEN, GREY, INK, LABEL,
    ORANGE, RED, SMALL, TEAL, TITLE, WHITE,
};
use super::panels::power_visual;
use super::{approach, Ui};
use crate::app::{
    App, Drawer, HomeItem, HomeView, Page, ShelfMotion, SystemServiceKind, ViewMode, POWER_TILES, SHELF_HOME,
    SHELF_HOME_PLAT, SHELF_KIDS, SHELF_STORE, SHELF_WRAP_MIN,
};
use crate::assets::{platform, PLATFORMS};
use crate::i18n::{human_size, T};
use crate::storefront::{CatalogStatus, JobStatus, StoreKind, StoreSection};
use gizlet_packages::apps;
use gizlet_packages::inbox;
use gizlet_packages::local_assets::AppPlayability;
use gizlet_packages::store::Summary;
use gizlet_packages::store_jobs::Job;
use rayui::ffi::{Color, Texture2D};
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use rayui::widgets::Places;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

const GAP: f32 = 6.0;
const TILE_R: f32 = 4.0;
const HEADER: f32 = 52.0;
const BANNER_H: f32 = 152.0;
const CARD: f32 = 196.0;
/// 16:9 landscape card size for Store Featured 3D Coverflow (matches `~device/cover.png` 640×360).
const STORE_CARD_W: f32 = 352.0;
const STORE_CARD_H: f32 = 198.0;
const STORE_CARD_R: f32 = 18.0;
/// Dimming tint paired with `grayscale = 1.0` for unplayable Home tiles.
const UNPLAYABLE_TINT: Color = rgb(0xb8b8b8);

fn unplayable_overlay_kind(app: &App, id: &str) -> Option<UnplayableOverlayKind> {
    match app.app_playability(id) {
        AppPlayability::Missing { .. } => Some(UnplayableOverlayKind::MissingAsset),
        AppPlayability::Offline { .. } => Some(UnplayableOverlayKind::OfflineCard),
        AppPlayability::Ready => app
            .dropped_gzl_missing_runtime
            .contains_key(id)
            .then_some(UnplayableOverlayKind::MissingRuntime),
    }
}
const CARD_PAD: f32 = 12.0;
const MAX_BAKES_PER_FRAME: usize = 2;

const OWNER_HOME: u64 = 0x4c41_554e_4348_0001;
const OWNER_HOME_PLAT: u64 = 0x4c41_554e_4348_0003;
const OWNER_KIDS: u64 = 0x4c41_554e_4348_0004;
const OWNER_STORE: u64 = 0x4c41_554e_4348_0005;

const POS_SPRING: (f32, f32) = (210.0, 29.0);
const SWING_SPRING: (f32, f32) = (180.0, 18.0);

#[derive(Default)]
struct ShelfAnim {
    pos: Spring,
    swing: Spring,
    last_sel: Option<usize>,
    last_count: usize,
    last_step_acc: i64,
    last_edge_seq: u64,
    born: f64,
    moved: f64,
}

impl ShelfAnim {
    fn update(&mut self, sel: usize, count: usize, motion: ShelfMotion, now: f64, dt: f32) {
        if count == 0 {
            self.last_sel = None;
            self.last_count = 0;
            self.last_step_acc = motion.step_acc;
            self.last_edge_seq = motion.edge_seq;
            return;
        }
        let sel = sel.min(count - 1);
        let wraps = count >= SHELF_WRAP_MIN;
        let step_delta = motion.step_acc.wrapping_sub(self.last_step_acc);
        let edge_bumped = motion.edge_seq != self.last_edge_seq;
        self.last_step_acc = motion.step_acc;
        self.last_edge_seq = motion.edge_seq;
        match self.last_sel {
            None => {
                self.pos = Spring { value: sel as f32, velocity: 0.0, target: sel as f32 };
                self.swing = Spring::default();
                self.born = now;
                self.moved = now;
            }
            Some(prev) if self.last_count != count => {
                if wraps {
                    let n = count as f32;
                    let mut d = (self.pos.value - sel as f32).rem_euclid(n);
                    if d > n * 0.5 {
                        d -= n;
                    }
                    self.pos.value = sel as f32 + d;
                } else {
                    self.pos.value = self.pos.value.clamp(-0.35, (count - 1) as f32 + 0.35);
                }
                self.pos.target = sel as f32;
                self.pos.velocity = 0.0;
                if prev != sel {
                    self.moved = now;
                }
            }
            Some(prev) if prev != sel || step_delta != 0 => {
                if wraps {
                    let n = count as f32;
                    let delta = if step_delta != 0 {
                        let candidate = self.pos.target + step_delta as f32;
                        if (candidate.round() as i64).rem_euclid(count as i64) == sel as i64 {
                            step_delta as f32
                        } else {
                            let mut d = (sel as f32 - self.pos.target).rem_euclid(n);
                            if d > n * 0.5 {
                                d -= n;
                            }
                            d
                        }
                    } else {
                        let mut d = (sel as f32 - self.pos.target).rem_euclid(n);
                        if d > n * 0.5 {
                            d -= n;
                        }
                        d
                    };
                    self.pos.target += delta;
                    self.swing.velocity -= delta.clamp(-2.0, 2.0) * 165.0;
                } else {
                    let delta = sel as f32 - self.pos.target;
                    self.pos.target = sel as f32;
                    self.swing.velocity -= delta.clamp(-2.0, 2.0) * 165.0;
                }
                self.moved = now;
            }
            _ => {}
        }
        if edge_bumped && !wraps {
            let dir = motion.edge_dir.signum() as f32;
            self.pos.velocity += dir * 2.2;
            self.swing.velocity -= dir * 95.0;
            self.moved = now;
        }
        self.last_sel = Some(sel);
        self.last_count = count;
        self.pos.step(POS_SPRING, dt);
        self.swing.target = 0.0;
        self.swing.step(SWING_SPRING, dt);
    }

    fn moving(&self, now: f64) -> bool {
        self.pos.moving() || self.swing.moving() || now - self.moved < 0.24 || now - self.born < 0.30
    }
}

#[derive(Default)]
pub struct SceneUi {
    home_shelf: ShelfAnim,
    home_plat_shelf: ShelfAnim,
    kids_shelf: ShelfAnim,
    store_shelf: ShelfAnim,
    home_grid_y: f32,
    home_grid_target: f32,
    pub(super) home_list_y: f32,
    pub(super) home_list_target: f32,
    store_grid_y: f32,
    store_grid_target: f32,
    pub(super) store_list_y: f32,
    pub(super) store_list_target: f32,
    services_y: f32,
    services_target: f32,
    last_grid_key: (u8, usize),
    grid_moved: f64,
    last_carousel: usize,
    carousel_prev: Option<usize>,
    carousel_fade: f32,
    active_backdrop: Option<(Option<usize>, Option<usize>, f32)>,
    pending_bakes: bool,
    last_store_key: Option<(StoreSection, Option<usize>, StoreKind, u32)>,
}

impl SceneUi {
    pub fn has_pending_bakes(&self) -> bool {
        self.pending_bakes
    }

    pub fn store_scrolling(&self) -> bool {
        (self.store_grid_y - self.store_grid_target).abs() > 2.0
            || (self.carousel_prev.is_some() && self.carousel_fade < 0.998)
    }

    pub fn moving(&self, now: f64, page: Page, app: &App) -> bool {
        let shelf = match page {
            Page::Home if !app.in_home_list() && app.home_on_platform_picker() => self.home_plat_shelf.moving(now),
            Page::Home if !app.in_home_list() && app.home_view_mode() == ViewMode::Coverflow => {
                self.home_shelf.moving(now)
            }
            Page::Store if !app.in_store_all_list() && app.store_view_mode() == ViewMode::Coverflow => {
                self.store_shelf.moving(now)
            }
            Page::Kids => self.kids_shelf.moving(now),
            _ => false,
        };
        let scroll = match page {
            Page::Home if app.in_home_list() => (self.home_list_y - self.home_list_target).abs() > 0.25,
            Page::Home | Page::Library
                if !app.home_on_platform_picker()
                    && !(page == Page::Home && app.home_view_mode() == ViewMode::Coverflow) =>
            {
                (self.home_grid_y - self.home_grid_target).abs() > 0.25
            }
            Page::Store if app.in_store_all_list() => (self.store_list_y - self.store_list_target).abs() > 0.25,
            Page::Store if app.store_view_mode() == ViewMode::Grid => {
                (self.store_grid_y - self.store_grid_target).abs() > 0.25
            }
            Page::Services => (self.services_y - self.services_target).abs() > 0.25,
            _ => false,
        };
        let car = page == Page::Store && self.carousel_prev.is_some() && self.carousel_fade < 0.998;
        let bg = self.active_backdrop.is_some_and(|(_, _, t)| t < 0.998);
        shelf || scroll || car || bg || now - self.grid_moved < 0.24
    }

    /// Deterministic hash of visual scene positions so cached frosted backdrops
    /// repaint immediately when any scroll, shelf, carousel fade, or platform art changes.
    pub fn state_sig(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.home_shelf.pos.value.to_bits().hash(&mut h);
        self.home_shelf.swing.value.to_bits().hash(&mut h);
        self.home_plat_shelf.pos.value.to_bits().hash(&mut h);
        self.kids_shelf.pos.value.to_bits().hash(&mut h);
        self.store_shelf.pos.value.to_bits().hash(&mut h);
        self.store_shelf.swing.value.to_bits().hash(&mut h);
        self.home_grid_y.to_bits().hash(&mut h);
        self.home_list_y.to_bits().hash(&mut h);
        self.store_grid_y.to_bits().hash(&mut h);
        self.store_list_y.to_bits().hash(&mut h);
        self.services_y.to_bits().hash(&mut h);
        self.last_carousel.hash(&mut h);
        self.carousel_prev.hash(&mut h);
        self.carousel_fade.to_bits().hash(&mut h);
        if let Some((prev, cur, t)) = self.active_backdrop {
            (1u8, prev, cur, t.to_bits()).hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
        h.finish()
    }

    fn grid_pop(&mut self, tag: u8, sel: usize, now: f64) -> f32 {
        if self.last_grid_key != (tag, sel) {
            self.last_grid_key = (tag, sel);
            self.grid_moved = now;
        }
        pop_at(now, self.grid_moved)
    }

    fn track_backdrop(&mut self, want: Option<usize>, dt: f32) {
        match self.active_backdrop {
            None => {
                self.active_backdrop = Some((None, want, 1.0));
            }
            Some((prev, cur, t)) => {
                if cur != want {
                    self.active_backdrop = Some((cur, want, 0.0));
                } else if t < 1.0 {
                    let nt = approach_unit(t, 1.0, 9.0, dt);
                    self.active_backdrop = Some((prev, cur, nt));
                }
            }
        }
    }
}

fn card_distance(k: usize, pos: f32, count: usize) -> f32 {
    if count < SHELF_WRAP_MIN {
        return k as f32 - pos;
    }
    let n = count as f32;
    let mut d = (k as f32 - pos).rem_euclid(n);
    if d > n * 0.5 {
        d -= n;
    }
    d
}

fn visible_cards(pos: f32, count: usize) -> Vec<(usize, f32)> {
    let mut out: Vec<(usize, f32)> =
        (0..count).map(|k| (k, card_distance(k, pos, count))).filter(|(_, d)| d.abs() < 2.95).collect();
    out.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    out
}

fn stage_y(h: f32) -> f32 {
    TOP_H + (h - BAND_H - TOP_H) * 0.47
}

/// Logical-unit `(cx, cy, size)` of the focused card on the Home / Kids 3D shelf.
pub(super) fn shelf_focus_origin(p: &Painter) -> (f32, f32, f32) {
    (p.w * 0.5, stage_y(p.h), CARD * 1.10)
}

fn id_color(id: &str) -> Color {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    const PALETTE: [u32; 8] = [0x2f8fe0, 0x2fae78, 0x8a62e8, 0xe5822b, 0x16a2a0, 0xd64045, 0x5b5fe0, 0xd48824];
    rgb(PALETTE[(h.finish() as usize) % PALETTE.len()])
}

fn pkg_color(pkg: &apps::App) -> Color {
    if let Some([r, g, b]) = pkg.manifest.rgb() {
        Color { r, g, b, a: 255 }
    } else {
        id_color(pkg.id())
    }
}

fn summary_color(g: &Summary) -> Color {
    if let Some([r, g, b]) = g.rgb() {
        Color { r, g, b, a: 255 }
    } else {
        id_color(&g.id)
    }
}

fn job_visual<'a>(ui: &mut Ui, app: &'a App, job: &'a Job, now: f64) -> (Option<Texture2D>, &'a str, Color) {
    let lc = app.lang_code();
    let summary = app.store.summary_for_job(job);
    let tex = summary
        .and_then(|s| app.store.art_path(s.device_icon_url.as_deref()))
        .and_then(|path| ui.art.get(path, Shape::Icon, now))
        .map(|(t, _)| t);
    let name = summary.map_or(job.name.as_str(), |s| s.name_for(lc));
    let color = summary.map_or_else(|| id_color(&job.id), summary_color);
    (tex, name, color)
}

fn pending_item_color(item: &inbox::PendingItem) -> Color {
    if let Some([r, g, b]) = item.rgb() {
        Color { r, g, b, a: 255 }
    } else {
        id_color(&item.id)
    }
}

fn inbox_visual<'a>(ui: &mut Ui, app: &'a App, item: &'a inbox::PendingItem, now: f64) -> (Option<Texture2D>, &'a str, Color) {
    let lc = app.lang_code();
    let tex = item
        .icon_path
        .as_deref()
        .and_then(|path| ui.art.get(path, Shape::Icon, now))
        .map(|(t, _)| t);
    (tex, item.name_for(lc), pending_item_color(item))
}

/// Runs strictly BEFORE `BeginDrawing()`: steps 3D shelf springs, lazily uploads
/// visible embedded platform art (bounded per frame), and bakes at most
/// `MAX_BAKES_PER_FRAME` dirty visible 196×196 shelf cards into `Painter`'s FBO cache.
pub fn prepare_shelf_cards(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let page = app.page();
    let now = app.time;
    ui.scene.pending_bakes = false;
    ui.platform_art.clear_pending();
    p.keep_target_owner(OWNER_HOME);
    p.keep_target_owner(OWNER_HOME_PLAT);
    p.keep_target_owner(OWNER_KIDS);
    p.keep_target_owner(OWNER_STORE);

    if page == Page::Store {
        let store_key = (app.store.section, app.store.store_platform, app.store.store_kind, app.store.store_tags);
        if ui.scene.last_store_key != Some(store_key) {
            if ui.scene.last_store_key.is_some() {
                ui.scene.store_grid_y = 0.0;
                ui.scene.store_grid_target = 0.0;
                ui.scene.store_list_y = 0.0;
                ui.scene.store_list_target = 0.0;
                ui.scene.store_shelf = ShelfAnim::default();
            }
            ui.scene.last_store_key = Some(store_key);
            ui.art.clear_low_priority();
        }
    }

    // Track platform backdrop crossfade.
    let want_bg = if app.home_on_platform_picker() {
        let plats = app.home_installed_platform_indices();
        plats.get(app.redesign.home_plat_sel).copied()
    } else {
        None
    };
    ui.scene.track_backdrop(want_bg, dt);

    // Track Store hero carousel crossfade.
    if page == Page::Store {
        let cur = app.store.carousel;
        if ui.scene.last_carousel != cur {
            ui.scene.carousel_prev = Some(ui.scene.last_carousel);
            ui.scene.last_carousel = cur;
            ui.scene.carousel_fade = 0.0;
        } else if ui.scene.carousel_prev.is_some() {
            ui.scene.carousel_fade = approach_unit(ui.scene.carousel_fade, 1.0, 9.0, dt);
            if ui.scene.carousel_fade >= 0.998 {
                ui.scene.carousel_prev = None;
                ui.scene.carousel_fade = 1.0;
            }
        }
    }

    let px = (p.scale * p.dpi).max(1.0);
    let side = ((CARD + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;
    let dark = p.colors().dark;
    let font_gen = p.fonts.generation();
    let l = app.lang();
    let lc = app.lang_code();
    let max_bakes = if ui.page_since < 0.16 { 1 } else { MAX_BAKES_PER_FRAME };
    let mut bakes = 0usize;

    match page {
        Page::Home if !app.in_home_list() && app.home_on_platform_picker() => {
            let plats = app.home_installed_platform_indices();
            ui.scene.home_plat_shelf.update(
                app.redesign.home_plat_sel,
                plats.len(),
                app.redesign.shelf_motion[SHELF_HOME_PLAT],
                now,
                dt,
            );
            let mut shown = visible_cards(ui.scene.home_plat_shelf.pos.value, plats.len());
            shown.reverse();
            let vis_icons: Vec<usize> = shown.iter().map(|&(k, _)| plats[k]).collect();
            let mut vis_bgs = Vec::with_capacity(2);
            if let Some(bg) = want_bg {
                vis_bgs.push(bg);
            }
            if let Some((Some(prev), _, _)) = ui.scene.active_backdrop {
                if !vis_bgs.contains(&prev) {
                    vis_bgs.push(prev);
                }
            }
            ui.platform_art.ensure_visible(&vis_icons, &vis_bgs, 2);
            for (k, _) in shown {
                let pi = plats[k];
                let tex = ui.platform_art.icon(pi);
                let tex_id = tex.map_or(0, |t| t.id);
                let key = (OWNER_HOME_PLAT, k as u64);
                let mut h = DefaultHasher::new();
                (pi, side, px.to_bits(), dark, tex_id, if tex_id == 0 { font_gen } else { 0 }).hash(&mut h);
                let sig = h.finish();
                if p.has_cached_target(key, side, side, sig) {
                    let _ = p.cached_target(key);
                } else if bakes < MAX_BAKES_PER_FRAME {
                    bakes += 1;
                    let pl = &PLATFORMS[pi];
                    p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                        paint_app_card(p, &mut ui.art, tex, true, pl.display_name(l), rgb(pl.hue), false);
                    });
                } else {
                    ui.scene.pending_bakes = true;
                    let _ = p.cached_target(key);
                }
                p.mark_target_prepared(key);
            }
        }
        Page::Home if !app.in_home_list() && app.home_view_mode() == ViewMode::Coverflow => {
            let is_recent_shelf = app.redesign.home_view == HomeView::Shelf;
            let shelf_items = app.home_scope_items();
            let total = if is_recent_shelf { app.home_shelf_len() } else { shelf_items.len() };
            ui.scene.home_shelf.update(app.home_tile, total, app.redesign.shelf_motion[SHELF_HOME], now, dt);
            let recent_n = shelf_items.len();
            let plat_count = app.home_installed_platform_indices().len();
            // Bake center-first so the focused card is always ready before outer cards.
            let mut shown = visible_cards(ui.scene.home_shelf.pos.value, total);
            shown.reverse();
            for (k, _) in shown {
                let key = (OWNER_HOME, k as u64);
                let mut h = DefaultHasher::new();
                (k, side, px.to_bits(), dark, lc).hash(&mut h);
                if k < recent_n {
                    match shelf_items[k] {
                        HomeItem::Installed(pkg) => {
                            let (tex, is_boxart) = resolve_app_art_tex(&mut ui.art, app, pkg, now);
                            let unplayable = app
                                .package_activity_status(pkg.id())
                                .is_none()
                                .then(|| unplayable_overlay_kind(app, pkg.id()))
                                .flatten();
                            let tex_id = tex.map_or(0, |t| t.id);
                            let needs_update = app.needs_update(pkg).is_some();
                            (pkg.id(), tex_id, is_boxart, needs_update, unplayable, if tex_id == 0 { font_gen } else { 0 }).hash(&mut h);
                            let sig = h.finish();
                            if p.has_cached_target(key, side, side, sig) {
                                let _ = p.cached_target(key);
                            } else if bakes < MAX_BAKES_PER_FRAME {
                                bakes += 1;
                                let name = pkg.manifest.name_for(lc);
                                let color = pkg_color(pkg);
                                let opaque = is_boxart || tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                                p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                                    paint_app_card_art(p, &mut ui.art, tex, is_boxart, opaque, name, color, unplayable.is_some());
                                    if let Some(kind) = unplayable {
                                        draw_unplayable_overlay(p, 0.0, 0.0, CARD, CARD * CARD_CORNER, kind);
                                    }
                                    if needs_update {
                                        badge(p, CARD - 20.0, 20.0, rgb(super::home::NEEDS_UPDATE_RED), Badge::Update);
                                    }
                                });
                            } else {
                                ui.scene.pending_bakes = true;
                                let _ = p.cached_target(key);
                            }
                        }
                        HomeItem::Downloading(job, _) => {
                            let (tex, name, color) = job_visual(ui, app, job, now);
                            let tex_id = tex.map_or(0, |t| t.id);
                            (job.id.as_str(), tex_id, if tex_id == 0 { font_gen } else { 0 }).hash(&mut h);
                            let sig = h.finish();
                            if p.has_cached_target(key, side, side, sig) {
                                let _ = p.cached_target(key);
                            } else if bakes < MAX_BAKES_PER_FRAME {
                                bakes += 1;
                                let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                                p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                                    paint_app_card(p, &mut ui.art, tex, opaque, name, color, false);
                                });
                            } else {
                                ui.scene.pending_bakes = true;
                                let _ = p.cached_target(key);
                            }
                        }
                        HomeItem::Unpacking(item, _) => {
                            let (tex, name, color) = inbox_visual(ui, app, item, now);
                            let tex_id = tex.map_or(0, |t| t.id);
                            (item.id.as_str(), tex_id, if tex_id == 0 { font_gen } else { 0 }).hash(&mut h);
                            let sig = h.finish();
                            if p.has_cached_target(key, side, side, sig) {
                                let _ = p.cached_target(key);
                            } else if bakes < MAX_BAKES_PER_FRAME {
                                bakes += 1;
                                let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                                p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                                    paint_app_card(p, &mut ui.art, tex, opaque, name, color, false);
                                });
                            } else {
                                ui.scene.pending_bakes = true;
                                let _ = p.cached_target(key);
                            }
                        }
                    }
                } else if is_recent_shelf {
                    (plat_count, font_gen).hash(&mut h);
                    let sig = h.finish();
                    if p.has_cached_target(key, side, side, sig) {
                        let _ = p.cached_target(key);
                    } else if bakes < MAX_BAKES_PER_FRAME {
                        bakes += 1;
                        let title = T::ByPlatform.get(l);
                        let sub = T::ShelfCount.fmt(l, &[&plat_count.to_string()]);
                        p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                            paint_platforms_card(p, title, &sub);
                        });
                    } else {
                        ui.scene.pending_bakes = true;
                        let _ = p.cached_target(key);
                    }
                }
                p.mark_target_prepared(key);
            }
        }
        Page::Store if !app.in_store_all_list() && app.store_view_mode() == ViewMode::Coverflow => {
            let items = app.store.browse_display_items();
            let total = items.len();
            let wide = app.store.section == StoreSection::Featured;
            let (cw, ch, cr) = if wide {
                (STORE_CARD_W, STORE_CARD_H, STORE_CARD_R)
            } else {
                (CARD, CARD, CARD * CARD_CORNER)
            };
            let wide_px = px.min(1.5);
            let tw = ((cw + 2.0 * CARD_PAD) * wide_px).round().max(1.0) as u32;
            let th = ((ch + 2.0 * CARD_PAD) * wide_px).round().max(1.0) as u32;
            ui.scene.store_shelf.update(app.store.store_sel, total, app.redesign.shelf_motion[SHELF_STORE], now, dt);
            let mut shown = visible_cards(ui.scene.store_shelf.pos.value, total);
            shown.reverse();
            for (k, _) in shown {
                let g = &items[k];
                let has_update = app.store.update_for(&g.id).is_some();
                let installed = app.installed_package(&g.id).is_some();
                let key = (OWNER_STORE, k as u64);
                let mut h = DefaultHasher::new();
                if wide {
                    let cover_tex = app
                        .store
                        .art_path(g.device_cover_url.as_deref())
                        .and_then(|path| ui.art.get(path, Shape::Frame, now))
                        .map(|(t, _)| t)
                        .filter(|t| t.id != 0);
                    let icon_tex = if cover_tex.is_some() {
                        None
                    } else {
                        app.store
                            .art_path(g.device_icon_url.as_deref())
                            .and_then(|path| ui.art.get(path, Shape::Icon, now))
                            .map(|(t, _)| t)
                            .filter(|t| t.id != 0)
                    };
                    let cover_id = cover_tex.map_or(0, |t| t.id);
                    let icon_id = icon_tex.map_or(0, |t| t.id);
                    (k, g.id.as_str(), g.repo.as_str(), true, tw, th, wide_px.to_bits(), dark, lc).hash(&mut h);
                    (cover_id, icon_id, has_update, installed, if cover_id == 0 { font_gen } else { 0 }).hash(&mut h);
                    let sig = h.finish();
                    if p.has_cached_target(key, tw, th, sig) {
                        let _ = p.cached_target(key);
                    } else if bakes < max_bakes {
                        bakes += 1;
                        let name = g.name_for(lc);
                        let color = summary_color(g);
                        p.paint_target_cached(key, tw, th, Some(sig), (CARD_PAD, CARD_PAD), wide_px, |p| {
                            paint_wide_store_card(p, &mut ui.art, cover_tex, icon_tex, name, color, cw, ch, cr);
                            if has_update {
                                badge(p, cw - 20.0, 20.0, rgb(ORANGE), Badge::Update);
                            } else if installed {
                                badge(p, cw - 20.0, 20.0, rgb(GREEN), Badge::Installed);
                            }
                        });
                    } else {
                        ui.scene.pending_bakes = true;
                        let _ = p.cached_target(key);
                    }
                } else {
                    let tex = app
                        .store
                        .art_path(g.device_icon_url.as_deref())
                        .and_then(|path| ui.art.get(path, Shape::Icon, now))
                        .map(|(t, _)| t);
                    let tex_id = tex.map_or(0, |t| t.id);
                    (
                        k,
                        g.id.as_str(),
                        g.repo.as_str(),
                        false,
                        side,
                        px.to_bits(),
                        dark,
                        lc,
                        tex_id,
                        has_update,
                        installed,
                        if tex_id == 0 { font_gen } else { 0 },
                    )
                        .hash(&mut h);
                    let sig = h.finish();
                    if p.has_cached_target(key, side, side, sig) {
                        let _ = p.cached_target(key);
                    } else if bakes < MAX_BAKES_PER_FRAME {
                        bakes += 1;
                        let name = g.name_for(lc);
                        let color = summary_color(g);
                        let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                        p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                            paint_app_card(p, &mut ui.art, tex, opaque, name, color, false);
                            if has_update {
                                badge(p, CARD - 20.0, 20.0, rgb(ORANGE), Badge::Update);
                            } else if installed {
                                badge(p, CARD - 20.0, 20.0, rgb(GREEN), Badge::Installed);
                            }
                        });
                    } else {
                        ui.scene.pending_bakes = true;
                        let _ = p.cached_target(key);
                    }
                }
                p.mark_target_prepared(key);
            }
        }
        Page::Kids => {
            let kids = app.kids_apps();
            ui.scene.kids_shelf.update(app.home_tile, kids.len(), app.redesign.shelf_motion[SHELF_KIDS], now, dt);
            let mut shown = visible_cards(ui.scene.kids_shelf.pos.value, kids.len());
            shown.reverse();
            for (k, _) in shown {
                let pkg = kids[k];
                let (tex, is_boxart) = resolve_app_art_tex(&mut ui.art, app, pkg, now);
                let unplayable = unplayable_overlay_kind(app, pkg.id());
                let tex_id = tex.map_or(0, |t| t.id);
                let key = (OWNER_KIDS, k as u64);
                let mut h = DefaultHasher::new();
                (k, pkg.id(), side, px.to_bits(), dark, tex_id, is_boxart, if tex_id == 0 { font_gen } else { 0 }, unplayable).hash(&mut h);
                let sig = h.finish();
                if p.has_cached_target(key, side, side, sig) {
                    let _ = p.cached_target(key);
                } else if bakes < MAX_BAKES_PER_FRAME {
                    bakes += 1;
                    let name = pkg.manifest.name_for(lc);
                    let color = pkg_color(pkg);
                    let opaque = is_boxart || tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    p.paint_target_cached(key, side, side, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                        paint_app_card_art(p, &mut ui.art, tex, is_boxart, opaque, name, color, unplayable.is_some());
                        if let Some(kind) = unplayable {
                            draw_unplayable_overlay(p, 0.0, 0.0, CARD, CARD * CARD_CORNER, kind);
                        }
                    });
                } else {
                    ui.scene.pending_bakes = true;
                    let _ = p.cached_target(key);
                }
                p.mark_target_prepared(key);
            }
        }
        _ => {}
    }

    if app.redesign.drawer == Drawer::StoreNav {
        use crate::app::redesign::STORE_MENU;
        let selected = STORE_MENU.get(app.redesign.store_nav_sel).copied();
        let mut icons = Vec::with_capacity(STORE_MENU.len());
        if let Some(i) = selected.and_then(super::panels::store_nav_art_index) {
            icons.push(i);
        }
        for &item in STORE_MENU.iter().filter(|&&item| Some(item) != selected) {
            if let Some(i) = super::panels::store_nav_art_index(item) {
                icons.push(i);
            }
        }
        if !icons.is_empty() {
            ui.platform_art.ensure_visible(&icons, &[], 2);
        }
    }
    if app.redesign.drawer == Drawer::HomeNav {
        use crate::app::HomeNavItem;
        let items = app.home_nav_items();
        let selected = items.get(app.redesign.home_nav_sel).copied();
        let mut icons = Vec::with_capacity(items.len());
        if let Some(HomeNavItem::Platform(i)) = selected {
            icons.push(i);
        }
        for item in items.into_iter().filter(|&item| Some(item) != selected) {
            if let HomeNavItem::Platform(i) = item {
                icons.push(i);
            }
        }
        if !icons.is_empty() {
            ui.platform_art.ensure_visible(&icons, &[], 2);
        }
    }
}

/// Draws the background + optional blurred platform backdrop scrims.
pub fn draw_backdrop(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) -> bool {
    let aura_moving = ui.bg.draw(p, app, dt);
    if let Some((prev, cur, t)) = ui.scene.active_backdrop {
        let e = ease_out(t);
        let prev_tex = prev.and_then(|i| ui.platform_art.backdrop(i));
        let cur_tex = cur.and_then(|i| ui.platform_art.backdrop(i));
        let amt = match (prev_tex.is_some(), cur_tex.is_some()) {
            (false, false) => 0.0,
            (false, true) => e,
            (true, false) => 1.0 - e,
            (true, true) => 1.0,
        };
        if amt > 0.005 {
            let pal = p.colors();
            let (w, h) = (p.w, p.h);
            let (bx, by, bw, bh) = (-24.0, -18.0, w + 48.0, h + 36.0);
            if let Some(tex) = prev_tex {
                let a = if cur_tex.is_some() { 1.0 } else { 1.0 - e };
                cover(p, tex, 0.5, bx, by, bw, bh, alpha(WHITE, a));
            }
            if let Some(tex) = cur_tex {
                cover(p, tex, 0.5, bx, by, bw, bh, alpha(WHITE, e));
            }
            p.rect(0.0, 0.0, w, h, 0.0, alpha(pal.background_bottom, 0.40 * amt));
            p.gradient_v(0.0, 0.0, w, h * 0.32, alpha(pal.background_bottom, 0.55 * amt), alpha(pal.background_bottom, 0.0));
            p.gradient_v(0.0, h * 0.56, w, h * 0.44, alpha(pal.background_bottom, 0.0), alpha(pal.background_bottom, 0.88 * amt));
            p.circle_gradient(w * 0.5, stage_y(h), h * 0.55, alpha(WHITE, 0.07 * amt), alpha(WHITE, 0.0));
        }
    }
    aura_moving
}

/// Draws the redesigned page content for `Home`, `Library`, `Services`, `Power`, `Store`, or `Kids`.
pub fn draw_page(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let show_ring = app.redesign.drawer == Drawer::None
        && !app.redesign.top_nav_focused
        && !app.redesign.sub_nav_focused;
    match app.page() {
        Page::Home | Page::Library => {
            if app.in_home_list() {
                super::dense_list::draw_home_list(ui, p, app, dt);
            } else if app.redesign.home_view == HomeView::Services {
                draw_home_services(ui, p, app, dt, show_ring);
            } else if app.redesign.home_view == HomeView::Screenshots {
                super::screenshots::draw_home_screenshots(ui, p, app, dt, show_ring);
            } else if app.redesign.home_view == HomeView::Updates {
                draw_home_updates(ui, p, app, dt, show_ring);
            } else if app.home_on_platform_picker() {
                let n = app.home_installed_platform_indices().len();
                if n == 0 {
                    draw_empty(p, app.t(T::NoInstalledApps), app.t(T::NoInstalledAppsBody));
                } else {
                    draw_shelf(p, &ui.scene.home_plat_shelf, OWNER_HOME_PLAT, n, app.time, show_ring, 0.0, |_| true, |_| None);
                }
            } else if app.home_shows_welcome_cover() {
                draw_pocket_welcome_cover(p, app, show_ring);
            } else if app.page() == Page::Home && app.home_view_mode() == ViewMode::Coverflow {
                let is_recent_shelf = app.redesign.home_view == HomeView::Shelf;
                let shelf_items = app.home_scope_items();
                let n = if is_recent_shelf { app.home_shelf_len() } else { shelf_items.len() };
                if !app.kids {
                    super::dense_list::draw_home_subview_bar(
                        p,
                        app,
                        SIDE,
                        TOP_H + super::dense_list::SUBBAR_TOP_PAD,
                        (p.w - 2.0 * SIDE).max(120.0),
                    );
                }
                if n == 0 {
                    if is_recent_shelf {
                        draw_empty(p, app.t(T::NoInstalledApps), app.t(T::NoInstalledAppsBody));
                    } else {
                        draw_empty(p, app.t(T::StoreNoMatch), app.t(T::HomeNoMatchHint));
                    }
                } else {
                    draw_shelf(
                        p,
                        &ui.scene.home_shelf,
                        OWNER_HOME,
                        n,
                        app.time,
                        show_ring && (!is_recent_shelf || app.home_row != crate::app::HomeRow::Banner),
                        app.launch_progress(),
                        |k| match shelf_items.get(k) {
                            Some(HomeItem::Installed(pkg)) => pkg
                                .icon_ref()
                                .map_or(true, |(path, stamp)| ui.art.local_icon_opaque(path, stamp)),
                            Some(HomeItem::Downloading(..) | HomeItem::Unpacking(..)) | None => true,
                        },
                        |k| match shelf_items.get(k) {
                            Some(HomeItem::Installed(pkg)) => app.package_activity_status(pkg.id()),
                            Some(HomeItem::Downloading(_, st) | HomeItem::Unpacking(_, st)) => Some(*st),
                            None => None,
                        },
                    );
                }
                if is_recent_shelf && !app.kids {
                    ui.notice_visible = draw_home_banners(p, app, show_ring);
                }
            } else {
                let is_recent_shelf = app.redesign.home_view == HomeView::Shelf;
                draw_home_grid(ui, p, app, dt, show_ring && (!is_recent_shelf || app.home_row != crate::app::HomeRow::Banner));
                if is_recent_shelf && !app.kids {
                    ui.notice_visible = draw_home_banners(p, app, show_ring);
                }
            }
        }
        Page::Kids => {
            let kids = app.kids_apps();
            let n = kids.len();
            if n == 0 {
                draw_empty(p, app.t(T::KidsEmptyTitle), app.t(T::KidsEmptyBody));
            } else {
                draw_shelf(
                    p,
                    &ui.scene.kids_shelf,
                    OWNER_KIDS,
                    n,
                    app.time,
                    show_ring,
                    app.launch_progress(),
                    |k| {
                        kids.get(k)
                            .and_then(|pkg| pkg.icon_ref())
                            .map_or(true, |(path, stamp)| ui.art.local_icon_opaque(path, stamp))
                    },
                    |_| None,
                );
            }
        }
        Page::Services => draw_services(ui, p, app, dt, show_ring),
        Page::Power => draw_power(ui, p, app, show_ring),
        Page::Store => {
            if app.in_store_all_list() {
                super::dense_list::draw_store_all_list(ui, p, app, dt);
            } else if app.store_view_mode() == ViewMode::Coverflow {
                draw_store_shelf(ui, p, app, show_ring);
            } else {
                draw_store(ui, p, app, dt, show_ring);
            }
        }
        _ => {}
    }
}

fn draw_home_banners(p: &mut Painter, app: &App, show_ring: bool) -> bool {
    let pal = p.colors();
    let max_w = (p.w - 2.0 * SIDE).max(200.0);
    let y = TOP_H + super::dense_list::SUBBAR_H + 4.0;
    let h = 34.0;
    let cy = y + h * 0.5;
    let focused = show_ring && app.home_row == crate::app::HomeRow::Banner;
    if let Some((text, progress, warn)) = app.inbox_banner_text() {
        let icon_w = 24.0;
        let fit = p.fit(&text, (max_w - icon_w - 40.0).max(80.0), SMALL, Weight::Bold);
        let w = (p.measure(&fit, SMALL, Weight::Bold) + icon_w + 40.0).min(max_w);
        let x = ((p.w - w) * 0.5).round();
        let accent = if warn { pal.warning } else { pal.primary };
        p.rect(x, y, w, h, h * 0.5, alpha(pal.surface, 0.94));
        if let Some(frac) = progress {
            p.rect(x, y, (w * frac.clamp(0.0, 1.0)).max(h), h, h * 0.5, alpha(pal.primary, 0.22));
        }
        p.outline(x, y, w, h, h * 0.5, 1.2, alpha(accent, 0.72));
        let icx = x + 16.0;
        match progress {
            Some(frac) => {
                p.ring(icx, cy, 5.0, 7.5, 0.0, 360.0, alpha(pal.outline, 0.9));
                p.ring(icx, cy, 5.0, 7.5, -90.0, -90.0 + frac.clamp(0.02, 1.0) * 360.0, pal.primary);
            }
            None if warn => {
                p.circle(icx, cy, 8.0, alpha(pal.warning, 0.22));
                p.text_center("!", icx, cy, SMALL, Weight::Bold, pal.warning);
            }
            None => icons::check(p, icx, cy, 15.0, pal.success),
        }
        p.text_mid(&fit, x + icon_w + 8.0, cy, SMALL, Weight::Bold, pal.on_surface);
        icons::chevron(p, x + w - 15.0, cy, 12.0, true, accent);
        if focused {
            super::glyphs::tight_ring(p, x, y, w, h, h * 0.5, 0.0);
        }
        return true;
    }
    if app.needs_update_banner() {
        let red = rgb(super::home::NEEDS_UPDATE_RED);
        let btn_lbl = app.t(T::StoreUpdateAll);
        let btn_w = p.measure(btn_lbl, SMALL, Weight::Bold) + 20.0;
        let fixed = 34.0 + btn_w + 18.0;
        let fit = p.fit(&app.needs_update_text(), (max_w - fixed).max(60.0), SMALL, Weight::Bold);
        let w = (p.measure(&fit, SMALL, Weight::Bold) + fixed).min(max_w);
        let x = ((p.w - w) * 0.5).round();
        p.rect(x, y, w, h, h * 0.5, alpha(pal.surface, 0.94));
        p.outline(x, y, w, h, h * 0.5, 1.4, alpha(red, 0.78));
        p.circle(x + 16.0, cy, 8.5, red);
        p.text_center("!", x + 16.0, cy, SMALL, Weight::Bold, WHITE);
        p.text_mid(&fit, x + 32.0, cy, SMALL, Weight::Bold, pal.on_surface);
        let bh = h - 8.0;
        let (bx, by) = (x + w - 4.0 - btn_w, cy - bh * 0.5);
        p.rect(bx, by, btn_w, bh, bh * 0.5, if focused { pal.primary } else { pal.surface_variant });
        p.text_center(btn_lbl, bx + btn_w * 0.5, cy, SMALL, Weight::Bold, if focused { pal.on_primary } else { pal.on_surface });
        if focused {
            super::glyphs::tight_ring(p, bx, by, btn_w, bh, bh * 0.5, 0.0);
        }
        return true;
    }
    false
}

fn draw_empty(p: &mut Painter, title: &str, hint: &str) {
    let pal = p.colors();
    let cy = ((TOP_H + p.h - BAND_H) * 0.5).round();
    let tf = p.fit(title, p.w - 64.0, BODY, Weight::Bold);
    let lines: Vec<String> = p.wrap(hint, p.w - 72.0, LABEL, Weight::Regular).into_iter().take(2).collect();
    let offset = if lines.len() > 1 { 14.0 } else { 0.0 };
    p.text_center(&tf, p.w * 0.5, cy - 16.0 - offset, BODY, Weight::Bold, pal.on_surface);
    for (i, line) in lines.iter().enumerate() {
        p.text_center(line, p.w * 0.5, cy + 18.0 - offset + i as f32 * 28.0, LABEL, Weight::Regular, pal.on_surface_variant);
    }
}

/// Full-stage Plan B welcome cover for an empty `我的口袋` (`Page::Home`), matching
/// `我的 ROM`'s sidebar-free welcome aesthetic: sculpted 3D App/Store Cube + breathing
/// rings + category chips + glowing `[A] 前往商店` CTA button (pure ShapeAtlas, 0 FBO bakes).
fn draw_pocket_welcome_cover(p: &mut Painter, app: &App, show_ring: bool) {
    let pal = p.colors();
    let l = app.lang();
    let now = app.time;
    let ent = app
        .redesign
        .home_welcome_entered_at
        .map_or(1.0, |at| ease_out(((now - at).max(0.0) as f32) / 0.42));
    let before_op = p.opacity;
    let before_oy = p.origin.1;
    p.opacity = before_op * ent;
    p.origin.1 = before_oy + (1.0 - ent) * 14.0;

    let cx = p.w * 0.5;
    let emblem_cy = TOP_H + 124.0;
    let accent = rgb(0xe85d75);

    // 1. Soft rose-violet ambient halo + subtle breathing SDF rings.
    p.circle_gradient(
        cx,
        emblem_cy,
        118.0,
        alpha(accent, if pal.dark { 0.24 } else { 0.15 }),
        alpha(accent, 0.0),
    );
    if p.pulse > 0.01 {
        for i in 0..2 {
            let phase = ((now * 0.32 + i as f64 * 0.5).fract()) as f32;
            let r = 48.0 + phase * 74.0;
            let a = (1.0 - phase) * 0.20 * p.pulse;
            p.ring(cx, emblem_cy, (r - 1.5).max(1.0), r, 0.0, 360.0, alpha(accent, a));
        }
    }
    p.ring(cx, emblem_cy, 74.0, 75.4, 0.0, 360.0, alpha(accent, 0.14));

    // Sculpted 3D rounded App/Store Cube emblem.
    let bob = ((now * 1.8).sin() as f32) * 2.5 * p.pulse;
    let s = 104.0f32;
    let x = (cx - s * 0.5).round();
    let y = (emblem_cy - s * 0.5 + bob).round();
    let r = 26.0f32;
    p.shadow(x + 2.0, y + 6.0, s - 4.0, s - 4.0, r, 16.0, 0.50);
    rounded_gradient(p, x, y, s, s, r, rgb(0xff7a90), rgb(0x7c2780));
    p.circle_gradient(cx - 14.0, y + 26.0, 56.0, alpha(WHITE, 0.22), alpha(WHITE, 0.0));

    // Stylized Store-Bag + Play emblem inside the cube.
    let bag_cy = y + s * 0.5;
    p.ring(cx, bag_cy - 14.0, 12.0, 15.5, 180.0, 360.0, alpha(WHITE, 0.94));
    p.rect(cx - 25.0, bag_cy - 12.0, 50.0, 38.0, 10.0, alpha(WHITE, 0.94));
    p.triangle(
        (cx - 5.0, bag_cy - 1.0),
        (cx - 5.0, bag_cy + 15.0),
        (cx + 10.0, bag_cy + 7.0),
        rgb(0xc93b6b),
    );
    p.rect(x + r * 0.85, y + 1.5, s - r * 1.7, 1.5, 0.75, alpha(WHITE, 0.34));
    p.outline(x, y, s, s, r, 1.5, alpha(WHITE, 0.24));

    // 2. Bold Headline (`我的口袋`).
    p.text_center(T::NavHome.get(l), cx, TOP_H + 224.0, TITLE, Weight::Bold, pal.on_surface);

    // 3. Four category chips (`原生游戏 · 实用应用 · 后台服务 · 启动器`).
    let cats = [
        T::PocketEmptyCatGames.get(l),
        T::PocketEmptyCatApps.get(l),
        T::PocketEmptyCatServices.get(l),
        T::PocketEmptyCatLaunchers.get(l),
    ];
    let gap = 6.0;
    let pill_h = 22.0;
    let pills_y = TOP_H + 258.0;
    let widths: [f32; 4] = cats.map(|lbl| p.measure(lbl, SMALL, Weight::Bold) + 16.0);
    let total_w: f32 = widths.iter().sum::<f32>() + gap * 3.0;
    let mut px = (cx - total_w * 0.5).max(16.0);
    for (lbl, pw) in cats.iter().zip(widths.iter()) {
        p.rect(px, pills_y - pill_h * 0.5, *pw, pill_h, pill_h * 0.5, alpha(pal.on_surface, 0.08));
        p.text_center(lbl, px + pw * 0.5, pills_y, SMALL, Weight::Bold, pal.on_surface_variant);
        px += *pw + gap;
    }

    // 4. Concise subtitle.
    let body_max = p.w - 48.0;
    let body_fit = super::fit_line(p, T::PocketEmptyBody.get(l), body_max, SMALL, Weight::Regular);
    p.text_center(&body_fit, cx, TOP_H + 288.0, SMALL, Weight::Regular, pal.faint);

    // 5. Primary glowing pill button (`[A] 前往商店`).
    let btn_cy = TOP_H + 336.0;
    let btn_h = 44.0;
    let btn_y = btn_cy - btn_h * 0.5;
    let lbl = T::PocketGoStoreBtn.get(l);
    let key_lbl = super::chrome::glyph(app, "A");
    let tw = p.measure(lbl, CAPTION, Weight::Bold);
    let bw = (tw + 74.0).clamp(196.0, 260.0);
    let bx = (cx - bw * 0.5).round();
    if show_ring {
        p.shadow(bx, btn_y, bw, btn_h, btn_h * 0.5, 14.0, 0.45);
    }
    let (bg, fg) = if show_ring {
        (pal.primary, pal.on_primary)
    } else {
        (alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 }), super::glyphs::tone(p, pal.primary))
    };
    p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, bg);
    let key_cx = bx + 28.0;
    p.circle(key_cx, btn_cy, 11.0, alpha(fg, 0.20));
    p.text_center(key_lbl, key_cx, btn_cy, SMALL, Weight::Bold, fg);
    p.text_center(lbl, cx + 10.0, btn_cy, CAPTION, Weight::Bold, fg);
    if show_ring {
        ring(p, bx, btn_y, bw, btn_h, btn_h * 0.5, 0.0);
    }

    p.origin.1 = before_oy;
    p.opacity = before_op;
}

/// Full-stage Plan B offline / connection-failed cover for `Page::Store`, matching
/// `我的口袋` and `我的 ROM`: sculpted 3D rounded cube emblem (Wi-Fi / USB / Retry) +
/// subtle breathing SDF rings + primary `[A]` CTA button (pure ShapeAtlas, 0 FBO bakes).
fn draw_store_offline_cover(
    p: &mut Painter,
    app: &App,
    err: &gizlet_packages::store::Error,
    stage_top: f32,
    show_ring: bool,
) {
    let pal = p.colors();
    let l = app.lang();
    let now = app.time;
    let offline = app.store_offline_no_network();
    let has_wifi = app.quick_wifi_available();
    let refreshing = app.store.is_manual_refreshing();

    let stage_h = (p.h - stage_top).max(260.0);
    let cx = p.w * 0.5;
    let base_y = stage_top + ((stage_h - 360.0) * 0.5).max(8.0);
    let emblem_cy = base_y + 92.0;

    let (accent, grad_top, grad_bot, title, body, btn_lbl, icon_kind): (
        Color,
        Color,
        Color,
        String,
        String,
        &str,
        u8,
    ) = if offline && has_wifi {
        (
            rgb(ORANGE),
            rgb(0xf59e3d),
            rgb(0xb8462a),
            T::StoreOfflineWifiTitle.get(l).into(),
            T::StoreOfflineWifiBody.get(l).into(),
            T::StoreOfflineWifiBtn.get(l),
            0, // Wi-Fi emblem
        )
    } else if offline {
        (
            rgb(TEAL),
            rgb(0x28c7b8),
            rgb(0x1f4f8a),
            T::StoreOfflineNoWifiTitle.get(l).into(),
            T::StoreOfflineNoWifiBody.get(l).into(),
            T::StoreOfflineGoRomsBtn.get(l),
            1, // USB / offline card emblem
        )
    } else {
        (
            rgb(BLUE),
            rgb(0x4b93e6),
            rgb(0x233b7a),
            T::StoreFailedTitle.get(l).into(),
            app.store_error_text(err),
            T::StoreFailedRetryBtn.get(l),
            2, // Cloud / retry emblem
        )
    };

    // 1. Soft radial halo + subtle breathing SDF rings (or active scan rings while retrying).
    p.circle_gradient(
        cx,
        emblem_cy,
        112.0,
        alpha(accent, if pal.dark { 0.22 } else { 0.14 }),
        alpha(accent, 0.0),
    );
    if refreshing {
        for i in 0..2 {
            let phase = ((now * 0.85 + i as f64 * 0.5).fract()) as f32;
            let rad = 48.0 + phase * 82.0;
            p.ring(cx, emblem_cy, (rad - 2.0).max(1.0), rad, 0.0, 360.0, alpha(accent, (1.0 - phase) * 0.42));
        }
    } else if p.pulse > 0.01 {
        let phase = ((now * 0.34).fract()) as f32;
        let rad = 48.0 + phase * 68.0;
        p.ring(cx, emblem_cy, (rad - 1.5).max(1.0), rad, 0.0, 360.0, alpha(accent, (1.0 - phase) * 0.20 * p.pulse));
    }
    p.ring(cx, emblem_cy, 70.0, 71.4, 0.0, 360.0, alpha(accent, 0.14));

    // Sculpted 3D rounded cube emblem (`98 × 98`).
    let bob = ((now * 1.8).sin() as f32) * 2.2 * p.pulse;
    let s = 98.0f32;
    let x = (cx - s * 0.5).round();
    let y = (emblem_cy - s * 0.5 + bob).round();
    let r = 24.0f32;
    p.shadow(x + 2.0, y + 6.0, s - 4.0, s - 4.0, r, 16.0, 0.48);
    rounded_gradient(p, x, y, s, s, r, grad_top, grad_bot);
    p.circle_gradient(cx - 12.0, y + 24.0, 52.0, alpha(WHITE, 0.22), alpha(WHITE, 0.0));

    let ic_cy = y + s * 0.5;
    if refreshing {
        icons::spinner(p, cx, ic_cy, 20.0, 3.6, WHITE);
    } else if icon_kind == 0 {
        // Crisp Wi-Fi arcs + subtle diagonal disconnect slash.
        p.ring(cx, ic_cy + 14.0, 23.0, 27.5, 225.0, 315.0, alpha(WHITE, 0.94));
        p.ring(cx, ic_cy + 14.0, 13.0, 17.5, 225.0, 315.0, alpha(WHITE, 0.94));
        p.circle(cx, ic_cy + 14.0, 4.5, WHITE);
        p.line(cx - 21.0, ic_cy - 18.0, cx + 21.0, ic_cy + 20.0, 4.0, grad_bot);
        p.line(cx - 21.0, ic_cy - 18.0, cx + 21.0, ic_cy + 20.0, 2.4, WHITE);
    } else if icon_kind == 1 {
        // USB plug / offline device glyph.
        glyph(p, Glyph::Storage, cx, ic_cy, 38.0, WHITE, grad_bot);
    } else {
        // Connection alert / retry glyph.
        glyph(p, Glyph::Globe, cx, ic_cy, 38.0, WHITE, grad_bot);
    }
    p.rect(x + r * 0.85, y + 1.5, s - r * 1.7, 1.5, 0.75, alpha(WHITE, 0.34));
    p.outline(x, y, s, s, r, 1.5, alpha(WHITE, 0.24));

    // 2. Bold Headline + wrapped 2-line subtitle.
    p.text_center(&title, cx, base_y + 186.0, TITLE, Weight::Bold, pal.on_surface);
    let body_max = (p.w - 72.0).min(460.0);
    let lines: Vec<String> = p.wrap(&body, body_max, SMALL, Weight::Regular).into_iter().take(2).collect();
    for (i, line) in lines.iter().enumerate() {
        p.text_center(line, cx, base_y + 218.0 + i as f32 * 21.0, SMALL, Weight::Regular, pal.on_surface_variant);
    }

    // 3. Primary glowing pill button (`[A] 连接 Wi-Fi` / `[A] 前往我的 ROM` / `[A] 重新加载`).
    let btn_cy = base_y + 288.0;
    let btn_h = 44.0;
    let btn_y = btn_cy - btn_h * 0.5;
    if refreshing {
        let lbl = T::StoreRefreshing.get(l);
        let bw = (p.measure(lbl, CAPTION, Weight::Bold) + 64.0).clamp(176.0, 260.0);
        let bx = (cx - bw * 0.5).round();
        p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, alpha(pal.primary, if pal.dark { 0.18 } else { 0.12 }));
        p.outline(bx, btn_y, bw, btn_h, btn_h * 0.5, 1.4, alpha(pal.primary, 0.48));
        icons::spinner(p, bx + 24.0, btn_cy, 7.5, 2.2, pal.primary);
        p.text_mid(lbl, bx + 42.0, btn_cy, CAPTION, Weight::Bold, pal.on_surface);
    } else {
        let key_lbl = super::chrome::glyph(app, "A");
        let tw = p.measure(btn_lbl, CAPTION, Weight::Bold);
        let bw = (tw + 74.0).clamp(196.0, 272.0);
        let bx = (cx - bw * 0.5).round();
        if show_ring {
            p.shadow(bx, btn_y, bw, btn_h, btn_h * 0.5, 14.0, 0.45);
        }
        let (bg, fg) = if show_ring {
            (pal.primary, pal.on_primary)
        } else {
            (alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 }), super::glyphs::tone(p, pal.primary))
        };
        p.rect(bx, btn_y, bw, btn_h, btn_h * 0.5, bg);
        let key_cx = bx + 28.0;
        p.circle(key_cx, btn_cy, 11.0, alpha(fg, 0.20));
        p.text_center(key_lbl, key_cx, btn_cy, SMALL, Weight::Bold, fg);
        p.text_center(btn_lbl, cx + 10.0, btn_cy, CAPTION, Weight::Bold, fg);
        if show_ring {
            ring(p, bx, btn_y, bw, btn_h, btn_h * 0.5, 0.0);
        }
    }

    // 4. Subtle bottom retry hint (`按 Y 重新检测网络`).
    p.text_center(T::StoreOfflineRetryFoot.get(l), cx, p.h - 22.0, SMALL, Weight::Regular, pal.faint);
}

#[allow(clippy::too_many_arguments)]
fn draw_shelf(
    p: &mut Painter,
    st: &ShelfAnim,
    owner: u64,
    n: usize,
    now: f64,
    show_ring: bool,
    launch: f32,
    card_opaque: impl Fn(usize) -> bool,
    card_status: impl Fn(usize) -> Option<JobStatus>,
) {
    draw_shelf_sized(
        p,
        st,
        owner,
        n,
        now,
        show_ring,
        launch,
        CARD,
        CARD,
        CARD,
        CARD * CARD_CORNER,
        card_opaque,
        card_status,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_shelf_sized(
    p: &mut Painter,
    st: &ShelfAnim,
    owner: u64,
    n: usize,
    now: f64,
    show_ring: bool,
    launch: f32,
    card_w: f32,
    card_h: f32,
    step_w: f32,
    radius: f32,
    card_opaque: impl Fn(usize) -> bool,
    card_status: impl Fn(usize) -> Option<JobStatus>,
) {
    if n == 0 {
        return;
    }
    let shown = visible_cards(st.pos.value, n);
    let mut faces = Vec::with_capacity(shown.len());
    for &(k, d) in &shown {
        if let Some(tex) = p.take_prepared_target((owner, k as u64)) {
            faces.push((tex, d));
        }
    }
    let (mid_x, mid_y) = (p.w * 0.5, stage_y(p.h));
    let places = Places::shelf();
    let age = (now - st.born).max(0.0) as f32;
    let appear = ease_out_back(age / p.theme.motion.entrance.max(0.01));
    let fade = ease_out(age / 0.25);
    let grow = 0.86 + 0.14 * appear;
    let swing = st.swing.value;
    let place = |d: f32| {
        let pl = places.place(d);
        let near = (1.0 - d.abs()).max(0.0);
        let k = pl[1] * grow * (1.0 + 0.10 * launch * near);
        let cx = mid_x + pl[0] * step_w * (1.0 + 0.25 * launch * (1.0 - near));
        let opacity = pl[3] * fade * if near > 0.5 { 1.0 } else { 1.0 - launch };
        (cx, k, opacity, pl[2] + swing * near, near)
    };
    let shadow = p.theme.elevation.level(2);
    for &(k, d) in &shown {
        if !card_opaque(k) {
            continue;
        }
        let (cx, k, opacity, _, near) = place(d);
        if near > 0.0 {
            let w = card_w * k;
            let h = card_h * k;
            let strength = shadow.strength * near * opacity * 1.3;
            p.shadow_under_opaque(
                cx - w * 0.5,
                mid_y - h * 0.5,
                w,
                h,
                radius * k,
                shadow.spread * 1.6,
                strength,
                opacity >= 0.99,
            );
        }
    }
    let pad_frac = CARD_PAD / (card_h + 2.0 * CARD_PAD);
    let distance = if (card_w - card_h).abs() < 1.0 { 3.8 * card_w } else { 3.4 * card_w };
    let pop = pop_at(now, st.moved);
    let sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
    let arrival = -0.15 + (1.0 - pop) * 1.45;
    p.turned_batch(|p| {
        for &(tex, d) in &faces {
            let (cx, k, opacity, angle, _) = place(d);
            let full_w = (card_w + 2.0 * CARD_PAD) * k;
            let full_h = (card_h + 2.0 * CARD_PAD) * k;
            p.turned_reflection(tex, cx, mid_y, full_w, full_h, angle, 0.2 * opacity, 0.24, pad_frac, 8.0, distance);
        }
        for &(tex, d) in &faces {
            let (cx, k, opacity, angle, near) = place(d);
            let full_w = (card_w + 2.0 * CARD_PAD) * k;
            let full_h = (card_h + 2.0 * CARD_PAD) * k;
            let tilt = (angle.abs() / 42.0).clamp(0.0, 1.0) * 0.22 * opacity;
            let arrive = if near > 0.6 { sheen * 0.3 * opacity } else { 0.0 };
            let (sweep, strength) =
                if arrive > tilt { (arrival, arrive) } else { ((0.54 - angle * 0.015).clamp(0.05, 1.05), tilt) };
            p.turned_quads_foil(tex, cx, mid_y, full_w, full_h, angle, opacity, distance, sweep, strength);
        }
    });
    // Draw live download/unpack spinners outside the cached card FBO so 12 Hz
    // spinner motion never re-bakes off-screen card targets.
    for &(k, d) in &shown {
        if let Some(status) = card_status(k) {
            let (cx, scale_k, opacity, _, _) = place(d);
            if opacity > 0.02 {
                let w = card_w * scale_k;
                let h = card_h * scale_k;
                let before = p.opacity;
                p.opacity *= opacity;
                draw_download_overlay_rect(p, cx - w * 0.5, mid_y - h * 0.5, w, h, radius * scale_k, status);
                p.opacity = before;
            }
        }
    }
    if let Some(&(_, d)) = shown.iter().min_by(|a, b| a.1.abs().total_cmp(&b.1.abs())) {
        let (cx, k, _, _, _) = place(d);
        let show = (1.0 - 2.5 * d.abs()).clamp(0.0, 1.0) * (1.0 - launch) * fade;
        if show > 0.01 && show_ring {
            let w = card_w * k;
            let h = card_h * k;
            let before = p.opacity;
            p.opacity *= show;
            ring(p, cx - w * 0.5, mid_y - h * 0.5, w, h, radius * k, pop);
            p.opacity = before;
        }
    }
}

/// Paints a 16:9 landscape Featured Store card using full-bleed `cover.png` artwork
/// when available, or a clean bespoke gradient + crisp square icon + title layout
/// when a gizlet does not provide a landscape cover.
#[allow(clippy::too_many_arguments)]
fn paint_wide_store_card(
    p: &mut Painter,
    art: &mut ArtCache,
    cover_tex: Option<Texture2D>,
    icon_tex: Option<Texture2D>,
    name: &str,
    color: Color,
    cw: f32,
    ch: f32,
    cr: f32,
) {
    match cover_tex {
        Some(t) if t.id != 0 => {
            art.draw_frame_styled(
                p,
                t,
                FrameDraw {
                    x: 0.0,
                    y: 0.0,
                    w: cw,
                    h: ch,
                    radius: cr,
                    scrim: false,
                    tint: WHITE,
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: None,
                },
                0.0,
            );
        }
        _ => {
            let top = mix(color, WHITE, 0.14);
            let bot = mix(color, BLACK, 0.26);
            rounded_gradient(p, 0.0, 0.0, cw, ch, cr, top, bot);
            p.circle_gradient(cw * 0.26, ch * 0.48, ch * 0.72, alpha(WHITE, 0.14), alpha(WHITE, 0.0));
            if let Some(t) = icon_tex.filter(|t| t.id != 0) {
                let icon_s = 108.0;
                let ix = 28.0;
                let iy = (ch - icon_s) * 0.5;
                let ir = 18.0;
                if art.is_opaque(t.id) {
                    p.shadow(ix, iy, icon_s, icon_s, ir, 10.0, 0.45);
                }
                art.draw_frame_styled(
                    p,
                    t,
                    FrameDraw {
                        x: ix,
                        y: iy,
                        w: icon_s,
                        h: icon_s,
                        radius: ir,
                        scrim: false,
                        tint: WHITE,
                        window: None,
                        parallax_x: 0.0,
                        zoom: 1.0,
                        border: Some((0.18, 1.0)),
                    },
                    0.0,
                );
                let tx = ix + icon_s + 20.0;
                let tw = (cw - tx - 24.0).max(60.0);
                let lines: Vec<String> = p.wrap(name, tw, LABEL, Weight::Bold).into_iter().take(2).collect();
                let line_h = 28.0;
                let start_y = ch * 0.5 - (lines.len().saturating_sub(1) as f32 * line_h) * 0.5;
                for (i, line) in lines.iter().enumerate() {
                    let fit = super::fit_line(p, line, tw, LABEL, Weight::Bold);
                    p.text_mid(&fit, tx, start_y + i as f32 * line_h, LABEL, Weight::Bold, WHITE);
                }
            } else {
                if let Some(ch_first) = name.chars().next() {
                    let mut buf = [0u8; 4];
                    p.text_center(
                        ch_first.encode_utf8(&mut buf),
                        cw * 0.5,
                        ch * 0.40,
                        68.0,
                        Weight::Display,
                        alpha(WHITE, 0.90),
                    );
                }
                let fit = super::fit_line(p, name, cw - 40.0, LABEL, Weight::Bold);
                p.text_center(&fit, cw * 0.5, ch * 0.76, LABEL, Weight::Bold, WHITE);
            }
        }
    }
    p.rect(cr * 0.85, 1.5, cw - cr * 1.7, 1.5, 0.75, alpha(WHITE, 0.28));
    p.outline(0.0, 0.0, cw, ch, cr, 1.5, alpha(WHITE, 0.16));
}

#[allow(clippy::too_many_arguments)]
fn resolve_app_art_tex(
    art: &mut ArtCache,
    app: &App,
    pkg: &gizlet_packages::apps::App,
    now: f64,
) -> (Option<Texture2D>, bool) {
    match app.resolve_app_art(pkg) {
        Some(crate::app::ResolvedRomArt::LocalBoxArt { vol_root, path }) => {
            (art.request_rom_boxart(&vol_root, &path, true, now), true)
        }
        Some(crate::app::ResolvedRomArt::AppIcon { path, stamp }) => {
            (art.request_icon(&path, stamp, true, now), false)
        }
        None => (None, false),
    }
}

fn paint_app_card_art(
    p: &mut Painter,
    art: &mut ArtCache,
    tex: Option<Texture2D>,
    is_boxart: bool,
    opaque: bool,
    name: &str,
    color: Color,
    grayscale: bool,
) {
    if is_boxart {
        if let Some(t) = tex.filter(|t| t.id != 0) {
            art.draw_box_art_tile(
                p,
                t,
                0.0,
                0.0,
                CARD,
                CARD * CARD_CORNER,
                color,
                if grayscale { 1.0 } else { 0.0 },
                if grayscale { UNPLAYABLE_TINT } else { WHITE },
            );
            return;
        }
    }
    paint_app_card(p, art, tex, opaque, name, color, grayscale);
}

fn paint_app_card(
    p: &mut Painter,
    art: &mut ArtCache,
    tex: Option<Texture2D>,
    opaque: bool,
    name: &str,
    color: Color,
    grayscale: bool,
) {
    let r = CARD * CARD_CORNER;
    match tex {
        Some(t) if t.id != 0 => {
            art.draw_frame_styled(
                p,
                t,
                FrameDraw {
                    x: 0.0,
                    y: 0.0,
                    w: CARD,
                    h: CARD,
                    radius: r,
                    scrim: false,
                    tint: if grayscale { UNPLAYABLE_TINT } else { WHITE },
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: None,
                },
                if grayscale { 1.0 } else { 0.0 },
            );
        }
        _ => {
            let base = if grayscale { grayscale_color(color) } else { color };
            let top = mix(base, WHITE, 0.14);
            let bot = mix(base, BLACK, 0.22);
            rounded_gradient(p, 0.0, 0.0, CARD, CARD, r, top, bot);
            if let Some(ch) = name.chars().next() {
                let mut buf = [0u8; 4];
                p.text_center(
                    ch.encode_utf8(&mut buf),
                    CARD * 0.5,
                    CARD * 0.44,
                    68.0,
                    Weight::Display,
                    alpha(WHITE, if grayscale { 0.60 } else { 0.92 }),
                );
            }
            let fit = super::fit_line(p, name, CARD - 28.0, LABEL, Weight::Bold);
            p.text_center(&fit, CARD * 0.5, CARD * 0.80, LABEL, Weight::Bold, alpha(WHITE, if grayscale { 0.72 } else { 1.0 }));
        }
    }
    if opaque {
        p.rect(r * 0.85, 1.5, CARD - r * 1.7, 1.5, 0.75, alpha(WHITE, 0.30));
        p.outline(0.0, 0.0, CARD, CARD, r, 1.5, alpha(WHITE, 0.14));
    }
}

fn paint_platforms_card(p: &mut Painter, title: &str, sub: &str) {
    let r = CARD * CARD_CORNER;
    let (top, bottom) = (rgb(0x8864f2), rgb(0x412894));
    rounded_gradient(p, 0.0, 0.0, CARD, CARD, r, top, bottom);
    let (cx, cy) = (CARD * 0.5, CARD * 0.40);
    let (sw, sh) = (26.0, 56.0);
    p.rect(cx - 50.0, cy - sh * 0.5, sw, sh, 7.0, alpha(WHITE, 0.48));
    p.rect(cx + 50.0 - sw, cy - sh * 0.5, sw, sh, 7.0, alpha(WHITE, 0.48));
    let (cw, ch) = (50.0, 68.0);
    p.rect(cx - cw * 0.5 - 4.0, cy - ch * 0.5 - 4.0, cw + 8.0, ch + 8.0, 12.0, mix(top, bottom, 0.42));
    p.rect(cx - cw * 0.5, cy - ch * 0.5, cw, ch, 9.0, alpha(WHITE, 0.94));
    p.rect(cx - 14.0, cy - 18.0, 28.0, 19.0, 4.0, rgb(0xffc94a));
    p.circle(cx - 9.0, cy + 15.0, 4.5, mix(top, bottom, 0.55));
    p.circle(cx + 9.0, cy + 12.0, 3.0, mix(top, bottom, 0.55));
    p.circle(cx + 15.0, cy + 18.0, 3.0, mix(top, bottom, 0.55));
    p.text_center(title, CARD * 0.5, CARD * 0.74, TITLE, Weight::Bold, WHITE);
    p.text_center(sub, CARD * 0.5, CARD * 0.88, CAPTION, Weight::Regular, alpha(WHITE, 0.82));
    p.rect(r * 0.85, 1.5, CARD - r * 1.7, 1.5, 0.75, alpha(WHITE, 0.28));
    p.outline(0.0, 0.0, CARD, CARD, r, 1.5, alpha(WHITE, 0.14));
}

fn draw_square_placeholder(p: &mut Painter, name: &str, color: Color, x: f32, y: f32, s: f32) {
    let top = mix(color, WHITE, 0.12);
    let bot = mix(color, BLACK, 0.24);
    rounded_gradient(p, x, y, s, s, TILE_R, top, bot);
    if let Some(ch) = name.chars().next() {
        let mut buf = [0u8; 4];
        p.text_center(
            ch.encode_utf8(&mut buf),
            x + s * 0.5,
            y + s * 0.42,
            (s * 0.34).clamp(24.0, 44.0),
            Weight::Display,
            alpha(WHITE, 0.90),
        );
    }
    let fit = super::fit_line(p, name, s - 14.0, CAPTION, Weight::Bold);
    p.text_center(&fit, x + s * 0.5, y + s * 0.78, CAPTION, Weight::Bold, WHITE);
}

#[allow(clippy::too_many_arguments)]
fn draw_square_tile(p: &mut Painter, art: &mut ArtCache, tex: Option<Texture2D>, name: &str, color: Color, x: f32, y: f32, s: f32) {
    draw_square_tile_styled(p, art, tex, name, color, x, y, s, false);
}

#[allow(clippy::too_many_arguments)]
fn draw_square_tile_styled(
    p: &mut Painter,
    art: &mut ArtCache,
    tex: Option<Texture2D>,
    name: &str,
    color: Color,
    x: f32,
    y: f32,
    s: f32,
    grayscale: bool,
) {
    match tex {
        Some(t) if t.id != 0 => {
            let border = if p.colors().dark { (0.09, 1.0) } else { (0.08, 0.0) };
            art.draw_frame_styled(
                p,
                t,
                FrameDraw {
                    x,
                    y,
                    w: s,
                    h: s,
                    radius: TILE_R,
                    scrim: false,
                    tint: if grayscale { UNPLAYABLE_TINT } else { WHITE },
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: Some(border),
                },
                if grayscale { 1.0 } else { 0.0 },
            );
        }
        _ => draw_square_placeholder(p, name, if grayscale { grayscale_color(color) } else { color }, x, y, s),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_block_tile(p: &mut Painter, name: &str, hue: u32, g: Glyph, x: f32, y: f32, s: f32, big: bool) {
    let color = rgb(hue);
    let top = mix(color, WHITE, 0.08);
    let bottom = mix(color, BLACK, 0.22);
    rounded_gradient(p, x, y, s, s, TILE_R, top, bottom);
    let pad = if big { 16.0 } else { 12.0 };
    let gs = if big { 36.0 } else { 26.0 };
    let cy = pad + gs * 0.5;
    let hole = mix(top, bottom, (cy / s.max(1.0)).clamp(0.0, 1.0));
    glyph(p, g, x + pad + gs * 0.5, y + cy, gs, alpha(WHITE, 0.94), hole);
    let room = (s - 2.0 * pad).max(40.0);
    let mut size = if big { BODY } else { LABEL };
    if p.measure(name, size, Weight::Bold) > room {
        size = CAPTION;
    }
    let fit = p.fit(name, room, size, Weight::Bold);
    p.text_mid(&fit, x + pad, y + s - pad - size * 0.3, size, Weight::Bold, WHITE);
}

fn draw_home_grid(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, show_ring: bool) {
    let subbar_h = super::dense_list::SUBBAR_H;
    let show_bar = !app.kids;
    let draw_subbar = |p: &mut Painter| {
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
    };
    let items = app.home_scope_items();
    if items.is_empty() {
        draw_subbar(p);
        draw_empty(p, app.t(T::StoreNoMatch), app.t(T::HomeNoMatchHint));
        return;
    }
    let cols = app.display_cols();
    let max_tile = if p.w >= 760.0 { 148.0 } else { 200.0 };
    let tile = (((p.w - 2.0 * SIDE - (cols - 1) as f32 * GAP) / cols as f32).floor()).min(max_tile);
    let grid_w = cols as f32 * tile + (cols - 1) as f32 * GAP;
    let x0 = ((p.w - grid_w) * 0.5).round();
    let has_banner = app.redesign.home_view == HomeView::Shelf
        && !app.kids
        && (app.inbox_banner_text().is_some() || app.needs_update_banner());
    let base_top = if show_bar { TOP_H + subbar_h } else { TOP_H };
    let top = if has_banner { base_top + 46.0 } else { base_top + 12.0 };
    let bottom = p.h - BAND_H - 20.0;
    let sel = app.redesign.home_grid_sel.min(items.len() - 1);
    let rows = items.len().div_ceil(cols);
    let total_end = top + rows as f32 * tile + rows.saturating_sub(1) as f32 * GAP;

    let sr = sel / cols;
    let sy = top + sr as f32 * (tile + GAP);
    let mut target = ui.scene.home_grid_target;
    if sy - target < top {
        target = sy - top;
    }
    if sy + tile - target > bottom {
        target = sy + tile - bottom;
    }
    target = target.clamp(0.0, (total_end - bottom).max(0.0));
    ui.scene.home_grid_target = target;
    ui.scene.home_grid_y = approach(ui.scene.home_grid_y.min((total_end - bottom).max(0.0)), target, 15.0, dt);
    let scroll = ui.scene.home_grid_y;
    let pop = ui.scene.grid_pop(1, sel, app.time);
    let lc = app.lang_code();

    // Let tiles extend softly beneath the frosted top bar and bottom caption band.
    // Batch all unfocused square icon frames under `FrameShader` (normal + desaturated),
    // then draw outlines, placeholders, download/unplayable/update overlays, and finally the focused tile on top.
    let mut visible_unfocused: Vec<(usize, f32, f32, Option<Texture2D>, bool)> = Vec::with_capacity(24);
    let mut icon_batch: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(24);
    let mut gray_icon_batch: Vec<(Texture2D, f32, f32)> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i == sel {
            continue;
        }
        let x = x0 + (i % cols) as f32 * (tile + GAP);
        let y = top + (i / cols) as f32 * (tile + GAP) - scroll;
        if y >= p.h - BAND_H || y + tile <= TOP_H {
            continue;
        }
        let (tex, is_boxart, gray) = match *item {
            HomeItem::Downloading(job, _) => (job_visual(ui, app, job, app.time).0, false, false),
            HomeItem::Unpacking(item, _) => (inbox_visual(ui, app, item, app.time).0, false, false),
            HomeItem::Installed(pkg) => {
                let (t, boxart) = resolve_app_art_tex(&mut ui.art, app, pkg, app.time);
                let g = app.package_activity_status(pkg.id()).is_none()
                    && unplayable_overlay_kind(app, pkg.id()).is_some();
                (t, boxart, g)
            }
        };
        if !is_boxart {
            if let Some(t) = tex.filter(|t| t.id != 0) {
                if gray {
                    gray_icon_batch.push((t, x, y));
                } else {
                    icon_batch.push((t, x, y));
                }
            }
        }
        visible_unfocused.push((i, x, y, tex, is_boxart));
    }
    ui.art.draw_square_frames_batch(p, tile, TILE_R, &icon_batch);
    ui.art.draw_square_frames_batch_styled(p, tile, TILE_R, &gray_icon_batch, 1.0, UNPLAYABLE_TINT);
    for (i, x, y, tex, is_boxart) in visible_unfocused {
        match items[i] {
            HomeItem::Downloading(job, status) => {
                if !tex.is_some_and(|t| t.id != 0) {
                    let (_, name, color) = job_visual(ui, app, job, app.time);
                    draw_square_placeholder(p, name, color, x, y, tile);
                }
                draw_download_overlay(p, x, y, tile, TILE_R, status);
            }
            HomeItem::Unpacking(item, status) => {
                if !tex.is_some_and(|t| t.id != 0) {
                    let (_, name, color) = inbox_visual(ui, app, item, app.time);
                    draw_square_placeholder(p, name, color, x, y, tile);
                }
                draw_download_overlay(p, x, y, tile, TILE_R, status);
            }
            HomeItem::Installed(pkg) => {
                let act = app.package_activity_status(pkg.id());
                let unplayable = act.is_none().then(|| unplayable_overlay_kind(app, pkg.id())).flatten();
                if is_boxart {
                    if let Some(t) = tex.filter(|t| t.id != 0) {
                        ui.art.draw_box_art_tile(
                            p,
                            t,
                            x,
                            y,
                            tile,
                            TILE_R,
                            pkg_color(pkg),
                            if unplayable.is_some() { 1.0 } else { 0.0 },
                            if unplayable.is_some() { UNPLAYABLE_TINT } else { WHITE },
                        );
                    } else {
                        let col = if unplayable.is_some() { grayscale_color(pkg_color(pkg)) } else { pkg_color(pkg) };
                        draw_square_placeholder(p, pkg.manifest.name_for(lc), col, x, y, tile);
                    }
                } else if !tex.is_some_and(|t| t.id != 0) {
                    let col = if unplayable.is_some() { grayscale_color(pkg_color(pkg)) } else { pkg_color(pkg) };
                    draw_square_placeholder(p, pkg.manifest.name_for(lc), col, x, y, tile);
                }
                if let Some(status) = act {
                    draw_download_overlay(p, x, y, tile, TILE_R, status);
                } else {
                    if let Some(kind) = unplayable {
                        draw_unplayable_overlay(p, x, y, tile, TILE_R, kind);
                    }
                    if app.needs_update(pkg).is_some() {
                        badge(p, x + tile - 16.0, y + 16.0, rgb(super::home::NEEDS_UPDATE_RED), Badge::Update);
                    } else if app.store.update_for(pkg.id()).is_some() {
                        badge(p, x + tile - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
                    }
                }
            }
        }
    }
    if let Some(&item) = items.get(sel) {
        let grow = if show_ring { 8.0 } else { 0.0 };
        let s = tile + grow;
        let x = x0 + (sel % cols) as f32 * (tile + GAP) - grow * 0.5;
        let y = top + (sel / cols) as f32 * (tile + GAP) - grow * 0.5 - scroll;
        if y <= p.h + 20.0 && y + s >= -20.0 {
            match item {
                HomeItem::Downloading(job, status) => {
                    let (tex, name, color) = job_visual(ui, app, job, app.time);
                    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    if show_ring && opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    draw_square_tile(p, &mut ui.art, tex, name, color, x, y, s);
                    draw_download_overlay(p, x, y, s, TILE_R, status);
                }
                HomeItem::Unpacking(item, status) => {
                    let (tex, name, color) = inbox_visual(ui, app, item, app.time);
                    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    if show_ring && opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    draw_square_tile(p, &mut ui.art, tex, name, color, x, y, s);
                    draw_download_overlay(p, x, y, s, TILE_R, status);
                }
                HomeItem::Installed(pkg) => {
                    let (tex, is_boxart) = resolve_app_art_tex(&mut ui.art, app, pkg, app.time);
                    let opaque = is_boxart || tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    let act = app.package_activity_status(pkg.id());
                    let unplayable = act.is_none().then(|| unplayable_overlay_kind(app, pkg.id())).flatten();
                    if show_ring && opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    if is_boxart {
                        if let Some(t) = tex.filter(|t| t.id != 0) {
                            ui.art.draw_box_art_tile(
                                p,
                                t,
                                x,
                                y,
                                s,
                                TILE_R,
                                pkg_color(pkg),
                                if unplayable.is_some() { 1.0 } else { 0.0 },
                                if unplayable.is_some() { UNPLAYABLE_TINT } else { WHITE },
                            );
                        } else {
                            draw_square_placeholder(p, pkg.manifest.name_for(lc), pkg_color(pkg), x, y, s);
                        }
                    } else {
                        draw_square_tile_styled(
                            p,
                            &mut ui.art,
                            tex,
                            pkg.manifest.name_for(lc),
                            pkg_color(pkg),
                            x,
                            y,
                            s,
                            unplayable.is_some(),
                        );
                    }
                    if let Some(status) = act {
                        draw_download_overlay(p, x, y, s, TILE_R, status);
                    } else {
                        if let Some(kind) = unplayable {
                            draw_unplayable_overlay(p, x, y, s, TILE_R, kind);
                        }
                        if app.needs_update(pkg).is_some() {
                            badge(p, x + s - 16.0, y + 16.0, rgb(super::home::NEEDS_UPDATE_RED), Badge::Update);
                        } else if app.store.update_for(pkg.id()).is_some() {
                            badge(p, x + s - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
                        }
                    }
                }
            }
            if show_ring {
                ring(p, x, y, s, s, TILE_R, pop);
            }
        }
    }
    draw_subbar(p);
    let sb_top = base_top + 8.0;
    draw_scrollbar(p, p.w - 6.0, sb_top, (p.h - sb_top - BAND_H - 8.0).max(20.0), scroll, total_end - base_top);
}

#[allow(clippy::too_many_arguments)]
fn draw_update_all_tile(
    p: &mut Painter,
    app: &App,
    count: usize,
    x: f32,
    y: f32,
    s: f32,
    focused: bool,
    pop: f32,
) {
    if y > p.h + 20.0 || y + s < -20.0 {
        return;
    }
    if focused {
        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
    }
    draw_block_tile(p, app.t(T::StoreUpdateAll), 0x2f8fe0, Glyph::Download, x, y, s, false);
    let rim = if p.colors().dark { alpha(INK, 0.9) } else { WHITE };
    let cnt = count.to_string();
    let badge_h = 20.0;
    let badge_w = (p.measure(&cnt, SMALL, Weight::Bold) + 12.0).max(badge_h);
    let bx = x + s - 6.0 - badge_w;
    let by = y + 6.0;
    p.rect(bx - 1.5, by - 1.5, badge_w + 3.0, badge_h + 3.0, (badge_h + 3.0) * 0.5, rim);
    p.rect(bx, by, badge_w, badge_h, badge_h * 0.5, rgb(ORANGE));
    p.text_center(&cnt, bx + badge_w * 0.5, by + badge_h * 0.5, SMALL, Weight::Bold, WHITE);
    if focused {
        ring(p, x, y, s, s, TILE_R, pop);
    }
}

fn draw_home_services(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, show_ring: bool) {
    use crate::app::redesign::HomeServiceItem;

    let pal = p.colors();
    let lc = app.lang_code();
    let subbar_h = super::dense_list::SUBBAR_H;
    let show_bar = !app.kids;
    let draw_subbar = |p: &mut Painter| {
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
    };
    let items = app.home_service_items();
    if items.is_empty() {
        draw_subbar(p);
        if app.services.list.is_none() {
            let cy = ((TOP_H + subbar_h + p.h - BAND_H) * 0.5).round();
            icons::spinner(p, p.w * 0.5, cy - 18.0, 14.0, 3.0, pal.primary);
            p.text_center(app.t(T::StoreLoadingList), p.w * 0.5, cy + 20.0, LABEL, Weight::Regular, pal.on_surface_variant);
        } else {
            draw_empty(p, app.t(T::HomeNoServicesTitle), app.t(T::HomeNoServicesHint));
        }
        return;
    }

    let cols = app.display_cols();
    let max_tile = if p.w >= 760.0 { 148.0 } else { 200.0 };
    let tile = (((p.w - 2.0 * SIDE - (cols - 1) as f32 * GAP) / cols as f32).floor()).min(max_tile);
    let grid_w = cols as f32 * tile + (cols - 1) as f32 * GAP;
    let x0 = ((p.w - grid_w) * 0.5).round();
    let base_top = if show_bar { TOP_H + subbar_h } else { TOP_H };
    let top = base_top + 12.0;
    let bottom = p.h - BAND_H - 20.0;
    let sel = app.redesign.home_grid_sel.min(items.len() - 1);
    let rows = items.len().div_ceil(cols);
    let total_end = top + rows as f32 * tile + rows.saturating_sub(1) as f32 * GAP;

    let sr = sel / cols;
    let sy = top + sr as f32 * (tile + GAP);
    let mut target = ui.scene.home_grid_target;
    if sy - target < top {
        target = sy - top;
    }
    if sy + tile - target > bottom {
        target = sy + tile - bottom;
    }
    target = target.clamp(0.0, (total_end - bottom).max(0.0));
    ui.scene.home_grid_target = target;
    ui.scene.home_grid_y = approach(ui.scene.home_grid_y.min((total_end - bottom).max(0.0)), target, 15.0, dt);
    let scroll = ui.scene.home_grid_y;
    let pop = ui.scene.grid_pop(1, sel, app.time);

    let mut visible_unfocused: Vec<(usize, f32, f32, Option<Texture2D>)> = Vec::with_capacity(20);
    let mut icon_batch: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(20);
    for (i, item) in items.iter().enumerate() {
        if i == sel {
            continue;
        }
        let x = x0 + (i % cols) as f32 * (tile + GAP);
        let y = top + (i / cols) as f32 * (tile + GAP) - scroll;
        if y >= p.h - BAND_H || y + tile <= TOP_H {
            continue;
        }
        let tex = match *item {
            HomeServiceItem::Downloading(job, _) => job_visual(ui, app, job, app.time).0,
            HomeServiceItem::Unpacking(item, _) => inbox_visual(ui, app, item, app.time).0,
            HomeServiceItem::Installed(svc) => svc
                .package
                .icon_ref()
                .and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time)),
        };
        if let Some(t) = tex.filter(|t| t.id != 0) {
            icon_batch.push((t, x, y));
        }
        visible_unfocused.push((i, x, y, tex));
    }
    ui.art.draw_square_frames_batch(p, tile, TILE_R, &icon_batch);
    for (i, x, y, tex) in visible_unfocused {
        match items[i] {
            HomeServiceItem::Downloading(job, status) => {
                if !tex.is_some_and(|t| t.id != 0) {
                    let (_, name, color) = job_visual(ui, app, job, app.time);
                    draw_square_placeholder(p, name, color, x, y, tile);
                }
                draw_download_overlay(p, x, y, tile, TILE_R, status);
            }
            HomeServiceItem::Unpacking(item, status) => {
                if !tex.is_some_and(|t| t.id != 0) {
                    let (_, name, color) = inbox_visual(ui, app, item, app.time);
                    draw_square_placeholder(p, name, color, x, y, tile);
                }
                draw_download_overlay(p, x, y, tile, TILE_R, status);
            }
            HomeServiceItem::Installed(svc) => {
                if !tex.is_some_and(|t| t.id != 0) {
                    draw_square_placeholder(p, svc.package.manifest.name_for(lc), pkg_color(&svc.package), x, y, tile);
                }
                if let Some(status) = app.package_activity_status(svc.package.id()) {
                    draw_download_overlay(p, x, y, tile, TILE_R, status);
                } else if app.store.update_for(svc.package.id()).is_some() {
                    badge(p, x + tile - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
                } else {
                    let (_, dot, _) = carousel::service_state_info(app, svc, &pal);
                    p.circle(x + tile - 13.0, y + 13.0, 7.0, if pal.dark { alpha(INK, 0.85) } else { WHITE });
                    p.circle(x + tile - 13.0, y + 13.0, 5.0, dot);
                }
            }
        }
    }
    if let Some(&item) = items.get(sel) {
        let grow = if show_ring { 8.0 } else { 0.0 };
        let s = tile + grow;
        let x = x0 + (sel % cols) as f32 * (tile + GAP) - grow * 0.5;
        let y = top + (sel / cols) as f32 * (tile + GAP) - grow * 0.5 - scroll;
        if y <= p.h + 20.0 && y + s >= -20.0 {
            match item {
                HomeServiceItem::Downloading(job, status) => {
                    let (tex, name, color) = job_visual(ui, app, job, app.time);
                    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    if show_ring && opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    draw_square_tile(p, &mut ui.art, tex, name, color, x, y, s);
                    draw_download_overlay(p, x, y, s, TILE_R, status);
                }
                HomeServiceItem::Unpacking(item, status) => {
                    let (tex, name, color) = inbox_visual(ui, app, item, app.time);
                    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    if show_ring && opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    draw_square_tile(p, &mut ui.art, tex, name, color, x, y, s);
                    draw_download_overlay(p, x, y, s, TILE_R, status);
                }
                HomeServiceItem::Installed(svc) => {
                    let tex = svc.package.icon_ref().and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
                    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                    if show_ring && opaque {
                        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
                    }
                    draw_square_tile(p, &mut ui.art, tex, svc.package.manifest.name_for(lc), pkg_color(&svc.package), x, y, s);
                    if let Some(status) = app.package_activity_status(svc.package.id()) {
                        draw_download_overlay(p, x, y, s, TILE_R, status);
                    } else if app.store.update_for(svc.package.id()).is_some() {
                        badge(p, x + s - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
                    } else {
                        let (_, dot, _) = carousel::service_state_info(app, svc, &pal);
                        p.circle(x + s - 13.0, y + 13.0, 7.0, if pal.dark { alpha(INK, 0.85) } else { WHITE });
                        p.circle(x + s - 13.0, y + 13.0, 5.0, dot);
                    }
                }
            }
            if show_ring {
                ring(p, x, y, s, s, TILE_R, pop);
            }
        }
    }
    draw_subbar(p);
    let sb_top = base_top + 8.0;
    draw_scrollbar(p, p.w - 6.0, sb_top, (p.h - sb_top - BAND_H - 8.0).max(20.0), scroll, total_end - base_top);
}

fn draw_home_updates(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, show_ring: bool) {
    let pal = p.colors();
    let lc = app.lang_code();
    let subbar_h = super::dense_list::SUBBAR_H;
    let draw_subbar = |p: &mut Painter| {
        if !app.kids {
            super::dense_list::draw_store_subbar_bg(p, 0.0, TOP_H, p.w, subbar_h);
            super::dense_list::draw_home_subview_bar(
                p,
                app,
                SIDE,
                TOP_H + super::dense_list::SUBBAR_TOP_PAD,
                (p.w - 2.0 * SIDE).max(120.0),
            );
        }
    };
    let items: &[Summary] = &app.store.app_update_cards;
    if items.is_empty() {
        draw_subbar(p);
        if app.store.checking {
            let cy = ((TOP_H + subbar_h + p.h - BAND_H) * 0.5).round();
            icons::spinner(p, p.w * 0.5, cy - 18.0, 14.0, 3.0, pal.primary);
            p.text_center(app.t(T::OtaChecking), p.w * 0.5, cy + 20.0, LABEL, Weight::Regular, pal.on_surface_variant);
        } else if let Some(err) = &app.store.update_error {
            let msg = app.store_error_text(err);
            draw_empty(p, &msg, app.t(T::StoreRetry));
        } else {
            draw_empty(p, app.t(T::StoreUpToDate), app.t(T::StoreUpToDateBody));
        }
        return;
    }

    let cols = app.display_cols();
    let max_tile = if p.w >= 760.0 { 148.0 } else { 200.0 };
    let tile = (((p.w - 2.0 * SIDE - (cols - 1) as f32 * GAP) / cols as f32).floor()).min(max_tile);
    let grid_w = cols as f32 * tile + (cols - 1) as f32 * GAP;
    let x0 = ((p.w - grid_w) * 0.5).round();
    let base_top = if !app.kids { TOP_H + subbar_h } else { TOP_H };
    let top = base_top + 12.0;
    let bottom = p.h - BAND_H - 20.0;
    let total_cells = items.len() + 1;
    let sel = app.redesign.home_grid_sel.min(total_cells - 1);

    let grid_y = top;
    let rows = total_cells.div_ceil(cols);
    let stride = tile + GAP;
    let total_end = grid_y + rows as f32 * tile + rows.saturating_sub(1) as f32 * GAP;

    let fy = grid_y + (sel / cols) as f32 * stride;
    let mut target = ui.scene.home_grid_target;
    if fy - target < top {
        target = fy - top;
    }
    if fy + tile - target > bottom {
        target = fy + tile - bottom;
    }
    target = target.clamp(0.0, (total_end - bottom).max(0.0));
    ui.scene.home_grid_target = target;
    ui.scene.home_grid_y = approach(ui.scene.home_grid_y.min((total_end - bottom).max(0.0)), target, 15.0, dt);
    let scroll = ui.scene.home_grid_y;
    let pop = ui.scene.grid_pop(1, sel, app.time);

    if sel != 0 {
        draw_update_all_tile(p, app, items.len(), x0, grid_y - scroll, tile, false, pop);
    }

    let tile_tex = |ui: &mut Ui, g: &Summary| -> Option<Texture2D> {
        app.installed_package(&g.id)
            .and_then(|pkg| pkg.icon_ref())
            .and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time))
            .or_else(|| {
                app.store
                    .art_path(g.device_icon_url.as_deref())
                    .and_then(|path| ui.art.get(path, Shape::Icon, app.time))
                    .map(|(t, _)| t)
            })
    };

    let mut visible_unfocused: Vec<(usize, f32, f32, Option<Texture2D>)> = Vec::with_capacity(24);
    let mut icon_batch: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(24);
    for (gi, g) in items.iter().enumerate() {
        let ci = gi + 1;
        if ci == sel {
            continue;
        }
        let x = x0 + (ci % cols) as f32 * stride;
        let y = grid_y + (ci / cols) as f32 * stride - scroll;
        if y >= p.h || y + tile <= 0.0 {
            continue;
        }
        let tex = tile_tex(ui, g);
        if let Some(t) = tex.filter(|t| t.id != 0) {
            icon_batch.push((t, x, y));
        }
        visible_unfocused.push((gi, x, y, tex));
    }
    ui.art.draw_square_frames_batch(p, tile, TILE_R, &icon_batch);
    for (gi, x, y, tex) in visible_unfocused {
        let g = &items[gi];
        if !tex.is_some_and(|t| t.id != 0) {
            draw_square_placeholder(p, g.name_for(lc), summary_color(g), x, y, tile);
        }
        if let Some((_, status)) = app.store.download_job_for(&g.repo, &g.id) {
            draw_download_overlay(p, x, y, tile, TILE_R, status);
        } else {
            badge(p, x + tile - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
        }
    }

    if sel == 0 {
        let grow = if show_ring { 8.0 } else { 0.0 };
        let s = tile + grow;
        draw_update_all_tile(
            p,
            app,
            items.len(),
            x0 - grow * 0.5,
            grid_y - grow * 0.5 - scroll,
            s,
            show_ring,
            pop,
        );
    } else if let Some(g) = items.get(sel - 1) {
        let ci = sel;
        let grow = if show_ring { 8.0 } else { 0.0 };
        let s = tile + grow;
        let x = x0 + (ci % cols) as f32 * stride - grow * 0.5;
        let y = grid_y + (ci / cols) as f32 * stride - grow * 0.5 - scroll;
        if y <= p.h + 20.0 && y + s >= -20.0 {
            let tex = tile_tex(ui, g);
            let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
            if show_ring && opaque {
                p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
            }
            draw_square_tile(p, &mut ui.art, tex, g.name_for(lc), summary_color(g), x, y, s);
            if let Some((_, status)) = app.store.download_job_for(&g.repo, &g.id) {
                draw_download_overlay(p, x, y, s, TILE_R, status);
            } else {
                badge(p, x + s - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
            }
            if show_ring {
                ring(p, x, y, s, s, TILE_R, pop);
            }
        }
    }
    draw_subbar(p);
    let sb_top = base_top + 8.0;
    draw_scrollbar(p, p.w - 6.0, sb_top, (p.h - sb_top - BAND_H - 8.0).max(20.0), scroll, total_end - base_top);
}

fn sys_service_glyph(k: SystemServiceKind) -> Glyph {
    match k {
        SystemServiceKind::Ssh => Glyph::Terminal,
        SystemServiceKind::Remote => Glyph::Globe,
        SystemServiceKind::Lan => Glyph::Network,
        SystemServiceKind::Cast => Glyph::Cast,
    }
}

fn sys_service_active(app: &App, k: SystemServiceKind) -> bool {
    match k {
        SystemServiceKind::Ssh => app
            .snapshot
            .as_ref()
            .and_then(|s| s.ssh.as_ref().ok())
            .is_some_and(|s| s.running),
        SystemServiceKind::Remote => app.remote.running(),
        SystemServiceKind::Lan => app.lan.is_connected(),
        SystemServiceKind::Cast => app.cast.is_casting(),
    }
}

fn draw_services(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, show_ring: bool) {
    let pal = p.colors();
    let l = app.lang();
    let lc = app.lang_code();
    let installed = app.installed_services();
    let cols = 5usize;
    let max_tile = if p.w >= 760.0 { 148.0 } else { 200.0 };
    let tile = (((p.w - 2.0 * SIDE - (cols - 1) as f32 * GAP) / cols as f32).floor()).min(max_tile);
    let grid_w = cols as f32 * tile + (cols - 1) as f32 * GAP;
    let x0 = ((p.w - grid_w) * 0.5).round();
    let top = TOP_H + 20.0;
    let bottom = p.h - BAND_H - 20.0;

    let mut y = top;
    let inst_header_y = y;
    let inst_rows = installed.len().div_ceil(cols);
    if !installed.is_empty() {
        y += HEADER + inst_rows as f32 * tile + inst_rows.saturating_sub(1) as f32 * GAP + 18.0;
    }
    let sys_header_y = y;
    let sys_grid_y = sys_header_y + HEADER;
    let total_end = sys_grid_y + tile;

    let total_items = installed.len() + SystemServiceKind::ALL.len();
    let sel = app.redesign.services_sel.min(total_items.saturating_sub(1));
    let (fy, under_title) = if sel < installed.len() {
        let r = sel / cols;
        (inst_header_y + HEADER + r as f32 * (tile + GAP), r == 0)
    } else {
        (sys_grid_y, true)
    };
    let mut target = ui.scene.services_target;
    let want = fy - if under_title { HEADER } else { 0.0 };
    if want - target < top {
        target = want - top;
    }
    if fy + tile - target > bottom {
        target = fy + tile - bottom;
    }
    target = target.clamp(0.0, (total_end - bottom).max(0.0));
    ui.scene.services_target = target;
    ui.scene.services_y = approach(ui.scene.services_y.min((total_end - bottom).max(0.0)), target, 15.0, dt);
    let scroll = ui.scene.services_y;
    let pop = ui.scene.grid_pop(2, sel, app.time);

    if !installed.is_empty() {
        let cy = inst_header_y + 15.0 - scroll;
        let tw = p.text_mid(T::ServicesInstalled.get(l), x0, cy, BODY, Weight::Bold, pal.on_surface);
        p.text_mid(&installed.len().to_string(), x0 + tw + 10.0, cy, CAPTION, Weight::Regular, pal.faint);
    }
    let cy_sys = sys_header_y + 15.0 - scroll;
    let tw = p.text_mid(T::ServicesSystem.get(l), x0, cy_sys, BODY, Weight::Bold, pal.on_surface);
    p.text_mid(&SystemServiceKind::ALL.len().to_string(), x0 + tw + 10.0, cy_sys, CAPTION, Weight::Regular, pal.faint);

    let mut visible_installed: Vec<(usize, f32, f32, Option<Texture2D>)> = Vec::with_capacity(installed.len().min(20));
    let mut icon_batch: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(installed.len().min(20));
    for i in 0..installed.len() {
        if i == sel {
            continue;
        }
        let x = x0 + (i % cols) as f32 * (tile + GAP);
        let ry = inst_header_y + HEADER + (i / cols) as f32 * (tile + GAP) - scroll;
        if ry >= p.h - BAND_H || ry + tile <= TOP_H {
            continue;
        }
        let tex = installed[i].package.icon_ref().and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
        if let Some(t) = tex.filter(|t| t.id != 0) {
            icon_batch.push((t, x, ry));
        }
        visible_installed.push((i, x, ry, tex));
    }
    ui.art.draw_square_frames_batch(p, tile, TILE_R, &icon_batch);
    for (i, x, ry, tex) in visible_installed {
        let svc = &installed[i];
        if !tex.is_some_and(|t| t.id != 0) {
            draw_square_placeholder(p, svc.package.manifest.name_for(lc), pkg_color(&svc.package), x, ry, tile);
        }
        if let Some(status) = app.package_activity_status(svc.package.id()) {
            draw_download_overlay(p, x, ry, tile, TILE_R, status);
        } else if app.store.update_for(svc.package.id()).is_some() {
            badge(p, x + tile - 16.0, ry + 16.0, rgb(ORANGE), Badge::Update);
        } else {
            let (_, dot, _) = carousel::service_state_info(app, svc, &pal);
            p.circle(x + tile - 13.0, ry + 13.0, 7.0, if pal.dark { alpha(INK, 0.85) } else { WHITE });
            p.circle(x + tile - 13.0, ry + 13.0, 5.0, dot);
        }
    }
    for i in installed.len()..total_items {
        if i == sel {
            continue;
        }
        let si = i - installed.len();
        let x = x0 + si as f32 * (tile + GAP);
        let ry = sys_grid_y - scroll;
        if ry > p.h + 20.0 || ry + tile < -20.0 {
            continue;
        }
        let kind = SystemServiceKind::ALL[si];
        draw_block_tile(p, kind.title().get(l), kind.hue(), sys_service_glyph(kind), x, ry, tile, false);
        if sys_service_active(app, kind) {
            p.circle(x + tile - 13.0, ry + 13.0, 7.0, if pal.dark { alpha(INK, 0.85) } else { WHITE });
            p.circle(x + tile - 13.0, ry + 13.0, 5.0, rgb(GREEN));
        }
    }
    if sel < total_items {
        let grow = if show_ring { 8.0 } else { 0.0 };
        let s = tile + grow;
        let (x, ry) = if sel < installed.len() {
            (
                x0 + (sel % cols) as f32 * (tile + GAP) - grow * 0.5,
                inst_header_y + HEADER + (sel / cols) as f32 * (tile + GAP) - grow * 0.5 - scroll,
            )
        } else {
            let si = sel - installed.len();
            (x0 + si as f32 * (tile + GAP) - grow * 0.5, sys_grid_y - grow * 0.5 - scroll)
        };
        if ry <= p.h + 20.0 && ry + s >= -20.0 {
            if sel < installed.len() {
                let svc = &installed[sel];
                let tex = svc.package.icon_ref().and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
                let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
                if show_ring && opaque {
                    p.shadow(x, ry, s, s, TILE_R, 12.0, 1.0);
                }
                draw_square_tile(p, &mut ui.art, tex, svc.package.manifest.name_for(lc), pkg_color(&svc.package), x, ry, s);
                if let Some(status) = app.package_activity_status(svc.package.id()) {
                    draw_download_overlay(p, x, ry, s, TILE_R, status);
                } else if app.store.update_for(svc.package.id()).is_some() {
                    badge(p, x + s - 16.0, ry + 16.0, rgb(ORANGE), Badge::Update);
                } else {
                    let (_, dot, _) = carousel::service_state_info(app, svc, &pal);
                    p.circle(x + s - 13.0, ry + 13.0, 7.0, if pal.dark { alpha(INK, 0.85) } else { WHITE });
                    p.circle(x + s - 13.0, ry + 13.0, 5.0, dot);
                }
            } else {
                if show_ring {
                    p.shadow(x, ry, s, s, TILE_R, 12.0, 1.0);
                }
                let kind = SystemServiceKind::ALL[sel - installed.len()];
                draw_block_tile(p, kind.title().get(l), kind.hue(), sys_service_glyph(kind), x, ry, s, false);
                if sys_service_active(app, kind) {
                    p.circle(x + s - 13.0, ry + 13.0, 7.0, if pal.dark { alpha(INK, 0.85) } else { WHITE });
                    p.circle(x + s - 13.0, ry + 13.0, 5.0, rgb(GREEN));
                }
            }
            if show_ring {
                ring(p, x, ry, s, s, TILE_R, pop);
            }
        }
    }
    draw_scrollbar(p, p.w - 6.0, TOP_H + 8.0, p.h - TOP_H - BAND_H - 16.0, scroll, total_end - TOP_H);
}

fn draw_power(ui: &mut Ui, p: &mut Painter, app: &App, show_ring: bool) {
    let l = app.lang();
    let n = POWER_TILES.len();
    let sel = app.redesign.power_sel.min(n - 1);
    let pop = ui.scene.grid_pop(3, sel, app.time);
    let grid_w = p.w - 2.0 * SIDE;
    let gap = 12.0;
    let side = ((grid_w - (n - 1) as f32 * gap) / n as f32).floor();
    let bx = ((p.w - n as f32 * side - (n - 1) as f32 * gap) * 0.5).round();
    let by = ((TOP_H + p.h - BAND_H - side) * 0.5).round();

    for i in (0..n).filter(|&i| i != sel).chain(std::iter::once(sel)) {
        let (act, title_tok, _, hue) = POWER_TILES[i];
        let (g, _) = power_visual(act);
        let focused = i == sel;
        let grow = if focused && show_ring { 8.0 } else { 0.0 };
        let s = side + grow;
        let x = bx + i as f32 * (side + gap) - grow * 0.5;
        let y = by - grow * 0.5;
        if focused && show_ring {
            p.shadow(x, y, s, s, TILE_R, 14.0, 1.0);
        }
        draw_block_tile(p, title_tok.get(l), hue, g, x, y, s, true);
        if focused && show_ring {
            ring(p, x, y, s, s, TILE_R, pop);
        }
    }
}

fn store_section_title(app: &App) -> String {
    let l = app.lang();
    match app.store.section {
        StoreSection::Featured => T::StoreSecFeatured.get(l).into(),
        StoreSection::Games => T::StoreKindGame.get(l).into(),
        StoreSection::Apps => T::StoreKindApp.get(l).into(),
        StoreSection::Services => T::StoreKindService.get(l).into(),
        StoreSection::Launchers => T::TagLauncher.get(l).into(),
        StoreSection::Downloads | StoreSection::Fame | StoreSection::Updated | StoreSection::Newest
        | StoreSection::All => T::StoreSecAll.get(l).into(),
        StoreSection::Platforms => app
            .store
            .store_platform
            .and_then(|i| PLATFORMS.get(i))
            .map(|pl| pl.display_name(l).to_string())
            .unwrap_or_else(|| T::StoreSecPlatforms.get(l).into()),
        StoreSection::Updates => T::StoreSecUpdates.get(l).into(),
    }
}

fn draw_store_shelf(ui: &mut Ui, p: &mut Painter, app: &App, show_ring: bool) {
    let pal = p.colors();
    let is_updates = app.store.section == StoreSection::Updates;
    let has_sort_bar = app.store.section.is_list();
    let has_kind_bar = app.store.section.is_primary();
    let items = app.store.browse_display_items();

    let hide_subbar_offline = app.store_shows_offline_cover() && app.store_offline_no_network();
    if (has_sort_bar || has_kind_bar) && !hide_subbar_offline {
        let bar_x = SIDE;
        let bar_w = (p.w - 2.0 * SIDE).max(120.0);
        let bar_y = TOP_H + super::dense_list::SUBBAR_TOP_PAD;
        if has_sort_bar {
            super::dense_list::draw_store_sort_bar(p, app, bar_x, bar_y, bar_w, bar_w < 430.0);
        } else {
            super::dense_list::draw_store_kind_bar(p, app, bar_x, bar_y, bar_w, bar_w < 360.0);
        }
    }

    if items.is_empty() {
        match app.store.browse_status() {
            CatalogStatus::Loading => {
                let cy = ((TOP_H + p.h - BAND_H) * 0.5).round();
                icons::spinner(p, p.w * 0.5, cy - 18.0, 14.0, 3.0, pal.primary);
                p.text_center(app.t(T::StoreLoadingList), p.w * 0.5, cy + 20.0, LABEL, Weight::Regular, pal.on_surface_variant);
            }
            CatalogStatus::Failed(err) => {
                let top = if hide_subbar_offline || !(has_sort_bar || has_kind_bar) {
                    TOP_H
                } else {
                    TOP_H + super::dense_list::SUBBAR_H
                };
                draw_store_offline_cover(p, app, err, top, show_ring);
            }
            CatalogStatus::Ready { .. } if is_updates => {
                draw_empty(p, app.t(T::StoreUpToDate), app.t(T::StoreUpToDateBody));
            }
            CatalogStatus::Ready { .. } => {
                if app.store.section.is_primary()
                    && app.store.store_kind == StoreKind::All
                    && app.store.store_tags == 0
                {
                    draw_empty(p, app.t(T::StoreNoAwesomeCategory), app.t(T::StoreNoAwesomeCategoryHint));
                } else {
                    draw_empty(p, app.t(T::StoreNoMatch), app.t(T::StoreNoMatchHint));
                }
            }
        }
        return;
    }

    let job_status = |k: usize| {
        items
            .get(k)
            .and_then(|g| app.store.download_job_for(&g.repo, &g.id))
            .map(|(_, st)| st)
    };
    if app.store.section == StoreSection::Featured {
        draw_shelf_sized(
            p,
            &ui.scene.store_shelf,
            OWNER_STORE,
            items.len(),
            app.time,
            show_ring,
            0.0,
            STORE_CARD_W,
            STORE_CARD_H,
            STORE_CARD_W * 0.76,
            STORE_CARD_R,
            |_| true,
            job_status,
        );
    } else {
        draw_shelf(
            p,
            &ui.scene.store_shelf,
            OWNER_STORE,
            items.len(),
            app.time,
            show_ring,
            0.0,
            |_| true,
            job_status,
        );
    }
}

fn draw_store(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, show_ring: bool) {
    let pal = p.colors();
    let lc = app.lang_code();
    let is_updates = app.store.section == StoreSection::Updates;
    let has_sort_bar = app.store.section.is_list();
    let has_kind_bar = app.store.section.is_primary();
    let has_top_bar = has_sort_bar || has_kind_bar;
    let items: &[Summary] = app.store.browse_display_items();
    let hero_items: &[Summary] = if app.store_shows_hero() { app.store.hero_items() } else { &[] };
    let has_hero = !hero_items.is_empty();

    let subbar_h = super::dense_list::SUBBAR_H;
    let hide_subbar_offline = app.store_shows_offline_cover() && app.store_offline_no_network();
    if items.is_empty() && !has_hero {
        if has_top_bar && !hide_subbar_offline {
            let bar_w = (p.w - 2.0 * SIDE).max(120.0);
            super::dense_list::draw_store_subbar_bg(p, 0.0, TOP_H, p.w, subbar_h);
            if has_sort_bar {
                super::dense_list::draw_store_sort_bar(p, app, SIDE, TOP_H + super::dense_list::SUBBAR_TOP_PAD, bar_w, bar_w < 430.0);
            } else {
                super::dense_list::draw_store_kind_bar(p, app, SIDE, TOP_H + super::dense_list::SUBBAR_TOP_PAD, bar_w, bar_w < 430.0);
            }
        }
        match app.store.browse_status() {
            CatalogStatus::Loading => {
                let cy = ((TOP_H + p.h - BAND_H) * 0.5).round();
                icons::spinner(p, p.w * 0.5, cy - 18.0, 14.0, 3.0, pal.primary);
                p.text_center(app.t(T::StoreLoadingList), p.w * 0.5, cy + 20.0, LABEL, Weight::Regular, pal.on_surface_variant);
                return;
            }
            CatalogStatus::Failed(err) => {
                let top = if hide_subbar_offline || !has_top_bar {
                    TOP_H
                } else {
                    TOP_H + subbar_h
                };
                draw_store_offline_cover(p, app, err, top, show_ring);
                return;
            }
            CatalogStatus::Ready { .. } if is_updates => {
                draw_empty(p, app.t(T::StoreUpToDate), app.t(T::StoreUpToDateBody));
                return;
            }
            CatalogStatus::Ready { .. } => {
                if app.store.section.is_primary()
                    && app.store.store_kind == StoreKind::All
                    && app.store.store_tags == 0
                {
                    draw_empty(p, app.t(T::StoreNoAwesomeCategory), app.t(T::StoreNoAwesomeCategoryHint));
                } else {
                    draw_empty(p, app.t(T::StoreNoMatch), app.t(T::StoreNoMatchHint));
                }
                return;
            }
        }
    }

    let cols = app.display_cols();
    let max_tile = if p.w >= 760.0 { 148.0 } else { 200.0 };
    let tile = (((p.w - 2.0 * SIDE - (cols - 1) as f32 * GAP) / cols as f32).floor()).min(max_tile);
    let grid_w = cols as f32 * tile + (cols - 1) as f32 * GAP;
    let x0 = ((p.w - grid_w) * 0.5).round();
    let top = if has_top_bar {
        TOP_H + subbar_h + 12.0
    } else {
        TOP_H + 20.0
    };
    let bottom = p.h - BAND_H - 20.0;
    let has_upd_tile = is_updates && !items.is_empty();
    let banner_offset = usize::from(has_hero);
    let upd_offset = usize::from(has_upd_tile);
    let item_offset = banner_offset + upd_offset;
    let retry = app.store.browse_retry_below_hero();
    let total_cells = app.store.browse_cell_count();
    let sel = app.store.store_sel.min(total_cells.saturating_sub(1));

    let hero_w = if has_hero && p.w >= 760.0 { grid_w.min(680.0) } else { grid_w };
    let hero_x = ((p.w - hero_w) * 0.5).round();
    let mut y = top;
    let banner_y = y;
    let banner_h = if has_hero {
        if p.w >= 760.0 { (hero_w * 0.25).clamp(144.0, 172.0).round() } else { BANNER_H }
    } else {
        0.0
    };
    if banner_offset > 0 {
        y += banner_h + GAP + 14.0;
    }
    let header_y = y;
    let show_section_heading = !has_top_bar || has_hero;
    let grid_y = if show_section_heading { header_y + HEADER } else { header_y };
    let rows = (upd_offset + items.len() + usize::from(retry.is_some())).div_ceil(cols);
    let loading_more = !is_updates && app.store.browse_loading_more();
    let footer_h = if loading_more { 44.0 } else { 0.0 };
    let total_end = grid_y + rows as f32 * tile + rows.saturating_sub(1) as f32 * GAP + footer_h;

    let (fy, fh, under_title) = if sel == 0 && banner_offset > 0 {
        (banner_y, banner_h, false)
    } else {
        let slot = sel - banner_offset;
        let r = slot / cols;
        (grid_y + r as f32 * (tile + GAP), tile, r == 0 && show_section_heading)
    };
    let mut target = ui.scene.store_grid_target;
    let want = fy - if under_title { HEADER } else { 0.0 };
    if want - target < top {
        target = want - top;
    }
    let focused_bottom = if loading_more && sel >= banner_offset && (sel - banner_offset) / cols + 1 == rows {
        total_end
    } else {
        fy + fh
    };
    if focused_bottom - target > bottom {
        target = focused_bottom - bottom;
    }
    target = target.clamp(0.0, (total_end - bottom).max(0.0));
    ui.scene.store_grid_target = target;
    ui.scene.store_grid_y = approach(ui.scene.store_grid_y.min((total_end - bottom).max(0.0)), target, 15.0, dt);
    let scroll = ui.scene.store_grid_y;
    let pop = ui.scene.grid_pop(4, sel, app.time);

    if show_section_heading {
        // Section heading + count (tiles flow smoothly behind the translucent top & L2/R2 bars).
        let hcy = header_y + 15.0 - scroll;
        let sec_title = store_section_title(app);
        let tw = p.text_mid(&sec_title, x0, hcy, BODY, Weight::Bold, pal.on_surface);
        let cnt_str = items.len().to_string();
        let _ = p.text_mid(&cnt_str, x0 + tw + 10.0, hcy, CAPTION, Weight::Regular, pal.faint);
    }

    // Draw top hero banner if unfocused (focused drawn last so ring floats above).
    let draw_top = |ui: &mut Ui, p: &mut Painter, focused: bool| {
        let grow = if focused && show_ring { 4.0 } else { 0.0 };
        let (bx, by, bw, bh) = (hero_x - grow * 0.5, banner_y - grow * 0.5 - scroll, hero_w + grow, banner_h + grow);
        if by > p.h + 20.0 || by + bh < -20.0 {
            return;
        }
        if focused && show_ring {
            p.shadow(bx, by, bw, bh, TILE_R, 12.0, 1.0);
        }
        draw_hero_carousel(ui, p, app, hero_items, bx, by, bw, bh, focused && show_ring);
        if focused && show_ring {
            ring(p, bx, by, bw, bh, TILE_R, pop);
        }
    };

    if banner_offset > 0 && sel != 0 {
        draw_top(ui, p, false);
    }
    if has_upd_tile && sel != 0 {
        draw_update_all_tile(p, app, items.len(), x0, grid_y - scroll, tile, false, pop);
    }

    if let Some(err) = retry {
        let action = if app.store_error_is_no_network(err) { T::StoreWifi } else { T::StoreRetry };
        let cy = grid_y + tile * 0.5 - scroll;
        let error = app.store_error_text(err);
        let msg = super::fit_line(p, &error, grid_w - 24.0, CAPTION, Weight::Regular);
        p.text_center(&msg, p.w * 0.5, cy - 15.0, CAPTION, Weight::Regular, pal.on_surface_variant);
        p.text_center(app.t(action), p.w * 0.5, cy + 14.0, BODY, Weight::Bold, pal.primary);
        if sel == banner_offset && show_ring {
            ring(p, x0, cy - 36.0, grid_w, 72.0, TILE_R, pop);
        }
    } else if items.is_empty() && !is_updates && matches!(app.store.browse_status(), CatalogStatus::Loading) {
        let cy = grid_y + ((bottom - grid_y).max(60.0) * 0.45) - scroll;
        icons::spinner(p, p.w * 0.5, cy, 12.0, 2.8, pal.primary);
    }

    // Batch all unfocused visible Store icons under one `FrameShader` bind, prefetch
    // 1 row above and 2 rows below the viewport, and draw placeholders + status badges.
    let stride = tile + GAP;
    let vis_top = 0.0;
    let vis_bot = p.h;
    let prefetch_top = vis_top - stride;
    let prefetch_bot = vis_bot + 2.0 * stride;
    let mut visible_unfocused: Vec<(usize, f32, f32, Option<Texture2D>)> = Vec::with_capacity(24);
    let mut icon_batch: Vec<(Texture2D, f32, f32)> = Vec::with_capacity(24);
    for (gi, g) in items.iter().enumerate() {
        let ci = gi + item_offset;
        let slot = gi + upd_offset;
        let x = x0 + (slot % cols) as f32 * stride;
        let y = grid_y + (slot / cols) as f32 * stride - scroll;
        if y >= vis_bot || y + tile <= vis_top {
            if y < prefetch_bot && y + tile > prefetch_top {
                if let Some(path) = app.store.art_path(g.device_icon_url.as_deref()) {
                    ui.art.prefetch(path, Shape::Icon, app.time);
                }
            }
            continue;
        }
        if ci == sel {
            continue;
        }
        let tex = app
            .store
            .art_path(g.device_icon_url.as_deref())
            .and_then(|path| ui.art.get(path, Shape::Icon, app.time))
            .map(|(t, _)| t);
        if let Some(t) = tex.filter(|t| t.id != 0) {
            icon_batch.push((t, x, y));
        }
        visible_unfocused.push((gi, x, y, tex));
    }
    ui.art.draw_square_frames_batch(p, tile, TILE_R, &icon_batch);
    for (gi, x, y, tex) in visible_unfocused {
        let g = &items[gi];
        if !tex.is_some_and(|t| t.id != 0) {
            draw_square_placeholder(p, g.name_for(lc), summary_color(g), x, y, tile);
        }
        if let Some((_, status)) = app.store.download_job_for(&g.repo, &g.id) {
            draw_download_overlay(p, x, y, tile, TILE_R, status);
        } else if app.store.update_for(&g.id).is_some() {
            badge(p, x + tile - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
        } else if app.installed_package(&g.id).is_some() {
            badge(p, x + tile - 16.0, y + 16.0, rgb(GREEN), Badge::Installed);
        }
    }

    if sel == 0 && banner_offset > 0 {
        draw_top(ui, p, true);
    } else if sel == 0 && has_upd_tile {
        let grow = if show_ring { 8.0 } else { 0.0 };
        let s = tile + grow;
        draw_update_all_tile(
            p,
            app,
            items.len(),
            x0 - grow * 0.5,
            grid_y - grow * 0.5 - scroll,
            s,
            show_ring,
            pop,
        );
    } else if sel >= item_offset {
        let gi = sel - item_offset;
        if gi < items.len() {
            let slot = gi + upd_offset;
            draw_store_tile(ui, p, app, &items[gi], x0, grid_y, tile, cols, slot, scroll, show_ring, pop, lc);
        }
    }

    if loading_more {
        let foot_cy = grid_y + rows as f32 * (tile + GAP) + 16.0 - scroll;
        if foot_cy > TOP_H - 20.0 && foot_cy < p.h - BAND_H + 20.0 {
            let lbl = app.t(T::StoreLoadingList);
            let lw = p.measure(lbl, SMALL, Weight::Regular);
            let total_w = 24.0 + lw;
            let fx = (p.w - total_w) * 0.5;
            icons::spinner(p, fx + 9.0, foot_cy, 8.0, 2.2, pal.primary);
            p.text_mid(lbl, fx + 24.0, foot_cy, SMALL, Weight::Regular, pal.on_surface_variant);
        }
    }

    if has_top_bar {
        let bar_w = (p.w - 2.0 * SIDE).max(120.0);
        super::dense_list::draw_store_subbar_bg(p, 0.0, TOP_H, p.w, subbar_h);
        if has_sort_bar {
            super::dense_list::draw_store_sort_bar(p, app, SIDE, TOP_H + super::dense_list::SUBBAR_TOP_PAD, bar_w, bar_w < 430.0);
        } else {
            super::dense_list::draw_store_kind_bar(p, app, SIDE, TOP_H + super::dense_list::SUBBAR_TOP_PAD, bar_w, bar_w < 430.0);
        }
    }

    let sb_top = if has_top_bar { top } else { TOP_H + 8.0 };
    draw_scrollbar(p, p.w - 6.0, sb_top, (p.h - sb_top - BAND_H - 8.0).max(1.0), scroll, (total_end - sb_top).max(1.0));
}

#[allow(clippy::too_many_arguments)]
fn draw_store_tile(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    g: &Summary,
    x0: f32,
    grid_y: f32,
    tile: f32,
    cols: usize,
    gi: usize,
    scroll: f32,
    focused: bool,
    pop: f32,
    lc: &str,
) {
    let grow = if focused { 8.0 } else { 0.0 };
    let s = tile + grow;
    let x = x0 + (gi % cols) as f32 * (tile + GAP) - grow * 0.5;
    let y = grid_y + (gi / cols) as f32 * (tile + GAP) - grow * 0.5 - scroll;
    if y > p.h + 20.0 || y + s < -20.0 {
        return;
    }
    let tex = app
        .store
        .art_path(g.device_icon_url.as_deref())
        .and_then(|path| ui.art.get(path, Shape::Icon, app.time))
        .map(|(t, _)| t);
    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
    if focused && opaque {
        p.shadow(x, y, s, s, TILE_R, 12.0, 1.0);
    }
    draw_square_tile(p, &mut ui.art, tex, g.name_for(lc), summary_color(g), x, y, s);
    if let Some((_, status)) = app.store.download_job_for(&g.repo, &g.id) {
        draw_download_overlay(p, x, y, s, TILE_R, status);
    } else if app.store.update_for(&g.id).is_some() {
        badge(p, x + s - 16.0, y + 16.0, rgb(ORANGE), Badge::Update);
    } else if app.installed_package(&g.id).is_some() {
        badge(p, x + s - 16.0, y + 16.0, rgb(GREEN), Badge::Installed);
    }
    if focused {
        ring(p, x, y, s, s, TILE_R, pop);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_hero_carousel(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    items: &[Summary],
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    focused: bool,
) {
    let n = items.len();
    if n == 0 {
        return;
    }
    let cur = app.store.carousel.min(n - 1);
    let e = ease_out(ui.scene.carousel_fade);
    let l = app.lang();
    let lc = app.lang_code();

    let draw_bg = |ui: &mut Ui, p: &mut Painter, g: &Summary, a: f32| {
        if a <= 0.005 {
            return;
        }
        let tex = app
            .store
            .art_path(g.device_cover_url.as_deref())
            .or_else(|| app.store.art_path(g.device_icon_url.as_deref()))
            .and_then(|path| ui.art.get(path, Shape::Frame, app.time))
            .map(|(t, _)| t);
        match tex {
            Some(t) if t.id != 0 => ui.art.draw_frame(
                p,
                t,
                FrameDraw {
                    x,
                    y,
                    w,
                    h,
                    radius: TILE_R,
                    scrim: true,
                    tint: alpha(WHITE, a),
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: None,
                },
            ),
            _ => {
                let c = summary_color(g);
                rounded_gradient(p, x, y, w, h, TILE_R, alpha(mix(c, WHITE, 0.14), a), alpha(mix(c, BLACK, 0.25), a));
            }
        }
    };
    p.rect(x, y, w, h, TILE_R, p.colors().surface_variant);
    if let Some(pr) = ui.scene.carousel_prev.filter(|&i| i < n && i != cur) {
        draw_bg(ui, p, &items[pr], 1.0);
        draw_bg(ui, p, &items[cur], e);
    } else {
        draw_bg(ui, p, &items[cur], 1.0);
    }
    p.gradient_v(x + 1.0, y + 1.0, (w - 2.0).max(1.0), 46.0, alpha(BLACK, 0.46), alpha(BLACK, 0.0));
    p.gradient_v(x + 1.0, y + h - 68.0, (w - 2.0).max(1.0), 67.0, alpha(BLACK, 0.0), alpha(BLACK, 0.52));

    let g = &items[cur];
    let tag = T::StoreHeroFame.fmt(l, &[&(cur + 1).to_string()]);
    chip(p, &tag, x + 14.0, y + 24.0, rgb(0xf2a93b), true);

    if let Some((_, status)) = app.store.download_job_for(&g.repo, &g.id) {
        let lbl = status.label(l);
        let cw = chip_w(p, &lbl);
        chip(p, &lbl, x + w - 14.0 - cw, y + 24.0, rgb(BLUE), true);
    } else if app.store.update_for(&g.id).is_some() {
        badge(p, x + w - 22.0, y + 24.0, rgb(ORANGE), Badge::Update);
    } else if app.installed_package(&g.id).is_some() {
        badge(p, x + w - 22.0, y + 24.0, rgb(GREEN), Badge::Installed);
    }

    let dy = y + h - 22.0;
    let indicator_w = if n <= 1 {
        0.0
    } else if n <= 8 {
        // One active pill plus a dot and a gap for each remaining item.
        let dots_w = 18.0 + (n - 1) as f32 * 12.0;
        let mut dx = x + w - 16.0 - dots_w;
        for i in 0..n {
            if i == cur {
                p.rect(dx, dy - 3.0, 18.0, 6.0, 3.0, WHITE);
                dx += 24.0;
            } else {
                p.circle(dx + 3.0, dy, 3.0, alpha(WHITE, 0.48));
                dx += 12.0;
            }
        }
        dots_w
    } else {
        let counter = format!("{} / {}", cur + 1, n);
        let cw = p.measure(&counter, CAPTION, Weight::Bold) + 18.0;
        let px = x + w - 16.0 - cw;
        p.rect(px, dy - 11.0, cw, 22.0, 11.0, alpha(BLACK, 0.56));
        p.text_center(&counter, px + cw * 0.5, dy, CAPTION, Weight::Bold, WHITE);
        cw
    };

    let text_room = (w - 32.0 - indicator_w - if indicator_w > 0.0 { 16.0 } else { 0.0 }).max(120.0);
    let title = super::fit_line(p, g.name_for(lc), text_room, BODY, Weight::Bold);
    p.text_mid(&title, x + 16.0, y + h - 48.0, BODY, Weight::Bold, WHITE);
    let sub_src = g.description_for(lc).unwrap_or(g.version.as_deref().unwrap_or(""));
    let sub = super::fit_line(p, sub_src, text_room, CAPTION, Weight::Regular);
    p.text_mid(&sub, x + 16.0, dy, CAPTION, Weight::Regular, alpha(WHITE, 0.85));

    if focused && n > 1 {
        let cy = y + h * 0.5;
        icons::chevron(p, x + 18.0, cy, 16.0, false, alpha(WHITE, 0.82));
        icons::chevron(p, x + w - 18.0, cy, 16.0, true, alpha(WHITE, 0.82));
    }
    p.outline(x, y, w, h, TILE_R, 1.0, hairline(p));
}

fn summary_caption(app: &App, g: &Summary, index: usize, count: usize) -> Caption {
    let l = app.lang();
    let lc = app.lang_code();
    let kind = if g.kind == "service" {
        T::StoreKindService.get(l)
    } else if crate::app::launcher_tagged(&g.tags) {
        T::TagLauncher.get(l)
    } else if g.category.as_deref() == Some("game") {
        T::StoreKindGame.get(l)
    } else {
        T::StoreKindApp.get(l)
    };
    let dl = app.store.download_job_for(&g.repo, &g.id).map(|(_, st)| st);
    let status = if let Some(st) = dl {
        Some((st.label(l), BLUE))
    } else if app.store.update_for(&g.id).is_some() {
        Some((T::StoreSecUpdates.get(l).into(), ORANGE))
    } else if app.installed_package(&g.id).is_some() {
        Some((T::ServicesInstalled.get(l).into(), GREEN))
    } else {
        None
    };
    let meta = match dl {
        Some(JobStatus::Downloading(bytes, total)) if total > 0 => {
            format!("{} / {} · {}", human_size(bytes.min(total)), human_size(total), T::HomeDownloadingHint.get(l))
        }
        Some(_) => T::HomeDownloadingHint.get(l).to_string(),
        None => g
            .description_for(lc)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| g.version.as_deref().map(|v| format!("v{v}")).unwrap_or_default()),
    };
    Caption { title: g.name_for(lc).to_string(), kind: kind.into(), status, meta, index, count, dots: false }
}

fn app_card_label(lang: gizlet_base::settings::Language, key: Option<&str>, tags: &[String]) -> Option<&'static str> {
    if crate::app::launcher_tagged(tags) {
        Some(T::TagLauncher.get(lang))
    } else {
        key.and_then(platform).map(|pl| pl.display_name(lang))
    }
}

fn downloading_caption(app: &App, job: &Job, status: JobStatus, index: usize, count: usize, dots: bool) -> Caption {
    let l = app.lang();
    let lc = app.lang_code();
    let summary = app.store.summary_for_job(job);
    let title = summary.map_or(job.name.as_str(), |s| s.name_for(lc)).to_string();
    let kind = summary
        .and_then(|s| app_card_label(l, s.platform.as_deref(), &s.tags))
        .or_else(|| {
            summary.map(|s| {
                if s.category.as_deref() == Some("game") {
                    T::StoreKindGame.get(l)
                } else {
                    T::StoreKindApp.get(l)
                }
            })
        })
        .unwrap_or_else(|| T::StoreKindApp.get(l));
    let meta = match status {
        JobStatus::Downloading(bytes, total) if total > 0 => {
            format!("{} / {} · {}", human_size(bytes.min(total)), human_size(total), T::HomeDownloadingHint.get(l))
        }
        _ => T::HomeDownloadingHint.get(l).to_string(),
    };
    Caption {
        title,
        kind: kind.into(),
        status: Some((status.label(l), BLUE)),
        meta,
        index,
        count,
        dots,
    }
}

fn inbox_unpacking_caption(app: &App, item: &inbox::PendingItem, status: JobStatus, index: usize, count: usize, dots: bool) -> Caption {
    let l = app.lang();
    let lc = app.lang_code();
    let kind = app_card_label(l, item.platform.as_deref(), &item.tags)
        .unwrap_or_else(|| {
            if item.category.as_deref() == Some("game") {
                T::StoreKindGame.get(l)
            } else {
                T::StoreKindApp.get(l)
            }
        });
    Caption {
        title: item.name_for(lc).to_string(),
        kind: kind.into(),
        status: Some((status.label(l), TEAL)),
        meta: T::HomeInboxUnpackingHint.get(l).into(),
        index,
        count,
        dots,
    }
}

fn package_caption(app: &App, pkg: &apps::App, index: usize, count: usize, dots: bool) -> Caption {
    let l = app.lang();
    let lc = app.lang_code();
    let kind = app_card_label(l, app.package_platform(pkg), app.package_tags(pkg))
        .unwrap_or_else(|| if app.is_game(pkg) { T::StoreKindGame.get(l) } else { T::StoreKindApp.get(l) });
    let act = app.package_activity_status(pkg.id());
    // Keep the badge short. Asset names and card labels belong on the fitted
    // second line, after the action so even a very long name leaves it visible.
    // My Pocket opens details with A. Kids mode still launches with the confirm key.
    let confirm = super::chrome::glyph(app, "A");
    let mut hint = None;
    let status = if let Some(st) = act {
        Some((st.label(l), if st.is_unpacking() { TEAL } else { BLUE }))
    } else if app.dropped_gzl_missing_runtime.contains_key(pkg.id()) {
        let retry = if app.kids { confirm } else { "Start" };
        hint = Some(T::HomeUnpackMissingRuntimeHint.fmt(l, &[retry]));
        Some((T::DroppedGzlMissingRuntimeTitle.get(l).into(), ORANGE))
    } else {
        match app.app_playability(pkg.id()) {
            AppPlayability::Ready if app.needs_update(pkg).is_some() => {
                Some((T::NeedsUpdate.get(l).into(), super::home::NEEDS_UPDATE_RED))
            }
            AppPlayability::Ready => app.store.update_for(pkg.id()).map(|_| (T::StoreSecUpdates.get(l).into(), ORANGE)),
            AppPlayability::Offline { volume_label, .. } => {
                hint = Some(T::HomeHintInsertCard.fmt(l, &[volume_label]));
                Some((T::BadgeNeedCard.get(l).into(), ORANGE))
            }
            AppPlayability::Missing { slot_title } => {
                hint = Some(if app.kids {
                    T::KidsHintMissingAsset.fmt(l, &[slot_title])
                } else {
                    T::HomeHintMissingAsset.fmt(l, &[confirm, slot_title])
                });
                Some((T::BadgeMissingAsset.get(l).into(), RED))
            }
        }
    };
    let meta = match act {
        Some(st) if st.is_unpacking() => {
            if app.inbox_unpack_status(pkg.id()).is_some() {
                T::HomeInboxUnpackingHint.get(l).to_string()
            } else {
                T::HomeUnpackingHint.get(l).to_string()
            }
        }
        Some(JobStatus::Downloading(bytes, total)) if total > 0 => {
            format!("{} / {} · {}", human_size(bytes.min(total)), human_size(total), T::HomeDownloadingHint.get(l))
        }
        _ => hint.unwrap_or_else(|| {
            pkg.manifest
                .description_for(lc)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("v{}", pkg.manifest.version))
        }),
    };
    Caption { title: pkg.manifest.name_for(lc).to_string(), kind: kind.into(), status, meta, index, count, dots }
}

/// Returns the bottom caption band content for redesigned top-level pages, or `None`
/// for full-height pages (`Settings`, `RuntimeDetails`, `NowPlaying`, detail views).
pub fn caption_for(app: &App) -> Option<Caption> {
    let l = app.lang();
    let lc = app.lang_code();
    match app.page() {
        Page::Home | Page::Library => {
            if app.in_home_list() {
                return None;
            }
            if app.redesign.home_view == HomeView::Services {
                use crate::app::redesign::HomeServiceItem;
                let items = app.home_service_items();
                if items.is_empty() {
                    return Some(Caption {
                        title: T::StoreKindService.get(l).into(),
                        kind: T::NavHome.get(l).into(),
                        status: None,
                        meta: T::HomeNoServicesHint.get(l).into(),
                        index: 0,
                        count: 0,
                        dots: false,
                    });
                }
                let idx = app.redesign.home_grid_sel.min(items.len() - 1);
                return match items[idx] {
                    HomeServiceItem::Installed(svc) => {
                        let running = matches!(svc.state, gizlet_packages::services::State::Running);
                        let st = if let Some(act) = app.package_activity_status(svc.package.id()) {
                            (act.label(l), if act.is_unpacking() { TEAL } else { BLUE })
                        } else if app.store.update_for(svc.package.id()).is_some() {
                            (T::StoreSecUpdates.get(l).into(), ORANGE)
                        } else if running {
                            (T::QuickOn.get(l).into(), GREEN)
                        } else {
                            (T::QuickOff.get(l).into(), GREY)
                        };
                        Some(Caption {
                            title: svc.package.manifest.name_for(lc).to_string(),
                            kind: T::ServicesInstalled.get(l).into(),
                            status: Some(st),
                            meta: svc.package.manifest.description_for(lc).unwrap_or("").to_string(),
                            index: idx,
                            count: items.len(),
                            dots: false,
                        })
                    }
                    HomeServiceItem::Downloading(job, status) => {
                        Some(downloading_caption(app, job, status, idx, items.len(), false))
                    }
                    HomeServiceItem::Unpacking(item, status) => {
                        Some(inbox_unpacking_caption(app, item, status, idx, items.len(), false))
                    }
                };
            }
            if app.redesign.home_view == HomeView::Screenshots {
                let filtered = app.screenshots.filtered_indices();
                if filtered.is_empty() {
                    return None;
                }
                let idx = app.screenshots.grid_sel.min(filtered.len() - 1);
                let entry = &app.screenshots.index.items[filtered[idx]];
                let title = if entry.app_id == gizlet_screenshots::store::SYSTEM_APP_ID {
                    "Gizlet OS".to_string()
                } else {
                    entry.app_name.clone()
                };
                let src = match entry.source {
                    gizlet_screenshots::ScreenshotSource::System => T::ScreenshotsFilterSystem.get(l),
                    gizlet_screenshots::ScreenshotSource::App => T::ScreenshotsBadgeApp.get(l),
                };
                return Some(Caption {
                    title,
                    kind: src.into(),
                    status: None,
                    meta: format!("{}×{} · {}", entry.width, entry.height, crate::i18n::human_size(entry.size)),
                    index: idx,
                    count: filtered.len(),
                    dots: false,
                });
            }
            if app.redesign.home_view == HomeView::Updates {
                let cards = &app.store.app_update_cards;
                if cards.is_empty() {
                    let meta = if app.store.checking {
                        T::OtaChecking.get(l).into()
                    } else if let Some(err) = &app.store.update_error {
                        app.store_error_text(err)
                    } else {
                        T::StoreUpToDate.get(l).into()
                    };
                    return Some(Caption {
                        title: T::StoreSecUpdates.get(l).into(),
                        kind: T::NavHome.get(l).into(),
                        status: None,
                        meta,
                        index: 0,
                        count: 0,
                        dots: false,
                    });
                }
                let total = cards.len() + 1;
                let idx = app.redesign.home_grid_sel.min(total - 1);
                if idx == 0 {
                    return Some(Caption {
                        title: T::StoreUpdateAll.get(l).into(),
                        kind: T::StoreSecUpdates.get(l).into(),
                        status: Some((T::StoreUpdateCount.fmt(l, &[&cards.len().to_string()]), ORANGE)),
                        meta: T::DownloadsStoreRow.get(l).into(),
                        index: 0,
                        count: total,
                        dots: false,
                    });
                }
                return Some(summary_caption(app, &cards[idx - 1], idx, total));
            }
            if app.home_shows_welcome_cover() {
                return None;
            }
            if app.home_on_platform_picker() {
                let plats = app.home_installed_platform_indices();
                let idx = app.redesign.home_plat_sel.min(plats.len().saturating_sub(1));
                let pl = &PLATFORMS[*plats.get(idx)?];
                let cnt = app.home_platform_count(pl.key);
                Some(Caption {
                    title: pl.display_name(l).into(),
                    kind: T::ByPlatform.get(l).into(),
                    status: None,
                    meta: T::StoreInstalledCount.fmt(l, &[&cnt.to_string()]),
                    index: idx,
                    count: plats.len(),
                    dots: true,
                })
            } else if app.page() == Page::Home && app.home_view_mode() == ViewMode::Coverflow {
                let is_recent_shelf = app.redesign.home_view == HomeView::Shelf;
                let shelf_items = app.home_scope_items();
                let count = if is_recent_shelf { app.home_shelf_len() } else { shelf_items.len() };
                if count == 0 {
                    return Some(Caption {
                        title: if is_recent_shelf { T::NoInstalledApps.get(l) } else { T::StoreNoMatch.get(l) }.into(),
                        kind: String::new(),
                        status: None,
                        meta: if is_recent_shelf { T::NoInstalledAppsBody.get(l) } else { T::HomeNoMatchHint.get(l) }.into(),
                        index: 0,
                        count: 0,
                        dots: false,
                    });
                }
                let idx = app.home_tile.min(count - 1);
                if is_recent_shelf && app.home_shelf_on_all() {
                    let games = app.apps.iter().filter(|a| app.is_game(a)).count();
                    let apps_n = app.apps.len().saturating_sub(games);
                    let dl_n = app.home_downloading_jobs().len();
                    let unpack_n = app.home_inbox_unpacking_items().len();
                    let total_all = app.apps.len() + dl_n + unpack_n;
                    let status = if dl_n > 0 {
                        Some((T::QuickDlActive.fmt(l, &[&dl_n.to_string()]), BLUE))
                    } else if unpack_n > 0 {
                        Some((T::StoreUnpacking.get(l).into(), TEAL))
                    } else {
                        None
                    };
                    return Some(Caption {
                        title: T::ViewAll.get(l).into(),
                        kind: T::ShelfCount.fmt(l, &[&total_all.to_string()]),
                        status,
                        meta: T::HomeInstalledMeta.fmt(l, &[&games.to_string(), &apps_n.to_string()]),
                        index: idx,
                        count,
                        dots: true,
                    });
                }
                if is_recent_shelf && app.home_shelf_on_platforms() {
                    let pn = app.home_installed_platform_indices().len();
                    return Some(Caption {
                        title: T::ByPlatform.get(l).into(),
                        kind: T::StorePlatformsCount.fmt(l, &[&pn.to_string()]),
                        status: None,
                        meta: T::ByPlatformMeta.fmt(l, &[&pn.to_string()]),
                        index: idx,
                        count,
                        dots: true,
                    });
                }
                match *shelf_items.get(idx)? {
                    HomeItem::Installed(pkg) => Some(package_caption(app, pkg, idx, count, true)),
                    HomeItem::Downloading(job, status) => Some(downloading_caption(app, job, status, idx, count, true)),
                    HomeItem::Unpacking(item, status) => Some(inbox_unpacking_caption(app, item, status, idx, count, true)),
                }
            } else {
                let items = app.home_scope_items();
                if items.is_empty() {
                    return Some(Caption {
                        title: T::StoreNoMatch.get(l).into(),
                        kind: String::new(),
                        status: None,
                        meta: T::HomeNoMatchHint.get(l).into(),
                        index: 0,
                        count: 0,
                        dots: false,
                    });
                }
                let idx = app.redesign.home_grid_sel.min(items.len() - 1);
                match items[idx] {
                    HomeItem::Installed(pkg) => Some(package_caption(app, pkg, idx, items.len(), false)),
                    HomeItem::Downloading(job, status) => {
                        Some(downloading_caption(app, job, status, idx, items.len(), false))
                    }
                    HomeItem::Unpacking(item, status) => {
                        Some(inbox_unpacking_caption(app, item, status, idx, items.len(), false))
                    }
                }
            }
        }
        Page::Roms => {
            if app.in_roms_list() {
                return None;
            }
            if app.roms_in_welcome_cover()
                && app
                    .roms_celebrate_elapsed()
                    .is_none_or(|e| e < crate::app::roms::ROMS_CELEBRATE_HOLD)
            {
                return None;
            }
            use crate::app::roms::{RomsSidebarItem, RomsToolAction};
            use gizlet_packages::rom_catalog::RomGameState;
            if !app.roms.in_content {
                match app.roms.focused_sidebar_item() {
                    RomsSidebarItem::AllCards => {
                        let n = app.roms.all_cards_games_count();
                        Some(Caption {
                            title: T::RomsAllCards.get(l).into(),
                            kind: T::NavRoms.get(l).into(),
                            status: Some((T::ShelfCount.fmt(l, &[&n.to_string()]), TEAL)),
                            meta: T::NavRomsBlurb.get(l).into(),
                            index: app.roms.sidebar_sel,
                            count: app.roms.sidebar_items().len(),
                            dots: false,
                        })
                    }
                    RomsSidebarItem::Card(ci) => {
                        let card = app.roms.cards.get(ci)?;
                        let st = if card.online && card.indexed {
                            (T::RomsCardOnline.get(l).into(), GREEN)
                        } else if card.online {
                            (T::RomsCardUnindexed.get(l).into(), ORANGE)
                        } else {
                            (T::RomsCardOffline.get(l).into(), ORANGE)
                        };
                        let card_count = app.roms.card_games_count(&card.volume_key);
                        let meta = if card.online && !card.indexed && card_count == 0 {
                            T::RomsEmptyUnindexedHint.get(l).into()
                        } else if !card.online {
                            let cnt = T::ShelfCount.fmt(l, &[&card_count.to_string()]);
                            T::RomsCardOfflineMeta.fmt(l, &[&cnt, super::chrome::glyph(app, "Y")])
                        } else {
                            T::ShelfCount.fmt(l, &[&card_count.to_string()])
                        };
                        Some(Caption {
                            title: card.display_name.clone(),
                            kind: T::RomsGroupCards.get(l).into(),
                            status: Some(st),
                            meta,
                            index: app.roms.sidebar_sel,
                            count: app.roms.sidebar_items().len(),
                            dots: false,
                        })
                    }
                    RomsSidebarItem::Manual => {
                        let n = app.roms.manual_games_count();
                        Some(Caption {
                            title: T::RomsManualTab.get(l).into(),
                            kind: T::NavRoms.get(l).into(),
                            status: Some((T::ShelfCount.fmt(l, &[&n.to_string()]), BLUE)),
                            meta: T::RomsManualEmptyDesc.get(l).into(),
                            index: app.roms.sidebar_sel,
                            count: app.roms.sidebar_items().len(),
                            dots: false,
                        })
                    }
                    RomsSidebarItem::Tools => {
                        let st = (!app.roms.index_version.is_empty())
                            .then(|| (format!("v{}", app.roms.index_version), BLUE));
                        let src_lbl = match app.roms.index_source {
                            gizlet_packages::rom_index::RomIndexSource::ExternalSquashFs => {
                                T::RomsToolIndexSourceExternal.get(l)
                            }
                            gizlet_packages::rom_index::RomIndexSource::Builtin => {
                                T::RomsToolIndexSourceBuiltin.get(l)
                            }
                        };
                        let meta = T::RomsToolUpdateIndexDesc.fmt(
                            l,
                            &[
                                &app.roms.index_version,
                                src_lbl,
                                &app.roms.rule_unique_games.to_string(),
                            ],
                        );
                        Some(Caption {
                            title: T::RomsGroupTools.get(l).into(),
                            kind: T::NavRoms.get(l).into(),
                            status: st,
                            meta,
                            index: app.roms.sidebar_sel,
                            count: app.roms.sidebar_items().len(),
                            dots: false,
                        })
                    }
                }
            } else if app.roms.showing_tools_pane() {
                let actions = app.roms.tool_actions();
                let act = app.roms.focused_tool_action();
                let src_lbl = match app.roms.index_source {
                    gizlet_packages::rom_index::RomIndexSource::ExternalSquashFs => {
                        T::RomsToolIndexSourceExternal.get(l)
                    }
                    gizlet_packages::rom_index::RomIndexSource::Builtin => {
                        T::RomsToolIndexSourceBuiltin.get(l)
                    }
                };
                let (title, meta) = match act {
                    RomsToolAction::UpdateIndex => (
                        T::RomsToolUpdateIndex.get(l),
                        T::RomsToolUpdateIndexDesc.fmt(
                            l,
                            &[
                                &app.roms.index_version,
                                src_lbl,
                                &app.roms.rule_unique_games.to_string(),
                            ],
                        ),
                    ),
                    RomsToolAction::FastScan => (T::RomsToolFastScan.get(l), T::RomsToolFastScanDesc.get(l).into()),
                    RomsToolAction::DeepScan => (T::RomsToolDeepScan.get(l), T::RomsToolDeepScanDesc.get(l).into()),
                    RomsToolAction::ImportSaves => (
                        T::RomsToolImportSaves.get(l),
                        T::RomsToolImportSavesDesc.get(l).into(),
                    ),
                    RomsToolAction::CoverSource => (
                        T::RomsToolCoverSource.get(l),
                        T::RomsToolCoverSourceDesc.get(l).into(),
                    ),
                    RomsToolAction::LocalVideos => (
                        T::RomsToolLocalVideos.get(l),
                        T::RomsToolLocalVideosDesc.get(l).into(),
                    ),
                    RomsToolAction::ClearOfflineCards => (
                        T::RomsToolClearOffline.get(l),
                        T::RomsToolClearOfflineDesc.fmt(l, &[&app.roms.offline_cards_count().to_string()]),
                    ),
                };
                let status = match act {
                    RomsToolAction::UpdateIndex if !app.roms.index_version.is_empty() => {
                        Some((format!("v{}", app.roms.index_version), BLUE))
                    }
                    RomsToolAction::CoverSource => Some((
                        match app.settings.rom_cover_source {
                            gizlet_base::settings::RomCoverSource::LocalFirst => {
                                T::RomsToolCoverSourceLocal.get(l).into()
                            }
                            gizlet_base::settings::RomCoverSource::StoreFirst => {
                                T::RomsToolCoverSourceStore.get(l).into()
                            }
                        },
                        BLUE,
                    )),
                    RomsToolAction::LocalVideos => Some((
                        if app.settings.rom_local_videos {
                            T::QuickOn.get(l).into()
                        } else {
                            T::QuickOff.get(l).into()
                        },
                        if app.settings.rom_local_videos { GREEN } else { ORANGE },
                    )),
                    _ => None,
                };
                Some(Caption {
                    title: title.into(),
                    kind: T::RomsGroupTools.get(l).into(),
                    status,
                    meta,
                    index: app.roms.tool_sel.min(actions.len().saturating_sub(1)),
                    count: actions.len(),
                    dots: false,
                })
            } else if app.roms.is_add_manual_tile_focused() {
                Some(Caption {
                    title: T::RomsManualAddTile.get(l).into(),
                    kind: T::RomsManualTab.get(l).into(),
                    status: None,
                    meta: T::RomsManualEmptyDesc.get(l).into(),
                    index: 0,
                    count: app.roms.grid_tile_count(),
                    dots: false,
                })
            } else if let Some(game) = app.roms.focused_game() {
                let kind = game
                    .platform
                    .as_deref()
                    .and_then(crate::assets::platform)
                    .map(|pl| pl.display_name(l).to_string())
                    .unwrap_or_else(|| {
                        if game.platform.as_deref() == Some("portmaster") {
                            "PortMaster".into()
                        } else {
                            T::NavRoms.get(l).into()
                        }
                    });
                let status = if let Some((_, st)) = app.store.job_for_id(&game.id) {
                    Some((st.label(l), BLUE))
                } else {
                    match game.state {
                        RomGameState::ReadyInstalled => Some((T::RomsStateReady.get(l).into(), GREEN)),
                        RomGameState::ReadyDirectLaunch => Some((T::RomsStateDirect.get(l).into(), TEAL)),
                        RomGameState::NeedPrepare => Some((T::RomsStatePrepare.get(l).into(), BLUE)),
                        RomGameState::Installing => Some((T::RomsStateInstalling.get(l).into(), BLUE)),
                        RomGameState::CardOffline => Some((T::RomsStateOffline.get(l).into(), ORANGE)),
                        RomGameState::MissingSlots => Some((T::RomsStateMissing.get(l).into(), super::glyphs::RED)),
                    }
                };
                let meta = match game.state {
                    RomGameState::CardOffline => T::RomsInsertCardToast.fmt(l, &[&game.primary_card_name]),
                    RomGameState::MissingSlots => {
                        let slots = game.missing_slot_names.join(", ");
                        T::RomsMissingSlotsToast.fmt(l, &[&slots])
                    }
                    _ if !game.primary_path.is_empty() => {
                        format!("{} · {}", game.primary_card_name, game.primary_path)
                    }
                    _ => game.primary_card_name.clone(),
                };
                Some(Caption {
                    title: game.name_for(lc).into(),
                    kind,
                    status,
                    meta,
                    index: app.roms.game_sel.min(app.roms.games.len().saturating_sub(1)),
                    count: app.roms.games.len(),
                    dots: false,
                })
            } else {
                use crate::app::roms::RomsEmptyAction;
                let (title, meta) = match app.roms_empty_action() {
                    Some(RomsEmptyAction::ClearFilter) => (
                        T::RomsEmptyClearFilterBtn.get(l).into(),
                        T::RomsEmptyFilterHint.get(l).into(),
                    ),
                    Some(RomsEmptyAction::AutoInit) => {
                        let card_unindexed = app
                            .roms
                            .active_card()
                            .is_some_and(|c| c.online && !c.indexed);
                        if app.roms.busy() {
                            let status = super::roms::format_active_job_status(app, l);
                            (status, T::RomsEmptyCancelHint.get(l).into())
                        } else if card_unindexed {
                            (
                                T::RomsEmptyScanCardBtn.get(l).into(),
                                T::RomsEmptyCardHint.get(l).into(),
                            )
                        } else if app.roms_needs_init() {
                            (
                                T::RomsEmptyInitBtn.get(l).into(),
                                T::RomsEmptyInitHint.get(l).into(),
                            )
                        } else {
                            (
                                T::RomsEmptyRescanBtn.get(l).into(),
                                T::RomsEmptyNoMatchesHint.get(l).into(),
                            )
                        }
                    }
                    Some(RomsEmptyAction::AddManualGame) => (
                        T::RomsManualAddTile.get(l).into(),
                        T::RomsManualEmptyDesc.get(l).into(),
                    ),
                    Some(RomsEmptyAction::RemoveOfflineCard) => {
                        let card_name = app
                            .roms
                            .active_card()
                            .map(|c| c.display_name.as_str())
                            .unwrap_or("");
                        (
                            T::RomsEmptyRemoveOfflineBtn.get(l).into(),
                            T::RomsEmptyOfflineHint.fmt(l, &[card_name]),
                        )
                    }
                    None => (
                        T::RomsEmptyOfflineTitle.get(l).into(),
                        T::RomsEmptyNoMatchesHint.get(l).into(),
                    ),
                };
                Some(Caption {
                    title,
                    kind: T::NavRoms.get(l).into(),
                    status: None,
                    meta,
                    index: 0,
                    count: 0,
                    dots: false,
                })
            }
        }
        Page::Kids => {
            let kids = app.kids_apps();
            if kids.is_empty() {
                return None;
            }
            let idx = app.home_tile.min(kids.len() - 1);
            Some(package_caption(app, kids[idx], idx, kids.len(), true))
        }
        Page::Services => {
            let installed = app.installed_services();
            let total = installed.len() + SystemServiceKind::ALL.len();
            let idx = app.redesign.services_sel.min(total - 1);
            if idx < installed.len() {
                let svc = &installed[idx];
                let running = matches!(svc.state, gizlet_packages::services::State::Running);
                let st = if let Some(act) = app.package_activity_status(svc.package.id()) {
                    (act.label(l), if act.is_unpacking() { TEAL } else { BLUE })
                } else if app.store.update_for(svc.package.id()).is_some() {
                    (T::StoreSecUpdates.get(l).into(), ORANGE)
                } else if running {
                    (T::QuickOn.get(l).into(), GREEN)
                } else {
                    (T::QuickOff.get(l).into(), GREY)
                };
                Some(Caption {
                    title: svc.package.manifest.name_for(lc).to_string(),
                    kind: T::ServicesInstalled.get(l).into(),
                    status: Some(st),
                    meta: svc.package.manifest.description_for(lc).unwrap_or("").to_string(),
                    index: idx,
                    count: total,
                    dots: false,
                })
            } else {
                let kind = SystemServiceKind::ALL[idx - installed.len()];
                let on = sys_service_active(app, kind);
                Some(Caption {
                    title: kind.title().get(l).into(),
                    kind: T::ServicesSystem.get(l).into(),
                    status: Some((if on { T::QuickOn.get(l).into() } else { T::QuickOff.get(l).into() }, if on { GREEN } else { GREY })),
                    meta: T::QuickOpenCatHint.fmt(l, &[kind.category().title().get(l)]),
                    index: idx,
                    count: total,
                    dots: false,
                })
            }
        }
        Page::Power => {
            let n = POWER_TILES.len();
            let idx = app.redesign.power_sel.min(n - 1);
            let (_, title_tok, desc_tok, _) = POWER_TILES[idx];
            Some(Caption {
                title: title_tok.get(l).into(),
                kind: T::Power.get(l).into(),
                status: None,
                meta: desc_tok.get(l).into(),
                index: idx,
                count: n,
                dots: true,
            })
        }
        Page::Store => {
            if app.in_store_all_list() || app.store_shows_offline_cover() {
                return None;
            }
            if app.store_view_mode() == ViewMode::Coverflow {
                let items = app.store.browse_display_items();
                if !items.is_empty() {
                    let idx = app.store.store_sel.min(items.len() - 1);
                    let mut cap = summary_caption(app, &items[idx], idx, items.len());
                    cap.dots = true;
                    return Some(cap);
                }
                return Some(Caption {
                    title: store_section_title(app),
                    kind: T::Store.get(l).into(),
                    status: None,
                    meta: String::new(),
                    index: 0,
                    count: 0,
                    dots: false,
                });
            }
            if app.store.browse_update_all_focused() {
                let n = app.store.app_update_cards.len();
                return Some(Caption {
                    title: T::StoreUpdateAll.get(l).into(),
                    kind: T::StoreSecUpdates.get(l).into(),
                    status: Some((T::StoreUpdateCount.fmt(l, &[&n.to_string()]), ORANGE)),
                    meta: T::DownloadsStoreRow.get(l).into(),
                    index: 0,
                    count: n + 1,
                    dots: false,
                });
            }
            let total = app.store.browse_cell_count();
            if let Some(g) = app.store.browse_focused_summary() {
                return Some(summary_caption(app, g, app.store.store_sel.min(total.saturating_sub(1)), total));
            }
            Some(Caption {
                title: store_section_title(app),
                kind: T::Store.get(l).into(),
                status: None,
                meta: String::new(),
                index: 0,
                count: 0,
                dots: false,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_anim_linear_below_six_and_directional_wrap_at_six_plus() {
        // Linear distance for n < 6: no wrap seam teleportation.
        assert!((card_distance(0, 0.0, 2) - 0.0).abs() < 1e-4);
        assert!((card_distance(1, 0.0, 2) - 1.0).abs() < 1e-4);
        assert!((card_distance(0, 1.0, 2) - (-1.0)).abs() < 1e-4);
        assert!((card_distance(4, 0.0, 5) - 4.0).abs() < 1e-4);

        // Wrapping distance for n >= 6: seam at ±3 stays off-screen.
        assert!((card_distance(5, 0.0, 6) - (-1.0)).abs() < 1e-4);
        assert!((card_distance(0, 5.0, 6) - 1.0).abs() < 1e-4);

        // ShelfAnim edge bounce when n < 6 and directional step passthrough when n >= 6.
        let mut anim = ShelfAnim::default();
        let mut m = ShelfMotion::default();
        anim.update(0, 2, m, 1.0, 0.016);
        assert!((anim.pos.target - 0.0).abs() < 1e-4);
        m.edge_seq = 1;
        m.edge_dir = -1;
        anim.update(0, 2, m, 1.1, 0.016);
        assert!(anim.pos.value < 0.0, "left edge bump should nudge negatively before springing back");
        assert!((anim.pos.target - 0.0).abs() < 1e-4);

        // Wrapping n = 6: rapid 4 leftward steps keep negative direction instead of shortest-arc +2.
        let mut wrap = ShelfAnim::default();
        let mut wm = ShelfMotion::default();
        wrap.update(0, 6, wm, 2.0, 0.016);
        wm.step_acc -= 4;
        wrap.update(2, 6, wm, 2.05, 0.016);
        assert!((wrap.pos.target - (-4.0)).abs() < 1e-4, "target={}", wrap.pos.target);
    }
}
