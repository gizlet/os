//! Draws the launcher's state. Only animation state lives here; every decision is in `app`.

mod art;
mod audio_test;
mod carousel;
mod chrome;
mod diagnostics;
mod display_test;
pub mod glyphs;
mod home;
mod library_grid;
#[cfg(unix)]
mod now_playing;
mod overlays;
mod panels;
mod scene;
mod settings;
mod store;
mod test;
mod tile;
mod welcome;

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
        Some(owned)
    }
}

/// Decodes an image into lossless RGBA8, scaled proportionally to at most 640 px
/// on Gizlet OS (960 px on desktop). Cropping, rounded corners, and reading scrim
/// run on the GPU via [`art::FrameShader`] so one GPU texture serves Featured covers,
/// Detail headers, Screenshot thumbnails, and the Fullscreen viewer with zero CPU `powf`.
fn prepare_frame(path: &Path) -> Option<Image> {
    let c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut owned = Image(ffi::LoadImage(c.as_ptr()));
        let image = &mut owned.0;
        if !ffi::IsImageValid(*image) || image.width < 2 || image.height < 2 {
            return None;
        }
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
        Some(owned)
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct SettingsItemsKey {
    revision: u64,
    apps_revision: u64,
    category: crate::app::Category,
    lang: gizlet_launcher::settings::Language,
    kids: bool,
    /// Minute bucket for `Category::Time` so live clock rollover invalidates automatically.
    time_minute: Option<(u32, u32, u32, u32)>,
}

#[derive(Default)]
struct SettingsItemsCache {
    key: Option<SettingsItemsKey>,
    items: Vec<crate::app::Item>,
}

impl SettingsItemsCache {
    fn ensure(&mut self, app: &App, cat: crate::app::Category) {
        let time_minute = (cat == crate::app::Category::Time).then(|| {
            let now = crate::clock::now();
            (now.month, now.day, now.hour, now.minute)
        });
        let key = SettingsItemsKey {
            revision: app.revision,
            apps_revision: app.apps_revision,
            category: cat,
            lang: app.lang(),
            kids: app.kids,
            time_minute,
        };
        if self.key != Some(key) {
            self.items = app.settings_items(cat);
            self.key = Some(key);
        }
    }
}

#[derive(Default)]
pub struct Ui {
    settings_scroll: f32,
    categories_scroll: f32,
    audio_scroll: f32,
    diag_scroll: f32,
    settings_items_cache: SettingsItemsCache,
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
    /// How far `Page::Library` / `Page::Services` 4-column grid is scrolled down: `(target, current)`.
    library_grid_y: (f32, f32),
    /// Last rendered `(Page, PlatformFilter, active_tag)` for grid view switch detection.
    library_view: Option<(Page, crate::app::PlatformFilter, Option<&'static str>)>,
    /// Slide-out animation progress (`0.0..=1.0`) of the `X` Tag filter drawer.
    tag_drawer_t: f32,
    /// Vertical scroll offset inside the `X` Tag filter drawer.
    tag_drawer_scroll: f32,
    /// Focused tile anchor in `Page::Library` / `Page::Services` for Hero Morph into details.
    library_grid_anchor: Option<carousel::FocusAnchor>,
    /// How far the Now Playing page's list is scrolled down.
    np_list_y: f32,
    /// The Now Playing cover last looked for, and whether its file is there.
    #[cfg_attr(not(unix), allow(dead_code))]
    np_art: Option<(String, bool)>,
    /// Shared-element Hero Morph transition between 3D carousel and `AppDetails`/`ServiceDetails`.
    hero_morph: Option<HeroMorph>,
    bg: chrome::BackgroundCache,
    carousel: carousel::LibraryCarousel,
    welcome: welcome::WelcomeUi,
    /// Unified async artwork cache (installed icons + Store art).
    art: ArtCache,
    tiles: tile::TileMasks,
    /// The Store tab shown, and since when.
    store_tab: (usize, f64),
    /// The active Store Games/Apps platform filter, and since when.
    store_platform: (crate::app::PlatformFilter, f64),
    /// How far the Store's home is scrolled down: where it is going, and where it is.
    store_y: (f32, f32),
    /// How far Featured's gallery is scrolled across.
    store_x: f32,
    /// `(focused_col, landed_time)` for `Store::Featured` `1.04→1.00` Ken Burns settle (`0.34 s`).
    featured_landed: (Option<usize>, f64),
    /// Cached description wrap lines per Featured card.
    featured_wrap_cache: store::FeaturedWrapCache,
    /// True once Frame 0 Home favorite icons have been enqueued for decode.
    home_prefetched: bool,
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
    /// Embedded 14-platform cover & blurred backdrop textures (lazy GPU upload).
    platform_art: glyphs::PlatformArt,
    /// Orthogonal frosted slide-in drawers (`Fn`, `Select`, `X`, `Y`).
    panels: panels::PanelsUi,
    /// Redesigned 3D shelves, grids, and Store hero carousel animation state.
    scene: scene::SceneUi,
    /// Focus-pop tracking for the Switch split-pane Settings screen.
    settings_ui: settings::SettingsUi,
    /// Whether `prepare_frame` captured the underlying page into `Painter`'s backdrop FBO.
    backdrop_ready: bool,
    /// Whether any underlying scroll or ambient aura moved during `prepare_frame`.
    underlying_moving: bool,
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
    #[serde(default)]
    library_grid: (f32, f32),
}

impl Ui {
    pub(super) fn ensure_settings_items(&mut self, app: &App, cat: crate::app::Category) {
        self.settings_items_cache.ensure(app, cat);
    }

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
            library_grid: self.library_grid_y,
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
        self.store_platform = (app.store.active_platform().unwrap_or_default(), 0.0);
        self.detail_y = scroll.detail;
        self.detail_end = scroll.detail_end;
        self.about_top = scroll.about_top;
        self.about_end = scroll.about_end;
        self.shots_span = scroll.shots_span;
        self.links_span = scroll.links_span;
        self.shots_x = scroll.shots.unwrap_or(f32::NAN);
        self.library_grid_y = scroll.library_grid;
        self.tag_drawer_t = 0.0;
        self.tag_drawer_scroll = 0.0;
        match app.page() {
            Page::Home => self.carousel.snap(Page::Home, app.home_tile, app.home_slot_count(), app.depth(), app.time),
            Page::Kids => self.carousel.snap(Page::Kids, app.home_tile, app.kids_apps().len(), app.depth(), app.time),
            Page::Library | Page::Services => {
                self.library_view = Some((app.page(), app.effective_library_platform(), app.active_tag_on(app.page())));
            }
            _ => {}
        }
    }

    pub fn has_pending(&self) -> bool {
        self.art.has_pending() || self.tiles.has_pending() || self.carousel.has_pending() || self.welcome.has_pending()
    }

    /// Pre-uploads fonts, `ShapeAtlas`, `TileMasks`, visible Home icons, and
    /// initial 3D carousel FBOs while `gizlet-splash` animates on `/dev/fb0`
    /// under `GIZLET_DEFER_CRTC=1`, eliminating the post-splash black gap.
    pub fn prewarm_for_boot(&mut self, p: &mut Painter, app: &mut App) {
        self.prepare_frame(p, app, 0.0, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(160);
        while self.has_pending() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.prepare_frame(p, app, 0.0, None);
        }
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
        if !self.home_prefetched {
            self.home_prefetched = true;
            for pkg in app.home_packages().iter().take(crate::app::HOME_RECENT_LIMIT) {
                if let Some((path, stamp)) = pkg.icon_ref() {
                    let _ = self.art.request_icon(path, stamp, true, app.time);
                }
            }
        }
        let featured_sliding = app.page() == Page::Store
            && app.store.shown().is_some_and(|row| row.kind == crate::storefront::RowKind::Featured)
            && {
                let card_w = (p.w - chrome::MARGIN * 2.0).max(1.0);
                let target = app.store.col() as f32 * card_w;
                (self.store_x - target).abs() > 2.0
            };
        self.art.prepare_frame(app.time, featured_sliding);
        let missing = self.art.take_missing_paths();
        if !missing.is_empty() {
            app.store.evict_missing(&missing);
        }
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_art();
        }
        prewarm_visible_text(p, app, &self.carousel, &mut self.settings_items_cache);
        p.begin_frame();
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_font();
        }
        self.tiles.prepare_frame();
        if app.page() == Page::Welcome {
            self.welcome.prepare_frame(p, app, dt);
        }
        if app.page() == Page::ButtonTest {
            test::prepare_frame(p);
        }
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_tile();
        }
        self.panels.tick(app, (p.h - chrome::TOP_H).max(1.0), dt);
        scene::prepare_shelf_cards(self, p, app, dt);
        if let Some(t) = timer {
            t.mark_prepare_carousel(0);
        }
        let use_backdrop = (uses_top_bar(app.page()) || self.panels.cover() > 0.002)
            && !store::fullscreen_viewer_open(app)
            && !app.remote.qr;
        if use_backdrop {
            let before = (self.categories_scroll, self.settings_scroll, self.detail_y, self.store_y.1, self.np_list_y);
            if p.begin_backdrop(None) {
                let aura = self.draw_underlying(p, app, dt);
                p.end_backdrop();
                self.backdrop_ready = true;
                self.underlying_moving = aura
                    || before != (self.categories_scroll, self.settings_scroll, self.detail_y, self.store_y.1, self.np_list_y);
            } else {
                self.backdrop_ready = false;
                self.underlying_moving = false;
            }
        } else {
            self.backdrop_ready = false;
            self.underlying_moving = false;
        }
    }

    fn draw_underlying(&mut self, p: &mut Painter, app: &App, dt: f32) -> bool {
        let page = app.page();
        let aura = if matches!(
            page,
            Page::Home | Page::Library | Page::Services | Page::Power | Page::Store | Page::Kids
        ) {
            scene::draw_backdrop(self, p, app, dt)
        } else if page == Page::NowPlaying {
            false
        } else {
            self.bg.draw(p, app, dt)
        };
        match page {
            Page::Home | Page::Library | Page::Services | Page::Power | Page::Store | Page::Kids => {
                scene::draw_page(self, p, app, dt);
            }
            Page::Settings | Page::RuntimeDetails => settings::draw(self, p, app, dt),
            Page::ServiceDetails | Page::AppDetails | Page::ProfileDetails | Page::BtRemoteConfig => {
                settings::details(self, p, app, dt);
            }
            Page::StoreDetail => store::detail(self, p, app, dt),
            Page::StoreSearch => store::search(self, p, app, dt),
            #[cfg(unix)]
            Page::NowPlaying => now_playing::draw(self, p, app, dt),
            #[cfg(not(unix))]
            Page::NowPlaying => {}
            _ => {}
        }
        aura
    }

    /// Draws the frame. Returns true while something eases toward a new
    /// layout (the shelf, the settings list, a focus pop, ambient aura, or a page fade),
    /// so the caller keeps drawing every frame until it settles to 0 FPS idle sleep.
    pub fn draw(&mut self, p: &mut Painter, app: &App, pad: &RawPad, dt: f32) -> bool {
        let before = (
            self.shelf_x,
            self.dock_yield,
            self.dock_lifts,
            (self.library_grid_y.1, self.tag_drawer_t, self.tag_drawer_scroll),
            (self.categories_scroll, self.settings_scroll, self.audio_scroll, self.diag_scroll),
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
            // Trigger Hero Morph when opening AppDetails/ServiceDetails from Home/Kids carousel
            // or Library/Services 4-column grid, or shrinking back on B.
            let is_source = |pg: Page| carousel::page_card_kind(pg).is_some() || matches!(pg, Page::Library | Page::Services);
            let anchor_for = |pg: Page, this: &Ui| {
                if matches!(pg, Page::Library | Page::Services) {
                    this.library_grid_anchor
                } else {
                    this.carousel.focus_anchor
                }
            };
            let to_details = matches!(new_page, Page::AppDetails | Page::ServiceDetails);
            let from_details = matches!(prev_page, Some(Page::AppDetails | Page::ServiceDetails));
            if let Some(prev) = prev_page.filter(|&pg| is_source(pg) && to_details && key.1 > prev_depth) {
                if let Some(anchor) = anchor_for(prev, self) {
                    self.hero_morph = Some(HeroMorph { anchor, started: app.time, closing: false });
                }
            } else if from_details && is_source(new_page) && key.1 < prev_depth {
                if let Some(anchor) = anchor_for(new_page, self) {
                    self.hero_morph = Some(HeroMorph { anchor, started: app.time, closing: true });
                }
            } else {
                self.hero_morph = None;
            }

            // Skip duplicate full-screen fade when opening a carousel (has its own ENTRANCE_FADE)
            // or when Hero Morph drives the transition.
            let to_carousel = carousel::page_card_kind(new_page).is_some();
            let skip_fade = prev_page.is_none() || to_carousel || self.hero_morph.is_some();
            self.page_since = if skip_fade { 1.0 } else { 0.0 };
            self.settings_scroll = 0.0;
            self.audio_scroll = 0.0;
            self.diag_scroll = 0.0;
            if matches!(new_page, Page::Library | Page::Services) && key.1 > prev_depth {
                self.library_grid_y = (0.0, 0.0);
                self.tag_drawer_t = 0.0;
                self.tag_drawer_scroll = 0.0;
            }
            self.page_key = key;
            store::opened(self, app, new_page);
            if self.expand.is_some() {
                self.page_since = 1.0;
            }
        } else {
            self.page_since += dt;
        }

        let skip_bg = store::fullscreen_viewer_open(app) || matches!(app.page(), Page::DisplayTest | Page::Welcome);
        let kb_clip = overlays::keyboard_opaque_top(p, app);
        if let Some(top) = kb_clip {
            p.push_clip(rayui::geom::Rect::new(0.0, 0.0, p.w, top));
        }

        let mut aura_moving = false;
        let used_backdrop = std::mem::take(&mut self.backdrop_ready);
        if used_backdrop {
            let cover = self.panels.cover();
            p.backdrop(cover, glyphs::veil(p, 0.35 * cover));
            if let Some(cap) = scene::caption_for(app) {
                chrome::draw_band(p, &cap, 1.0 - cover);
            }
            self.panels.draw(p, app);
            if uses_top_bar(app.page()) {
                chrome::draw_top_bar(p, app);
            }
        } else {
            aura_moving = if skip_bg { false } else { self.bg.draw(p, app, dt) };
            match app.page() {
                Page::Welcome => self.welcome.draw(p, app),
                Page::Home | Page::Library | Page::Services | Page::Power | Page::Store | Page::Kids => {
                    scene::draw_page(self, p, app, dt);
                    if let Some(cap) = scene::caption_for(app) {
                        chrome::draw_band(p, &cap, 1.0 - self.panels.cover());
                    }
                    self.panels.draw(p, app);
                    chrome::draw_top_bar(p, app);
                }
                Page::ServiceDetails | Page::AppDetails | Page::ProfileDetails | Page::BtRemoteConfig => {
                    settings::details(self, p, app, dt);
                    chrome::draw_top_bar(p, app);
                }
                Page::Settings | Page::RuntimeDetails => {
                    settings::draw(self, p, app, dt);
                    if !app.remote.qr {
                        chrome::draw_top_bar(p, app);
                    }
                }
                Page::ButtonTest => test::draw(p, app, pad),
                Page::DisplayTest => display_test::draw(p, app, dt),
                Page::AudioTest => audio_test::draw(self, p, app, dt),
                Page::Diagnostics => diagnostics::draw(self, p, app, dt),
                Page::StoreDetail => store::detail(self, p, app, dt),
                Page::StoreSearch => store::search(self, p, app, dt),
                #[cfg(unix)]
                Page::NowPlaying => now_playing::draw(self, p, app, dt),
                #[cfg(not(unix))]
                Page::NowPlaying => {}
            }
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
        if app.bt_guided.is_some() {
            overlays::bt_guided(p, app);
        }
        if app.bt_passkey.is_some() {
            overlays::bt_passkey(p, app);
        }
        if app.bt_learn.is_some() {
            overlays::bt_learn(p, app);
        }
        if app.keyboard.is_some() {
            overlays::keyboard(p, app);
        }

        before
            != (
                self.shelf_x,
                self.dock_yield,
                self.dock_lifts,
                (self.library_grid_y.1, self.tag_drawer_t, self.tag_drawer_scroll),
                (self.categories_scroll, self.settings_scroll, self.audio_scroll, self.diag_scroll),
                self.detail_y,
                self.store_y.1,
                self.store_x,
                self.shots_x.to_bits(),
                self.np_list_y,
            )
            || app.page() == Page::Welcome
            || aura_moving
            || std::mem::take(&mut self.underlying_moving)
            || self.panels.moving()
            || self.scene.moving(app.time, app.page(), app)
            || (matches!(app.page(), Page::Settings | Page::RuntimeDetails) && self.settings_ui.moving(app.time))
            || (app.now_playing_is_playing()
                && (app.page() == Page::NowPlaying
                    || matches!(app.redesign.drawer, crate::app::Drawer::Nav | crate::app::Drawer::Quick)))
            || hero_moving
            || launch_t > 0.0
            || self.carousel.moving(app.page(), app.time, &p.theme)
            || self.art.animating(app.time)
            || store::expanding(self, app)
            || store::ken_burns_moving(self, app)
            || app.time - self.store_tab.1 < 0.3
            || (app.page() == Page::Store && app.time - self.store_platform.1 < 0.22)
            || self.page_since < 0.2
            || self.button_pop.moving()
            || self.tile_pop.moving()
            || self.list_pop.moving()
            || (app.tag_drawer_open && app.store.checking)
    }
}

fn uses_top_bar(page: Page) -> bool {
    matches!(
        page,
        Page::Home
            | Page::Library
            | Page::Services
            | Page::Power
            | Page::Store
            | Page::Settings
            | Page::RuntimeDetails
            | Page::NowPlaying
            | Page::Kids
            | Page::AppDetails
            | Page::ServiceDetails
            | Page::StoreDetail
            | Page::StoreSearch
            | Page::ProfileDetails
            | Page::BtRemoteConfig
    )
}

/// Ensures text visible on the active page, overlays, dialogs, keyboard, and toasts
/// is queued into the exact `(Weight, bucket_px)` font buckets before `Painter::begin_frame()`.
fn prewarm_visible_text(
    p: &mut Painter,
    app: &App,
    carousel: &carousel::LibraryCarousel,
    settings_cache: &mut SettingsItemsCache,
) {
    let lang = app.lang_code();
    if uses_top_bar(app.page()) {
        p.prewarm_text(&app.top_bar_title(), glyphs::LABEL, Weight::Bold);
        p.prewarm_text("0123456789:% ·AMP", glyphs::LABEL, Weight::Regular);
        p.prewarm_text("0123456789:ABXYSelectFn", glyphs::KEY, Weight::Bold);
        p.prewarm_text("0123456789%", glyphs::SMALL, Weight::Bold);
        p.prewarm_text("0123456789%", glyphs::CAPTION, Weight::Bold);
        p.prewarm_text("0123456789%", glyphs::LABEL, Weight::Bold);
    }
    if let Some(cap) = scene::caption_for(app) {
        p.prewarm_text(&cap.title, glyphs::HEADLINE, Weight::Bold);
        p.prewarm_text(&cap.meta, glyphs::LABEL, Weight::Regular);
    }
    if app.home_on_platform_picker() || (app.page() == Page::Store && app.store.on_platform_picker()) {
        for pl in crate::assets::PLATFORMS {
            let n = pl.display_name(app.lang());
            p.prewarm_text(n, glyphs::HEADLINE, Weight::Bold);
            p.prewarm_text(n, glyphs::LABEL, Weight::Bold);
        }
    }
    match app.page() {
        Page::Welcome => welcome::prewarm_text(p),
        Page::Home => {
            p.prewarm_text(app.t(T::Recent), 21.0, Weight::Bold);
            if app.home_has_view_all() {
                p.prewarm_text(app.t(T::ViewAll), 32.0, Weight::Display);
                p.prewarm_text(&T::AllLibrary.fmt(app.lang(), &[&app.home_packages().len().to_string()]), 18.0, Weight::Bold);
                p.prewarm_text(&T::ViewAllCaption.fmt(app.lang(), &[&app.home_packages().len().to_string()]), 18.0, Weight::Regular);
            }
            for idx in carousel.visible_indices(app) {
                if let Some(pkg) = app.home_package_at(idx) {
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
        Page::Library | Page::Services => library_grid::prewarm(p, app),
        Page::Settings | Page::RuntimeDetails => {
            p.prewarm_text(app.t(T::Settings), 34.0, Weight::Display);
            for cat in crate::app::Category::ALL {
                p.prewarm_text(app.t(cat.title()), glyphs::CAPTION, Weight::Regular);
                p.prewarm_text(app.t(cat.title()), glyphs::CAPTION, Weight::Bold);
            }
            let cat = app.focused_category();
            settings_cache.ensure(app, cat);
            for item in settings_cache.items.iter().take(24) {
                p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Regular);
                p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Bold);
            }
        }
        Page::AppDetails | Page::ServiceDetails | Page::ProfileDetails | Page::BtRemoteConfig => {
            for item in app.detail_items().iter().take(20) {
                p.prewarm_text(&item.label, 24.0, Weight::Regular);
                p.prewarm_text(&item.label, 24.0, Weight::Bold);
            }
        }
        Page::Store => {
            p.prewarm_text(app.t(T::Store), 34.0, Weight::Display);
            for plat in crate::app::PlatformFilter::ALL {
                p.prewarm_text(app.t(plat.label()), 18.0, Weight::Bold);
            }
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
            p.prewarm_text(app.t(T::ButtonTestRumble), 18.0, Weight::Bold);
            p.prewarm_text(app.t(T::ButtonTestLed), 18.0, Weight::Bold);
            for mode in crate::app::RumbleMode::ALL {
                p.prewarm_text(app.t(mode.label()), 15.0, Weight::Bold);
            }
            for pat in crate::app::LedTestPattern::ALL {
                p.prewarm_text(app.t(pat.label()), 15.0, Weight::Bold);
            }
        }
        Page::DisplayTest => {
            for pat in crate::app::DisplayPattern::ALL {
                p.prewarm_text(app.t(pat.label()), 20.0, Weight::Display);
            }
        }
        Page::AudioTest => {
            p.prewarm_text(app.t(T::AudioTestTitle), 34.0, Weight::Display);
            for &pat in gizlet_launcher::diagnostics::audio::TestPattern::ALL {
                p.prewarm_text(app.t(crate::app::audio_test::pattern_label(pat)), 17.0, Weight::Bold);
            }
        }
        Page::Diagnostics => {
            p.prewarm_text(app.t(T::HardwareDiagnosticsTitle), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::DiagReportTitle), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::DiagViewReport), 21.0, Weight::Bold);
            p.prewarm_text(app.t(T::DiagExportSnapshot), 21.0, Weight::Bold);
            for &tab in gizlet_launcher::diagnostics::report::ReportTab::ALL {
                p.prewarm_text(app.t(crate::app::diagnostics::report_tab_label(tab)), 18.0, Weight::Bold);
            }
            for &jump in crate::app::DiagQuickJump::ALL {
                p.prewarm_text(app.t(jump.label()), 21.0, Weight::Bold);
            }
        }
        Page::NowPlaying => {
            p.prewarm_text(app.t(T::NowPlaying), 34.0, Weight::Display);
        }
        Page::Power => {
            for (_, title, _, _) in crate::app::POWER_TILES {
                p.prewarm_text(app.t(title), glyphs::BODY, Weight::Bold);
            }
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
    if let Some(pk) = &app.bt_passkey {
        p.prewarm_text(app.t(T::BtPasskeyTitle), 26.0, Weight::Display);
        p.prewarm_text(&pk.device_name, 20.0, Weight::Regular);
        p.prewarm_text(&pk.passkey, 38.0, Weight::Display);
        p.prewarm_text(app.t(T::BtPasskeyWaiting), 20.0, Weight::Regular);
    }
    if let Some(g) = &app.bt_guided {
        p.prewarm_text(app.t(T::BtGuidedTitle), 26.0, Weight::Display);
        p.prewarm_text(app.t(T::BtGuidedHint), 20.0, Weight::Regular);
        for d in &g.devices {
            p.prewarm_text(&d.name, 22.0, Weight::Bold);
        }
    }
    if let Some(learn) = &app.bt_learn {
        p.prewarm_text(&T::BtLearnTitle.fmt(app.lang(), &[&learn.slot_label]), 25.0, Weight::Display);
        p.prewarm_text(&learn.device_name, 18.0, Weight::Regular);
        if let Some(cap) = &learn.captured {
            p.prewarm_text(&format!("{} ({}) 0123456789abcdef scan x", cap.name, cap.code), 23.0, Weight::Display);
        }
    }
    for toast in &app.toasts {
        p.prewarm_text(&toast.text, 23.0, Weight::Regular);
    }
}
