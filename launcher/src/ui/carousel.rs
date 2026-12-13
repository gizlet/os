//! Unified 3D Carousel for Home Favorites, Kids Mode, and the installed library
//! pages (`Page::Home`, `Page::Kids`, `Page::Games`, `Page::Apps`, `Page::Services`).
//!
//! Supports two card geometries:
//! - `CardKind::SquareIcon` (`184×184 lu`, `s = 1.0`, no text inside FBO so font
//!   changes never invalidate it): used by `Page::Home` and `Page::Kids`.
//! - `CardKind::TallLibrary` (`220×280 lu`, per-bucket font generation): used by
//!   `Page::Games`, `Page::Apps`, and `Page::Services`.
//!
//! Reuses `rayui`'s `Places::shelf()`, `Theme::motion` springs, depth-less
//! Color-only FBOs with 20-slot cross-page LRU, `MAX_BAKES_PER_FRAME = 2`,
//! specular foil sheen (`turned_quads_foil`), and Cover Flow stage floor
//! reflections (`turned_reflection`).

use super::art::ArtCache;
use super::chrome::{BOTTOM_H, MARGIN, TOP_H};
use super::initial_font_size;
use crate::app::{App, CarouselMove, Page};
use crate::apps::{App as Package, Kind};
use crate::i18n::T;
use gizlet_launcher::services::{self, Service};
use rayui::element::Id;
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb, ColorScheme, Theme};
use rayui::widgets::{Places, CAROUSEL_ROOM};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

const WHITE: Color = rgb(0xffffff);
const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };

const TALL_W: f32 = 220.0;
const TALL_H: f32 = 280.0;
const SQUARE_W: f32 = 184.0;
const SQUARE_H: f32 = 184.0;

const CARD_PAD: f32 = 12.0;
const TALL_RADIUS: f32 = 18.0;
const SQUARE_RADIUS: f32 = 30.0;
const CAPTION_H: f32 = 82.0;
const ENTRANCE_FADE: f32 = 0.25;
const VISIBLE_CUTOFF: f32 = 2.95;
const MAX_BAKES_PER_FRAME: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardKind {
    SquareIcon,
    TallLibrary,
}

impl CardKind {
    fn dims(self) -> (f32, f32, f32) {
        match self {
            CardKind::SquareIcon => (SQUARE_W, SQUARE_H, SQUARE_RADIUS),
            CardKind::TallLibrary => (TALL_W, TALL_H, TALL_RADIUS),
        }
    }
}

pub(super) fn page_card_kind(page: Page) -> Option<CardKind> {
    match page {
        Page::Home | Page::Kids => Some(CardKind::SquareIcon),
        Page::Games | Page::Apps | Page::Services => Some(CardKind::TallLibrary),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub fn at(v: f32) -> Self {
        Self { value: v, velocity: 0.0, target: v }
    }

    pub fn step(&mut self, (k, c): (f32, f32), dt: f32) {
        let h = dt / 4.0;
        for _ in 0..4 {
            self.velocity += (k * (self.target - self.value) - c * self.velocity) * h;
            self.value += self.velocity * h;
        }
    }

    pub fn settle(&mut self) -> bool {
        if (self.target - self.value).abs() < 0.001 && self.velocity.abs() < 0.001 {
            self.value = self.target;
            self.velocity = 0.0;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PageState {
    pos: Spring,
    swing: Spring,
    selected: usize,
    count: usize,
    born: f64,
    initialized: bool,
}

impl Default for PageState {
    fn default() -> Self {
        Self {
            pos: Spring::default(),
            swing: Spring::default(),
            selected: 0,
            count: 0,
            born: -10.0,
            initialized: false,
        }
    }
}

impl PageState {
    fn open(&mut self, selected: usize, count: usize, now: f64) {
        let sel = selected.min(count.saturating_sub(1));
        self.pos = Spring::at(sel as f32);
        self.swing = Spring::default();
        self.selected = sel;
        self.count = count;
        self.born = now;
        self.initialized = true;
    }

    fn snap(&mut self, selected: usize, count: usize, now: f64) {
        let sel = selected.min(count.saturating_sub(1));
        self.pos = Spring::at(sel as f32);
        self.swing = Spring::default();
        self.selected = sel;
        self.count = count;
        self.born = now - 10.0;
        self.initialized = true;
    }

    fn apply_move(&mut self, mv: CarouselMove, count: usize) {
        if count == 0 {
            return;
        }
        if self.count != count || !self.initialized {
            self.count = count;
            self.initialized = true;
            if let CarouselMove::Moved { next, .. } = mv {
                self.selected = next.min(count - 1);
                self.pos = Spring::at(self.selected as f32);
            }
            return;
        }
        match mv {
            CarouselMove::Moved { next, by } => {
                let toward = by.signum() as f32;
                self.swing.velocity -= toward * 220.0;
                self.pos.target += by as f32;
                self.selected = next.min(count - 1);
            }
            CarouselMove::Edge(toward) => {
                self.swing.velocity -= toward.signum() as f32 * 160.0;
            }
        }
    }

    fn follow(&mut self, selected: usize, count: usize, now: f64) {
        let sel = selected.min(count.saturating_sub(1));
        if !self.initialized {
            self.open(sel, count, now);
            return;
        }
        if self.count != count {
            self.count = count;
            self.selected = sel;
            self.pos = Spring::at(sel as f32);
            self.swing = Spring::default();
            return;
        }
        if self.selected != sel {
            let mut delta = sel as i32 - self.selected as i32;
            if wraps(count) && count > 0 {
                let n = count as i32;
                delta = delta.rem_euclid(n);
                if delta > n / 2 {
                    delta -= n;
                }
            }
            self.pos.target += delta as f32;
            self.selected = sel;
        }
    }
}

/// Snapshot of the focused carousel card's screen rectangle and color, used to
/// anchor Hero Morph transitions (`Y` → details, `A` → launch ceremony).
#[derive(Clone, Copy, Debug)]
pub(super) struct FocusAnchor {
    pub rect: (f32, f32, f32, f32),
    pub radius: f32,
    pub base: Color,
}

#[derive(Default)]
pub(super) struct LibraryCarousel {
    home: PageState,
    kids: PageState,
    games: PageState,
    apps: PageState,
    services: PageState,
    last_page: Option<(Page, usize)>,
    pending_bakes: bool,
    pub focus_anchor: Option<FocusAnchor>,
    prewarmed_rev: u64,
}

fn owner_id(page: Page) -> Id {
    match page {
        Page::Home => 0x484f_4d45_0000_0004,
        Page::Kids => 0x4b49_4453_0000_0005,
        Page::Games => 0x4741_4d45_5300_0001,
        Page::Apps => 0x4150_5053_0000_0002,
        Page::Services => 0x5345_5256_0000_0003,
        _ => 0x4c49_4200_0000_0000,
    }
}

fn card_id(package_id: &str) -> Id {
    let mut h = DefaultHasher::new();
    package_id.hash(&mut h);
    h.finish()
}

pub(super) fn wraps(count: usize) -> bool {
    count >= 4
}

pub(super) fn card_distance(k: usize, pos: f32, count: usize, wrap: bool) -> f32 {
    let mut d = k as f32 - pos;
    if wrap && count > 0 {
        let nf = count as f32;
        d = d.rem_euclid(nf);
        if d > nf / 2.0 {
            d -= nf;
        }
    }
    d
}

pub(super) fn visible_cards(pos: f32, count: usize, wrap: bool) -> Vec<(usize, f32)> {
    let mut out: Vec<(usize, f32)> = (0..count)
        .map(|k| (k, card_distance(k, pos, count, wrap)))
        .filter(|(_, d)| d.abs() < VISIBLE_CUTOFF)
        .collect();
    out.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    out
}

fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    let c1 = 1.70158;
    1.0 + (c1 + 1.0) * t * t * t + c1 * t * t
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

#[derive(Clone, Copy)]
struct Stage {
    mid_x: f32,
    mid_y: f32,
    caption_top: f32,
    s: f32,
    card_w: f32,
    card_h: f32,
    radius: f32,
}

fn stage_metrics(p: &Painter, page: Page) -> Stage {
    match page {
        Page::Home => {
            // 4:3 (800x600 at ZOOM=1.2): heading ends ~118, title sits at bottom-150, dock below.
            let top = 122.0;
            let bottom = p.h - BOTTOM_H - 182.0;
            let stage_h = (bottom - top).max(160.0);
            let s = (stage_h / (SQUARE_H * CAROUSEL_ROOM)).clamp(0.65, 1.0);
            Stage {
                mid_x: p.w * 0.5,
                mid_y: top + stage_h * 0.5 - 4.0,
                caption_top: bottom,
                s,
                card_w: SQUARE_W,
                card_h: SQUARE_H,
                radius: SQUARE_RADIUS,
            }
        }
        Page::Kids => {
            let top = TOP_H + 14.0;
            let bottom = p.h - BOTTOM_H - 196.0;
            let stage_h = (bottom - top).max(160.0);
            let s = (stage_h / (SQUARE_H * CAROUSEL_ROOM)).clamp(0.65, 1.0);
            Stage {
                mid_x: p.w * 0.5,
                mid_y: top + stage_h * 0.5,
                caption_top: bottom,
                s,
                card_w: SQUARE_W,
                card_h: SQUARE_H,
                radius: SQUARE_RADIUS,
            }
        }
        _ => {
            let top = if matches!(page, Page::Games | Page::Apps) { TOP_H + 34.0 } else { TOP_H + 2.0 };
            let caption_top = p.h - BOTTOM_H - CAPTION_H;
            let stage_h = (caption_top - top).max(160.0);
            let s = (stage_h / (TALL_H * CAROUSEL_ROOM)).clamp(0.5, 1.0);
            Stage {
                mid_x: p.w * 0.5,
                mid_y: top + stage_h * 0.5,
                caption_top,
                s,
                card_w: TALL_W,
                card_h: TALL_H,
                radius: TALL_RADIUS,
            }
        }
    }
}

fn color_bits(c: Color) -> u32 {
    u32::from_le_bytes([c.r, c.g, c.b, c.a])
}

fn hash_colors(c: &ColorScheme, h: &mut DefaultHasher) {
    for color in [
        c.background_top,
        c.background_bottom,
        c.surface,
        c.surface_variant,
        c.outline,
        c.on_surface,
        c.on_surface_variant,
        c.primary,
        c.success,
        c.warning,
        c.error,
        c.shadow,
    ] {
        color_bits(color).hash(h);
    }
}

pub(super) fn service_state_info(app: &App, service: &Service, pal: &ColorScheme) -> (u8, Color, String) {
    let l = app.lang();
    let t = |k: T| k.get(l).to_string();
    let switching = match &app.services.switching {
        Some((crate::app::ItemId::ServiceRunning(id), target)) if id == service.id() => Some(*target),
        _ => None,
    };
    if let Some(on) = switching {
        let label = if on { t(T::ServiceStarting) } else { t(T::ServiceStopping) };
        return (if on { 1 } else { 2 }, pal.warning, label);
    }
    match &service.state {
        services::State::Running => (3, pal.success, t(T::SshRunning)),
        services::State::Starting => (1, pal.warning, t(T::ServiceStarting)),
        services::State::Stopping => (2, pal.warning, t(T::ServiceStopping)),
        services::State::Stopped => (4, pal.on_surface_variant, t(T::ServiceStopped)),
        services::State::Restarting(why) => (5, pal.warning, T::ServiceRestarting.fmt(l, &[why])),
        services::State::Failed(why) => (6, pal.error, T::ServiceFailed.fmt(l, &[why])),
    }
}

fn packages_for(app: &App, page: Page) -> Vec<&Package> {
    match page {
        Page::Home => app.favorites(),
        Page::Kids => app.kids_apps(),
        Page::Games | Page::Apps | Page::Services => app.grid_packages().collect(),
        _ => Vec::new(),
    }
}

fn selected_for(app: &App, page: Page) -> usize {
    match page {
        Page::Home | Page::Kids => app.home_tile,
        _ => app.grid_tile,
    }
}

impl LibraryCarousel {
    fn state(&self, page: Page) -> Option<&PageState> {
        match page {
            Page::Home => Some(&self.home),
            Page::Kids => Some(&self.kids),
            Page::Games => Some(&self.games),
            Page::Apps => Some(&self.apps),
            Page::Services => Some(&self.services),
            _ => None,
        }
    }

    fn state_mut(&mut self, page: Page) -> Option<&mut PageState> {
        match page {
            Page::Home => Some(&mut self.home),
            Page::Kids => Some(&mut self.kids),
            Page::Games => Some(&mut self.games),
            Page::Apps => Some(&mut self.apps),
            Page::Services => Some(&mut self.services),
            _ => None,
        }
    }

    pub fn has_pending(&self) -> bool {
        self.pending_bakes
    }

    /// Visible indices around the active page's carousel position (for scoped
    /// `±2` text prewarming without prewarming off-screen entries).
    pub fn visible_indices(&self, app: &App) -> Vec<usize> {
        let page = app.page();
        let packages = packages_for(app, page);
        let count = packages.len();
        if count == 0 {
            return Vec::new();
        }
        let pos = self
            .state(page)
            .filter(|st| st.initialized && st.count == count)
            .map_or(selected_for(app, page).min(count - 1) as f32, |st| st.pos.value);
        visible_cards(pos, count, wraps(count)).into_iter().map(|(k, _)| k).collect()
    }

    /// Snaps the active carousel page immediately to `selected` with settled entrance
    /// animation (used by `ReturnPage` / `restore_scroll` when returning from an app).
    pub fn snap(&mut self, page: Page, selected: usize, count: usize, depth: usize, now: f64) {
        if let Some(st) = self.state_mut(page) {
            st.snap(selected, count, now);
        }
        self.last_page = Some((page, depth));
    }

    /// Runs strictly BEFORE `BeginDrawing()`:
    /// - handles page transitions and queued 1D carousel turns
    /// - steps `pos` and `swing` springs
    /// - requests/prefetches async icons for visible, nearby, and top-5 library cards
    /// - pre-bakes at most `MAX_BAKES_PER_FRAME = 2` dirty visible card FBOs (center first!)
    /// Returns the number of FBOs baked this frame for `FrameLog v2`.
    pub fn prepare_frame(&mut self, p: &mut Painter, app: &mut App, art: &mut ArtCache, dt: f32) -> u32 {
        self.pending_bakes = false;
        let page = app.page();
        let depth = app.depth();
        let turns = app.take_grid_turns();
        let Some(kind) = page_card_kind(page) else {
            self.last_page = Some((page, depth));
            return 0;
        };

        let packages = packages_for(app, page);
        let count = packages.len();
        let prev = self.last_page;
        self.last_page = Some((page, depth));
        if count == 0 {
            if let Some(st) = self.state_mut(page) {
                st.count = 0;
                st.initialized = false;
            }
            return 0;
        }

        let returning_from_child = prev.is_some_and(|(old_page, old_depth)| old_page != page && old_depth > depth);
        let opened_fresh = prev.is_none_or(|(old_page, _)| old_page != page) && !returning_from_child;
        let selected = selected_for(app, page).min(count - 1);
        let motion = p.theme.motion;
        {
            let st = self.state_mut(page).expect("carousel page");
            if opened_fresh {
                // On cold startup onto Home/Kids, snap cleanly instead of bouncing in from empty.
                if prev.is_none() && matches!(page, Page::Home | Page::Kids) {
                    st.snap(selected, count, app.time);
                } else {
                    st.open(selected, count, app.time);
                }
            } else if returning_from_child {
                st.snap(selected, count, app.time);
            }
            for (turn_page, mv) in turns {
                if turn_page == page {
                    st.apply_move(mv, count);
                }
            }
            st.follow(selected, count, app.time);
            if !wraps(count) {
                st.pos.target = st.selected as f32;
            }
            st.pos.step(motion.turn, dt);
            st.swing.step(motion.swing, dt);
            let _ = st.pos.settle();
            let _ = st.swing.settle();
        }

        let st = *self.state(page).expect("carousel page");
        let wrap = wraps(count);
        let shown = visible_cards(st.pos.value, count, wrap);
        let owner = owner_id(page);
        p.keep_target_owner(owner);

        let stage = stage_metrics(p, page);
        let (cw, ch, radius) = kind.dims();
        let px = p.scale * p.dpi * stage.s;
        let tw = ((cw + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;
        let th = ((ch + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;

        // Low-priority prefetch for cards just outside the visible window (`|d| ∈ [2.95, 4.2)`).
        if count > shown.len() {
            for (k, package) in packages.iter().enumerate() {
                let d = card_distance(k, st.pos.value, count, wrap).abs();
                if (VISIBLE_CUTOFF..4.2).contains(&d) {
                    if let Some((path, stamp)) = package.icon_ref() {
                        let _ = art.request_icon(path, stamp, false, app.time);
                    }
                }
            }
        }

        // On Home, once per `apps_revision`, low-priority prefetch the first 5
        // local icons of Games and Apps so opening those carousels hits 0 placeholder bakes.
        if page == Page::Home && self.prewarmed_rev != app.apps_revision {
            self.prewarmed_rev = app.apps_revision;
            let mut games_left = 5usize;
            let mut apps_left = 5usize;
            for pkg in &app.apps {
                let cat = app.library_page(pkg);
                let slot = match cat {
                    Page::Games if games_left > 0 => {
                        games_left -= 1;
                        true
                    }
                    Page::Apps if apps_left > 0 => {
                        apps_left -= 1;
                        true
                    }
                    _ => false,
                };
                if slot {
                    if let Some((path, stamp)) = pkg.icon_ref() {
                        let _ = art.request_icon(path, stamp, false, app.time);
                    }
                }
                if games_left == 0 && apps_left == 0 {
                    break;
                }
            }
        }

        // Bake closest cards first so the focused center card is guaranteed fresh on Frame 1
        // while outer wings spread across subsequent 60 FPS frames (`MAX_BAKES_PER_FRAME = 2`).
        let mut bake_order = shown.clone();
        bake_order.sort_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));

        let pal = p.colors();
        let lang = app.lang_code();
        let mut bakes = 0u32;

        // Precompute per-bucket font generations only for TallLibrary cards (SquareIcon has no text).
        let tall_font_gens = if kind == CardKind::TallLibrary {
            let px19 = (19.0 * px).round().max(1.0) as u32;
            let px15 = (15.0 * px).round().max(1.0) as u32;
            let px13 = (13.0 * px).round().max(1.0) as u32;
            let px44 = (initial_font_size(114.0) * px).round().max(1.0) as u32;
            (
                p.fonts.bucket_generation(Weight::Bold, px19),
                p.fonts.bucket_generation(Weight::Regular, px15),
                p.fonts.bucket_generation(Weight::Bold, px13),
                p.fonts.bucket_generation(Weight::Display, px44),
            )
        } else {
            (0, 0, 0, 0)
        };

        for &(k, _) in &bake_order {
            let Some(&package) = packages.get(k) else { continue };
            let icon_tex = package
                .icon_ref()
                .and_then(|(path, stamp)| art.request_icon(path, stamp, true, app.time));
            let icon_tex_id = icon_tex.map_or(0, |t| t.id);
            let starred = kind == CardKind::TallLibrary && app.starred(package.id());
            let follows_dev = page != Page::Kids && app.follows_dev(package.id());
            let needs_update = (page != Page::Kids && app.needs_update(package).is_some()).then(|| app.t(T::NeedsUpdate));
            let service = (package.manifest.kind() == Kind::Service)
                .then(|| app.installed_services().iter().find(|s| s.id() == package.id()))
                .flatten();
            let svc_info = service.map(|s| service_state_info(app, s, &pal));
            let name = package.manifest.name_for(lang);
            let footer_text = if kind == CardKind::TallLibrary {
                match &svc_info {
                    Some((_, _, label)) => label.clone(),
                    None => format!("v{}", package.manifest.version),
                }
            } else {
                String::new()
            };
            let base_rgb = package.manifest.rgb();
            let base = base_rgb.map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 });

            let mut h = DefaultHasher::new();
            (
                kind as u8,
                package.id(),
                icon_tex_id,
                starred,
                follows_dev,
                needs_update,
                svc_info.as_ref().map(|(tag, _, _)| *tag),
                base_rgb,
                tw,
                th,
                px.to_bits(),
            )
                .hash(&mut h);
            if kind == CardKind::TallLibrary {
                (name, footer_text.as_str(), tall_font_gens.0, tall_font_gens.1).hash(&mut h);
                if follows_dev || needs_update.is_some() {
                    tall_font_gens.2.hash(&mut h);
                }
                if icon_tex_id == 0 {
                    tall_font_gens.3.hash(&mut h);
                }
            } else {
                // SquareIcon only uses fonts for a missing icon's initial letter or DEV badge.
                if icon_tex_id == 0 {
                    let px_init = (initial_font_size(124.0) * px).round().max(1.0) as u32;
                    let initial = name.chars().next();
                    (initial, p.fonts.bucket_generation(Weight::Display, px_init)).hash(&mut h);
                }
                if follows_dev || needs_update.is_some() {
                    let px13 = (13.0 * px).round().max(1.0) as u32;
                    p.fonts.bucket_generation(Weight::Bold, px13).hash(&mut h);
                }
            }
            hash_colors(&pal, &mut h);
            let sig = h.finish();

            let cid = card_id(package.id());
            let key = (owner, cid);
            if p.has_cached_target(key, tw, th, sig) {
                let _ = p.cached_target(key);
                p.mark_target_prepared(key);
                continue;
            }
            if bakes >= MAX_BAKES_PER_FRAME {
                // Keep showing any existing version this frame and schedule remaining bakes next frame.
                if p.cached_target(key).is_some() {
                    p.mark_target_prepared(key);
                }
                self.pending_bakes = true;
                continue;
            }
            p.paint_target_cached(key, tw, th, Some(sig), (CARD_PAD, CARD_PAD), px, |p| match kind {
                CardKind::SquareIcon => paint_square_card(
                    p,
                    package,
                    name,
                    base,
                    radius,
                    icon_tex,
                    follows_dev,
                    needs_update,
                    svc_info.as_ref().map(|(_, dot, _)| *dot),
                ),
                CardKind::TallLibrary => paint_tall_card(
                    p,
                    package,
                    name,
                    &footer_text,
                    base,
                    icon_tex,
                    starred,
                    follows_dev,
                    needs_update,
                    svc_info.as_ref().map(|(_, dot, _)| *dot),
                ),
            });
            p.mark_target_prepared(key);
            bakes += 1;
        }
        bakes
    }

    /// Draws the active page's 3D carousel inside `BeginDrawing()`.
    /// `dock_yield` in `0.0..=1.0` smoothly scales down/dims the front card and
    /// hides the carousel focus ring when focus drops onto Home/Kids Dock buttons.
    /// `launch_zoom` in `0.0..=1.0` drives the `0.18 s` `A`-launch zoom ceremony.
    pub fn draw_with_fx(
        &mut self,
        p: &mut Painter,
        app: &App,
        pop: f32,
        dock_yield: f32,
        launch_zoom: f32,
    ) {
        let page = app.page();
        let Some(kind) = page_card_kind(page) else { return };
        let packages = packages_for(app, page);
        let count = packages.len();
        if count == 0 {
            self.focus_anchor = None;
            return;
        }
        let Some(&st) = self.state(page) else { return };
        let owner = owner_id(page);
        p.keep_target_owner(owner);

        let wrap = wraps(count);
        let shown = visible_cards(st.pos.value, count, wrap);
        let mut faces = Vec::with_capacity(shown.len());
        for &(k, d) in &shown {
            let Some(&package) = packages.get(k) else { continue };
            let cid = card_id(package.id());
            if let Some(tex) = p.take_prepared_target((owner, cid)) {
                faces.push((k, tex, d));
            }
        }

        let stage = stage_metrics(p, page);
        let places = Places::shelf();
        let age = (app.time - st.born).max(0.0) as f32;
        let appear = ease_out_back(age / p.theme.motion.entrance.max(0.01));
        let fade = ease_out_cubic(age / ENTRANCE_FADE);
        let grow = 0.86 + (1.0 - 0.86) * appear;
        let s = stage.s;
        let radius = stage.radius * s;
        let shadow = p.theme.elevation.level(2);
        let pal = p.colors();

        let dy = dock_yield.clamp(0.0, 1.0);
        let lz = launch_zoom.clamp(0.0, 1.0);

        // Card scale/opacity helper factoring Dock focus yield and A-launch ceremony zoom.
        let card_transform = |d: f32| {
            let pl = places.place(d);
            let near = (1.0 - d.abs()).max(0.0);
            let yield_scale = 1.0 - 0.06 * dy * near;
            let launch_scale = 1.0 + 0.18 * lz * near;
            let k = pl[1] * grow * s * yield_scale * launch_scale;
            let cx = stage.mid_x + pl[0] * stage.card_w * s * (1.0 + 0.14 * lz * (1.0 - near));
            let w = stage.card_w * k;
            let h = stage.card_h * k;
            let yield_alpha = 1.0 - 0.25 * dy * near;
            let launch_alpha = if near > 0.5 { 1.0 } else { 1.0 - lz * 0.9 };
            let opacity = pl[3] * fade * yield_alpha * launch_alpha;
            let angle = pl[2] + st.swing.value * near;
            (cx, w, h, k, opacity, angle, near)
        };

        // 1. Opaque-center-skipped shadow under the foreground card.
        for &(_, d) in &shown {
            let near = (1.0 - d.abs()).max(0.0);
            if near > 0.0 {
                let (cx, w, h, _, opacity, _, _) = card_transform(d);
                p.shadow_under_opaque(
                    cx - w * 0.5,
                    stage.mid_y - h * 0.5,
                    w,
                    h,
                    radius,
                    shadow.spread,
                    shadow.strength * near * opacity,
                    opacity >= 0.99,
                );
            }
        }

        // 2. Single premultiplied batch: Cover Flow floor reflections + specular foil cards.
        let refl_base_alpha = if pal.dark { 0.18 } else { 0.09 };
        let pad_frac = CARD_PAD / (stage.card_h + 2.0 * CARD_PAD);
        let distance = 3.8 * stage.card_w * s;
        let arrival_sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
        let arrival_sweep = -0.15 + (1.0 - pop.clamp(0.0, 1.0)) * 1.45;

        p.turned_batch(|p| {
            // Stage-floor reflections first so closer cards layer naturally over reflections.
            let refl_height_frac = if kind == CardKind::TallLibrary { 0.16 } else { 0.22 };
            for &(_, tex, d) in &faces {
                let (cx, _, _, k, opacity, angle, _) = card_transform(d);
                let full_w = (stage.card_w + 2.0 * CARD_PAD) * k;
                let full_h = (stage.card_h + 2.0 * CARD_PAD) * k;
                let refl_alpha = refl_base_alpha * opacity * (1.0 - lz);
                p.turned_reflection(
                    tex,
                    cx,
                    stage.mid_y,
                    full_w,
                    full_h,
                    angle,
                    refl_alpha,
                    refl_height_frac,
                    pad_frac,
                    8.0 * s,
                    distance,
                );
            }
            // Cards with tilt-driven specular foil sheen + one-shot arrival highlight.
            for &(_, tex, d) in &faces {
                let (cx, _, _, k, opacity, angle, near) = card_transform(d);
                let full_w = (stage.card_w + 2.0 * CARD_PAD) * k;
                let full_h = (stage.card_h + 2.0 * CARD_PAD) * k;
                let tilt_foil = (angle.abs() / 42.0).clamp(0.0, 1.0) * 0.22 * opacity;
                let focus_foil = if near > 0.6 && dy < 0.5 { arrival_sheen * 0.28 * opacity } else { 0.0 };
                let (sweep, foil_strength) = if focus_foil > tilt_foil {
                    (arrival_sweep, focus_foil)
                } else {
                    ((0.54 - angle * 0.015).clamp(0.05, 1.05), tilt_foil)
                };
                p.turned_quads_foil(tex, cx, stage.mid_y, full_w, full_h, angle, opacity, distance, sweep, foil_strength);
            }
        });

        // 3. Focus ring (hidden smoothly when Dock has focus or during launch zoom) + record anchor.
        if let Some(&(k, d)) = shown.iter().min_by(|a, b| a.1.abs().total_cmp(&b.1.abs())) {
            let (cx, w, h, _, _, _, _) = card_transform(d);
            let card_rect = (cx - w * 0.5, stage.mid_y - h * 0.5, w, h);
            let base = packages
                .get(k)
                .and_then(|pkg| pkg.manifest.rgb())
                .map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 });
            self.focus_anchor = Some(FocusAnchor { rect: card_rect, radius, base });

            let ring = (1.0 - 2.5 * d.abs()).clamp(0.0, 1.0) * (1.0 - dy) * (1.0 - lz);
            if ring > 0.01 {
                let before = p.opacity;
                p.opacity *= ring * fade;
                p.focus_ring(card_rect.0, card_rect.1, card_rect.2, card_rect.3, radius, pop);
                // One-shot crisp arrival sheen highlight along the top of the focus ring.
                if arrival_sheen > 0.02 {
                    let gap = 3.0 + pop * 4.0 + 4.0;
                    p.outline(
                        card_rect.0 - gap,
                        card_rect.1 - gap,
                        card_rect.2 + 2.0 * gap,
                        card_rect.3 + 2.0 * gap,
                        radius + gap,
                        2.5,
                        alpha(WHITE, arrival_sheen * 0.55),
                    );
                }
                p.opacity = before;
            }
        }

        // 4. Bottom caption for library pages (Home/Kids draw their own unified 32 lu title).
        if kind == CardKind::TallLibrary {
            let focused_index = app.grid_tile.min(count - 1);
            if let Some(&package) = packages.get(focused_index) {
                draw_caption(p, app, page, package, stage.caption_top);
            }
        }
    }

    /// True while the active carousel page's springs, entrance, or deferred FBO bakes haven't settled.
    pub fn moving(&self, page: Page, now: f64, theme: &Theme) -> bool {
        if self.pending_bakes {
            return true;
        }
        let Some(st) = self.state(page) else { return false };
        if !st.initialized || st.count == 0 {
            return false;
        }
        let pos_moving = (st.pos.target - st.pos.value).abs() >= 0.001 || st.pos.velocity.abs() >= 0.001;
        let swing_moving = (st.swing.target - st.swing.value).abs() >= 0.001 || st.swing.velocity.abs() >= 0.001;
        let entering = ((now - st.born) as f32) < theme.motion.entrance.max(ENTRANCE_FADE);
        pos_moving || swing_moving || entering
    }
}

/// A Needs update pill centered on `cx` with its bottom at `bottom`, at most `max_w` wide, on a
/// gizlet below the lowest version that runs without root.
pub(super) fn needs_update_badge(p: &mut Painter, label: &str, cx: f32, bottom: f32, max_w: f32) {
    let (size, bh) = (13.0, 22.0);
    let text = p.fit(label, max_w - 14.0, size, Weight::Bold);
    let bw = (p.measure(&text, size, Weight::Bold) + 14.0).max(bh).min(max_w);
    let (bx, by) = (cx - bw * 0.5, bottom - bh);
    p.rect(bx - 1.0, by - 1.0, bw + 2.0, bh + 2.0, bh * 0.5 + 1.0, alpha(BLACK, 0.35));
    p.rect(bx, by, bw, bh, bh * 0.5, rgb(super::home::NEEDS_UPDATE_RED));
    p.text_center(&text, cx, by + bh * 0.5, size, Weight::Bold, WHITE);
}

/// Compact `184×184 lu` icon-only card for Home Favorites & Kids Mode:
/// crisp rounded background, 1 px top glass bevel rim, lossless `256²` icon,
/// and optional DEV/service status indicator — zero text inside FBO.
#[allow(clippy::too_many_arguments)]
fn paint_square_card(
    p: &mut Painter,
    package: &Package,
    name: &str,
    base: Color,
    radius: f32,
    icon_tex: Option<rayui::ffi::Texture2D>,
    follows_dev: bool,
    needs_update: Option<&str>,
    service_dot: Option<Color>,
) {
    let pal = p.colors();
    let (w, h) = (SQUARE_W, SQUARE_H);
    let top_tint = mix(base, WHITE, 0.14);
    let bottom_tint = mix(base, BLACK, 0.16);
    p.rect(0.0, 0.0, w, h, radius, top_tint);
    p.gradient_v(0.0, radius, w, (h - radius * 2.0).max(1.0), top_tint, bottom_tint);
    p.rect(0.0, h - radius * 2.0, w, radius * 2.0, radius, bottom_tint);

    // Full-bleed lossless 256² icon (already corner-clipped) or frosted initial fallback.
    if let Some(tex) = icon_tex {
        let inset = 12.0;
        let icon_s = w - inset * 2.0;
        p.shadow_under_opaque(inset, inset, icon_s, icon_s, icon_s * 0.26, 7.0, 0.34, false);
        p.texture(tex, inset, inset, icon_s, icon_s, WHITE);
    } else {
        let luma = 0.299 * base.r as f32 + 0.587 * base.g as f32 + 0.114 * base.b as f32;
        let dark_bg = luma < 165.0;
        let fg = if dark_bg { WHITE } else { pal.on_surface };
        let glass_fill = if dark_bg { alpha(WHITE, 0.16) } else { alpha(BLACK, 0.06) };
        let glass_line = if dark_bg { alpha(WHITE, 0.28) } else { alpha(BLACK, 0.14) };
        let chip_inner = if dark_bg { mix(base, WHITE, 0.16) } else { mix(base, BLACK, 0.06) };
        let box_s = 124.0;
        let (bx, by) = ((w - box_s) * 0.5, (h - box_s) * 0.5);
        p.rect(bx, by, box_s, box_s, 28.0, glass_fill);
        p.outline(bx, by, box_s, box_s, 28.0, 1.5, glass_line);
        if package.manifest.kind() == Kind::Service {
            icons::chip(p, w * 0.5, h * 0.5, 60.0, fg, chip_inner);
        } else {
            let initial: String = name.chars().take(1).collect();
            p.text_center(&initial, w * 0.5, h * 0.5, initial_font_size(box_s), Weight::Display, fg);
        }
    }

    // Top-left DEV badge when following dev channel.
    if follows_dev {
        let size = 13.0;
        let bh = 21.0;
        let bw = (p.measure("DEV", size, Weight::Bold) + 12.0).max(bh);
        let (bx, by) = (12.0, 12.0);
        p.rect(bx - 1.0, by - 1.0, bw + 2.0, bh + 2.0, bh * 0.5 + 1.0, alpha(BLACK, 0.35));
        p.rect(bx, by, bw, bh, bh * 0.5, rgb(0xff7a1a));
        p.text_center("DEV", bx + bw * 0.5, by + bh * 0.5, size, Weight::Bold, WHITE);
    }

    // Bottom: Needs update, below the lowest version that runs without root.
    if let Some(label) = needs_update {
        needs_update_badge(p, label, w * 0.5, h - 12.0, w - 24.0);
    }

    // Top-right service running status dot.
    if let Some(dot) = service_dot {
        let (dx, dy) = (w - 20.0, 20.0);
        p.circle(dx, dy, 8.5, alpha(BLACK, 0.4));
        p.circle(dx, dy, 6.0, dot);
    }

    // 1 px top glass bevel rim + crisp outer contour.
    p.rect(radius * 0.85, 1.5, w - radius * 1.7, 1.5, 0.75, alpha(WHITE, 0.28));
    p.outline(0.0, 0.0, w, h, radius, 1.5, alpha(pal.outline, 0.6));
}

#[allow(clippy::too_many_arguments)]
fn paint_tall_card(
    p: &mut Painter,
    package: &Package,
    name: &str,
    footer_text: &str,
    base: Color,
    icon_tex: Option<rayui::ffi::Texture2D>,
    starred: bool,
    follows_dev: bool,
    needs_update: Option<&str>,
    service_dot: Option<Color>,
) {
    let pal = p.colors();
    let art_h = TALL_H * 0.75;
    let foot_bg = mix(pal.surface, pal.background_bottom, 0.22);

    // Top 75% artwork zone: rounded top corners with a smooth top-to-bottom sheen.
    let top_tint = mix(base, WHITE, 0.10);
    let bottom_tint = mix(base, BLACK, 0.15);
    p.rect(0.0, 0.0, TALL_W, TALL_RADIUS * 2.0, TALL_RADIUS, top_tint);
    p.gradient_v(0.0, TALL_RADIUS, TALL_W, art_h - TALL_RADIUS, top_tint, bottom_tint);

    // Bottom 25% footer: square top meeting `art_h`, crisp rounded bottom corners.
    p.rect(0.0, art_h, TALL_W, TALL_H - art_h, TALL_RADIUS, foot_bg);
    p.rect(0.0, art_h, TALL_W, TALL_RADIUS, 0.0, foot_bg);

    // Centered icon (async texture once decoded, else crisp frosted placeholder).
    let (cx, cy) = (TALL_W * 0.5, art_h * 0.5);
    if let Some(tex) = icon_tex {
        let size = 126.0;
        let (ix, iy) = (cx - size * 0.5, cy - size * 0.5);
        p.shadow(ix, iy, size, size, size * 0.26, 8.0, 0.35);
        p.texture(tex, ix, iy, size, size, WHITE);
    } else {
        let luma = 0.299 * base.r as f32 + 0.587 * base.g as f32 + 0.114 * base.b as f32;
        let dark_bg = luma < 165.0;
        let fg = if dark_bg { WHITE } else { pal.on_surface };
        let glass_fill = if dark_bg { alpha(WHITE, 0.16) } else { alpha(BLACK, 0.06) };
        let glass_line = if dark_bg { alpha(WHITE, 0.28) } else { alpha(BLACK, 0.14) };
        let chip_inner = if dark_bg { mix(base, WHITE, 0.16) } else { mix(base, BLACK, 0.06) };
        let box_s = 114.0;
        let (bx, by) = (cx - box_s * 0.5, cy - box_s * 0.5);
        p.rect(bx, by, box_s, box_s, 28.0, glass_fill);
        p.outline(bx, by, box_s, box_s, 28.0, 1.5, glass_line);
        if package.manifest.kind() == Kind::Service {
            icons::chip(p, cx, cy, 56.0, fg, chip_inner);
        } else {
            let initial: String = name.chars().take(1).collect();
            p.text_center(&initial, cx, cy, initial_font_size(box_s), Weight::Display, fg);
        }
    }

    // Top-left DEV badge (baked into FBO).
    if follows_dev {
        let size = 13.0;
        let h = 21.0;
        let w = (p.measure("DEV", size, Weight::Bold) + 12.0).max(h);
        let (bx, by) = (10.0, 10.0);
        p.rect(bx - 1.0, by - 1.0, w + 2.0, h + 2.0, h * 0.5 + 1.0, alpha(BLACK, 0.35));
        p.rect(bx, by, w, h, h * 0.5, rgb(0xff7a1a));
        p.text_center("DEV", bx + w * 0.5, by + h * 0.5, size, Weight::Bold, WHITE);
    }

    // Top-right ★ star badge (baked into FBO).
    if starred {
        icons::star_badge(p, TALL_W - 22.0, 22.0, 11.0);
    }

    // Needs update at the artwork's bottom (baked into FBO).
    if let Some(label) = needs_update {
        needs_update_badge(p, label, TALL_W * 0.5, art_h - 10.0, TALL_W - 20.0);
    }

    // Bottom 25% footer: subtle separator, package name, and version / service status.
    p.rect(0.0, art_h, TALL_W, 1.0, 0.0, alpha(pal.outline, 0.45));
    let pad_x = 12.0;
    let max_w = TALL_W - pad_x * 2.0;
    let fitted_name = p.fit(name, max_w, 19.0, Weight::Bold);
    p.text_mid(&fitted_name, pad_x, art_h + 24.0, 19.0, Weight::Bold, pal.on_surface);

    let sub_y = art_h + 49.0;
    if let Some(dot_color) = service_dot {
        p.circle(pad_x + 4.5, sub_y, 4.5, dot_color);
        let fitted_sub = p.fit(footer_text, max_w - 15.0, 15.0, Weight::Regular);
        p.text_mid(&fitted_sub, pad_x + 15.0, sub_y, 15.0, Weight::Regular, pal.on_surface_variant);
    } else {
        let fitted_sub = p.fit(footer_text, max_w, 15.0, Weight::Regular);
        p.text_mid(&fitted_sub, pad_x, sub_y, 15.0, Weight::Regular, pal.on_surface_variant);
    }

    // 1 px top glass bevel rim + crisp outer card contour.
    p.rect(TALL_RADIUS, 1.5, TALL_W - TALL_RADIUS * 2.0, 1.5, 0.75, alpha(WHITE, 0.24));
    p.outline(0.0, 0.0, TALL_W, TALL_H, TALL_RADIUS, 1.5, alpha(pal.outline, 0.6));
}

fn draw_caption(p: &mut Painter, app: &App, page: Page, package: &Package, caption_top: f32) {
    let pal = p.colors();
    let lang = app.lang_code();
    let max_w = (p.w - MARGIN * 2.0).max(200.0);
    let cx = p.w * 0.5;

    let name = p.fit(package.manifest.name_for(lang), max_w, 26.0, Weight::Display);
    p.text_center(&name, cx, caption_top + 22.0, 26.0, Weight::Display, pal.on_surface);

    if page == Page::Services {
        if let Some(service) = app.installed_services().iter().find(|s| s.id() == package.id()) {
            let (_, dot, state_label) = service_state_info(app, service, &pal);
            let meta = if service.boot {
                format!("{state_label}  ·  {}  ·  v{}", app.t(T::ServiceAtBoot), package.manifest.version)
            } else {
                format!("{state_label}  ·  v{}", package.manifest.version)
            };
            let fitted = p.fit(&meta, max_w - 20.0, 19.0, Weight::Regular);
            let text_w = p.measure(&fitted, 19.0, Weight::Regular);
            let total_w = 14.0 + text_w;
            let start_x = cx - total_w * 0.5;
            let meta_y = caption_top + 54.0;
            p.circle(start_x + 4.5, meta_y, 4.5, dot);
            p.text_mid(&fitted, start_x + 14.0, meta_y, 19.0, Weight::Regular, pal.on_surface_variant);
            return;
        }
    }

    let meta = match package.manifest.description_for(lang) {
        Some(desc) => format!("v{}  ·  {desc}", package.manifest.version),
        None => format!("v{}", package.manifest.version),
    };
    let fitted = p.fit(&meta, max_w, 19.0, Weight::Regular);
    p.text_center(&fitted, cx, caption_top + 54.0, 19.0, Weight::Regular, pal.on_surface_variant);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_settles() {
        let mut spring = Spring::at(0.0);
        spring.target = 1.0;
        let motion = Theme::default().motion;
        let mut settled = false;
        for _ in 0..120 {
            spring.step(motion.turn, 1.0 / 60.0);
            if spring.settle() {
                settled = true;
                break;
            }
        }
        assert!(settled, "spring should converge within 2s: {spring:?}");
        assert_eq!(spring.value, 1.0);
        assert_eq!(spring.velocity, 0.0);
    }

    #[test]
    fn wrapping_distance_takes_shortest_path_and_sorts_farthest_first() {
        assert!((card_distance(0, 4.0, 5, true) - 1.0).abs() < 1e-4);
        assert!((card_distance(4, 0.0, 5, true) - (-1.0)).abs() < 1e-4);
        let shown = visible_cards(0.0, 12, true);
        assert_eq!(shown.len(), 5, "only |d| < 2.95 cards are visible (≤ 5)");
        assert_eq!(shown.last().unwrap().0, 0, "front card draws last (closest)");
        for pair in shown.windows(2) {
            assert!(pair[0].1.abs() >= pair[1].1.abs(), "farthest cards draw first");
        }
    }

    #[test]
    fn non_wrapping_edge_move_nudges_swing_without_moving_pos() {
        let mut st = PageState::default();
        st.open(0, 3, 1.0);
        st.apply_move(CarouselMove::Edge(-1), 3);
        assert_eq!(st.pos.target, 0.0);
        assert!(st.swing.velocity > 0.0, "left edge nudge swings front card right");
    }

    #[test]
    fn snap_settles_immediately_for_return_page() {
        let mut carousel = LibraryCarousel::default();
        let theme = Theme::default();
        carousel.snap(Page::Games, 5, 12, 2, 10.0);
        assert!(!carousel.moving(Page::Games, 10.0, &theme));
        assert_eq!(carousel.state(Page::Games).unwrap().pos.value, 5.0);
        carousel.snap(Page::Home, 2, 6, 1, 10.0);
        assert!(!carousel.moving(Page::Home, 10.0, &theme));
        assert_eq!(carousel.state(Page::Home).unwrap().pos.value, 2.0);
    }
}
