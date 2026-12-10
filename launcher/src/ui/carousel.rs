//! 3D Carousel for the installed library pages (`Page::Games`, `Page::Apps`, `Page::Services`).
//!
//! Reuses `rayui`'s `Places::shelf()`, `Theme::motion` springs (`turn=(260,24)`, `swing=(180,11)`,
//! `entrance=0.4s`), pre-baked off-screen FBO caching (`paint_target_cached` in `prepare_frame`
//! BEFORE `BeginDrawing()`), and single-batch 3D perspective strip rendering (`turned_batch` +
//! `turned_quads`) inside `BeginDrawing()`.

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
const CARD_W: f32 = 220.0;
const CARD_H: f32 = 280.0;
const CARD_PAD: f32 = 12.0;
const CARD_RADIUS: f32 = 18.0;
const CAPTION_H: f32 = 82.0;
const ENTRANCE_FADE: f32 = 0.25;
const VISIBLE_CUTOFF: f32 = 2.95;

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

#[derive(Default)]
pub(super) struct LibraryCarousel {
    games: PageState,
    apps: PageState,
    services: PageState,
    last_page: Option<(Page, usize)>,
}

fn is_library_page(page: Page) -> bool {
    matches!(page, Page::Games | Page::Apps | Page::Services)
}

fn owner_id(page: Page) -> Id {
    match page {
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

struct Stage {
    mid_x: f32,
    mid_y: f32,
    caption_top: f32,
    s: f32,
}

fn stage_metrics(p: &Painter) -> Stage {
    let top = TOP_H + 2.0;
    let caption_top = p.h - BOTTOM_H - CAPTION_H;
    let stage_h = (caption_top - top).max(160.0);
    let s = (stage_h / (CARD_H * CAROUSEL_ROOM)).clamp(0.5, 1.0);
    Stage { mid_x: p.w / 2.0, mid_y: top + stage_h * 0.5, caption_top, s }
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

fn service_state_info(app: &App, service: &Service, pal: &ColorScheme) -> (u8, Color, String) {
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

impl LibraryCarousel {
    fn state(&self, page: Page) -> Option<&PageState> {
        match page {
            Page::Games => Some(&self.games),
            Page::Apps => Some(&self.apps),
            Page::Services => Some(&self.services),
            _ => None,
        }
    }

    fn state_mut(&mut self, page: Page) -> Option<&mut PageState> {
        match page {
            Page::Games => Some(&mut self.games),
            Page::Apps => Some(&mut self.apps),
            Page::Services => Some(&mut self.services),
            _ => None,
        }
    }

    /// Snaps the active library page immediately to `selected` with settled entrance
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
    /// - requests/prefetches async icons for visible and nearby cards
    /// - pre-bakes dirty visible card FBOs via `Painter::paint_target_cached`
    pub fn prepare_frame(&mut self, p: &mut Painter, app: &mut App, art: &mut ArtCache, dt: f32) {
        let page = app.page();
        let depth = app.depth();
        let turns = app.take_grid_turns();
        if !is_library_page(page) {
            self.last_page = Some((page, depth));
            return;
        }
        let packages: Vec<&Package> = app.grid_packages().collect();
        let count = packages.len();
        let prev = self.last_page;
        self.last_page = Some((page, depth));
        if count == 0 {
            if let Some(st) = self.state_mut(page) {
                st.count = 0;
                st.initialized = false;
            }
            return;
        }

        let returning_from_child = prev.is_some_and(|(old_page, old_depth)| old_page != page && old_depth > depth);
        let opened_fresh = prev.is_none_or(|(old_page, _)| old_page != page) && !returning_from_child;
        let selected = app.grid_tile.min(count - 1);
        let motion = p.theme.motion;
        {
            let st = self.state_mut(page).expect("library page");
            if opened_fresh {
                st.open(selected, count, app.time);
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

        let st = *self.state(page).expect("library page");
        let wrap = wraps(count);
        let shown = visible_cards(st.pos.value, count, wrap);
        let owner = owner_id(page);
        p.keep_target_owner(owner);

        let stage = stage_metrics(p);
        let px = p.scale * p.dpi * stage.s;
        let tw = ((CARD_W + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;
        let th = ((CARD_H + 2.0 * CARD_PAD) * px).round().max(1.0) as u32;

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

        let pal = p.colors();
        let lang = app.lang_code();
        for &(k, _) in &shown {
            let Some(&package) = packages.get(k) else { continue };
            let icon_tex = package
                .icon_ref()
                .and_then(|(path, stamp)| art.request_icon(path, stamp, true, app.time));
            let icon_tex_id = icon_tex.map_or(0, |t| t.id);
            let starred = app.starred(package.id());
            let follows_dev = app.follows_dev(package.id());
            let service = (page == Page::Services)
                .then(|| app.installed_services().iter().find(|s| s.id() == package.id()))
                .flatten();
            let svc_info = service.map(|s| service_state_info(app, s, &pal));
            let name = package.manifest.name_for(lang);
            let footer_text = match &svc_info {
                Some((_, _, label)) => label.clone(),
                None => format!("v{}", package.manifest.version),
            };
            let base_rgb = package.manifest.rgb();
            let base = base_rgb.map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 });

            let mut h = DefaultHasher::new();
            (
                package.id(),
                icon_tex_id,
                starred,
                follows_dev,
                svc_info.as_ref().map(|(tag, _, _)| *tag),
                name,
                footer_text.as_str(),
                base_rgb,
                tw,
                th,
                px.to_bits(),
                p.fonts.generation(),
            )
                .hash(&mut h);
            hash_colors(&pal, &mut h);
            let sig = h.finish();

            let cid = card_id(package.id());
            p.paint_target_cached((owner, cid), tw, th, Some(sig), (CARD_PAD, CARD_PAD), px, |p| {
                paint_card(
                    p,
                    package,
                    name,
                    &footer_text,
                    base,
                    icon_tex,
                    starred,
                    follows_dev,
                    svc_info.as_ref().map(|(_, dot, _)| *dot),
                );
            });
            p.mark_target_prepared((owner, cid));
        }
    }

    /// Runs strictly INSIDE `BeginDrawing()`: draws the front card shadow, all visible
    /// pre-baked cards in a single `turned_batch`, the front focus ring, and the bottom caption.
    pub fn draw(&mut self, p: &mut Painter, app: &App, pop: f32) {
        let page = app.page();
        let packages: Vec<&Package> = app.grid_packages().collect();
        let count = packages.len();
        if count == 0 {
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
                faces.push((tex, d));
            }
        }

        let stage = stage_metrics(p);
        let places = Places::shelf();
        let age = (app.time - st.born).max(0.0) as f32;
        let appear = ease_out_back(age / p.theme.motion.entrance.max(0.01));
        let fade = ease_out_cubic(age / ENTRANCE_FADE);
        let grow = 0.86 + (1.0 - 0.86) * appear;
        let s = stage.s;
        let radius = CARD_RADIUS * s;
        let shadow = p.theme.elevation.level(2);

        let box_of = |d: f32| {
            let pl = places.place(d);
            let k = pl[1] * grow * s;
            (stage.mid_x + pl[0] * CARD_W * s, CARD_W * k, CARD_H * k)
        };

        for &(_, d) in &shown {
            let near = (1.0 - d.abs()).max(0.0);
            if near > 0.0 {
                let (cx, w, h) = box_of(d);
                p.shadow(
                    cx - w / 2.0,
                    stage.mid_y - h / 2.0,
                    w,
                    h,
                    radius,
                    shadow.spread,
                    shadow.strength * near * fade,
                );
            }
        }

        p.turned_batch(|p| {
            for &(tex, d) in &faces {
                let pl = places.place(d);
                let near = (1.0 - d.abs()).max(0.0);
                let k = pl[1] * grow * s;
                let (cx, w, h) = (
                    stage.mid_x + pl[0] * CARD_W * s,
                    (CARD_W + 2.0 * CARD_PAD) * k,
                    (CARD_H + 2.0 * CARD_PAD) * k,
                );
                p.turned_quads(
                    tex,
                    cx,
                    stage.mid_y,
                    w,
                    h,
                    pl[2] + st.swing.value * near,
                    pl[3] * fade,
                    3.8 * CARD_W * s,
                );
            }
        });

        if let Some(&(_, d)) = shown.iter().min_by(|a, b| a.1.abs().total_cmp(&b.1.abs())) {
            let ring = (1.0 - 2.5 * d.abs()).clamp(0.0, 1.0);
            if ring > 0.0 {
                let (cx, w, h) = box_of(d);
                let before = p.opacity;
                p.opacity *= ring * fade;
                p.focus_ring(cx - w / 2.0, stage.mid_y - h / 2.0, w, h, radius, pop);
                p.opacity = before;
            }
        }

        // Focused bottom caption: name + version/description (or service state + boot policy).
        let focused_index = app.grid_tile.min(count - 1);
        if let Some(&package) = packages.get(focused_index) {
            draw_caption(p, app, page, package, stage.caption_top);
        }
    }

    /// True while the active library page's springs or entrance animation have not settled.
    pub fn moving(&self, page: Page, now: f64, theme: &Theme) -> bool {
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

#[allow(clippy::too_many_arguments)]
fn paint_card(
    p: &mut Painter,
    package: &Package,
    name: &str,
    footer_text: &str,
    base: Color,
    icon_tex: Option<rayui::ffi::Texture2D>,
    starred: bool,
    follows_dev: bool,
    service_dot: Option<Color>,
) {
    let pal = p.colors();
    let art_h = CARD_H * 0.75;
    let foot_bg = mix(pal.surface, pal.background_bottom, 0.22);

    // Top 75% artwork zone: rounded top corners with a smooth top-to-bottom sheen
    // that stays strictly inside the rounded silhouette (zero corner bleed in the FBO).
    let top_tint = mix(base, WHITE, 0.10);
    let bottom_tint = mix(base, BLACK, 0.15);
    p.rect(0.0, 0.0, CARD_W, CARD_RADIUS * 2.0, CARD_RADIUS, top_tint);
    p.gradient_v(0.0, CARD_RADIUS, CARD_W, art_h - CARD_RADIUS, top_tint, bottom_tint);

    // Bottom 25% footer: square top meeting `art_h`, crisp rounded bottom corners.
    p.rect(0.0, art_h, CARD_W, CARD_H - art_h, CARD_RADIUS, foot_bg);
    p.rect(0.0, art_h, CARD_W, CARD_RADIUS, 0.0, foot_bg);

    // Centered icon (async texture once decoded, else crisp frosted placeholder).
    let (cx, cy) = (CARD_W * 0.5, art_h * 0.5);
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
        icons::star_badge(p, CARD_W - 22.0, 22.0, 11.0);
    }

    // Bottom 25% footer: subtle separator, package name, and version / service status.
    p.rect(0.0, art_h, CARD_W, 1.0, 0.0, alpha(pal.outline, 0.45));
    let pad_x = 12.0;
    let max_w = CARD_W - pad_x * 2.0;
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

    // Crisp outer card contour.
    p.outline(0.0, 0.0, CARD_W, CARD_H, CARD_RADIUS, 1.5, alpha(pal.outline, 0.6));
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
    }
}
