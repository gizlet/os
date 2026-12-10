//! Draws the launcher's state. Only animation state lives here; every decision is in `app`.

mod art;
mod carousel;
mod chrome;
mod home;
mod overlays;
mod settings;
mod store;
mod test;
mod tile;

use crate::app::{App, Page};
use crate::input::RawPad;
use crate::theme;
use art::{ArtCache, Shape};
use gizlet_launcher::apps;
use rayui::ffi;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix};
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
        if matches!(app.page(), Page::Games | Page::Apps | Page::Services) {
            self.carousel.snap(app.page(), app.grid_tile, app.grid_packages().count(), app.depth(), app.time);
        }
    }

    pub fn has_pending(&self) -> bool {
        self.art.has_pending() || self.tiles.has_pending()
    }

    /// Runs strictly BEFORE `BeginDrawing()`:
    /// 1. Prunes removed local icons when `app.apps_revision` changes.
    /// 2. Uploads at most 2 decoded textures (≤ 2 ms) and runs LRU eviction.
    /// 3. Prewarms visible page text and flushes incremental font glyphs via `Painter::begin_frame`.
    /// 4. Uploads pre-baked `TileMasks`.
    /// 5. Steps 3D Carousel springs and pre-bakes dirty visible card FBOs.
    pub fn prepare_frame(&mut self, p: &mut Painter, app: &mut App, dt: f32) {
        p.theme.colors = theme::colors(app.settings.theme, app.kids);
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
        prewarm_visible_text(p, app);
        p.begin_frame();
        self.tiles.prepare_frame();
        self.carousel.prepare_frame(p, app, &mut self.art, dt);
    }

    /// Draws the frame. Returns true while something eases toward a new
    /// layout (the shelf, the settings list, a focus pop or a page fade), so
    /// the caller keeps drawing every frame until it settles.
    pub fn draw(&mut self, p: &mut Painter, app: &App, pad: &RawPad, dt: f32) -> bool {
        let before = (self.shelf_x, self.categories_scroll, self.settings_scroll, self.detail_y, self.store_y.1, self.store_x, self.shots_x.to_bits());
        p.theme.colors = theme::colors(app.settings.theme, app.kids);
        let key = (Some(app.page()), app.depth());
        if key != self.page_key {
            // The first frame shows at once; later pages fade in.
            self.page_since = if self.page_key.0.is_none() { 1.0 } else { 0.0 };
            self.settings_scroll = 0.0;
            self.page_key = key;
            store::opened(self, app, app.page());
            if self.expand.is_some() {
                // The page grows out of its card instead of fading in.
                self.page_since = 1.0;
            }
        } else {
            self.page_since += dt;
        }

        chrome::background(p);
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
        }

        let fade = 1.0 - ease_out(self.page_since / 0.2);
        if fade > 0.0 {
            let c = mix(p.theme.colors.background_top, p.theme.colors.background_bottom, 0.5);
            p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(c, fade));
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

        before != (self.shelf_x, self.categories_scroll, self.settings_scroll, self.detail_y, self.store_y.1, self.store_x, self.shots_x.to_bits())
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

/// Ensures text visible on the active page is queued into the appropriate
/// `(Weight, bucket_px)` font buckets before `Painter::begin_frame()` flushes them.
fn prewarm_visible_text(p: &mut Painter, app: &App) {
    let lang = app.lang_code();
    match app.page() {
        Page::Home => {
            for package in app.favorites() {
                p.prewarm_text(package.manifest.name_for(lang), 32.0, Weight::Display);
            }
        }
        Page::Kids => {
            for package in app.kids_apps() {
                p.prewarm_text(package.manifest.name_for(lang), 24.0, Weight::Display);
            }
        }
        Page::Games | Page::Apps | Page::Services => {
            for package in app.grid_packages() {
                let name = package.manifest.name_for(lang);
                p.prewarm_text(name, 20.0, Weight::Bold);
                p.prewarm_text(name, 26.0, Weight::Display);
                p.prewarm_text(name, 44.0, Weight::Display);
                if let Some(desc) = package.manifest.description_for(lang) {
                    p.prewarm_text(desc, 19.0, Weight::Regular);
                }
            }
        }
        Page::Store => {
            if let Some(row) = app.store.shown() {
                let col = app.store.col();
                if row.kind == crate::storefront::RowKind::Featured {
                    if let Some(g) = row.cards.get(col) {
                        p.prewarm_text(g.name_for(lang), 44.0, Weight::Display);
                        if let Some(desc) = g.description_for(lang) {
                            p.prewarm_text(desc, 23.0, Weight::Regular);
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
        _ => {}
    }
    for toast in &app.toasts {
        p.prewarm_text(&toast.text, 22.0, Weight::Bold);
    }
}
