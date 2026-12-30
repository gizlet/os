//! Unified 3D Carousel for Home recent apps (up to 8 + 9th-slot "View All" card)
//! and Kids Mode (`Page::Home`, `Page::Kids`).
//!
//! Uses `CardKind::SquareIcon` (`184×184 lu`, `s = 1.0`), `rayui`'s `Places::shelf()`,
//! `Theme::motion` springs, depth-less Color-only FBOs with 20-slot LRU,
//! `MAX_BAKES_PER_FRAME = 2`, specular foil sheen (`turned_quads_foil`), and Cover Flow
//! stage floor reflections (`turned_reflection`).

use super::art::ArtCache;
use super::chrome::{BOTTOM_H, TOP_H};
use super::initial_font_size;
use crate::app::{App, CarouselMove, Page, HOME_RECENT_LIMIT};
use crate::i18n::T;
use gizlet_packages::apps::{App as Package, Kind};
use gizlet_packages::services::{self, Service};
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

const SQUARE_W: f32 = 184.0;
const SQUARE_H: f32 = 184.0;

const CARD_PAD: f32 = 12.0;
const SQUARE_RADIUS: f32 = 30.0;
const ENTRANCE_FADE: f32 = 0.25;
const VISIBLE_CUTOFF: f32 = 2.95;
const MAX_BAKES_PER_FRAME: u32 = 2;
const VIEW_ALL_CARD_ID: Id = 0x5649_4557_414c_4c01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardKind {
    SquareIcon,
}

impl CardKind {
    fn dims(self) -> (f32, f32, f32) {
        match self {
            CardKind::SquareIcon => (SQUARE_W, SQUARE_H, SQUARE_RADIUS),
        }
    }
}

pub(super) fn page_card_kind(page: Page) -> Option<CardKind> {
    match page {
        Page::Home | Page::Kids => Some(CardKind::SquareIcon),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Slot<'a> {
    Package(&'a Package),
    ViewAll { total: usize },
}

impl Slot<'_> {
    fn id(self) -> Id {
        match self {
            Slot::Package(pkg) => card_id(pkg.id()),
            Slot::ViewAll { .. } => VIEW_ALL_CARD_ID,
        }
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
    last_page: Option<(Page, usize)>,
    pending_bakes: bool,
    pub focus_anchor: Option<FocusAnchor>,
    prewarmed_rev: u64,
}

fn owner_id(page: Page) -> Id {
    match page {
        Page::Home => 0x484f_4d45_0000_0004,
        Page::Kids => 0x4b49_4453_0000_0005,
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
    s: f32,
    card_w: f32,
    card_h: f32,
    radius: f32,
}

fn stage_metrics(p: &Painter, page: Page) -> Stage {
    match page {
        Page::Home => {
            // Heading/banners sit at TOP_H + 26 (bottom ~92), title sits at bottom-154, dock below.
            let top = (TOP_H + 54.0).min(122.0);
            let bottom = p.h - BOTTOM_H - 182.0;
            let stage_h = (bottom - top).max(110.0);
            let s = (stage_h / (SQUARE_H * CAROUSEL_ROOM)).clamp(0.55, 1.0);
            Stage {
                mid_x: p.w * 0.5,
                mid_y: top + stage_h * 0.5,
                s,
                card_w: SQUARE_W,
                card_h: SQUARE_H,
                radius: SQUARE_RADIUS,
            }
        }
        _ => {
            let top = TOP_H + 14.0;
            let bottom = p.h - BOTTOM_H - 196.0;
            let stage_h = (bottom - top).max(110.0);
            let s = (stage_h / (SQUARE_H * CAROUSEL_ROOM)).clamp(0.55, 1.0);
            Stage {
                mid_x: p.w * 0.5,
                mid_y: top + stage_h * 0.5,
                s,
                card_w: SQUARE_W,
                card_h: SQUARE_H,
                radius: SQUARE_RADIUS,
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

fn slots_for(app: &App, page: Page) -> Vec<Slot<'_>> {
    match page {
        Page::Home => {
            let pkgs = app.home_packages();
            if pkgs.len() > HOME_RECENT_LIMIT {
                let mut out: Vec<Slot<'_>> = pkgs[..HOME_RECENT_LIMIT].iter().map(Slot::Package).collect();
                out.push(Slot::ViewAll { total: pkgs.len() });
                out
            } else {
                pkgs.iter().map(Slot::Package).collect()
            }
        }
        Page::Kids => app.kids_apps().into_iter().map(Slot::Package).collect(),
        _ => Vec::new(),
    }
}

fn selected_for(app: &App, _page: Page) -> usize {
    app.home_tile
}

impl LibraryCarousel {
    fn state(&self, page: Page) -> Option<&PageState> {
        match page {
            Page::Home => Some(&self.home),
            Page::Kids => Some(&self.kids),
            _ => None,
        }
    }

    fn state_mut(&mut self, page: Page) -> Option<&mut PageState> {
        match page {
            Page::Home => Some(&mut self.home),
            Page::Kids => Some(&mut self.kids),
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
        let slots = slots_for(app, page);
        let count = slots.len();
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
    /// - requests/prefetches async icons for visible, nearby, and first-8 library cards
    /// - pre-bakes at most `MAX_BAKES_PER_FRAME = 2` dirty visible card FBOs (center first!)
    /// Returns the number of FBOs baked this frame for `FrameLog v2`.
    pub fn prepare_frame(&mut self, p: &mut Painter, app: &mut App, art: &mut ArtCache, dt: f32) -> u32 {
        self.pending_bakes = false;
        let page = app.page();
        let depth = app.depth();
        let turns: Vec<(Page, CarouselMove)> = Vec::new();
        let Some(kind) = page_card_kind(page) else {
            self.last_page = Some((page, depth));
            return 0;
        };

        let slots = slots_for(app, page);
        let count = slots.len();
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
            for (k, slot) in slots.iter().enumerate() {
                if let Slot::Package(package) = *slot {
                    let d = card_distance(k, st.pos.value, count, wrap).abs();
                    if (VISIBLE_CUTOFF..4.2).contains(&d) {
                        if let Some((path, stamp)) = package.icon_ref() {
                            let _ = art.request_icon(path, stamp, false, app.time);
                        }
                    }
                }
            }
        }

        // On Home, once per `apps_revision`, low-priority prefetch the first 8 local icons
        // so opening `Page::Library` hits 0 placeholder bakes on the first two rows.
        if page == Page::Home && self.prewarmed_rev != app.apps_revision {
            self.prewarmed_rev = app.apps_revision;
            for pkg in app.apps.iter().take(HOME_RECENT_LIMIT) {
                if let Some((path, stamp)) = pkg.icon_ref() {
                    let _ = art.request_icon(path, stamp, false, app.time);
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

        for &(k, _) in &bake_order {
            let Some(&slot) = slots.get(k) else { continue };
            match slot {
                Slot::ViewAll { total } => {
                    let pill = T::AllLibrary.fmt(app.lang(), &[&total.to_string()]);
                    let px18 = (18.0 * px).round().max(1.0) as u32;
                    let font_gen = p.fonts.bucket_generation(Weight::Bold, px18);
                    let mut h = DefaultHasher::new();
                    (VIEW_ALL_CARD_ID, total, pill.as_str(), font_gen, tw, th, px.to_bits()).hash(&mut h);
                    hash_colors(&pal, &mut h);
                    let sig = h.finish();
                    let key = (owner, VIEW_ALL_CARD_ID);
                    if p.has_cached_target(key, tw, th, sig) {
                        let _ = p.cached_target(key);
                        p.mark_target_prepared(key);
                        continue;
                    }
                    if bakes >= MAX_BAKES_PER_FRAME {
                        if p.cached_target(key).is_some() {
                            p.mark_target_prepared(key);
                        }
                        self.pending_bakes = true;
                        continue;
                    }
                    p.paint_target_cached(key, tw, th, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                        paint_view_all_card(p, radius, &pill);
                    });
                    p.mark_target_prepared(key);
                    bakes += 1;
                }
                Slot::Package(package) => {
                    let icon_tex = package
                        .icon_ref()
                        .and_then(|(path, stamp)| art.request_icon(path, stamp, true, app.time));
                    let icon_tex_id = icon_tex.map_or(0, |t| t.id);
                    let follows_dev = page != Page::Kids && app.follows_dev(package.id());
                    let needs_update = (page != Page::Kids && app.needs_update(package).is_some()).then(|| app.t(T::NeedsUpdate));
                    let asset_badge = match app.app_playability(package.id()) {
                        gizlet_packages::local_assets::AppPlayability::Ready => None,
                        gizlet_packages::local_assets::AppPlayability::Offline { .. } => {
                            Some((AssetBadgeKind::Offline, app.t(T::BadgeNeedCard)))
                        }
                        gizlet_packages::local_assets::AppPlayability::Missing { .. } => {
                            Some((AssetBadgeKind::Missing, app.t(T::BadgeMissingAsset)))
                        }
                    };
                    let name = package.manifest.name_for(lang);
                    let base_rgb = package.manifest.rgb();
                    let base = base_rgb.map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 });

                    let mut h = DefaultHasher::new();
                    (
                        kind as u8,
                        package.id(),
                        icon_tex_id,
                        follows_dev,
                        needs_update,
                        asset_badge,
                        base_rgb,
                        tw,
                        th,
                        px.to_bits(),
                    )
                        .hash(&mut h);
                    // SquareIcon only uses fonts for a missing icon's initial letter or DEV/NeedsUpdate/Asset badge.
                    if icon_tex_id == 0 {
                        let px_init = (initial_font_size(124.0) * px).round().max(1.0) as u32;
                        let initial = name.chars().next();
                        (initial, p.fonts.bucket_generation(Weight::Display, px_init)).hash(&mut h);
                    }
                    if follows_dev || needs_update.is_some() || asset_badge.is_some() {
                        let px13 = (13.0 * px).round().max(1.0) as u32;
                        p.fonts.bucket_generation(Weight::Bold, px13).hash(&mut h);
                    }
                    hash_colors(&pal, &mut h);
                    let sig = h.finish();

                    let cid = slot.id();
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
                    p.paint_target_cached(key, tw, th, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                        paint_square_card(
                            p,
                            package,
                            name,
                            base,
                            radius,
                            icon_tex,
                            follows_dev,
                            needs_update,
                            asset_badge,
                        );
                    });
                    p.mark_target_prepared(key);
                    bakes += 1;
                }
            }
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
        if page_card_kind(page).is_none() {
            return;
        }
        let slots = slots_for(app, page);
        let count = slots.len();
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
            let Some(&slot) = slots.get(k) else { continue };
            let cid = slot.id();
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
            let refl_height_frac = 0.22;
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
            let base = match slots.get(k) {
                Some(Slot::Package(pkg)) => pkg
                    .manifest
                    .rgb()
                    .map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 }),
                _ => pal.surface_variant,
            };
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

/// 9th-slot "View All" `184×184 lu` SquareIcon card on Home when `total > 8`:
/// frosted 2×2 grid emblem + total count capsule, matching the 3D carousel's bevel & foil.
fn paint_view_all_card(p: &mut Painter, radius: f32, pill: &str) {
    let pal = p.colors();
    let (w, h) = (SQUARE_W, SQUARE_H);
    let top_tint = mix(pal.surface_variant, pal.primary, if pal.dark { 0.22 } else { 0.14 });
    let bottom_tint = mix(pal.surface, pal.background_bottom, if pal.dark { 0.35 } else { 0.15 });
    p.rect(0.0, 0.0, w, h, radius, top_tint);
    p.gradient_v(0.0, radius, w, (h - radius * 2.0).max(1.0), top_tint, bottom_tint);
    p.rect(0.0, h - radius * 2.0, w, radius * 2.0, radius, bottom_tint);

    // 2×2 rounded-square grid emblem + count capsule vertically centered as a single group.
    let tile = 26.0;
    let gap = 10.0;
    let grid_s = tile * 2.0 + gap;
    let ph = 32.0;
    let group_gap = 16.0;
    let gx = (w - grid_s) * 0.5;
    let gy = (h - (grid_s + group_gap + ph)) * 0.5;
    for r in 0..2 {
        for c in 0..2 {
            let color = if r == 0 && c == 0 { pal.primary } else { alpha(pal.primary, 0.72) };
            p.rect(gx + c as f32 * (tile + gap), gy + r as f32 * (tile + gap), tile, tile, 7.0, color);
        }
    }

    // Total count capsule below the 2×2 emblem.
    let pill_text = p.fit(pill, w - 40.0, 18.0, Weight::Bold);
    let pw = (p.measure(&pill_text, 18.0, Weight::Bold) + 26.0).min(w - 28.0);
    let (px, py) = ((w - pw) * 0.5, gy + grid_s + group_gap);
    p.rect(px, py, pw, ph, ph * 0.5, alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 }));
    p.outline(px, py, pw, ph, ph * 0.5, 1.5, alpha(pal.primary, 0.55));
    p.text_center(&pill_text, w * 0.5, py + ph * 0.5, 18.0, Weight::Bold, pal.primary);

    // 1 px top glass bevel rim + crisp outer contour.
    p.rect(radius * 0.85, 1.5, w - radius * 1.7, 1.5, 0.75, alpha(WHITE, 0.28));
    p.outline(0.0, 0.0, w, h, radius, 1.5, alpha(pal.outline, 0.65));
}

/// Playability state badge category rendered on game cards whose required local asset
/// is either on an unplugged volume (`Offline`) or unbound (`Missing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum AssetBadgeKind {
    Offline,
    Missing,
}

/// Top-right playability status pill anchored at `(right, top)` inside a card or grid tile.
pub(super) fn playability_badge(
    p: &mut Painter,
    kind: AssetBadgeKind,
    label: &str,
    right: f32,
    top: f32,
    max_w: f32,
) {
    let size = 13.0;
    let bh = 21.0;
    let text = p.fit(label, (max_w - 14.0).max(20.0), size, Weight::Bold);
    let bw = (p.measure(&text, size, Weight::Bold) + 14.0).min(max_w).max(bh);
    let bx = right - bw;
    let fill = match kind {
        AssetBadgeKind::Offline => rgb(0xd98a00),
        AssetBadgeKind::Missing => rgb(0xc84038),
    };
    p.rect(bx - 1.0, top - 1.0, bw + 2.0, bh + 2.0, bh * 0.5 + 1.0, alpha(BLACK, 0.45));
    p.rect(bx, top, bw, bh, bh * 0.5, fill);
    p.text_center(&text, bx + bw * 0.5, top + bh * 0.5, size, Weight::Bold, WHITE);
}

/// Compact `184×184 lu` icon-only card for Home Recent & Kids Mode:
/// crisp rounded background, 1 px top glass bevel rim, lossless `256²` icon,
/// and optional DEV / Playability / Needs update badge.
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
    asset_badge: Option<(AssetBadgeKind, &str)>,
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

    // Subtle dim veil + top-right pill badge when a required local asset is offline or missing.
    if let Some((kind, label)) = asset_badge {
        p.rect(0.0, 0.0, w, h, radius, alpha(BLACK, 0.34));
        playability_badge(p, kind, label, w - 12.0, 12.0, w - 24.0);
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

    // 1 px top glass bevel rim + crisp outer contour.
    p.rect(radius * 0.85, 1.5, w - radius * 1.7, 1.5, 0.75, alpha(WHITE, 0.28));
    p.outline(0.0, 0.0, w, h, radius, 1.5, alpha(pal.outline, 0.6));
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
        carousel.snap(Page::Kids, 3, 6, 1, 10.0);
        assert!(!carousel.moving(Page::Kids, 10.0, &theme));
        assert_eq!(carousel.state(Page::Kids).unwrap().pos.value, 3.0);
        carousel.snap(Page::Home, 2, 9, 1, 10.0);
        assert!(!carousel.moving(Page::Home, 10.0, &theme));
        assert_eq!(carousel.state(Page::Home).unwrap().pos.value, 2.0);
    }
}
