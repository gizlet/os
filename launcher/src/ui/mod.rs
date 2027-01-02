//! Draws the launcher's state. Only animation state lives here; every decision is in `app`.

mod art;
pub(crate) use art::{predecode_local_icons, PredecodedIcon};
mod audio_test;
mod carousel;
mod chrome;
mod dense_list;
mod diagnostics;
mod display_test;
pub mod glyphs;
mod home;
mod ime;
mod library_grid;
#[cfg(unix)]
mod now_playing;
mod overlays;
mod panels;
mod roms;
mod scene;
mod screenshots;
mod settings;
mod store;
mod store_community;
mod test;
mod tile;
mod video;
mod welcome;

use crate::app::{App, HomeButton, Page};
use crate::frame_log::FrameTimer;
use crate::i18n::T;
use crate::input::RawPad;
use crate::theme;
use art::{ArtCache, Shape};
use gizlet_packages::apps;
use rayui::ffi;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::ffi::CString;
use std::hash::{Hash, Hasher};
use std::path::Path;

const CONTENT_TRANSITION_SEC: f32 = 0.16;

/// Single-row fields can contain multi-line manifest text. rayui measures the
/// widest line, so flatten line breaks before deciding whether the row fits.
fn fit_line<'a>(
    m: &mut dyn rayui::paint::Measure,
    text: &'a str,
    width: f32,
    size: f32,
    weight: Weight,
) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let line = if text.contains(['\r', '\n']) {
        Cow::Owned(text.split_whitespace().collect::<Vec<_>>().join(" "))
    } else {
        Cow::Borrowed(text)
    };
    if m.text_width(&line, size, weight) <= width {
        line
    } else if m.text_width("…", size, weight) > width {
        Cow::Borrowed("")
    } else {
        Cow::Owned(rayui::paint::fit(m, &line, width, size, weight))
    }
}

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

pub(super) fn quantized_frame_max_dim(phys_w: u32) -> u32 {
    if phys_w <= 680 {
        640
    } else if phys_w <= 820 {
        768
    } else {
        1024
    }
}

/// Decodes an image into lossless RGBA8, scaled proportionally to the quantized
/// display width bucket (`640` / `768` / `1024`). Cropping, rounded corners, and reading scrim
/// run on the GPU via [`art::FrameShader`] so one GPU texture serves Featured covers,
/// Detail headers, Screenshot thumbnails, and the Fullscreen viewer with zero CPU `powf`.
fn prepare_frame(path: &Path, max_dim: u32) -> Option<Image> {
    let c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    unsafe { finish_frame_image(Image(ffi::LoadImage(c.as_ptr())), max_dim) }
}

fn prepare_frame_from_memory(ext: &str, bytes: &[u8], max_dim: u32) -> Option<Image> {
    let cext = CString::new(ext).ok()?;
    let len = i32::try_from(bytes.len()).ok()?;
    if len <= 0 {
        return None;
    }
    unsafe {
        finish_frame_image(
            Image(ffi::LoadImageFromMemory(cext.as_ptr(), bytes.as_ptr(), len)),
            max_dim,
        )
    }
}

unsafe fn finish_frame_image(mut owned: Image, max_dim: u32) -> Option<Image> {
    let image = &mut owned.0;
    if !ffi::IsImageValid(*image) || image.width < 2 || image.height < 2 {
        return None;
    }
    let max_dim = max_dim as f32;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Predictable advances for geometry tests without a GL context.
    pub(super) struct TestMeasure;

    impl rayui::paint::Measure for TestMeasure {
        fn text_width(&mut self, text: &str, size: f32, _: Weight) -> f32 {
            text.chars().map(|ch| size * if ch.is_ascii() { 0.4 } else { 0.76 }).sum()
        }
    }

    #[test]
    fn fitted_fields_stay_on_one_line_even_with_manifest_newlines() {
        assert_eq!(fit_line(&mut TestMeasure, "游戏\r\n\nPart 2", 180.0, 20.0, Weight::Bold), "游戏 Part 2");
        assert_eq!(fit_line(&mut TestMeasure, "游戏", 6.0, 20.0, Weight::Bold), "");
        assert_eq!(fit_line(&mut TestMeasure, "游戏镜像", 32.0, 20.0, Weight::Bold), "游…");
    }

    #[test]
    fn missing_rom_keeps_the_action_ahead_of_the_name_in_shelf_and_grid() {
        use crate::app::HomeView;
        use gizlet_base::settings::Language;
        let prefix = std::env::temp_dir().join(format!("gizlet-caption-{}", std::process::id()));
        let id = "dev.example.pocket";
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let slot = "PSP 游戏镜像（ISO/CSO）".repeat(4);
        let manifest = serde_json::json!({
            "schema": 5, "kind": "app", "id": id, "name": "Test", "version": "1.0.0",
            "runtime": 1, "target": apps::device_target(), "tier": "lite", "entry": "rom/game.iso",
            "assets": [{"name": "rom", "title": slot, "kind": "dir", "mount": "data",
                        "download": true, "required": true, "size": 1024,
                        "sha256": "0000000000000000000000000000000000000000000000000000000000000000"}]
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        for (lang, view, kids, swap, action) in [
            (Language::ZhCn, HomeView::Shelf, false, false, "A 详情绑定 · Start 扫描"),
            (Language::En, HomeView::All, false, true, "B Bind in Details · Start Scan"),
            (Language::ZhCn, HomeView::Shelf, true, false, "请家长添加"),
            (Language::En, HomeView::Shelf, true, true, "Ask a parent to add"),
        ] {
            app.kids = kids;
            app.settings.language = lang;
            app.redesign.home_view = view;
            app.swap_ab_hints = swap;
            let cap = scene::caption_for(&app).unwrap();
            assert_eq!(cap.status.unwrap(), (T::BadgeMissingAsset.get(lang).into(), glyphs::RED));
            assert!(cap.meta.ends_with(&slot));
            let meta = fit_line(&mut TestMeasure, &cap.meta, 450.0, glyphs::LABEL, Weight::Regular);
            assert!(meta.starts_with(action) && meta.ends_with('…'), "{meta}");

            // Kids launches with the mapped confirm button. My Pocket always uses Start.
            app.dropped_gzl_missing_runtime.insert(id.into(), vec!["test-runtime".into()]);
            let retry = scene::caption_for(&app).unwrap();
            let key = if kids { if swap { "B" } else { "A" } } else { "Start" };
            assert_eq!(retry.meta, T::HomeUnpackMissingRuntimeHint.fmt(lang, &[key]));
            app.dropped_gzl_missing_runtime.remove(id);
        }
        drop(app);
        let _ = std::fs::remove_dir_all(prefix);
    }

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

    #[test]
    fn prewarm_home_handles_pending_downloads_and_past_end_focus_without_panicking() {
        use crate::app::{HomeView, Page};
        use gizlet_packages::apps::Kind;
        use gizlet_packages::store_jobs::Job;
        use rayui::platform::fonts::Fonts;
        use rayui::theme::Theme;

        let prefix = std::env::temp_dir().join(format!("gizlet-ui-prewarm-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let mut app = App::with_prefix(prefix.clone(), None);
        app.apps.clear();
        let mk_job = |id: &str, name: &str| Job {
            repo: format!("github.com/gizlet/{id}"),
            id: id.into(),
            name: name.into(),
            removing: false,
            can_cancel: true,
            cancelling: false,
            progress: None,
            switching: None,
            kind: Some(Kind::App),
            unpacking: false,
        };
        app.store.job = Some(mk_job("io.gizlet.a", "Alpha"));
        app.store.queue = vec![mk_job("io.gizlet.b", "Beta"), mk_job("io.gizlet.c", "Gamma")];
        app.go_module(crate::app::NavModule::Home, -1.0);
        assert_eq!(app.page(), Page::Home);

        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        let mut settings_cache = SettingsItemsCache::default();
        let mut prewarm_seen = (None, HashSet::new());

        // Shelf with 0 installed apps, 3 queued downloads, focus on View All (index 3) or beyond.
        app.redesign.home_view = HomeView::Shelf;
        app.home_tile = 3;
        prewarm_visible_text(&mut p, &app, &mut settings_cache, &mut prewarm_seen);
        app.home_tile = 99;
        prewarm_visible_text(&mut p, &app, &mut settings_cache, &mut prewarm_seen);

        // Grid with 0 installed apps, 3 queued downloads, focus on last item or beyond.
        app.redesign.home_view = HomeView::All;
        app.redesign.home_grid_sel = 2;
        prewarm_visible_text(&mut p, &app, &mut settings_cache, &mut prewarm_seen);
        app.redesign.home_grid_sel = 99;
        prewarm_visible_text(&mut p, &app, &mut settings_cache, &mut prewarm_seen);

        let _ = std::fs::remove_dir_all(prefix);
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

    /// Non-mutating check for `prepare_frame` backdrop caching (does not consume `drawn`).
    fn is_active(&self) -> bool {
        self.drawn && self.since < 0.22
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
    lang: gizlet_base::settings::Language,
    kids: bool,
    /// Date/minute bucket for `Category::Time` so live clock rollover invalidates automatically.
    time_minute: Option<(i32, u32, u32, u32, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SettingsLayoutKey {
    card_w_bits: u32,
    is_detail: bool,
    standalone_hints_row: bool,
    scale_bits: u32,
    dpi_bits: u32,
    font_gen: u64,
}

#[derive(Default)]
struct SettingsItemsCache {
    key: Option<SettingsItemsKey>,
    items: Vec<crate::app::Item>,
    layout_key: Option<SettingsLayoutKey>,
    layouts: Vec<settings::SplitRowLayout>,
    right_total: f32,
}

impl SettingsItemsCache {
    fn ensure(&mut self, app: &App, cat: crate::app::Category) {
        let time_minute = (cat == crate::app::Category::Time).then(|| {
            let now = gizlet_base::clock::now();
            (now.year, now.month, now.day, now.hour, now.minute)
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
            self.layout_key = None;
        }
    }

    pub(super) fn ensure_layouts(
        &mut self,
        p: &mut Painter,
        app: &App,
        card_w: f32,
        is_detail: bool,
        standalone_hints_row: bool,
    ) {
        let lkey = SettingsLayoutKey {
            card_w_bits: card_w.to_bits(),
            is_detail,
            standalone_hints_row,
            scale_bits: p.scale.to_bits(),
            dpi_bits: p.dpi.to_bits(),
            font_gen: p.fonts.generation(),
        };
        if self.layout_key != Some(lkey) {
            let (layouts, total) =
                settings::compute_split_layouts(p, app, &self.items, card_w, is_detail, standalone_hints_row);
            self.layouts = layouts;
            self.right_total = total;
            self.layout_key = Some(lkey);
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
    community_pop: Pop,
    comments_pop: Pop,
    sheet_pop: Pop,
    page_key: (Option<Page>, usize),
    page_since: f32,
    /// True when the active page transition moved between two top-bar pages so
    /// the 44 px top bar stays persistent while only `TOP_H..p.h` animates.
    page_transition_content_only: bool,
    /// Horizontal slide direction (`-1.0` from left, `+1.0` from right, `0.0` fade only).
    page_transition_dir: f32,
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
    /// Last seen `app.now_playing.source_seq` so switching sources resets `np_list_y`.
    np_source_seq: u64,
    /// The Now Playing cover last looked for, and whether its file is there.
    #[cfg_attr(not(unix), allow(dead_code))]
    np_art: Option<(String, bool)>,
    /// Shared-element Hero Morph transition between 3D carousel and `AppDetails`/`ServiceDetails`.
    hero_morph: Option<HeroMorph>,
    bg: chrome::BackgroundCache,
    welcome: welcome::WelcomeUi,
    /// Unified async artwork cache (installed icons + Store art).
    art: ArtCache,
    /// Active Store detail MP4 preview video decoder and GPU texture.
    video: video::VideoPlayer,
    /// Staggered large-title prewarm tracker `(language, set of (kind, text_hash))`.
    prewarm_seen: (Option<gizlet_base::settings::Language>, HashSet<(u8, u64)>),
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
    /// Where the open Store page's interactive community strip begins and ends, unscrolled.
    community_span: (f32, f32),
    /// Where the open Store page's comments teaser begins and ends, unscrolled.
    teaser_span: (f32, f32),
    /// Vertical scroll offset on `Page::StoreComments`.
    comments_scroll: f32,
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
    /// The QR code of the device sign-in's verification URL.
    sign_in_qr: Option<crate::qr::Qr>,
    /// Embedded platform cover & blurred backdrop textures (lazy GPU upload).
    platform_art: glyphs::PlatformArt,
    /// Orthogonal frosted slide-in drawers (`Fn`, `Select`, `X`, `Y`).
    panels: panels::PanelsUi,
    /// Redesigned 3D shelves, grids, and Store hero carousel animation state.
    scene: scene::SceneUi,
    /// Focus-pop tracking for the Switch split-pane Settings screen.
    settings_ui: settings::SettingsUi,
    /// Scroll & animation state for `Page::Roms` (`我的 ROM`).
    roms_ui: roms::RomsUi,
    /// Scroll & focus-pop state for `我的口袋 → 截图` (`HomeView::Screenshots`).
    screenshots_ui: screenshots::ScreenshotsUi,
    /// Spring-driven bottom-edge screen indicator for the 44 px top bar.
    top_bar_ind: chrome::TopBarIndicator,
    /// A Home banner or the Store inbox summary was painted in this frame.
    pub notice_visible: bool,
    /// Whether `prepare_frame` captured the underlying page into `Painter`'s backdrop FBO.
    backdrop_ready: bool,
    /// Whether the deferred frosted-glass backdrop GLSL/FBO prewarm has already run.
    backdrop_prewarmed: bool,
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
            Page::Library | Page::Services => {
                self.library_view = Some((app.page(), app.effective_library_platform(), app.active_tag_on(app.page())));
            }
            _ => {}
        }
    }

    pub fn has_pending(&self) -> bool {
        self.art.has_pending()
            || self.platform_art.has_pending()
            || self.scene.has_pending_bakes()
            || self.welcome.has_pending()
    }

    /// Physical screen-pixel `(cx, cy, size)` of the focused Launcher card so the
    /// hardware launch overlay can glide the icon smoothly from its card position.
    pub fn launch_origin_px(&self, p: &Painter, app: &App, phys_w: i32, phys_h: i32) -> Option<(i32, i32, u32)> {
        if phys_w <= 0 || phys_h <= 0 || p.w <= 0.0 || p.h <= 0.0 {
            return None;
        }
        let (cx_lu, cy_lu, size_lu) = match app.page() {
            Page::Home if app.redesign.home_view == crate::app::HomeView::Shelf => {
                scene::shelf_focus_origin(p)
            }
            Page::Kids => scene::shelf_focus_origin(p),
            Page::Library | Page::Services => {
                let anchor = self.library_grid_anchor?;
                (
                    anchor.rect.0 + anchor.rect.2 * 0.5,
                    anchor.rect.1 + anchor.rect.3 * 0.5,
                    anchor.rect.2.min(anchor.rect.3),
                )
            }
            _ => return None,
        };
        let sx = phys_w as f32 / p.w;
        let sy = phys_h as f32 / p.h;
        let cx = (cx_lu * sx).round().clamp(-4096.0, 8192.0) as i32;
        let cy = (cy_lu * sy).round().clamp(-4096.0, 8192.0) as i32;
        let size = (size_lu * sx.min(sy)).round().clamp(1.0, 2048.0) as u32;
        Some((cx, cy, size))
    }

    /// Uploads local icons decoded on CPU in parallel with `InitWindow()`.
    pub fn install_predecoded_icons(&mut self, items: Vec<art::PredecodedIcon>, now: f64) {
        self.art.install_predecoded_icons(items, now);
    }

    /// Pre-loads core seeded font buckets from `.r8` disk cache (no-op when already
    /// installed from parallel CPU pre-init). Backdrop frosted-glass shader compilation
    /// is deferred to [`Self::prewarm_backdrop_deferred`] after Frame 2 so cold starts
    /// present Frame 0 without compiling 4 blur shaders up front.
    pub fn prewarm_startup(&mut self, p: &mut Painter) {
        for size in [glyphs::SMALL, glyphs::CAPTION] {
            for weight in [Weight::Regular, Weight::Bold] {
                p.prewarm_text("0123456789:ABXY", size, weight);
            }
        }
    }

    /// Compiles frosted-glass `Backdrop` GLSL shaders and allocates blur FBOs once
    /// after Frame 0 has already presented so the first drawer/overlay open stays instant.
    pub fn prewarm_backdrop_deferred(&mut self, p: &mut Painter) {
        if self.backdrop_prewarmed {
            return;
        }
        self.backdrop_prewarmed = true;
        p.begin_frame();
        if p.begin_backdrop(None) {
            p.end_backdrop();
            p.clear_backdrop();
        }
    }

    /// Pre-uploads fonts, `ShapeAtlas`, visible Home icons, backdrop shaders, and
    /// initial 3D carousel FBOs while `gizlet-splash` animates on `/dev/fb0`
    /// under `GIZLET_DEFER_CRTC=1`, eliminating the post-splash black gap.
    pub fn prewarm_for_boot(&mut self, p: &mut Painter, app: &mut App) {
        self.prewarm_startup(p);
        self.prewarm_backdrop_deferred(p);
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
        self.art.frame_max_dim = quantized_frame_max_dim((p.w * p.scale * p.dpi).round() as u32);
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
            for item in app.home_shelf_items() {
                if let crate::app::HomeItem::Installed(pkg) = item {
                    if let Some((path, stamp)) = pkg.icon_ref() {
                        let _ = self.art.request_icon(path, stamp, true, app.time);
                    }
                }
            }
        }
        // Platform covers decode on a worker; start it once the first screen has settled,
        // so Home's and the Store's platform pickers find them ready.
        if app.time > 3.0 {
            self.platform_art.prefetch(&[], &[]);
        }
        let page_sliding = self.page_key.0.is_some_and(|prev| {
            prev != app.page() && uses_top_bar(prev) && uses_top_bar(app.page())
        }) || (self.page_transition_content_only && self.page_since < CONTENT_TRANSITION_SEC);
        let defer_art = page_sliding
            || (app.page() == Page::Store && self.scene.store_scrolling())
            || (app.page() == Page::Roms && self.roms_ui.scrolling())
            || (app.page() == Page::Home && self.screenshots_ui.scrolling());
        for path in app.drain_screenshot_evictions() {
            self.art.evict_path(&path);
        }
        for path in app.drain_rom_cover_evictions() {
            self.art.evict_path(&path);
            self.art.clear_local_tombstone(&path);
        }
        self.art.prepare_frame(app.time, defer_art);
        let allow_video = matches!(app.page(), Page::StoreDetail | Page::Roms | Page::AppDetails)
            && (app.rom_video_fullscreen_open()
                || app.page() == Page::StoreDetail
                || (app.redesign.drawer == crate::app::Drawer::None
                    && app.dialog.is_none()
                    && app.keyboard.is_none()));
        if !allow_video {
            self.video.stop();
        } else {
            self.video.prepare_frame();
            if app.page() == Page::StoreDetail {
                if let Some(missing) = self.video.take_missing_path() {
                    app.store.evict_missing_video(&missing);
                }
            }
        }
        let missing = self.art.take_missing_paths();
        if !missing.is_empty() {
            let _ = app.store.evict_missing(&missing);
        }
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_art();
        }
        prewarm_visible_text(p, app, &mut self.settings_items_cache, &mut self.prewarm_seen);
        p.begin_frame();
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_font();
        }
        if app.page() == Page::Welcome {
            self.welcome.prepare_frame(p, app, dt);
        }
        if matches!(app.page(), Page::ButtonTest | Page::UsbGamepad | Page::AppButtonMap) {
            test::prepare_frame(p);
        }
        if let Some(t) = timer.as_deref_mut() {
            t.mark_prepare_tile();
        }
        self.notice_visible = false;
        self.panels.tick(app, (p.h - chrome::TOP_H).max(1.0), dt);
        scene::prepare_shelf_cards(self, p, app, dt);
        if let Some(t) = timer {
            t.mark_prepare_carousel(0);
        }
        let drawer_covering = self.panels.cover() > 0.002;
        let use_backdrop = (drawer_covering || page_needs_backdrop(app))
            && (uses_top_bar(app.page()) || drawer_covering)
            && !store::fullscreen_viewer_open(app)
            && !screenshots::fullscreen_viewer_open(app)
            && !app.rom_video_fullscreen_open()
            && !app.remote.qr
            && !app.sign_in_qr_open()
            && app.keyboard.is_none();
        if use_backdrop {
            let sig = self.backdrop_signature(p, app, drawer_covering);
            let before = (
                self.categories_scroll,
                self.settings_scroll,
                self.roms_ui.sidebar_scroll,
                self.roms_ui.list_scroll,
                self.detail_y,
                self.store_y.1,
                self.np_list_y,
            );
            if p.begin_backdrop(sig) {
                let aura = self.draw_underlying(p, app, dt);
                p.end_backdrop();
                self.backdrop_ready = true;
                self.underlying_moving = aura
                    || before
                        != (
                            self.categories_scroll,
                            self.settings_scroll,
                            self.roms_ui.sidebar_scroll,
                            self.roms_ui.list_scroll,
                            self.detail_y,
                            self.store_y.1,
                            self.np_list_y,
                        );
            } else if p.has_backdrop() {
                self.backdrop_ready = true;
                self.underlying_moving = false;
            } else {
                self.backdrop_ready = false;
                self.underlying_moving = false;
            }
        } else {
            p.clear_backdrop();
            self.backdrop_ready = false;
            self.underlying_moving = false;
        }
    }

    fn backdrop_signature(&self, p: &Painter, app: &App, drawer_covering: bool) -> Option<u64> {
        let page = app.page();
        let active_spinner = matches!(
            page,
            Page::Home
                | Page::Library
                | Page::Roms
            | Page::RomMatchPicker
                | Page::AppDetails
                | Page::Services
                | Page::Store
                | Page::StoreDetail
                | Page::StoreComments
        ) && (app.store.job_spinning()
            || app.has_spinning_unpack()
            || (page == Page::Roms && app.roms.busy())
            || (page == Page::AppDetails && app.roms.provisioning()));
        // When no drawer covers the page, let active underlying animations repaint every frame.
        // While a drawer covers the page, still let short underlying filter/scroll transitions,
        // newly uploaded artwork, or live indeterminate spinners settle before freezing the blur.
        if !drawer_covering {
            let animating = self.underlying_moving
                || self.bg.aura_would_move(&p.theme.colors, app)
                || self.scene.moving(app.time, page, app)
                || dense_list::az_flash_active(app)
                || self.art.animating(app.time)
                || self.video.is_active()
                || store::expanding(self, app)
                || store::ken_burns_moving(self, app)
                || (matches!(page, Page::Store | Page::StoreDetail | Page::StoreComments) && app.store.loading())
                || (page == Page::StoreDetail && app.store_asset_probe_checking())
                || (page == Page::StoreDetail && app.time - app.like_pop_at < 0.45)
                || active_spinner
                || (page == Page::Services && app.services.list.is_none())
                || self.hero_morph.is_some()
                || app.launch_progress() > 0.0
                || self.button_pop.is_active()
                || self.tile_pop.is_active()
                || self.list_pop.is_active()
                || self.community_pop.is_active()
                || self.comments_pop.is_active()
                || self.sheet_pop.is_active();
            if animating {
                return None;
            }
        } else if self.art.animating(app.time)
            || self.scene.moving(app.time, page, app)
            || self.bg.aura_would_move(&p.theme.colors, app)
            || active_spinner
        {
            return None;
        }

        let mut h = DefaultHasher::new();
        let underlying_rev = app.revision.wrapping_sub(app.redesign.drawer_nav_revisions);
        std::mem::discriminant(&app.page()).hash(&mut h);
        app.depth().hash(&mut h);
        underlying_rev.hash(&mut h);
        std::mem::discriminant(&app.settings.theme).hash(&mut h);
        std::mem::discriminant(&app.settings.language).hash(&mut h);
        app.kids.hash(&mut h);
        // While a drawer covers the page, rasterizing drawer labels/blurbs does
        // not alter the underlying page behind the glass, and opening/closing a
        // drawer on an already-backdropped page reuses its cached blur instead of
        // re-running 6 FBO passes just to hide/show a blurred focus ring.
        if !drawer_covering {
            p.fonts.generation().hash(&mut h);
            if !page_needs_backdrop(app) {
                (app.redesign.drawer != crate::app::Drawer::None).hash(&mut h);
            }
        }
        self.art.generation().hash(&mut h);
        (p.w.to_bits(), p.h.to_bits(), p.scale.to_bits(), p.dpi.to_bits()).hash(&mut h);
        self.scene.state_sig().hash(&mut h);
        (
            self.categories_scroll.to_bits(),
            self.settings_scroll.to_bits(),
            self.roms_ui.sidebar_scroll.to_bits(),
            self.roms_ui.list_scroll.to_bits(),
            self.roms_ui.dense_list_y.to_bits(),
            self.detail_y.to_bits(),
            self.comments_scroll.to_bits(),
            self.store_y.1.to_bits(),
            self.shots_x.to_bits(),
            self.np_list_y.to_bits(),
        )
            .hash(&mut h);
        (app.focus.category, app.focus.item, app.focus.in_content).hash(&mut h);
        (app.redesign.quick_list, app.redesign.search.zone).hash(&mut h);
        (
            app.home_tile,
            app.redesign.home_view as u8,
            app.redesign.home_platform,
            app.redesign.home_plat_sel,
            app.redesign.home_grid_sel,
            app.redesign.home_filter.kind,
            app.redesign.home_filter.tags,
            app.redesign.home_filter.sort,
            app.redesign.home_filter.cols,
            app.redesign.services_sel,
            app.redesign.power_sel,
            app.redesign.runtime_detail_id.as_deref(),
        )
            .hash(&mut h);
        (
            app.store.section,
            app.store.store_platform,
            app.store.plat_sel,
            app.store.store_kind,
            app.store.store_tags,
            app.store.store_sel,
            app.store.carousel,
            app.store.is_manual_refreshing(),
            app.store_shows_offline_cover(),
            app.has_network(),
        )
            .hash(&mut h);
        (
            app.redesign.search.home_list_sel,
            app.redesign.search.home_query.as_str(),
            app.redesign.search.store_query.as_str(),
            app.redesign.search.home_input_mode,
            app.redesign.search.store_input_mode,
            app.redesign.search.prefix_mode,
            app.redesign.search.focus_list,
            app.redesign.search.home_az_sort,
            app.redesign.search.store_az_sort,
            app.redesign.top_nav_focused,
            app.redesign.sub_nav_focused,
            app.redesign.drawer == crate::app::Drawer::Search,
        )
            .hash(&mut h);
        (
            app.redesign.search.roms_list_sel,
            app.redesign.search.roms_query.as_str(),
            app.redesign.search.roms_input_mode,
            app.redesign.search.roms_az_sort,
            app.redesign.search.roms_platform.as_deref(),
            app.roms.revision,
        )
            .hash(&mut h);
        (
            app.roms.filter_tags,
            app.roms.cols_pref,
            app.roms.platform_idx,
            app.roms.sidebar_sel,
            app.roms.game_sel,
            app.roms.in_content,
            app.roms.tool_sel,
            app.roms_in_welcome_cover(),
            app.home_shows_welcome_cover(),
        )
            .hash(&mut h);
        Some(h.finish())
    }

    fn draw_underlying_bg(&mut self, p: &mut Painter, app: &App, dt: f32) -> bool {
        let page = app.page();
        if matches!(
            page,
            Page::Home | Page::Library | Page::Services | Page::Power | Page::Store | Page::Kids
        ) {
            scene::draw_backdrop(self, p, app, dt)
        } else if page == Page::NowPlaying {
            false
        } else {
            self.bg.draw(p, app, dt)
        }
    }

    fn draw_underlying_content(&mut self, p: &mut Painter, app: &App, dt: f32) {
        match app.page() {
            Page::Home | Page::Library | Page::Services | Page::Power | Page::Store | Page::Kids => {
                scene::draw_page(self, p, app, dt);
            }
            Page::Roms => roms::draw(self, p, app, dt),
            Page::RomMatchPicker => dense_list::draw_rom_match_picker(self, p, app, dt),
            Page::Settings | Page::RuntimeDetails => settings::draw(self, p, app, dt),
            Page::ServiceDetails | Page::AppDetails | Page::ProfileDetails | Page::BtRemoteConfig | Page::GamepadConfig => {
                settings::details(self, p, app, dt);
            }
            Page::StoreDetail => store::detail(self, p, app, dt),
            Page::StoreComments => store_community::comments(self, p, app, dt),
            Page::StoreSearch => store::search(self, p, app, dt),
            #[cfg(unix)]
            Page::NowPlaying => now_playing::draw(self, p, app, dt),
            #[cfg(not(unix))]
            Page::NowPlaying => {}
            _ => {}
        }
    }

    fn draw_underlying(&mut self, p: &mut Painter, app: &App, dt: f32) -> bool {
        let aura = self.draw_underlying_bg(p, app, dt);
        self.draw_underlying_content(p, app, dt);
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
            (
                self.categories_scroll,
                self.settings_scroll,
                self.roms_ui.sidebar_scroll,
                self.roms_ui.list_scroll,
                self.roms_ui.dense_list_y,
                self.audio_scroll,
                self.diag_scroll,
            ),
            self.detail_y,
            self.comments_scroll,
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
                    None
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

            let skip_fade = prev_page.is_none() || self.hero_morph.is_some();
            self.page_since = if skip_fade { 1.0 } else { 0.0 };
            self.page_transition_content_only = prev_page.is_some_and(uses_top_bar) && uses_top_bar(new_page);
            self.page_transition_dir = if let Some(prev) = prev_page {
                if crate::app::NavModule::from_page(prev) != crate::app::NavModule::from_page(new_page) {
                    if app.redesign.module_dir == 0.0 { 1.0 } else { app.redesign.module_dir.signum() }
                } else if key.1 != prev_depth {
                    if key.1 > prev_depth { 1.0 } else { -1.0 }
                } else {
                    0.0
                }
            } else {
                0.0
            };
            self.settings_scroll = 0.0;
            self.audio_scroll = 0.0;
            self.diag_scroll = 0.0;
            if matches!(new_page, Page::Library | Page::Services) && key.1 > prev_depth {
                self.library_grid_y = (0.0, 0.0);
                self.tag_drawer_t = 0.0;
                self.tag_drawer_scroll = 0.0;
            }
            if prev_page != Some(new_page)
                && matches!(prev_page, Some(Page::Roms | Page::Store | Page::StoreDetail | Page::StoreComments | Page::StoreSearch))
                && !(prev_page == Some(Page::StoreComments) && new_page == Page::StoreDetail)
                && !(prev_page == Some(Page::StoreDetail) && new_page == Page::StoreComments)
            {
                self.art.clear_pending_remote();
            }
            self.page_key = key;
            if !(prev_page == Some(Page::StoreComments) && new_page == Page::StoreDetail) {
                store::opened(self, app, new_page);
            }
            if new_page == Page::StoreComments {
                self.comments_scroll = 0.0;
            }
            if self.expand.is_some() {
                self.page_since = 1.0;
            }
        } else {
            self.page_since += dt;
        }

        let skip_bg = store::fullscreen_viewer_open(app)
            || screenshots::fullscreen_viewer_open(app)
            || app.rom_video_fullscreen_open()
            || matches!(app.page(), Page::DisplayTest | Page::Welcome);
        let kb_clip = overlays::keyboard_opaque_top(p, app);
        if let Some(top) = kb_clip {
            p.push_clip(rayui::geom::Rect::new(0.0, 0.0, p.w, top));
        }

        if uses_top_bar(app.page()) {
            self.top_bar_ind.tick(app, dt);
        }

        let content_t = if self.page_transition_content_only && self.page_since < CONTENT_TRANSITION_SEC {
            Some(ease_out((self.page_since / CONTENT_TRANSITION_SEC).clamp(0.0, 1.0)))
        } else {
            None
        };

        let mut aura_moving = false;
        let used_backdrop = std::mem::take(&mut self.backdrop_ready);
        if used_backdrop {
            let cover = self.panels.cover();
            p.backdrop(cover, glyphs::veil(p, 0.35 * cover));
            if let Some(cap) = scene::caption_for(app) {
                chrome::draw_band(p, &cap, 1.0 - cover, true);
            }
            if let Some(t) = content_t {
                let c = mix(p.theme.colors.background_top, p.theme.colors.background_bottom, 0.5);
                p.rect(0.0, chrome::TOP_H, p.w, (p.h - chrome::TOP_H).max(0.0), 0.0, alpha(c, (1.0 - t) * 0.35));
            }
            self.panels.draw(p, app, &self.platform_art, &mut self.art);
            if uses_top_bar(app.page()) {
                chrome::draw_top_bar(p, app, &self.top_bar_ind, &self.settings_items_cache.items, true);
            }
        } else if uses_top_bar(app.page())
            && !store::fullscreen_viewer_open(app)
            && !screenshots::fullscreen_viewer_open(app)
            && !app.rom_video_fullscreen_open()
            && !app.remote.qr
            && !app.sign_in_qr_open()
        {
            if let Some(t) = content_t {
                aura_moving = self.draw_underlying_bg(p, app, dt);
                let content_h = (p.h - chrome::TOP_H).max(0.0);
                p.push_clip(rayui::geom::Rect::new(0.0, chrome::TOP_H, p.w, content_h));
                let prev_ox = p.origin.0;
                p.origin.0 += self.page_transition_dir * (1.0 - t) * 28.0;
                self.draw_underlying_content(p, app, dt);
                if let Some(cap) = scene::caption_for(app) {
                    chrome::draw_band(p, &cap, 1.0 - self.panels.cover(), false);
                }
                p.origin.0 = prev_ox;
                let c = mix(p.theme.colors.background_top, p.theme.colors.background_bottom, 0.5);
                p.rect(0.0, chrome::TOP_H, p.w, content_h, 0.0, alpha(c, (1.0 - t) * 0.35));
                p.pop_clip();
            } else {
                aura_moving = self.draw_underlying(p, app, dt);
                if let Some(cap) = scene::caption_for(app) {
                    chrome::draw_band(p, &cap, 1.0 - self.panels.cover(), false);
                }
            }
            self.panels.draw(p, app, &self.platform_art, &mut self.art);
            chrome::draw_top_bar(p, app, &self.top_bar_ind, &self.settings_items_cache.items, false);
        } else {
            aura_moving = if skip_bg { false } else { self.bg.draw(p, app, dt) };
            match app.page() {
                Page::Welcome => self.welcome.draw(p, app),
                Page::Settings | Page::RuntimeDetails => settings::draw(self, p, app, dt),
                Page::ButtonTest => test::draw(p, app, pad),
                Page::AppButtonMap => test::draw_app_button_map(p, app, pad),
                Page::UsbGamepad => test::draw_usb_gamepad(p, app, pad),
                Page::DisplayTest => display_test::draw(p, app, dt),
                Page::AudioTest => audio_test::draw(self, p, app, dt),
                Page::Diagnostics => diagnostics::draw(self, p, app, dt),
                Page::StoreDetail => store::detail(self, p, app, dt),
                Page::AppDetails if app.rom_video_fullscreen_open() => {
                    settings::draw_rom_video_fullscreen(self, p, app);
                }
                Page::Home if screenshots::fullscreen_viewer_open(app) => screenshots::draw_fullscreen(self, p, app, dt),
                _ => {}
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

        if !self.page_transition_content_only {
            let fade = 1.0 - ease_out(self.page_since / 0.2);
            if fade > 0.0 {
                let c = mix(p.theme.colors.background_top, p.theme.colors.background_bottom, 0.5);
                p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(c, fade));
            }
        }

        // Launch ceremony dim veil (`0.18 s` smooth fade-to-black around zoomed hero card).
        let launch_t = app.launch_progress();
        if launch_t > 0.0 {
            let dim_a = (launch_t * launch_t).clamp(0.0, 1.0);
            p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(rgb(0x000000), dim_a));
        }

        self.notice_visible &= !used_backdrop && self.page_since >= 0.2 && !self.panels.moving();
        overlays::compat_manual_hud(p, app);
        overlays::toasts(p, app);
        if app.dialog.is_some() {
            overlays::dialog(p, app);
        }
        if app.community_sheet.is_some() {
            store_community::sheet(self, p, app, dt);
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
                (
                self.categories_scroll,
                self.settings_scroll,
                self.roms_ui.sidebar_scroll,
                self.roms_ui.list_scroll,
                self.roms_ui.dense_list_y,
                self.audio_scroll,
                self.diag_scroll,
            ),
                self.detail_y,
                self.comments_scroll,
                self.store_y.1,
                self.store_x,
                self.shots_x.to_bits(),
                self.np_list_y,
            )
            || app.page() == Page::Welcome
            || aura_moving
            || std::mem::take(&mut self.underlying_moving)
            || self.panels.moving()
            || (uses_top_bar(app.page()) && self.top_bar_ind.moving(app.time))
            || (app.redesign.top_nav_focused && app.time - app.redesign.top_nav_moved < 0.25)
            || (app.redesign.sub_nav_focused && app.time - app.redesign.sub_nav_moved < 0.25)
            || self.scene.moving(app.time, app.page(), app)
            || dense_list::az_flash_active(app)
            || (matches!(app.page(), Page::Settings | Page::RuntimeDetails) && self.settings_ui.moving(app.time))
            || (matches!(app.page(), Page::Roms | Page::RomMatchPicker) && self.roms_ui.moving(app.time, app))
            || (app.home_shows_welcome_cover()
                && app.redesign.home_welcome_entered_at.is_some_and(|at| app.time - at < 0.50))
            || hero_moving
            || launch_t > 0.0
            || self.art.animating(app.time)
            || self.video.is_active()
            || store::expanding(self, app)
            || store::ken_burns_moving(self, app)
            || app.time - self.store_tab.1 < 0.3
            || (app.page() == Page::Store && app.time - self.store_platform.1 < 0.22)
            || self.page_since < if self.page_transition_content_only { CONTENT_TRANSITION_SEC } else { 0.2 }
            || self.button_pop.moving()
            || self.tile_pop.moving()
            || self.list_pop.moving()
            || self.community_pop.moving()
            || self.comments_pop.moving()
            || self.sheet_pop.moving()
            || (app.page() == Page::StoreDetail && app.time - app.like_pop_at < 0.45)
            || (app.tag_drawer_open && app.store.checking)
    }
}

fn uses_top_bar(page: Page) -> bool {
    matches!(
        page,
        Page::Home
            | Page::Library
            | Page::Roms
            | Page::RomMatchPicker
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
            | Page::StoreComments
            | Page::StoreSearch
            | Page::ProfileDetails
            | Page::BtRemoteConfig
            | Page::GamepadConfig
    )
}

/// Whether `page` requires an off-screen 6-pass frosted backdrop FBO even when
/// no drawer is open. Top bars and caption bands draw directly with a high-contrast
/// translucent fill during normal scrolling (0 FBO passes), reserving the blurred
/// backdrop FBO strictly for open frosted drawers (`drawer_covering`).
fn page_needs_backdrop(_app: &App) -> bool {
    false
}

fn prewarm_settings_item(p: &mut Painter, item: &crate::app::Item) {
    use crate::app::{ItemId, ItemValue};
    match &item.value {
        ItemValue::Section => {
            p.prewarm_text(&item.label, glyphs::SMALL, Weight::Bold);
        }
        ItemValue::Notice { body, .. } => {
            if body.is_empty() {
                p.prewarm_text(&item.label, glyphs::SMALL, Weight::Regular);
            } else {
                p.prewarm_text(&item.label, glyphs::SMALL, Weight::Bold);
                p.prewarm_text(body, glyphs::SMALL, Weight::Regular);
            }
        }
        ItemValue::Info(v) | ItemValue::WideInfo(v) => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Regular);
            if !v.is_empty() {
                p.prewarm_text(v, glyphs::CAPTION, Weight::Regular);
                p.prewarm_text(v, glyphs::SMALL, Weight::Regular);
            }
        }
        ItemValue::Choice(v) => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Regular);
            if !v.is_empty() {
                p.prewarm_text(v, glyphs::CAPTION, Weight::Bold);
                if item.id == ItemId::Theme {
                    p.prewarm_text(v, glyphs::SMALL, Weight::Bold);
                }
            }
        }
        ItemValue::Radio(on) => {
            let wt = if *on { Weight::Bold } else { Weight::Regular };
            p.prewarm_text(&item.label, glyphs::CAPTION, wt);
        }
        ItemValue::Toggle(_) => {
            let wt = if matches!(item.id, ItemId::SwapAb | ItemId::DpadAsLeftStick) { Weight::Bold } else { Weight::Regular };
            p.prewarm_text(&item.label, glyphs::CAPTION, wt);
        }
        ItemValue::Slider(_) | ItemValue::Busy => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Regular);
        }
        ItemValue::Button => {
            if let Some((left_txt, right_txt)) = item.label.split_once(" · ") {
                p.prewarm_text(left_txt, glyphs::CAPTION, Weight::Regular);
                p.prewarm_text(right_txt, glyphs::SMALL, Weight::Bold);
            } else {
                let wt = if matches!(
                    item.id,
                    ItemId::RuntimeUpdateAll
                        | ItemId::RuntimeInstall { .. }
                        | ItemId::RuntimeUpgrade(_)
                        | ItemId::RuntimeBack
                        | ItemId::WifiDisconnect
                        | ItemId::PackageUninstall(_)
                        | ItemId::ClearShared(_)
                        | ItemId::CastDisconnect
                        | ItemId::RuntimeCleanUnused
                        | ItemId::RuntimeRemove { .. }
                        | ItemId::SystemPower(crate::system::PowerAction::PowerOff)
                ) {
                    Weight::Bold
                } else {
                    Weight::Regular
                };
                p.prewarm_text(&item.label, glyphs::CAPTION, wt);
            }
        }
        ItemValue::Network { status, .. } => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Regular);
            if let Some(st) = status {
                p.prewarm_text(st, glyphs::CAPTION, Weight::Bold);
                p.prewarm_text(st, glyphs::SMALL, Weight::Bold);
            }
        }
        ItemValue::Bluetooth { status, .. } | ItemValue::CastDevice { status, .. } => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Regular);
            if !status.is_empty() {
                p.prewarm_text(status, glyphs::SMALL, Weight::Bold);
            }
        }
        ItemValue::Bar { value, .. } => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Bold);
            if !value.is_empty() {
                p.prewarm_text(value, glyphs::SMALL, Weight::Regular);
            }
        }
        ItemValue::FreqRange { summary, .. } => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Bold);
            if !summary.is_empty() {
                p.prewarm_text(summary, glyphs::SMALL, Weight::Bold);
            }
        }
        ItemValue::AudioGainBar { summary, labels, .. } => {
            p.prewarm_text(&item.label, glyphs::CAPTION, Weight::Bold);
            if !summary.is_empty() {
                p.prewarm_text(&format!("‹ {summary} ›"), glyphs::SMALL, Weight::Bold);
            }
            for label in labels {
                p.prewarm_text(label, glyphs::SMALL * 0.80, Weight::Regular);
                p.prewarm_text(label, glyphs::SMALL * 0.80, Weight::Bold);
            }
        }
    }
}

fn stagger_prewarm_card(
    p: &mut Painter,
    seen: &mut HashSet<(u8, u64)>,
    budget: &mut usize,
    title: &str,
    meta: Option<&str>,
) {
    if *budget == 0 || title.is_empty() {
        return;
    }
    let mut h = DefaultHasher::new();
    title.hash(&mut h);
    if let Some(m) = meta {
        m.hash(&mut h);
    }
    let key = (1u8, h.finish());
    if seen.insert(key) {
        if seen.len() > 512 {
            seen.clear();
            seen.insert(key);
        }
        p.prewarm_text(title, glyphs::HEADLINE, Weight::Bold);
        if let Some(m) = meta {
            if !m.is_empty() {
                p.prewarm_text(m, glyphs::LABEL, Weight::Regular);
            }
        }
        *budget -= 1;
    }
}

/// Ensures text visible on the active page, overlays, dialogs, keyboard, and toasts
/// is queued into the exact `(Weight, bucket_px)` font buckets before `Painter::begin_frame()`.
fn prewarm_visible_text(
    p: &mut Painter,
    app: &App,
    settings_cache: &mut SettingsItemsCache,
    prewarm_seen: &mut (Option<gizlet_base::settings::Language>, HashSet<(u8, u64)>),
) {
    let lang = app.lang_code();
    if prewarm_seen.0 != Some(app.lang()) {
        prewarm_seen.0 = Some(app.lang());
        prewarm_seen.1.clear();
    }
    if uses_top_bar(app.page()) {
        p.prewarm_text(&app.top_bar_title(), glyphs::LABEL, Weight::Bold);
        for m in crate::app::NavModule::ALL {
            p.prewarm_text(app.t(m.title()), glyphs::SMALL, Weight::Bold);
        }
        p.prewarm_text("0123456789:% ·AMP", glyphs::CAPTION, Weight::Regular);
        p.prewarm_text("0123456789:% ·AMP", glyphs::CAPTION, Weight::Bold);
        p.prewarm_text("0123456789:% ·AMP", glyphs::LABEL, Weight::Regular);
        p.prewarm_text("0123456789:ABXYSelectFn", glyphs::KEY, Weight::Bold);
        p.prewarm_text("LR", glyphs::SMALL * 0.85, Weight::Bold);
        p.prewarm_text("0123456789%", glyphs::SMALL, Weight::Bold);
        p.prewarm_text("0123456789%", glyphs::CAPTION, Weight::Bold);
        p.prewarm_text("0123456789%", glyphs::LABEL, Weight::Bold);
    }
    if let Some(cap) = scene::caption_for(app) {
        p.prewarm_text(&cap.title, glyphs::HEADLINE, Weight::Bold);
        p.prewarm_text(&cap.meta, glyphs::LABEL, Weight::Regular);
        if !cap.kind.is_empty() {
            p.prewarm_text(&cap.kind, glyphs::CAPTION, Weight::Bold);
        }
        if let Some((st, _)) = &cap.status {
            p.prewarm_text(st, glyphs::CAPTION, Weight::Bold);
        }
    }
    panels::prewarm(p, app);
    if app.in_dense_list() || app.redesign.drawer == crate::app::Drawer::Search {
        dense_list::prewarm(p, app);
    }
    if app.home_on_platform_picker() {
        // Prewarm LABEL (seeded bucket 28) for all platforms, but only prewarm
        // unseeded HEADLINE (52px Bold) for the focused platform ±1 so entering
        // Platforms never rasterizes 14 big titles synchronously in one frame.
        let (focused_pi, prev_pi, next_pi) = {
            let plats = app.home_installed_platform_indices();
            let n = plats.len();
            if n > 0 {
                let s = app.redesign.home_plat_sel.min(n - 1);
                (Some(plats[s]), Some(plats[(s + n - 1) % n]), Some(plats[(s + 1) % n]))
            } else {
                (None, None, None)
            }
        };
        for pi in [focused_pi, prev_pi, next_pi].into_iter().flatten() {
            if let Some(pl) = crate::assets::PLATFORMS.get(pi) {
                p.prewarm_text(pl.display_name(app.lang()), glyphs::HEADLINE, Weight::Bold);
            }
        }
        for pl in crate::assets::PLATFORMS {
            p.prewarm_text(pl.display_name(app.lang()), glyphs::LABEL, Weight::Bold);
        }
    }
    match app.page() {
        Page::Welcome => welcome::prewarm_text(p),
        Page::Home => {
            p.prewarm_text(app.t(T::ViewAll), glyphs::TITLE, Weight::Bold);
            p.prewarm_text(app.t(T::ByPlatform), glyphs::TITLE, Weight::Bold);
            p.prewarm_text(&T::ShelfCount.fmt(app.lang(), &[&app.apps.len().to_string()]), glyphs::CAPTION, Weight::Regular);
            p.prewarm_text(app.t(T::HomeTabRecent), glyphs::SMALL, Weight::Bold);
            p.prewarm_text(app.t(T::StoreKindAll), glyphs::SMALL, Weight::Bold);
            p.prewarm_text(app.t(T::HomeTabUpdates), glyphs::SMALL, Weight::Bold);
            for pi in app.home_installed_platform_indices() {
                p.prewarm_text(crate::assets::PLATFORMS[pi].display_name(app.lang()), glyphs::SMALL, Weight::Bold);
            }
            if app.in_home_list() {
                // Zero-icon dense list prewarming is handled by `dense_list::prewarm`.
            } else if app.home_shows_welcome_cover() {
                p.prewarm_text(app.t(T::NavHome), glyphs::TITLE, Weight::Bold);
                p.prewarm_text(app.t(T::PocketGoStoreBtn), glyphs::CAPTION, Weight::Bold);
                p.prewarm_text(app.t(T::PocketEmptyBody), glyphs::SMALL, Weight::Regular);
                for tok in [
                    T::PocketEmptyCatGames,
                    T::PocketEmptyCatApps,
                    T::PocketEmptyCatServices,
                    T::PocketEmptyCatLaunchers,
                ] {
                    p.prewarm_text(app.t(tok), glyphs::SMALL, Weight::Bold);
                }
            } else if !app.home_on_platform_picker() && app.home_view_mode() == crate::app::ViewMode::Coverflow {
                let items = app.home_scope_items();
                let start = app.home_tile.saturating_sub(2).min(items.len());
                let end = app.home_tile.saturating_add(3).min(items.len());
                for &item in items.get(start..end).unwrap_or(&[]) {
                    let name = match item {
                        crate::app::HomeItem::Installed(pkg) => pkg.manifest.name_for(lang),
                        crate::app::HomeItem::Downloading(job, _) => job.name.as_str(),
                        crate::app::HomeItem::Unpacking(item, _) => item.name_for(lang),
                    };
                    p.prewarm_text(name, glyphs::LABEL, Weight::Bold);
                    if let Some(first) = name.chars().next() {
                        let mut buf = [0u8; 4];
                        p.prewarm_text(first.encode_utf8(&mut buf), 68.0, Weight::Display);
                    }
                }
                let mut budget = 2usize;
                for dist in 1..=5usize {
                    for idx in [app.home_tile.checked_sub(dist), app.home_tile.checked_add(dist)].into_iter().flatten() {
                        if let Some(&item) = items.get(idx) {
                            let name = match item {
                                crate::app::HomeItem::Installed(pkg) => pkg.manifest.name_for(lang),
                                crate::app::HomeItem::Downloading(job, _) => job.name.as_str(),
                                crate::app::HomeItem::Unpacking(item, _) => item.name_for(lang),
                            };
                            stagger_prewarm_card(p, &mut prewarm_seen.1, &mut budget, name, None);
                        }
                    }
                }
            } else if !app.home_on_platform_picker() {
                let items = app.home_scope_items();
                let start = app.redesign.home_grid_sel.saturating_sub(6).min(items.len());
                let end = start.saturating_add(18).min(items.len());
                for &item in items.get(start..end).unwrap_or(&[]) {
                    let name = match item {
                        crate::app::HomeItem::Installed(pkg) => pkg.manifest.name_for(lang),
                        crate::app::HomeItem::Downloading(job, _) => job.name.as_str(),
                        crate::app::HomeItem::Unpacking(item, _) => item.name_for(lang),
                    };
                    p.prewarm_text(name, glyphs::CAPTION, Weight::Bold);
                    if let Some(first) = name.chars().next() {
                        let mut buf = [0u8; 4];
                        p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                    }
                }
                let mut budget = 2usize;
                let sel = app.redesign.home_grid_sel;
                for dist in 1..=5usize {
                    for idx in [sel.checked_sub(dist), sel.checked_add(dist)].into_iter().flatten() {
                        if let Some(&item) = items.get(idx) {
                            let name = match item {
                                crate::app::HomeItem::Installed(pkg) => pkg.manifest.name_for(lang),
                                crate::app::HomeItem::Downloading(job, _) => job.name.as_str(),
                                crate::app::HomeItem::Unpacking(item, _) => item.name_for(lang),
                            };
                            stagger_prewarm_card(p, &mut prewarm_seen.1, &mut budget, name, None);
                        }
                    }
                }
            }
        }
        Page::Kids => {
            let hello = T::KidsHello.fmt(app.lang(), &[&app.current_profile_label()]);
            p.prewarm_text(&hello, 34.0, Weight::Display);
            let kids = app.kids_apps();
            let start = app.home_tile.saturating_sub(2).min(kids.len());
            let end = app.home_tile.saturating_add(3).min(kids.len());
            for pkg in kids.get(start..end).unwrap_or(&[]) {
                let name = pkg.manifest.name_for(lang);
                p.prewarm_text(name, 28.0, Weight::Display);
                if let Some(first) = name.chars().next() {
                    let mut buf = [0u8; 4];
                    p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                }
            }
        }
        Page::Library | Page::Services => library_grid::prewarm(p, app),
        Page::Roms => {
            if !app.in_roms_list() {
                roms::prewarm(p, app);
                if !app.roms.showing_tools_pane() && !app.roms.games.is_empty() {
                    let sel = app.roms.game_sel.min(app.roms.games.len() - 1);
                    let mut budget = 1usize;
                    for dist in 1..=3usize {
                        for idx in [sel.checked_sub(dist), sel.checked_add(dist)].into_iter().flatten() {
                            if let Some(g) = app.roms.games.get(idx) {
                                stagger_prewarm_card(p, &mut prewarm_seen.1, &mut budget, g.name_for(lang), None);
                            }
                        }
                    }
                }
            }
        }
        Page::RomMatchPicker => {
            dense_list::prewarm(p, app);
        }
        Page::Settings | Page::RuntimeDetails => {
            for group_tok in crate::app::redesign::SETTINGS_GROUPS {
                p.prewarm_text(app.t(group_tok), glyphs::SMALL, Weight::Bold);
            }
            for cat in crate::app::Category::ALL {
                let title = app.t(cat.title());
                p.prewarm_text(title, glyphs::CAPTION, Weight::Regular);
                p.prewarm_text(title, glyphs::CAPTION, Weight::Bold);
                // Prewarm all 23 category titles into `(LABEL, Bold)` so top_bar_title
                // never stalls on unseeded 38/52 px buckets on 720×720 / 1024×768 / 1280×720.
                p.prewarm_text(title, glyphs::LABEL, Weight::Bold);
            }
            let cat = app.focused_category();
            settings_cache.ensure(app, cat);
            if let Some(rt_id) = app.redesign.runtime_detail_id.as_deref() {
                let head_title = app
                    .runtimes
                    .iter()
                    .find(|r| r.package.id() == rt_id)
                    .map(|r| r.package.manifest.name_for(lang))
                    .or_else(|| {
                        app.store
                            .runtime_catalog
                            .ready()
                            .and_then(|list| list.iter().find(|e| e.id == rt_id))
                            .map(|e| e.name_for(lang))
                    })
                    .unwrap_or_else(|| app.t(cat.title()));
                p.prewarm_text(head_title, glyphs::TITLE * 0.80, Weight::Bold);
                p.prewarm_text(&settings::runtime_detail_subtitle(app), glyphs::SMALL, Weight::Regular);
            } else {
                let (hx, hy) = app.settings_hints(&settings_cache.items);
                for tok in [hx, hy].into_iter().flatten() {
                    p.prewarm_text(app.t(tok), glyphs::SMALL, Weight::Regular);
                }
            }
            for item in settings_cache.items.iter().take(12) {
                prewarm_settings_item(p, item);
            }
        }
        Page::AppDetails | Page::ServiceDetails | Page::ProfileDetails | Page::BtRemoteConfig | Page::GamepadConfig => {
            for item in app.detail_items().iter().take(24) {
                prewarm_settings_item(p, item);
            }
        }
        Page::Store => {
            p.prewarm_text(app.t(T::StoreRefreshing), glyphs::SMALL, Weight::Bold);
            if app.store_shows_offline_cover() {
                for tok in [T::StoreOfflineWifiTitle, T::StoreOfflineNoWifiTitle, T::StoreFailedTitle] {
                    p.prewarm_text(app.t(tok), glyphs::TITLE, Weight::Bold);
                }
                for tok in [T::StoreOfflineWifiBtn, T::StoreOfflineGoRomsBtn, T::StoreFailedRetryBtn] {
                    p.prewarm_text(app.t(tok), glyphs::CAPTION, Weight::Bold);
                }
                for tok in [T::StoreOfflineWifiBody, T::StoreOfflineNoWifiBody, T::StoreOfflineRetryFoot] {
                    p.prewarm_text(app.t(tok), glyphs::SMALL, Weight::Regular);
                }
            }
            if app.store.section.is_list() {
                for s in crate::storefront::StoreSection::LIST_SORTS {
                    p.prewarm_text(app.t(s.list_sort_label()), glyphs::SMALL, Weight::Bold);
                }
            } else if app.store.section.is_primary() {
                for s in crate::storefront::StoreSection::PRIMARY {
                    p.prewarm_text(app.t(s.primary_label()), glyphs::SMALL, Weight::Bold);
                }
            }
            if app.in_store_all_list() {
                // Zero-icon dense list prewarming is handled by `dense_list::prewarm`.
            } else {
                let items = app.store.browse_display_items();
                let is_coverflow = app.store_view_mode() == crate::app::ViewMode::Coverflow;
                if app.store_shows_hero() {
                    let hero = app.store.hero_items();
                    if !hero.is_empty() {
                        let cur = app.store.carousel.min(hero.len() - 1);
                        if let Some(g) = hero.get(cur) {
                            p.prewarm_text(g.name_for(lang), glyphs::BODY, Weight::Bold);
                            if let Some(desc) = g.description_for(lang) {
                                p.prewarm_text(desc, glyphs::CAPTION, Weight::Regular);
                            }
                        }
                    }
                }
                let cols = app.display_cols();
                let focus_idx = if is_coverflow {
                    app.store.store_sel
                } else {
                    app.store.store_sel.saturating_sub(1)
                };
                if is_coverflow {
                    let wide = app.store.section == crate::storefront::StoreSection::Featured;
                    let start = focus_idx.saturating_sub(2).min(items.len());
                    let end = focus_idx.saturating_add(3).min(items.len());
                    for g in items.get(start..end).unwrap_or(&[]) {
                        let name = g.name_for(lang);
                        p.prewarm_text(name, glyphs::LABEL, Weight::Bold);
                        let has_art = if wide {
                            app.store.art_path(g.device_cover_url.as_deref()).is_some()
                                || app.store.art_path(g.device_icon_url.as_deref()).is_some()
                        } else {
                            app.store.art_path(g.device_icon_url.as_deref()).is_some()
                        };
                        if !has_art {
                            if let Some(first) = name.chars().next() {
                                let mut buf = [0u8; 4];
                                p.prewarm_text(
                                    first.encode_utf8(&mut buf),
                                    68.0,
                                    Weight::Display,
                                );
                            }
                        }
                    }
                } else {
                    // Grid view: prewarm ONLY visible 2 rows in CAPTION Bold, and skip unseeded
                    // 44px Display initials when cached icon artwork already exists on disk.
                    let start = ((focus_idx / cols) * cols).min(items.len());
                    let end = start.saturating_add(2 * cols).min(items.len());
                    for g in items.get(start..end).unwrap_or(&[]) {
                        let name = g.name_for(lang);
                        p.prewarm_text(name, glyphs::CAPTION, Weight::Bold);
                        if app.store.art_path(g.device_icon_url.as_deref()).is_none() {
                            if let Some(first) = name.chars().next() {
                                let mut buf = [0u8; 4];
                                p.prewarm_text(first.encode_utf8(&mut buf), 44.0, Weight::Display);
                            }
                        }
                    }
                }
                let mut budget = 1usize;
                for dist in 1..=3usize {
                    for idx in [focus_idx.checked_sub(dist), focus_idx.checked_add(dist)].into_iter().flatten() {
                        if let Some(g) = items.get(idx) {
                            stagger_prewarm_card(
                                p,
                                &mut prewarm_seen.1,
                                &mut budget,
                                g.name_for(lang),
                                None,
                            );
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
        Page::StoreComments => {
            if let Some(view) = &app.store.comments {
                p.prewarm_text(&view.title, 22.0, Weight::Bold);
                p.prewarm_text(app.t(T::StoreWriteComment), 20.0, Weight::Regular);
                p.prewarm_text(app.t(T::StoreSignInToComment), 20.0, Weight::Regular);
                if let Some(threads) = view.comments.ready() {
                    for c in threads.iter().take(6) {
                        p.prewarm_text(c.author.display_name(), 20.0, Weight::Bold);
                        if let Some(body) = &c.body {
                            p.prewarm_text(body, 20.0, Weight::Regular);
                        }
                        for r in c.replies.iter().take(3) {
                            p.prewarm_text(r.author.display_name(), 19.0, Weight::Bold);
                            if let Some(body) = &r.body {
                                p.prewarm_text(body, 19.0, Weight::Regular);
                            }
                        }
                    }
                }
            }
        }
        Page::StoreSearch => {
            if let Some(found) = app.store.search.as_ref().and_then(|s| s.results.as_ref()).and_then(crate::storefront::Load::ready) {
                let focus = app.store.search.as_ref().map_or(0, |s| s.focus);
                let start = ((focus / crate::app::STORE_PAGE_SIZE) * crate::app::STORE_PAGE_SIZE).min(found.len());
                let end = start.saturating_add(crate::app::STORE_PAGE_SIZE).min(found.len());
                for g in found.get(start..end).unwrap_or(&[]) {
                    p.prewarm_text(g.name_for(lang), 22.0, Weight::Regular);
                }
            }
        }
        Page::UsbGamepad => {
            p.prewarm_text(app.t(T::UsbGamepadTitle), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::UsbGamepadExit), 22.0, Weight::Regular);
            p.prewarm_text(app.t(T::UsbGamepadHint), 20.0, Weight::Regular);
            p.prewarm_text(app.t(T::UsbGamepadReady), 16.0, Weight::Regular);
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
        Page::AppButtonMap => {
            p.prewarm_text(app.t(T::ButtonMapTitleProfile), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::ButtonMapRecording), 16.0, Weight::Regular);
            p.prewarm_text(app.t(T::ButtonMapUnbound), 32.0, Weight::Display);
            p.prewarm_text(app.t(T::ButtonMapResetAllProfile), 20.0, Weight::Bold);
            p.prewarm_text(app.t(T::ButtonMapResetAllApp), 20.0, Weight::Bold);
        }
        Page::DisplayTest => {
            for pat in crate::app::DisplayPattern::ALL {
                p.prewarm_text(app.t(pat.label()), 20.0, Weight::Display);
            }
        }
        Page::AudioTest => {
            p.prewarm_text(app.t(T::AudioTestTitle), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::AudioTestTitleGeneric), 34.0, Weight::Display);
            for &pat in gizlet_diagnostics::audio::TestPattern::ALL {
                p.prewarm_text(app.t(crate::app::audio_test::pattern_label(pat)), 17.0, Weight::Bold);
            }
        }
        Page::Diagnostics => {
            p.prewarm_text(app.t(T::HardwareDiagnosticsTitle), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::DiagReportTitle), 34.0, Weight::Display);
            p.prewarm_text(app.t(T::DiagViewReport), 21.0, Weight::Bold);
            for &tab in gizlet_diagnostics::report::ReportTab::ALL {
                p.prewarm_text(app.t(crate::app::diagnostics::report_tab_label(tab)), 18.0, Weight::Bold);
            }
            for &jump in crate::app::DiagQuickJump::ALL {
                p.prewarm_text(app.t(jump.label()), 21.0, Weight::Bold);
            }
        }
        Page::NowPlaying => {
            #[cfg(unix)]
            now_playing::prewarm(p, app);
            #[cfg(not(unix))]
            p.prewarm_text(app.t(T::NowPlaying), glyphs::BODY, Weight::Bold);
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
        if kb.is_comment() {
            p.prewarm_text(&kb.text, 20.0, Weight::Regular);
            p.prewarm_text(&kb.text, 18.0, Weight::Regular);
            if let Some(err) = &kb.feedback {
                p.prewarm_text(err, 15.0, Weight::Bold);
            }
            if let Some((author, quote)) = kb.reply_context() {
                p.prewarm_text(author, 16.0, Weight::Regular);
                p.prewarm_text(quote, 16.0, Weight::Regular);
            }
        }
        if kb.allows_ime() {
            ime::prewarm(p, &kb.ime, false);
        }
    }
    if let Some(sheet) = &app.community_sheet {
        match sheet {
            crate::app::CommunitySheet::Rate { .. } => {
                for tok in [T::StoreStars1, T::StoreStars2, T::StoreStars3, T::StoreStars4, T::StoreStars5] {
                    p.prewarm_text(app.t(tok), 21.0, Weight::Bold);
                }
            }
            crate::app::CommunitySheet::SignInPrompt { .. } => {
                p.prewarm_text(app.t(T::StoreSignInToInteract), 24.0, Weight::Display);
                p.prewarm_text(app.t(T::StoreSignInToInteractBody), 19.0, Weight::Regular);
                p.prewarm_text(app.t(T::StoreGoSignIn), 20.0, Weight::Bold);
            }
            crate::app::CommunitySheet::DeleteComment { excerpt, .. } => {
                p.prewarm_text(app.t(T::StoreDeleteCommentTitle), 24.0, Weight::Display);
                p.prewarm_text(excerpt, 18.0, Weight::Regular);
            }
        }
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
    if let Some(hud) = &app.compat_hud {
        p.prewarm_text(&hud.header, 15.0, Weight::Bold);
        p.prewarm_text(&hud.instruction, 19.0, Weight::Display);
        p.prewarm_text(&hud.controls, 15.0, Weight::Regular);
    }
    for toast in &app.toasts {
        p.prewarm_text(&toast.text, 23.0, Weight::Regular);
    }
}
