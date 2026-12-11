//! Draws the launcher's state. Only animation state lives here; every decision is in `app`.

mod art;
mod carousel;
mod chrome;
mod home;
#[cfg(unix)]
mod now_playing;
mod overlays;
mod settings;
mod store;
mod test;
mod tile;

use crate::app::{App, HomeButton, Page};
use crate::frame_log::FrameTimer;
use crate::i18n::T;
use crate::input::RawPad;
use crate::theme;
use art::{ArtCache, Shape};
use gizlet_launcher::apps;
use rayui::ffi;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::collections::HashSet;
use std::ffi::CString;
use std::path::Path;

/// Standard font size for placeholder tile initials so placeholders reuse shared
/// font buckets instead of triggering unique oversized atlases per tile size.
pub(super) fn initial_font_size(tile_size: f32) -> f32 {
    if tile_size >= 100.0 {
        44.0
    } else if tile_size >= 50.0 {
        28.0
    } else {
        16.0
    }
}

struct Image(ffi::Image);

impl Drop for Image {
    fn drop(&mut self) {
        unsafe { ffi::UnloadImage(self.0) }
    }
}

fn prepare_icon(path: &Path) -> Option<Image> {
    let c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut owned = Image(ffi::LoadImage(c.as_ptr()));
        let image = &mut owned.0;
        if !ffi::IsImageValid(*image) {
            return None;
        }
        let side = image.width.min(image.height);
        if image.width != image.height {
            let crop = ffi::Rectangle {
                x: ((image.width - side) / 2) as f32,
                y: ((image.height - side) / 2) as f32,
                width: side as f32,
                height: side as f32,
            };
            ffi::ImageCrop(image, crop);
        }
        let size = side.clamp(128, 256);
        if image.width != size || image.height != size {
            ffi::ImageResize(image, size, size);
        }
        let rgba = ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32;
        ffi::ImageFormat(image, rgba);
        if !ffi::IsImageValid(*image) || image.format != rgba || image.width != size || image.height != size {
            return None;
        }
        let size = size as usize;
        let pixels = std::slice::from_raw_parts_mut(image.data.cast::<ffi::Color>(), size * size);
        tile::clip_icon(pixels, size);
        Some(owned)
    }
}

/// Fades the corners of a `width`×`height` image outside a rounded rectangle of `radius`.
fn round_rect_corners(pixels: &mut [ffi::Color], width: usize, height: usize, radius: f32) {
    let corner = (radius.ceil() as usize).min(width / 2).min(height / 2);
    for row in 0..corner {
        for column in 0..corner {
            let dx = radius - column as f32 - 0.5;
            let dy = radius - row as f32 - 0.5;
            let coverage = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
            let opposite_row = height - 1 - row;
            let opposite_column = width - 1 - column;
            for index in [
                row * width + column,
                row * width + opposite_column,
                opposite_row * width + column,
                opposite_row * width + opposite_column,
            ] {
                pixels[index].a = (pixels[index].a as f32 * coverage).round() as u8;
            }
        }
    }
}

/// An image cut to `aspect` around its center, at most 960 wide, with its
/// corners rounded by `radius` of its height, and darkened to the left and
/// bottom for text over it when `scrim`.
fn prepare_frame(path: &Path, aspect: f32, radius: f32, scrim: bool) -> Option<Image> {
    let c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut owned = Image(ffi::LoadImage(c.as_ptr()));
        let image = &mut owned.0;
        if !ffi::IsImageValid(*image) || image.width < 2 || image.height < 2 || aspect <= 0.0 {
            return None;
        }
        let (w, h) = (image.width as f32, image.height as f32);
        let crop = if w / h > aspect {
            let cw = (h * aspect).round().max(1.0);
            ffi::Rectangle { x: ((w - cw) / 2.0).floor(), y: 0.0, width: cw, height: h }
        } else {
            let ch = (w / aspect).round().max(1.0);
            ffi::Rectangle { x: 0.0, y: ((h - ch) / 2.0).floor(), width: w, height: ch }
        };
        ffi::ImageCrop(image, crop);
        let max_dim = if cfg!(feature = "gizlet-os") { 640.0 } else { 960.0 };
        let scale = (max_dim / image.width.max(image.height) as f32).min(1.0);
        if scale < 1.0 {
            let width = (image.width as f32 * scale).round().max(1.0) as i32;
            let height = (image.height as f32 * scale).round().max(1.0) as i32;
            ffi::ImageResize(image, width, height);
        }
        let rgba = ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32;
        ffi::ImageFormat(image, rgba);
        if !ffi::IsImageValid(*image) || image.format != rgba {
            return None;
        }
        let (width, height) = (image.width as usize, image.height as usize);
        let pixels = std::slice::from_raw_parts_mut(image.data.cast::<ffi::Color>(), width * height);
        if scrim {
            darken_for_text(pixels, width, height);
        }
        round_rect_corners(pixels, width, height, radius * height as f32);
        Some(owned)
    }
}

/// Darkens the left part and the bottom of an image, so white text over them reads.
fn darken_for_text(pixels: &mut [ffi::Color], width: usize, height: usize) {
    for row in 0..height {
        let v = row as f32 / height as f32;
        let bottom = 0.55 * ((v - 0.4) / 0.6).clamp(0.0, 1.0).powf(1.4);
        for column in 0..width {
            let u = column as f32 / width as f32;
            let left = 0.8 * ((0.75 - u) / 0.75).clamp(0.0, 1.0).powf(1.2);
            let keep = (1.0 - left) * (1.0 - bottom);
            let pixel = &mut pixels[row * width + column];
            pixel.r = (pixel.r as f32 * keep) as u8;
            pixel.g = (pixel.g as f32 * keep) as u8;
            pixel.b = (pixel.b as f32 * keep) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_mask_softens_corners_and_preserves_the_source_alpha() {
        let size = 128;
        let mut pixels = vec![ffi::Color { r: 48, g: 89, b: 150, a: 180 }; size * size];
        tile::clip_icon(&mut pixels, size);
        for index in [0, size - 1, size * (size - 1), size * size - 1] {
            assert_eq!(pixels[index].a, 0);
        }
        for index in [size / 2, size * (size / 2), size * (size / 2) + size / 2] {
            assert_eq!(pixels[index].a, 180);
        }
        // The corner's apex is 0.382 × 128 × (1 - 1/√2) ≈ 14.3 pixels in from each edge.
        assert_eq!(pixels[12 * size + 12].a, 0);
        assert_eq!(pixels[16 * size + 16].a, 180);
        for row in 0..size {
            for column in 0..row {
                assert_eq!(pixels[row * size + column].a, pixels[column * size + row].a);
            }
        }
        assert!(pixels.iter().any(|pixel| (1..180).contains(&pixel.a)));
        assert!(pixels.iter().all(|pixel| (pixel.r, pixel.g, pixel.b) == (48, 89, 150)));
    }
}

/// Exponential smoothing toward `target`; `rate` is roughly 1/time-constant.
pub fn approach(current: f32, target: f32, rate: f32, dt: f32) -> f32 {
    let v = current + (target - current) * (1.0 - (-rate * dt).exp());
    if (v - target).abs() < 0.05 {
        target
    } else {
        v
    }
}

/// Ease-out cubic over `0..=1`.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// A focus change "pop": 1 right after the change, easing to 0.
#[derive(Default)]
pub struct Pop {
    key: Option<(u8, usize)>,
    since: f32,
    /// Updated since the last frame was drawn.
    drawn: bool,
}

impl Pop {
    pub fn update(&mut self, key: (u8, usize), dt: f32) -> f32 {
        self.drawn = true;
        if self.key != Some(key) {
            self.key = Some(key);
            self.since = 0.0;
        } else {
            self.since += dt;
        }
        1.0 - ease_out(self.since / 0.22)
    }

    /// Still popping in this frame; a pop on a page not drawn does not count.
    fn moving(&mut self) -> bool {
        std::mem::take(&mut self.drawn) && self.since < 0.22
    }
}

/// Shared-element Hero Morph state for `Y` opening `AppDetails`/`ServiceDetails`
/// from a 3D carousel card (`0.24 s` expand, `0.20 s` shrink back).
#[derive(Clone, Copy)]
struct HeroMorph {
    anchor: carousel::FocusAnchor,
    started: f64,
    closing: bool,
}

const HERO_OPEN_SEC: f64 = 0.24;
const HERO_CLOSE_SEC: f64 = 0.20;

#[derive(Default)]
pub struct Ui {
    settings_scroll: f32,
    categories_scroll: f32,
    button_pop: Pop,
    tile_pop: Pop,
    list_pop: Pop,
    page_key: (Option<Page>, usize),
    page_since: f32,
    /// Last `app.apps_revision` whose local icons were pruned in `prepare_frame`.
    apps_revision: u64,
    shelf_x: f32,
    /// Smoothly animated Dock focus yield (`0.0` = carousel focused, `1.0` = Dock focused).
    dock_yield: f32,
    /// Smooth magnetic spring lift (`0.0..=1.0`) of each kind of Home Dock button.
    dock_lifts: [f32; HomeButton::COUNT],
    /// How far the Now Playing page's list is scrolled down.
    np_list_y: f32,
    /// The Now Playing cover last looked for, and whether its file is there.
    #[cfg_attr(not(unix), allow(dead_code))]
    np_art: Option<(String, bool)>,
    /// Shared-element Hero Morph transition between 3D carousel and `AppDetails`/`ServiceDetails`.
    hero_morph: Option<HeroMorph>,
    bg: chrome::BackgroundCache,
    carousel: carousel::LibraryCarousel,
    /// Unified async artwork cache (installed icons + Store art).
    art: ArtCache,
    tiles: tile::TileMasks,
    /// The Store tab shown, and since when.
    store_tab: (usize, f64),
    /// How far the Store's home is scrolled down: where it is going, and where it is.
    store_y: (f32, f32),
    /// How far Featured's gallery is scrolled across.
    store_x: f32,
    /// The focused Store card this frame, which a page opened from it grows out of.
    card_rect: Option<store::Rect>,
    expand: Option<(store::Rect, f64)>,
    detail_y: f32,
    detail_cache: store::DetailCache,
    /// Where the open Store page's content ends, unscrolled, as drawn last frame, and where its
    /// description and controls end.
    detail_end: f32,
    /// Where the open Store page's About heading is, unscrolled, as drawn last frame.
    about_top: f32,
    /// Where the open Store page's description and controls end, unscrolled, as drawn last frame.
    about_end: f32,
    /// Where the open Store page's screenshots begin and end, unscrolled, as drawn last frame.
    shots_span: (f32, f32),
    /// Where the open Store page's Developer section begins, its QR code ends and its
    /// chosen link ends, unscrolled, as drawn last frame.
    links_span: (f32, f32, f32),
    shots_x: f32,
    /// The QR code of the link the open Store page shows.
    qr: Option<crate::qr::Qr>,
    /// The QR code of Remote Connection's web page.
    remote_qr: Option<crate::qr::Qr>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ReturnScroll {
    settings: f32,
    /// The Settings categories' scroll; the name is kept from when they were a sidebar,
    /// so a scroll saved by an older Launcher still reads.
    sidebar: f32,
    shelf: f32,
    store: (f32, f32),
    #[serde(default)]
    store_x: f32,
    detail: f32,
    detail_end: f32,
    about_top: f32,
    #[serde(default)]
    about_end: f32,
    shots_span: (f32, f32),
    #[serde(default)]
    links_span: (f32, f32, f32),
    shots: Option<f32>,
}

impl Ui {
    pub fn return_scroll(&self) -> ReturnScroll {
        ReturnScroll {
            settings: self.settings_scroll,
            sidebar: self.categories_scroll,
            shelf: self.shelf_x,
            store: self.store_y,
            store_x: self.store_x,
            detail: self.detail_y,
            detail_end: self.detail_end,
            about_top: self.about_top,
            about_end: self.about_end,
            shots_span: self.shots_span,
            links_span: self.links_span,
            shots: self.shots_x.is_finite().then_some(self.shots_x),
        }
    }

    pub fn restore_scroll(&mut self, app: &App, scroll: ReturnScroll) {
        self.page_key = (Some(app.page()), app.depth());
        self.page_since = 1.0;
        self.settings_scroll = scroll.settings;
        self.categories_scroll = scroll.sidebar;
        self.shelf_x = scroll.shelf;
        self.store_y = scroll.store;
        self.store_x = scroll.store_x;
        self.store_tab = (app.store.tab, 0.0);
        self.detail_y = scroll.detail;
        self.detail_end = scroll.detail_end;
        self.about_top = scroll.about_top;
        self.about_end = scroll.about_end;
        self.shots_span = scroll.shots_span;
        self.links_span = scroll.links_span;
        self.shots_x = scroll.shots.unwrap_or(f32::NAN);
        match app.page() {
            Page::Home => self.carousel.snap(Page::Home, app.home_tile, app.favorites().len(), app.depth(), app.time),
            Page::Kids => self.carousel.snap(Page::Kids, app.home_tile, app.kids_apps().len(), app.depth(), app.time),
            Page::Games | Page::Apps | Page::Services => {
                self.carousel.snap(app.page(), app.grid_tile, app.grid_packages().count(), app.depth(), app.time);
            }
            _ => {}
        }
    }

    pub fn has_pending(&self) -> bool {
        self.art.has_pending() || self.tiles.has_pending() || self.carousel.has_pending()
    }

    /// Runs strictly BEFORE `BeginDrawing()`:
    /// 1. Prunes removed local icons when `app.apps_revision` changes and uploads ≤ 2 decoded textures.
    /// 2. Prewarms visible page & overlay text and flushes incremental font glyphs.
    /// 3. Pre-bakes static background, `TileMasks`, and `ButtonTest` chassis FBO.
    /// 4. Steps 3D Carousel springs and pre-bakes at most 2 dirty visible card FBOs.
    pub fn prepare_frame(&mut self, p: &mut Painter, app: &mut App, dt: f32, mut timer: Option<&mut FrameTimer>) {
        p.theme.colors = theme::colors(app.settings.theme, app.kids);
        self.bg.prepare(&p.theme.colors);
        if self.apps_revision != app.apps_revision {
            self.apps_revision = app.apps_revision;
            let keep: HashSet<(&Path, Option<apps::FileId>)> = app
                .apps
                .iter()
                .chain(app.installed_services().iter().map(|service| &service.package))
                .filter_map(|package| package.icon_ref())
                .collect();
            self.art.prune_local_icons(&keep);
        }
        self.art.prepare_frame(app.time);
        let missing = self.art.take_missing_paths();
        if !missing.is_empty() {
            app.store.evict_missing(&missing);
        }
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_art();
        }
        prewarm_visible_text(p, app, &self.carousel);
        p.begin_frame();
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_font();
        }
        self.tiles.prepare_frame();
        if app.page() == Page::ButtonTest {
            test::prepare_frame(p);
        }
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_tile();
        }
        let bakes = self.carousel.prepare_frame(p, app, &mut self.art, dt);
        if let Some(t) = timer {
            t.mark_prepare_carousel(bakes);
        }
    }

    /// Draws the frame. Returns true while something eases toward a new
    /// layout (the shelf, the settings list, a focus pop, ambient aura, or a page fade),
    /// so the caller keeps drawing every frame until it settles to 0 FPS idle sleep.
    pub fn draw(&mut self, p: &mut Painter, app: &App, pad: &RawPad, dt: f32) -> bool {
        let before = (
            self.shelf_x,
            self.dock_yield,
            self.dock_lifts,
            self.categories_scroll,
            self.settings_scroll,
            self.detail_y,
            self.store_y.1,
            self.store_x,
            self.shots_x.to_bits(),
            self.np_list_y,
        );
        p.theme.colors = theme::colors(app.settings.theme, app.kids);
        let key = (Some(app.page()), app.depth());
        if key != self.page_key {
            let prev_page = self.page_key.0;
            let prev_depth = self.page_key.1;
            let new_page = app.page();
            // Trigger Hero Morph when opening AppDetails/ServiceDetails from a 3D carousel
            // or shrinking back to the carousel on B.
            let from_carousel = prev_page.is_some_and(|pg| carousel::page_card_kind(pg).is_some());
            let to_details = matches!(new_page, Page::AppDetails | Page::ServiceDetails);
            let to_carousel = carousel::page_card_kind(new_page).is_some();
            let from_details = matches!(prev_page, Some(Page::AppDetails | Page::ServiceDetails));
            if from_carousel && to_details && key.1 > prev_depth {
                if let Some(anchor) = self.carousel.focus_anchor {
                    self.hero_morph = Some(HeroMorph { anchor, started: app.time, closing: false });
                }
            } else if from_details && to_carousel && key.1 < prev_depth {
                if let Some(anchor) = self.carousel.focus_anchor {
                    self.hero_morph = Some(HeroMorph { anchor, started: app.time, closing: true });
                }
            } else {
                self.hero_morph = None;
            }

            // Skip duplicate full-screen fade when opening a carousel (has its own ENTRANCE_FADE)
            // or when Hero Morph drives the transition.
            let skip_fade = prev_page.is_none() || to_carousel || self.hero_morph.is_some();
            self.page_since = if skip_fade { 1.0 } else { 0.0 };
            self.settings_scroll = 0.0;
            self.page_key = key;
            store::opened(self, app, new_page);
            if self.expand.is_some() {
                self.page_since = 1.0;
            }
        } else {
            self.page_since += dt;
        }

        let skip_bg = store::fullscreen_viewer_open(app);
        let kb_clip = overlays::keyboard_opaque_top(p, app);
        if let Some(top) = kb_clip {
            p.push_clip(rayui::geom::Rect::new(0.0, 0.0, p.w, top));
        }

        let aura_moving = if skip_bg { false } else { self.bg.draw(p, app, dt) };
        match app.page() {
            Page::Home => home::draw(self, p, app, dt),
            Page::Kids => home::kids(self, p, app, dt),
            Page::Games | Page::Apps | Page::Services => home::grid(self, p, app, dt),
            Page::ServiceDetails | Page::AppDetails | Page::ProfileDetails => settings::details(self, p, app, dt),
            Page::Settings => settings::draw(self, p, app, dt),
            Page::ButtonTest => test::draw(p, app, pad),
            Page::Store => store::home(self, p, app, dt),
            Page::StoreDetail => store::detail(self, p, app, dt),
            Page::StoreSearch => store::search(self, p, app, dt),
            #[cfg(unix)]
            Page::NowPlaying => now_playing::draw(self, p, app, dt),
            #[cfg(not(unix))]
            Page::NowPlaying => {}
        }

        // Shared-element Hero Morph visual ribbon (0.24 s open / 0.20 s close, then clears).
        let mut hero_moving = false;
        if let Some(morph) = self.hero_morph {
            let dur = if morph.closing { HERO_CLOSE_SEC } else { HERO_OPEN_SEC };
            let raw_t = ((app.time - morph.started) / dur) as f32;
            if raw_t >= 1.0 {
                self.hero_morph = None;
            } else {
                hero_moving = true;
                let t = ease_out(raw_t);
                let progress = if morph.closing { 1.0 - t } else { t };
                let from = morph.anchor.rect;
                let to = (chrome::MARGIN, chrome::TOP_H + 6.0, p.w - chrome::MARGIN * 2.0, 128.0);
                let lerp = |a: f32, b: f32| a + (b - a) * progress;
                let (mx, my, mw, mh) = (lerp(from.0, to.0), lerp(from.1, to.1), lerp(from.2, to.2), lerp(from.3, to.3));
                let mr = lerp(morph.anchor.radius, 18.0);
                let ribbon_alpha = (1.0 - t) * 0.45;
                p.rect(mx, my, mw, mh, mr, alpha(morph.anchor.base, ribbon_alpha));
                p.outline(mx, my, mw, mh, mr, 2.0, alpha(p.focus_color(), (1.0 - t) * 0.75));
            }
        }

        if kb_clip.is_some() {
            p.pop_clip();
        }

        let fade = 1.0 - ease_out(self.page_since / 0.2);
        if fade > 0.0 {
            let c = mix(p.theme.colors.background_top, p.theme.colors.background_bottom, 0.5);
            p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(c, fade));
        }

        // Launch ceremony dim veil (`0.18 s` smooth fade-to-black around zoomed hero card).
        let launch_t = app.launch_progress();
        if launch_t > 0.0 {
            let dim_a = (launch_t * launch_t).clamp(0.0, 1.0);
            p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(rgb(0x000000), dim_a));
        }

        overlays::toasts(p, app);
        if app.dialog.is_some() {
            overlays::dialog(p, app);
        }
        if app.cast_pin.is_some() {
            overlays::cast_pin(p, app);
        }
        if app.keyboard.is_some() {
            overlays::keyboard(p, app);
        }

        before
            != (
                self.shelf_x,
                self.dock_yield,
                self.dock_lifts,
                self.categories_scroll,
                self.settings_scroll,
                self.detail_y,
                self.store_y.1,
                self.store_x,
                self.shots_x.to_bits(),
                self.np_list_y,
            )
            || aura_moving
            || hero_moving
            || launch_t > 0.0
            || self.carousel.moving(app.page(), app.time, &p.theme)
            || self.art.animating(app.time)
            || store::expanding(self, app)
            || app.time - self.store_tab.1 < 0.3
            || self.page_since < 0.2
            || self.button_pop.moving()
            || self.tile_pop.moving()
            || self.list_pop.moving()
    }
}

/// Ensures text visible on the active page, overlays, dialogs, keyboard, and toasts
/// is queued into the exact `(Weight, bucket_px)` font buckets before `Painter::begin_frame()`.
fn prewarm_visible_text(p: &mut Painter, app: &App, carousel: &carousel::LibraryCarousel) {
    let lang = app.lang_code();
    let pal = p.colors();
    match app.page() {
        Page::Home => {
            p.prewarm_text(app.t(T::Favorites), 21.0, Weight::Bold);
            let favorites = app.favorites();
            for idx in carousel.visible_indices(app) {
                if let Some(pkg) = favorites.get(idx) {
                    let name = pkg.manifest.name_for(lang);
                    p.prewarm_text(name, 32.0, Weight::Display);
                    if let Some(first) = name.chars().next() {
                        let mut buf = [0u8; 4];
                        p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                    }
                }
            }
            for btn in app.dock() {
                p.prewarm_text(app.t(btn.title()), 32.0, Weight::Display);
            }
            #[cfg(unix)]
            now_playing::prewarm(p, app);
        }
        Page::Kids => {
            let hello = T::KidsHello.fmt(app.lang(), &[&app.current_profile_label()]);
            p.prewarm_text(&hello, 34.0, Weight::Display);
            let kids = app.kids_apps();
            for idx in carousel.visible_indices(app) {
                if let Some(pkg) = kids.get(idx) {
                    let name = pkg.manifest.name_for(lang);
                    p.prewarm_text(name, 28.0, Weight::Display);
                    if let Some(first) = name.chars().next() {
                        let mut buf = [0u8; 4];
                        p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                    }
                }
            }
        }
        Page::Games | Page::Apps | Page::Services => {
            let title = match app.page() {
                Page::Games => app.t(T::Games),
                Page::Services => app.t(T::Services),
                _ => app.t(T::Apps),
            };
            p.prewarm_text(title, 34.0, Weight::Display);
            let packages: Vec<_> = app.grid_packages().collect();
            for idx in carousel.visible_indices(app) {
                if let Some(package) = packages.get(idx) {
                    let name = package.manifest.name_for(lang);
                    p.prewarm_text(name, 19.0, Weight::Bold);
                    p.prewarm_text(name, 26.0, Weight::Display);
                    if let Some(first) = name.chars().next() {
                        let mut buf = [0u8; 4];
                        p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                    }
                    if app.page() == Page::Services {
                        if let Some(svc) = app.installed_services().iter().find(|s| s.id() == package.id()) {
                            let (_, _, label) = carousel::service_state_info(app, svc, &pal);
                            p.prewarm_text(&label, 15.0, Weight::Regular);
                            p.prewarm_text(&label, 19.0, Weight::Regular);
                        }
                    } else if let Some(desc) = package.manifest.description_for(lang) {
                        p.prewarm_text(desc, 19.0, Weight::Regular);
                    }
                }
            }
        }
        Page::Settings => {
            p.prewarm_text(app.t(T::Settings), 34.0, Weight::Display);
            for cat in crate::app::Category::ALL {
                p.prewarm_text(app.t(cat.title()), 25.0, Weight::Regular);
                p.prewarm_text(app.t(cat.title()), 25.0, Weight::Bold);
            }
            if app.focus.in_content {
                for item in app.settings_items(app.focused_category()).iter().take(24) {
                    p.prewarm_text(&item.label, 24.0, Weight::Regular);
                    p.prewarm_text(&item.label, 24.0, Weight::Bold);
                }
            }
        }
        Page::AppDetails | Page::ServiceDetails | Page::ProfileDetails => {
            for item in app.detail_items().iter().take(20) {
                p.prewarm_text(&item.label, 24.0, Weight::Regular);
                p.prewarm_text(&item.label, 24.0, Weight::Bold);
            }
        }
        Page::Store => {
            p.prewarm_text(app.t(T::Store), 34.0, Weight::Display);
            if let Some(row) = app.store.shown() {
                let col = app.store.col();
                if row.kind == crate::storefront::RowKind::Featured {
                    // Prewarm current AND col±1 neighbor cards so Featured swipes hit 0 font spikes.
                    let neighbors = [col.checked_sub(1), Some(col), (col + 1 < row.cards.len()).then_some(col + 1)];
                    for idx in neighbors.into_iter().flatten() {
                        if let Some(g) = row.cards.get(idx) {
                            p.prewarm_text(g.name_for(lang), 44.0, Weight::Display);
                            if let Some(desc) = g.description_for(lang) {
                                p.prewarm_text(desc, 23.0, Weight::Regular);
                            }
                        }
                    }
                } else {
                    let cols = crate::app::STORE_COLUMNS;
                    let start = (col / cols).saturating_sub(1) * cols;
                    let end = (start + 4 * cols).min(row.slots());
                    for slot in start..end {
                        if let Some(g) = row.card(slot) {
                            let name = g.name_for(lang);
                            p.prewarm_text(name, 21.0, Weight::Regular);
                            p.prewarm_text(name, 21.0, Weight::Bold);
                            if let Some(first) = name.chars().next() {
                                let mut buf = [0u8; 4];
                                p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                            }
                        }
                    }
                }
            }
        }
        Page::StoreDetail => {
            if let Some(view) = &app.store.detail {
                if let Some(g) = view.summary() {
                    let name = g.name_for(lang);
                    p.prewarm_text(name, 42.0, Weight::Display);
                    p.prewarm_text(name, 44.0, Weight::Display);
                    if let Some(desc) = g.description_for(lang) {
                        p.prewarm_text(desc, 22.0, Weight::Regular);
                    }
                }
                if let Some(data) = view.data.ready() {
                    if let Some(dev) = &data.developer {
                        p.prewarm_text(dev.display_name(), 28.0, Weight::Display);
                        p.prewarm_text(dev.display_name(), 22.0, Weight::Bold);
                        if let Some(bio) = &dev.bio {
                            p.prewarm_text(bio, 21.0, Weight::Regular);
                        }
                    }
                    for control in data.controls.iter().take(8) {
                        p.prewarm_text(control.action_for(lang), 22.0, Weight::Regular);
                    }
                }
            }
        }
        Page::StoreSearch => {
            if let Some(found) = app.store.search.as_ref().and_then(|s| s.results.as_ref()).and_then(crate::storefront::Load::ready) {
                let focus = app.store.search.as_ref().map_or(0, |s| s.focus);
                let start = (focus / crate::app::STORE_PAGE_SIZE) * crate::app::STORE_PAGE_SIZE;
                let end = (start + crate::app::STORE_PAGE_SIZE).min(found.len());
                for g in &found[start..end] {
                    p.prewarm_text(g.name_for(lang), 22.0, Weight::Regular);
                }
            }
        }
        Page::ButtonTest => {
            p.prewarm_text(app.t(T::TestTitle), 34.0, Weight::Display);
        }
        Page::NowPlaying => {
            p.prewarm_text(app.t(T::NowPlaying), 34.0, Weight::Display);
            #[cfg(unix)]
            now_playing::prewarm(p, app);
        }
    }
    if let Some(d) = &app.dialog {
        p.prewarm_text(&d.title, 28.0, Weight::Display);
        for (label, _) in d.buttons.iter().take(12) {
            p.prewarm_text(label, 24.0, Weight::Regular);
            p.prewarm_text(label, 24.0, Weight::Bold);
        }
    }
    if let Some(kb) = &app.keyboard {
        p.prewarm_text(&kb.title, 24.0, Weight::Display);
        p.prewarm_text(&kb.text, 26.0, Weight::Regular);
    }
    if let Some(pin) = &app.cast_pin {
        p.prewarm_text(app.t(T::CastPinTitle), 28.0, Weight::Display);
        p.prewarm_text(&pin.device_name, 21.0, Weight::Regular);
        p.prewarm_text("0123456789", 42.0, Weight::Display);
    }
    for toast in &app.toasts {
        p.prewarm_text(&toast.text, 23.0, Weight::Regular);
    }
}
