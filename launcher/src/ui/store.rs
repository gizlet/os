//! The Store: its home (tabs for Featured's gallery of large cards, the
//! categories and updates as grids of icons), a gizlet's page, search
//! results, and what is installing. Art fades in over the gizlet's own
//! colour; a card opens into its page.

use super::art::FrameDraw;
use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::home::focus_ring;
use super::tile::Tile;
use super::{approach, ease_out, initial_font_size, Shape, Ui};
use crate::app::{App, Page, PlatformFilter, StoreDetailAssetProbe, STORE_COLUMNS, STORE_PAGE_SIZE};
use crate::i18n::{human_size, T};
use crate::storefront::{CatalogStatus, DetailFocus, JobStatus, Load, Offer, RowKind};
use gizlet_packages::local_assets::StoreAssetReadiness;
use gizlet_packages::store::{Channel, Detail, Developer, Error, Link, StoreVideo, Summary};
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::ops::Range;

const WHITE: Color = rgb(0xffffff);
const GRID_TILE: f32 = 124.0;
/// The most a grid's columns spread apart on a wide screen.
const GRID_STEP_MAX: f32 = 200.0;
/// A grid cell: its tile and a name (plus optional downgrade note) under it.
const CELL_H: f32 = GRID_TILE + 56.0;
/// From one grid row to the next.
const GRID_ROW: f32 = CELL_H + 22.0;
/// The tabs' names above the tab shown.
const TAB_H: f32 = 40.0;
/// Compact primary tab height on Games / Apps tabs that also show the secondary platform bar.
const COMPACT_TAB_H: f32 = 38.0;
/// Secondary runtime platform bar height under Games and Apps.
const SUB_TAB_H: f32 = 32.0;
/// Gap between the primary tabs and secondary platform bar.
const SUB_TAB_OFFSET: f32 = 6.0;
/// Clearance from the secondary platform bar to the first grid row (> 14u focus ring overhang).
const SUB_TAB_GAP: f32 = 18.0;
/// How long a tab takes to slide in when L or R changes it.
const TAB_SLIDE: f64 = 0.25;
/// How long the grid takes to settle when switching platforms inside Games / Apps.
const PLATFORM_SLIDE: f64 = 0.18;
/// The corners of Featured's large card.
const FEATURE_RADIUS: f32 = 26.0;
/// Under the gallery: a dot for each card.
const GALLERY_DOTS: f32 = 46.0;
const ACTION_OFFSET: f32 = 78.0;
const ACTION_HEIGHT: f32 = 56.0;
const NOTE_LINE: f32 = 27.0;

/// The footer covers the scrolled content. At rest, keep the whole focus ring
/// and any replacement notice above it even at 640×480.
fn detail_header_room(height: f32, note_lines: usize) -> f32 {
    let actions = ACTION_HEIGHT + 24.0 + note_lines as f32 * NOTE_LINE;
    height - BOTTOM_H - ACTION_OFFSET - actions
}

/// Shrink the hero before scrolling. Keep enough height for the app icon and name.
/// All offers share a single row, so every action keeps the same scroll target.
fn detail_header_and_scroll(height: f32, note_lines: usize, extra: f32) -> (f32, f32) {
    let available = detail_header_room(height, note_lines) - extra;
    let header_h = available.clamp(116.0, if height < 540.0 { 184.0 } else { 260.0 });
    (header_h, (header_h - available).max(0.0))
}

/// How far each Down scrolls through a gizlet's description and controls.
const ABOUT_STEP: f32 = 160.0;
const EXPAND: f32 = 0.3;
/// Duration of the `1.04→1.00` Ken Burns settle when landing on a Featured card.
const KEN_BURNS_SEC: f64 = 0.34;

/// Cached wrapped descriptions for `Store::Featured` cards so sliding never re-wraps text.
#[derive(Default)]
pub(super) struct FeaturedWrapCache {
    entries: std::collections::HashMap<(String, &'static str, u32, usize), Vec<String>>,
}

/// True while the active Featured card's Ken Burns settle (`0.34 s`) is still easing.
pub(super) fn ken_burns_moving(ui: &Ui, app: &App) -> bool {
    app.page() == Page::Store
        && app.store.shown().is_some_and(|row| row.kind == RowKind::Featured)
        && ui.featured_landed.0.is_some()
        && app.time - ui.featured_landed.1 < KEN_BURNS_SEC
}

/// A rectangle: x, y, width, height.
pub type Rect = (f32, f32, f32, f32);

/// How a list's gizlets are placed: so many across, each so tall, a row from
/// the next so far.
#[derive(Clone, Copy)]
struct Grid {
    columns: usize,
    cell_h: f32,
    row: f32,
    /// From the bottom of the lists' names to the Featured card or the first
    /// row: room for the focus ring, which reaches 14 units outside a card,
    /// and clear space above it.
    tab_gap: f32,
}

/// The Store's lists, four across.
const GRID: Grid = Grid { columns: STORE_COLUMNS, cell_h: CELL_H, row: GRID_ROW, tab_gap: 30.0 };

impl Grid {
    fn visible_slots(self, count: usize, top: f32, shown: (f32, f32)) -> Range<usize> {
        if shown.1 <= shown.0 {
            return 0..0;
        }
        let first = ((shown.0 - top - self.cell_h) / self.row).ceil().max(0.0) as usize;
        let last = ((shown.1 - top + 20.0) / self.row).floor();
        let end = (last + 1.0).max(0.0) as usize;
        first.saturating_mul(self.columns).min(count)..end.saturating_mul(self.columns).min(count)
    }
}

fn tint(a: f32) -> Color {
    alpha(WHITE, a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rom_notice_clears_the_footer_with_a_replacement_warning() {
        for lines in 0..=3 {
            let header = detail_header_room(480.0 - ASSET_BANNER_SPACE, lines);
            let below = if lines > 0 { 8.0 + lines as f32 * NOTE_LINE } else { 0.0 };
            let banner = header + ACTION_OFFSET + ASSET_BANNER_TOP + below;
            assert!(header - 46.0 >= TOP_H);
            assert!(banner + ASSET_BANNER_HEIGHT < 480.0 - BOTTOM_H);
        }
    }

    #[test]
    fn rom_probe_keeps_its_space_when_metadata_wraps() {
        let start = MARGIN + 116.0 + 28.0;
        let right = 640.0 - MARGIN;
        let height = 480.0 - ASSET_BANNER_SPACE;
        for lines in 0..=3 {
            let available = detail_header_room(height, lines);
            let widths = [100.0, 130.0, 280.0, 200.0];
            let (pos, extra, probe_x) = detail_chips(&widths, start, right, 2, true, available);
            let probe_x = probe_x.unwrap();
            assert!(probe_x + 150.0 <= right);
            assert!(pos[1].0 + widths[1] < probe_x);
            if lines == 0 {
                assert_eq!(pos.len(), 4);
                assert_eq!(extra, 68.0);
            }
            let (header, scroll) = detail_header_and_scroll(480.0, lines, ASSET_BANNER_SPACE + extra);
            assert!(header - scroll - 46.0 >= TOP_H);
            let actions = header - scroll + ACTION_OFFSET + extra;
            let below = if lines > 0 { 8.0 + lines as f32 * NOTE_LINE } else { 0.0 };
            assert!(actions + ASSET_BANNER_TOP + below + ASSET_BANNER_HEIGHT < 480.0 - BOTTOM_H);
        }
    }

    #[test]
    fn four_store_actions_keep_their_labels_and_focus_rings_on_screen() {
        use crate::ui::tests::TestMeasure;
        use gizlet_base::settings::Language;
        use rayui::paint::Measure;
        let offers = [
            Offer::Update("1.0.0-preview.20261220".into(), false),
            Offer::Open,
            Offer::Uninstall,
            Offer::Channel(Some(Channel::Stable)),
        ];
        let room = 640.0 - 2.0 * MARGIN;
        for lines in 0..=3 {
            let y = detail_header_room(480.0, lines) + ACTION_OFFSET;
            let bottom = y + ACTION_HEIGHT + 18.0 + lines as f32 * NOTE_LINE;
            assert!(bottom < 480.0 - BOTTOM_H);
        }
        for lang in Language::CONCRETE {
            let row = action_layout(&mut TestMeasure, *lang, &offers, room);
            assert_eq!(row.len(), offers.len());
            assert!(row[0].0.contains(T::StoreUpdate.get(*lang)));
            assert!(row[3].0.contains(T::ChannelStable.get(*lang)));
            assert!(row.iter().map(|(_, w)| w).sum::<f32>() + 3.0 * ACTION_GAP <= room);
            for (text, w) in row {
                assert!(TestMeasure.text_width(&text, 24.0, Weight::Bold) + 20.0 <= w);
            }
        }
    }

    #[test]
    fn five_store_actions_keep_their_labels_and_focus_rings_on_screen() {
        use crate::ui::tests::TestMeasure;
        use gizlet_base::settings::Language;
        use rayui::paint::Measure;
        let room = 640.0 - 2.0 * MARGIN;
        for downgrade in [false, true] {
            let offers = [
                Offer::Update("1.0.0-preview.20261220".into(), downgrade),
                Offer::Open,
                Offer::Manage,
                Offer::Uninstall,
                Offer::Channel(Some(if downgrade { Channel::Dev } else { Channel::Stable })),
            ];
            for lang in Language::CONCRETE {
                let row = action_layout(&mut TestMeasure, *lang, &offers, room);
                assert_eq!(row.len(), offers.len());
                assert_eq!(row[1].0, T::Open.get(*lang));
                assert_eq!(row[2].0, T::StoreManage.get(*lang));
                assert_eq!(row[3].0, T::StoreUninstall.get(*lang));
                assert!(row.iter().map(|(_, w)| w).sum::<f32>() + 4.0 * ACTION_GAP <= room);
                for (text, w) in row {
                    assert!(
                        TestMeasure.text_width(&text, 24.0, Weight::Bold) + 20.0 <= w,
                        "{lang:?} {text:?} overflows width {w}"
                    );
                }
            }
        }
    }

    #[test]
    fn visible_slots_keep_partial_rows_and_clamp_to_the_list() {
        let grid = GRID;
        assert_eq!(grid.visible_slots(11, 100.0, (290.0, 400.0)), 4..8);
        assert_eq!(grid.visible_slots(11, 100.0, (300.0, 500.0)), 4..11);
        assert!(grid.visible_slots(11, 100.0, (700.0, 750.0)).is_empty());
        assert!(grid.visible_slots(11, 100.0, (50.0, 60.0)).is_empty());
    }

    #[test]
    fn secondary_platform_bar_keeps_focus_clearance_and_two_rows_on_r36s() {
        // R36S 640x480 with ZOOM = 1.2 -> 800x600 logical viewport.
        let screen_h = 600.0;
        let shown_bottom = screen_h - BOTTOM_H;

        let (tabs_y, tab_h, sub_y, top, shown_top) = home_metrics(true, GRID.tab_gap);
        assert!(sub_y.is_some());
        let sub_y = sub_y.unwrap();
        assert!(sub_y >= tabs_y + tab_h, "platform bar must clear primary tabs");
        assert!(top - shown_top >= 14.0, "row 0 focus ring needs >= 14u clearance above top");
        let row1_tile_bottom = top + GRID_ROW + GRID_TILE;
        let row1_label_center = row1_tile_bottom + 24.0;
        assert!(row1_label_center + 10.5 <= shown_bottom, "two full rows must fit above bottom hints");

        let (plain_tabs_y, plain_tab_h, plain_sub_y, plain_top, plain_shown_top) = home_metrics(false, GRID.tab_gap);
        assert_eq!((plain_tabs_y, plain_tab_h, plain_sub_y, plain_top, plain_shown_top), (TOP_H - 2.0, TAB_H, None, TOP_H - 2.0 + TAB_H + GRID.tab_gap, TOP_H - 2.0 + TAB_H));
    }

    #[test]
    fn wrapped_store_metadata_keeps_the_action_row_and_note_visible() {
        let start_x = MARGIN + 116.0 + 28.0;
        for count in 1..=4 {
            let (chips, extra) = wrap_meta_chips(&vec![260.0; count], start_x, 640.0 - MARGIN);
            assert_eq!(extra, (count - 1) as f32 * 34.0);
            assert!(chips.iter().all(|(x, _)| *x >= start_x && x + 260.0 <= 640.0 - MARGIN));
            for lines in 0..=3 {
                let (header, scroll) = detail_header_and_scroll(480.0, lines, extra);
                assert!(header <= 184.0);
                if lines == 0 {
                    assert_eq!(scroll, 0.0);
                }
                let y = header + ACTION_OFFSET + extra - scroll;
                assert!(y >= 18.0);
                assert!(y + ACTION_HEIGHT + 18.0 + lines as f32 * NOTE_LINE < 480.0 - BOTTOM_H);
                if count == 1 {
                    assert_eq!(scroll, 0.0);
                }
            }
        }
    }
}

fn base_color(p: &Painter, g: &Summary) -> Color {
    g.rgb().map_or(p.theme.colors.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 })
}


/// A gizlet's tile: its colour and initial until its icon fades in over them.
/// With `progress`, a gizlet the Store is working on dims under a progress pie.
/// Returns whether it did.
fn tile(ui: &mut Ui, p: &mut Painter, app: &App, g: &Summary, shape: &Tile, radius: f32, progress: bool) -> bool {
    let Tile { x, y, size } = *shape;
    let base = base_color(p, g);
    let status = app.store.job_for(&g.repo).filter(|_| progress).map(|(_, status)| status);
    let art = app.store.art_path(g.device_icon_url.as_deref()).and_then(|path| ui.art.get(path, Shape::Icon, app.time));
    let shown = art.map_or(0.0, |(_, fade)| ease_out(fade));
    if shown < 1.0 {
        p.rect(x, y, size, size, radius, alpha(base, 1.0 - shown));
        if status.is_none() {
            if g.is_service() {
                icons::chip(p, x + size / 2.0, y + size / 2.0, size * 0.48, alpha(WHITE, 1.0 - shown), base);
            } else {
                let initial: String = g.name_for(app.lang_code()).chars().take(1).collect();
                p.text_center(&initial, x + size / 2.0, y + size / 2.0, initial_font_size(size), Weight::Display, tint(1.0 - shown));
            }
        }
    }
    let opaque = if let Some((texture, _)) = art {
        let op = ui.art.is_opaque(texture.id);
        ui.art.draw_frame(
            p,
            texture,
            FrameDraw {
                x,
                y,
                w: size,
                h: size,
                radius,
                scrim: false,
                tint: tint(shown),
                window: None,
                parallax_x: 0.0,
                zoom: 1.0,
                border: None,
            },
        );
        op
    } else {
        true
    };
    if opaque {
        p.outline(x, y, size, size, radius, 1.0, super::glyphs::hairline(p));
    }
    let Some(status) = status else { return false };
    p.rect(x, y, size, size, radius, alpha(rgb(0x000000), 0.55));
    progress_pie(p, x + size / 2.0, y + size / 2.0, size * 0.2, status);
    true
}

/// A thin ring around a pie that fills as the download does; a spinner
/// while there is no share to show, and only the ring while it waits.
fn progress_pie(p: &Painter, cx: f32, cy: f32, r: f32, status: JobStatus) {
    let stroke = (r * 0.1).max(2.0);
    let inside = r - stroke * 2.2;
    p.ring(cx, cy, r - stroke, r, 0.0, 360.0, tint(0.92));
    if let Some(fraction) = status.fraction() {
        p.ring(cx, cy, 0.0, inside, -90.0, -90.0 + fraction * 360.0, tint(0.92));
    } else if status.spinning() {
        icons::spinner(p, cx, cy, inside, stroke, tint(0.92));
    }
}

/// The version a gizlet's page shows: what its channel installs, the one the Store follows for it
/// once installed from it, else the one chosen on the page.
fn shown_version(app: &App, g: &Summary) -> Option<String> {
    let Some(channels) = &g.channels else { return g.version.clone() };
    // The channel followed for the copy installed from this gizlet; else, as for a copy from elsewhere
    // that Install replaces, the one chosen on the page.
    let channel = app.store.channel_from(&g.id, &g.repo).filter(|_| app.installed_kind(&g.id).is_some()).unwrap_or_else(|| app.store.detail_channel());
    channels.version(channel).map(str::to_owned).or_else(|| g.version.clone())
}

/// At a Store card's top left: DEV on a gizlet installed from it whose development releases the
/// Store follows, and "Dev" on one not installed that has only development releases.
fn channel_badge(p: &mut Painter, app: &App, g: &Summary, shape: &Tile) {
    if app.installed_kind(&g.id).is_some() {
        if app.follows_dev(&g.id) {
            shape.label_badge(p, "DEV");
        }
    } else if g.dev_only() {
        shape.label_badge(p, app.t(T::ChannelDev));
    }
}

/// Needs update at the bottom of an installed gizlet's card, below the lowest version that runs
/// without root.
fn needs_update_badge(p: &mut Painter, app: &App, g: &Summary, shape: &Tile) {
    if app.needs_update_id(&g.id) {
        let (cx, bottom) = (shape.x + shape.size / 2.0, shape.y + shape.size - 6.0);
        super::carousel::needs_update_badge(p, app.t(T::NeedsUpdate), cx, bottom, shape.size - 8.0);
    }
}

/// An installed or update badge at a tile's top right corner.
fn badge(p: &mut Painter, app: &App, g: &Summary, shape: &Tile) {
    let pal = p.colors();
    let r = 13.0;
    let outer_radius = r + 2.0;
    let (cx, cy) = shape.badge_center(outer_radius);
    if let Some(update) = app.store.update_for(&g.id).filter(|_| app.installed_kind(&g.id).is_some()) {
        p.circle(cx, cy, outer_radius, alpha(rgb(0x000000), 0.35));
        p.circle(cx, cy, r, pal.primary);
        // An arrow up: a newer version; down: back to an older stable one.
        let (t, s) = (2.4, 6.0);
        let tip = if update.is_downgrade() { -s } else { s };
        p.line(cx, cy + tip, cx, cy - tip, t, pal.on_primary);
        p.line(cx - s * 0.8, cy - tip * 0.2, cx, cy - tip, t, pal.on_primary);
        p.line(cx + s * 0.8, cy - tip * 0.2, cx, cy - tip, t, pal.on_primary);
    } else if app.installed_kind(&g.id).is_some() {
        p.circle(cx, cy, outer_radius, alpha(rgb(0x000000), 0.35));
        p.circle(cx, cy, r, pal.success);
        icons::check(p, cx, cy, 15.0, WHITE);
    }
}

fn stars(p: &mut Painter, g: &Summary, x: f32, cy: f32, size: f32, c: Color) -> f32 {
    let Some(average) = g.rating.average.filter(|_| g.rating.count > 0) else { return 0.0 };
    icons::star(p, x + size * 0.45, cy, size * 0.45, rgb(0xffc23d));
    let label = format!("{average:.1}");
    let w = p.text_mid(&label, x + size + 4.0, cy, size, Weight::Bold, c);
    size + 4.0 + w
}

fn kind_label(app: &App, g: &Summary) -> &'static str {
    if g.is_runtime() {
        return app.t(T::StoreRuntime);
    }
    match (g.is_service(), g.category.as_deref()) {
        (true, _) => app.t(T::StoreService),
        (false, Some("game")) => app.t(T::StoreGame),
        _ => app.t(T::StoreApp),
    }
}

/// A small rounded label.
fn chip(p: &mut Painter, text: &str, x: f32, cy: f32, bg: Color, fg: Color) -> f32 {
    let room = p.w - MARGIN - x - 24.0;
    let text = super::fit_line(p, text, room, 19.0, Weight::Bold);
    if text.is_empty() {
        return 0.0;
    }
    let w = p.measure(&text, 19.0, Weight::Bold) + 24.0;
    p.rect(x, cy - 14.0, w, 28.0, 14.0, bg);
    p.text_center(&text, x + w / 2.0, cy, 19.0, Weight::Bold, fg);
    w
}

/// High-contrast pre-download ROM / local asset readiness chip drawn in StoreDetail's header.
fn asset_readiness_chip(
    p: &mut Painter,
    app: &App,
    probe: StoreDetailAssetProbe<'_>,
    x: f32,
    cy: f32,
    max_w: f32,
    a: f32,
) -> f32 {
    let pal = p.colors();
    let l = app.lang();
    let (label, accent) = match probe {
        StoreDetailAssetProbe::Checking => (T::StoreAssetChecking.get(l).to_string(), pal.on_surface_variant),
        StoreDetailAssetProbe::Unavailable => (T::StoreAssetUnavailable.get(l).to_string(), rgb(super::glyphs::GREY)),
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::NotRequired) => return 0.0,
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Ready { volume_label }) => {
            let lbl = if volume_label.is_empty() {
                T::StoreAssetReady.get(l).to_string()
            } else {
                T::StoreAssetReadyOn.fmt(l, &[volume_label])
            };
            (lbl, rgb(super::glyphs::GREEN))
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Offline { volume_label, .. }) => {
            (T::StoreAssetOffline.fmt(l, &[volume_label]), rgb(super::glyphs::ORANGE))
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Missing { .. }) => {
            (T::StoreAssetMissing.get(l).to_string(), rgb(super::glyphs::RED))
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Unindexed { .. }) => {
            (T::StoreAssetUnindexed.get(l).to_string(), rgb(super::glyphs::GREY))
        }
    };

    let icon_pad = 28.0;
    let text_max = (max_w - icon_pad - 10.0).max(0.0);
    let fit = super::fit_line(p, &label, text_max, 19.0, Weight::Bold);
    let w = (p.measure(&fit, 19.0, Weight::Bold) + icon_pad + 10.0).min(max_w);
    let bg = alpha(accent, (if pal.dark { 0.24 } else { 0.16 }) * a);
    let fg = alpha(super::glyphs::tone(p, accent), a);
    p.rect(x, cy - 14.0, w, 28.0, 14.0, bg);
    p.outline(x, cy - 14.0, w, 28.0, 14.0, 1.2, alpha(accent, 0.55 * a));

    let icx = x + 17.0;
    let hole = mix(pal.surface, accent, 0.2);
    match probe {
        StoreDetailAssetProbe::Checking => {
            icons::spinner(p, icx, cy, 6.5, 2.0, fg);
        }
        StoreDetailAssetProbe::Unavailable => {
            super::glyphs::glyph(p, super::glyphs::Glyph::Info, icx, cy, 14.0, fg, hole);
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Ready { .. }) => {
            icons::check(p, icx, cy, 14.0, fg);
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Offline { .. }) => {
            super::glyphs::draw_sd_card_icon(p, icx, cy, 15.0, fg, hole);
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Missing { .. }) => {
            super::glyphs::draw_prohibit_icon(p, icx, cy, 15.0, fg);
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::Unindexed { .. }) => {
            super::glyphs::glyph(p, super::glyphs::Glyph::Storage, icx, cy, 14.0, fg, hole);
        }
        StoreDetailAssetProbe::Ready(StoreAssetReadiness::NotRequired) => {}
    }
    p.text_mid(&fit, x + icon_pad, cy, 19.0, Weight::Bold, fg);
    w
}

const ASSET_BANNER_TOP: f32 = ACTION_HEIGHT + 18.0;
const ASSET_BANNER_LINE: f32 = 25.0;
const ASSET_BANNER_PADDING: f32 = 12.0;
const ASSET_BANNER_HEIGHT: f32 = 2.0 * (ASSET_BANNER_PADDING + ASSET_BANNER_LINE);
const ASSET_BANNER_SPACE: f32 = ASSET_BANNER_HEIGHT + 16.0;

/// A two-line local-file notice beneath the Store actions.
fn asset_readiness_banner(
    p: &mut Painter,
    app: &App,
    probe: StoreDetailAssetProbe<'_>,
    y: f32,
    a: f32,
) {
    let StoreDetailAssetProbe::Ready(readiness) = probe else { return };
    if a <= 0.01 || y + ASSET_BANNER_HEIGHT < 0.0 || y > p.h {
        return;
    }
    let l = app.lang();
    let (msg, accent) = match readiness {
        StoreAssetReadiness::NotRequired => return,
        StoreAssetReadiness::Ready { volume_label } => {
            let text = if volume_label.is_empty() {
                T::StoreAssetReadyLocalNote.get(l).to_string()
            } else {
                T::StoreAssetReadyNote.fmt(l, &[volume_label])
            };
            (text, rgb(super::glyphs::GREEN))
        }
        StoreAssetReadiness::Offline { slot_title, volume_label } => (
            T::StoreAssetOfflineNote.fmt(l, &[slot_title, volume_label]),
            rgb(super::glyphs::ORANGE),
        ),
        StoreAssetReadiness::Missing { slot_title, manual_only } => {
            let text = if *manual_only {
                T::StoreAssetManualOnlyNote.fmt(l, &[slot_title])
            } else {
                T::StoreAssetMissingNote.fmt(l, &[slot_title])
            };
            (text, rgb(super::glyphs::RED))
        }
        StoreAssetReadiness::Unindexed { slot_title } => (
            T::StoreAssetUnindexedNote.fmt(l, &[slot_title]),
            rgb(super::glyphs::GREY),
        ),
    };

    let full_w = p.w - MARGIN * 2.0;
    let icon_area = 44.0;
    let text_w = (full_w - icon_area - 16.0).max(120.0);
    let mut lines = p.wrap(&msg, text_w, 19.0, Weight::Regular);
    if lines.len() > 2 {
        let tail = lines[1..].join(" ");
        lines.truncate(1);
        lines.push(super::fit_line(p, &tail, text_w, 19.0, Weight::Regular).into_owned());
    }
    let line_h = ASSET_BANNER_LINE;
    let pad_y = ASSET_BANNER_PADDING;
    let h = pad_y * 2.0 + lines.len().max(1) as f32 * line_h;

    if y + h >= 0.0 {
        let pal = p.colors();
        let bg = alpha(accent, (if pal.dark { 0.16 } else { 0.11 }) * a);
        let fg = alpha(super::glyphs::tone(p, accent), a);
        p.rect(MARGIN, y, full_w, h, 14.0, bg);
        p.outline(MARGIN, y, full_w, h, 14.0, 1.3, alpha(accent, 0.45 * a));

        let icx = MARGIN + 22.0;
        let icy = y + h * 0.5;
        let hole = mix(pal.surface, accent, 0.2);
        match readiness {
            StoreAssetReadiness::Ready { .. } => icons::check(p, icx, icy, 18.0, fg),
            StoreAssetReadiness::Offline { .. } => super::glyphs::draw_sd_card_icon(p, icx, icy, 19.0, fg, hole),
            StoreAssetReadiness::Missing { .. } => super::glyphs::draw_prohibit_icon(p, icx, icy, 19.0, fg),
            StoreAssetReadiness::Unindexed { .. } => {
                super::glyphs::glyph(p, super::glyphs::Glyph::Storage, icx, icy, 18.0, fg, hole);
            }
            StoreAssetReadiness::NotRequired => {}
        }
        let first_cy = y + pad_y + line_h * 0.5;
        for (i, line) in lines.iter().enumerate() {
            p.text_mid(line, MARGIN + icon_area, first_cy + i as f32 * line_h, 19.0, Weight::Regular, fg);
        }
    }
}

pub fn home(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let left = chrome::status(p, app);
    chrome::page_title(p, app.t(T::Store), left);
    if app.store.saved || app.store.active_catalog_offline_fallback() {
        let min_x = MARGIN + 140.0;
        let avail = (left - 24.0 - min_x).max(0.0);
        if avail >= 60.0 {
            let note = p.fit(app.t(T::StoreSaved), (avail - 26.0).max(20.0), 19.0, Weight::Regular);
            let w = (p.measure(&note, 19.0, Weight::Regular) + 26.0).min(avail);
            let x = left - 24.0 - w;
            p.rect(x, TOP_H / 2.0 - 15.0, w, 30.0, 15.0, alpha(pal.warning, 0.18));
            p.text_center(&note, x + w / 2.0, TOP_H / 2.0, 19.0, Weight::Regular, pal.warning);
        }
    }
    let mut hints = vec![("B", app.t(T::Back))];
    let store = &app.store;
    if store.rows.is_empty() {
        hints.extend([("X", app.t(T::StoreLink)), ("Y", app.t(T::Search))]);
        state_card(p, app, &store.home);
        if matches!(store.home, Load::Failed(_)) {
            let retry = if matches!(&store.home, Load::Failed(err) if app.store_error_is_no_network(err)) {
                T::StoreWifi
            } else {
                T::StoreRetry
            };
            hints.push(("A", app.t(retry)));
        }
        chrome::hints(p, app, &hints);
        return;
    }

    // The tabs under the title, and the one shown under them: Featured as a
    // gallery of large cards, the rest as a grid of icons. Games and Apps also
    // show a secondary runtime platform bar right below the primary tabs.
    let cells = GRID;
    let Some(row) = store.shown() else { return };
    let has_platforms = row.kind.has_platforms();
    let platform = store.active_platform().unwrap_or_default();
    if has_platforms {
        hints.push(("L2/R2", app.t(T::FilterPlatform)));
    }
    hints.extend([("X", app.t(T::StoreLink)), ("Y", app.t(T::Search))]);

    let (tabs_y, tab_h, sub_y, top, shown_top) = home_metrics(has_platforms, cells.tab_gap);
    let bottom = p.h - BOTTOM_H - 8.0;
    let tab_switched = ui.store_tab.0 != store.tab;
    let platform_switched = !tab_switched && has_platforms && ui.store_platform.0 != platform;
    if tab_switched {
        ui.store_tab = (store.tab, app.time);
        ui.store_platform = (platform, app.time - 1.0);
        ui.art.clear_low_priority();
    } else if platform_switched {
        ui.store_platform = (platform, app.time);
        ui.art.clear_low_priority();
    }
    let switched = tab_switched || platform_switched;
    let col = store.col();
    let pop = ui.tile_pop.update((30 + store.tab as u8, col), dt);
    let featured = row.kind == RowKind::Featured;
    let slots = row.slots();
    let catalog_status = store.active_catalog_status();
    let is_loading = matches!(catalog_status, CatalogStatus::Loading);
    let loading_more = store.active_catalog_loading_more();
    let room = bottom - top;
    let (focus_top, item_h, max_scroll) = if featured {
        (0.0, room, 0.0)
    } else {
        let extra = if loading_more { 44.0 } else { 0.0 };
        let max = (slots.div_ceil(cells.columns).saturating_sub(1) as f32 * cells.row + cells.cell_h + extra - room).max(0.0);
        ((col / cells.columns) as f32 * cells.row, cells.cell_h, max)
    };
    let target = ui.store_y.0.max(focus_top + item_h - room).min(focus_top).clamp(0.0, max_scroll);
    ui.store_y.0 = target;
    // A tab or platform shows at its own place at once, as it slides in.
    ui.store_y.1 = if switched { target } else { approach(ui.store_y.1, target, 18.0, dt) };
    let scroll = ui.store_y.1;
    let shown = (shown_top, p.h - BOTTOM_H);
    if slots > 0 && featured {
        // The gallery clips its cards to their frame; its focus ring and
        // dots reach below the area the grids scroll in.
        gallery(ui, p, app, (top, bottom), pop, switched, dt);
    } else {
        p.push_clip(rayui::geom::Rect::new(0.0, shown.0, p.w, shown.1 - shown.0));
        if slots == 0 {
            match catalog_status {
                CatalogStatus::Loading => loading_tab(p, app, top, bottom),
                CatalogStatus::Failed(error) => failed_tab(p, app, error, top, bottom),
                CatalogStatus::Ready { .. } => empty_tab(p, app, row.kind, platform, top, bottom),
            }
        } else {
            let visible = cells.visible_slots(slots, top - scroll, shown);
            grid(ui, p, app, top - scroll, pop, shown, visible.clone());
            if loading_more {
                let spinner_y = top - scroll + slots.div_ceil(cells.columns) as f32 * cells.row + 12.0;
                if spinner_y + 24.0 >= shown.0 && spinner_y - 24.0 <= shown.1 {
                    icons::spinner(p, p.w / 2.0, spinner_y, 14.0, 3.5, pal.primary);
                }
            }
            prefetch_icons(ui, app, visible, cells.columns);
        }
        p.pop_clip();
    }
    tabs(p, app, tabs_y, tab_h);
    if let Some(sub_y) = sub_y {
        let bar_active = store.bar_focused || (slots == 0 && !is_loading);
        platform_tabs(ui, p, app, platform, bar_active, sub_y, dt);
    }
    scroll_bar(p, top, bottom, scroll, max_scroll);
    if store.bar_focused && slots > 0 {
        hints.push(("A", app.t(T::StoreBrowse)));
    } else if slots > 0 {
        let open = if store.update_all_focused() { T::StoreUpdateAll } else { T::StoreDetails };
        hints.push(("A", app.t(open)));
    } else if let CatalogStatus::Failed(error) = catalog_status {
        let retry = if app.store_error_is_no_network(error) { T::StoreWifi } else { T::StoreRetry };
        hints.push(("A", app.t(retry)));
    }
    chrome::hints(p, app, &hints);
}

/// Vertical layout of the Store's primary tabs, optional secondary platform bar,
/// first grid row (`top`), and scroll clip ceiling (`shown_top`).
fn home_metrics(has_platforms: bool, tab_gap: f32) -> (f32, f32, Option<f32>, f32, f32) {
    if has_platforms {
        let tabs_y = TOP_H - 4.0;
        let sub_y = tabs_y + COMPACT_TAB_H + SUB_TAB_OFFSET;
        let shown_top = sub_y + SUB_TAB_H;
        (tabs_y, COMPACT_TAB_H, Some(sub_y), shown_top + SUB_TAB_GAP, shown_top)
    } else {
        let tabs_y = TOP_H - 2.0;
        let shown_top = tabs_y + TAB_H;
        (tabs_y, TAB_H, None, shown_top + tab_gap, shown_top)
    }
}

/// Featured: one large card frame that stays in place while the cards'
/// contents slide through it, in like the grids when L or R shows the tab,
/// with a dot for each card under it. Only cards in the frame are drawn.
fn gallery(ui: &mut Ui, p: &mut Painter, app: &App, (top, bottom): (f32, f32), pop: f32, switched: bool, dt: f32) {
    let pal = p.colors();
    let store = &app.store;
    let Some(row) = store.shown() else { return };
    let (count, col) = (row.cards.len(), store.col());
    let w = p.w - MARGIN * 2.0;
    let dots = if count > 1 { GALLERY_DOTS } else { 0.0 };
    let h = (bottom - top - dots).min(w * 0.5).max(160.0);
    let target = col as f32 * w;
    ui.store_x = if switched { target } else { approach(ui.store_x, target, 18.0, dt) };
    if switched || ui.featured_landed.0 != Some(col) {
        ui.featured_landed = (Some(col), app.time);
    }
    // Prefetch adjacent covers (`col±1`) into VRAM while settled so switching is instant.
    if (ui.store_x - target).abs() <= 2.0 {
        for neighbor in [col.checked_sub(1), (col + 1 < count).then_some(col + 1)].into_iter().flatten() {
            if let Some(path) = store.art_path(row.cards[neighbor].device_cover_url.as_deref()) {
                ui.art.prefetch(path, Shape::Frame, app.time);
            }
        }
    }
    let slide = 1.0 - ease_out(((app.time - ui.store_tab.1) / TAB_SLIDE) as f32);
    let frame = MARGIN + slide * 40.0;
    // Hoist shadow once outside clip (using hollow opaque-occluded shadow).
    p.shadow_under_opaque(frame, top, w, h, FEATURE_RADIUS, 16.0, 0.6, true);
    let window = (frame, top, w, h, FEATURE_RADIUS);
    let kb_t = ease_out(((app.time - ui.featured_landed.1) / KEN_BURNS_SEC) as f32);
    p.push_clip(rayui::geom::Rect::new(frame, top, w, h));
    for (i, g) in row.cards.iter().enumerate() {
        let x = frame + i as f32 * w - ui.store_x;
        if x + w > frame && x < frame + w {
            let parallax_x = ((x - frame) / w.max(1.0)).clamp(-1.0, 1.0) * 0.15;
            let zoom = if i == col { 1.04 - 0.04 * kb_t } else { 1.0 };
            feature_card(ui, p, app, g, (x, top, w, h), window, parallax_x, zoom);
        }
    }
    p.pop_clip();
    focus_ring(p, frame, top, w, h, FEATURE_RADIUS, pop);
    ui.card_rect = Some((frame, top, w, h));
    if count > 1 {
        let (dot, gap, wide) = (8.0, 8.0, 24.0);
        let mut x = (p.w - (count - 1) as f32 * (dot + gap) - wide) / 2.0;
        let cy = top + h + dots / 2.0 + 6.0;
        for i in 0..count {
            let dw = if i == col { wide } else { dot };
            let c = if i == col { p.focus_color() } else { alpha(pal.on_surface_variant, 0.4) };
            p.rect(x, cy - dot / 2.0, dw, dot, dot / 2.0, c);
            x += dw + gap;
        }
    }
}

/// Inline loading state inside the grid viewport while a platform catalog fetches.
fn loading_tab(p: &mut Painter, app: &App, top: f32, bottom: f32) {
    let pal = p.colors();
    let (cx, cy) = (p.w / 2.0, (top + bottom) / 2.0 - 24.0);
    icons::spinner(p, cx, cy, 20.0, 4.5, pal.primary);
    p.text_center(app.t(T::StoreLoadingList), cx, cy + 54.0, 24.0, Weight::Display, pal.on_surface);
}

/// Inline network / offline failure state for a specific platform catalog.
fn failed_tab(p: &mut Painter, app: &App, error: &Error, top: f32, bottom: f32) {
    let pal = p.colors();
    let (cx, cy) = (p.w / 2.0, (top + bottom) / 2.0 - 46.0);
    let (title, body) = if app.store_error_is_no_network(error) {
        icons::wifi(p, cx, cy, 62.0, 0, pal.on_surface_variant, alpha(pal.on_surface_variant, 0.3));
        (app.t(T::StoreOffline).to_string(), app.t(T::StoreOfflineBody).to_string())
    } else {
        icons::bag(p, cx, cy, 62.0, alpha(pal.on_surface_variant, 0.8), mix(pal.background_bottom, pal.background_top, 0.5));
        (app.t(T::StoreUnreachable).to_string(), error.to_string())
    };
    p.text_center(&title, cx, cy + 70.0, 26.0, Weight::Display, pal.on_surface);
    let w = (p.w - MARGIN * 2.0).min(640.0);
    for (i, line) in p.wrap(&body, w, 20.0, Weight::Regular).iter().take(2).enumerate() {
        p.text_center(line, cx, cy + 108.0 + i as f32 * 27.0, 20.0, Weight::Regular, pal.on_surface_variant);
    }
}

/// A tab with nothing in it: Updates while everything is up to date, a
/// platform with no listed gizlets yet, or an empty category.
fn empty_tab(p: &mut Painter, app: &App, kind: RowKind, platform: PlatformFilter, top: f32, bottom: f32) {
    let pal = p.colors();
    let (cx, cy) = (p.w / 2.0, (top + bottom) / 2.0 - 46.0);
    let (title, body) = if kind == RowKind::Updates {
        icons::check(p, cx, cy, 64.0, pal.success);
        (T::StoreUpToDate, T::StoreUpToDateBody)
    } else if kind == RowKind::Games && platform != PlatformFilter::All {
        icons::gamepad(p, cx, cy, 64.0, alpha(pal.on_surface_variant, 0.8), mix(pal.background_bottom, pal.background_top, 0.5));
        (T::StoreEmptyGamesPlatform, T::StoreEmptyPlatformBody)
    } else if kind == RowKind::Apps && platform != PlatformFilter::All {
        icons::bag(p, cx, cy, 64.0, alpha(pal.on_surface_variant, 0.8), mix(pal.background_bottom, pal.background_top, 0.5));
        (T::StoreEmptyAppsPlatform, T::StoreEmptyPlatformBody)
    } else {
        icons::bag(p, cx, cy, 64.0, alpha(pal.on_surface_variant, 0.8), mix(pal.background_bottom, pal.background_top, 0.5));
        (T::StoreEmptyTab, T::StoreEmptyTabBody)
    };
    p.text_center(app.t(title), cx, cy + 70.0, 26.0, Weight::Display, pal.on_surface);
    let w = (p.w - MARGIN * 2.0).min(640.0);
    for (i, line) in p.wrap(app.t(body), w, 20.0, Weight::Regular).iter().take(2).enumerate() {
        p.text_center(line, cx, cy + 108.0 + i as f32 * 27.0, 20.0, Weight::Regular, pal.on_surface_variant);
    }
}

fn prefetch_icons(ui: &mut Ui, app: &App, slots: Range<usize>, columns: usize) {
    let store = &app.store;
    let mut prefetch = |tab: usize, range: Range<usize>| {
        let Some(row) = store.rows.get(tab) else { return };
        for slot in range.start..range.end.min(row.slots()) {
            let url = row.card(slot).and_then(|card| card.device_icon_url.as_deref());
            if let Some(path) = store.art_path(url) {
                ui.art.prefetch(path, Shape::Icon, app.time);
            }
        }
    };
    prefetch(store.tab, slots.start..slots.end + columns);
    prefetch(store.tab, slots.start.saturating_sub(columns)..slots.start);
    for tab in [store.tab.checked_sub(1), Some(store.tab + 1)].into_iter().flatten() {
        let focus = store.cols.get(tab).copied().unwrap_or(0) / columns * columns;
        prefetch(tab, focus..focus + 2 * columns);
    }
}

/// What the home shows without lists: loading, offline or unreachable.
fn state_card(p: &mut Painter, app: &App, home: &Load<Vec<Summary>>) {
    let pal = p.colors();
    let w = 560.0f32.min(p.w - MARGIN * 2.0);
    let h = 300.0f32.min((p.h - TOP_H - BOTTOM_H - 24.0).max(200.0));
    let x = (p.w - w) / 2.0;
    let y = TOP_H + ((p.h - TOP_H - BOTTOM_H) - h) * 0.5;
    p.rect(x, y, w, h, 28.0, alpha(pal.surface, 0.75));
    p.outline(x, y, w, h, 28.0, 2.0, alpha(pal.outline, 0.8));
    let cx = x + w / 2.0;
    let (title, body, is_spinner) = match home {
        Load::Loading => (app.t(T::StoreLoading).to_string(), String::new(), true),
        Load::Failed(error) if app.store_error_is_no_network(error) => {
            (app.t(T::StoreOffline).to_string(), app.t(T::StoreOfflineBody).to_string(), false)
        }
        Load::Failed(error) => (app.t(T::StoreUnreachable).to_string(), error.to_string(), false),
        Load::Ready(_) => (app.t(T::StoreNoResults).to_string(), String::new(), false),
    };
    let body_lines: Vec<String> = if body.is_empty() {
        Vec::new()
    } else {
        p.wrap(&body, w - 80.0, 21.0, Weight::Regular).into_iter().take(3).collect()
    };
    let icon_half = if is_spinner { 22.0 } else { 36.0 };
    let title_offset = icon_half + 36.0;
    let body_offset = title_offset + 40.0;
    let bottom_rel = if body_lines.is_empty() {
        title_offset + 14.0
    } else {
        body_offset + (body_lines.len() - 1) as f32 * 29.0 + 10.5
    };
    let total_h = icon_half + bottom_rel;
    let icon_cy = y + (h - total_h) * 0.5 + icon_half;
    match home {
        Load::Loading => icons::spinner(p, cx, icon_cy, 22.0, 5.0, pal.primary),
        Load::Failed(error) if app.store_error_is_no_network(error) => {
            icons::wifi(p, cx, icon_cy, 72.0, 0, pal.on_surface_variant, alpha(pal.on_surface_variant, 0.3))
        }
        Load::Failed(_) | Load::Ready(_) => {
            icons::bag(p, cx, icon_cy, 72.0, alpha(pal.on_surface_variant, 0.8), pal.surface)
        }
    }
    let title_fit = p.fit(&title, w - 64.0, 28.0, Weight::Display);
    p.text_center(&title_fit, cx, icon_cy + title_offset, 28.0, Weight::Display, pal.on_surface);
    for (i, line) in body_lines.iter().enumerate() {
        p.text_center(line, cx, icon_cy + body_offset + i as f32 * 29.0, 21.0, Weight::Regular, pal.on_surface_variant);
    }
}

/// A large card in Featured: the gizlet's cover (drawn via GPU `FrameShader` with
/// true `r=26` rounded slide window, exact `pow(1.2/1.4)` scrim, `0.85×` parallax,
/// and `1.04→1.00` Ken Burns settle), or its icon large at the right when uncovered.
#[allow(clippy::too_many_arguments)]
fn feature_card(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    g: &Summary,
    (x, y, w, h): Rect,
    window: (f32, f32, f32, f32, f32),
    parallax_x: f32,
    zoom: f32,
) {
    let pal = p.colors();
    let radius = FEATURE_RADIUS;
    let base = base_color(p, g);
    let cover = app.store.art_path(g.device_cover_url.as_deref());
    let tx = x + 40.0;
    let mut text_w = w * 0.56;
    if let Some((texture, fade)) = cover.and_then(|path| ui.art.get(path, Shape::Frame, app.time)) {
        let shown = ease_out(fade);
        // Zero overdraw: skip full-card solid base once the cover is fully opaque.
        if shown < 1.0 {
            p.rect(x, y, w, h, radius, mix(base, pal.background_bottom, 0.35));
        }
        ui.art.draw_frame(
            p,
            texture,
            FrameDraw {
                x,
                y,
                w,
                h,
                radius,
                scrim: true,
                tint: tint(shown),
                window: Some(window),
                parallax_x,
                zoom,
                border: None,
            },
        );
    } else {
        p.rect(x, y, w, h, radius, mix(base, pal.background_bottom, 0.35));
        // No cover: the gizlet's icon, large, at the right, and the text short of it.
        let size = (h * 0.62).min(w * 0.3);
        let icon_x = x + w - size - 48.0;
        tile(ui, p, app, g, &Tile { x: icon_x, y: y + (h - size) / 2.0, size }, size * super::glyphs::CARD_CORNER, true);
        text_w = text_w.min(icon_x - 28.0 - tx);
    }

    let mut cx = tx;
    cx += chip(p, kind_label(app, g), cx, y + 46.0, tint(0.2), WHITE) + 10.0;
    if !g.is_service() && !g.is_runtime() {
        if let Some(plat) = PlatformFilter::non_native(g.platform.as_deref()) {
            cx += chip(p, app.t(plat.label()), cx, y + 46.0, alpha(pal.primary, 0.35), WHITE) + 10.0;
        }
    }
    if let Some((_, status)) = app.store.job_for(&g.repo) {
        chip(p, &status.label(app.lang()), cx, y + 46.0, alpha(pal.primary, 0.9), pal.on_primary);
    } else if app.installed_kind(&g.id).is_some() {
        chip(p, app.t(T::StoreInstalledChip), cx, y + 46.0, alpha(pal.success, 0.85), WHITE);
    }
    let lang = app.lang_code();
    let name = p.fit(g.name_for(lang), text_w, 44.0, Weight::Display);
    p.text_mid(&name, tx, y + 104.0, 44.0, Weight::Display, WHITE);
    // As many lines as fit above the rating, up to three; cached by (repo, lang, width, room).
    let room = if h < 220.0 { 0 } else { (((h - 220.0) / 31.0).floor() as usize + 1).min(3) };
    if room > 0 {
        let wrap_key = (g.repo.clone(), lang, text_w.round().to_bits(), room);
        if !ui.featured_wrap_cache.entries.contains_key(&wrap_key) {
            if ui.featured_wrap_cache.entries.len() >= 64 {
                ui.featured_wrap_cache.entries.clear();
            }
            let description = g.description_for(lang).unwrap_or("");
            let mut lines = p.wrap(description, text_w, 23.0, Weight::Regular);
            if lines.len() > room {
                let rest = lines[room - 1..].join(" ");
                lines.truncate(room - 1);
                lines.push(p.fit(&format!("{rest} …"), text_w, 23.0, Weight::Regular));
            }
            ui.featured_wrap_cache.entries.insert(wrap_key.clone(), lines);
        }
        if let Some(lines) = ui.featured_wrap_cache.entries.get(&wrap_key) {
            for (i, line) in lines.iter().enumerate() {
                p.text_mid(line, tx, y + 152.0 + i as f32 * 31.0, 23.0, Weight::Regular, tint(0.86));
            }
        }
    }
    stars(p, g, tx, y + h - 40.0, 20.0, WHITE);
}

/// A tab's name on the home page.
fn tab_title(app: &App, kind: RowKind) -> &'static str {
    app.t(match kind {
        RowKind::Featured => T::StoreFeatured,
        RowKind::Games => T::Games,
        RowKind::Apps => T::Apps,
        RowKind::Services => T::Services,
        RowKind::Updates => T::StoreUpdates,
    })
}

/// The tabs' names in a strip, the one shown pill-filled, between the L and R
/// that go through them; Updates carries how many there are. Names shrink to
/// fit; past that, the strip keeps the shown one in view.
fn tabs(p: &mut Painter, app: &App, y: f32, tab_h: f32) {
    let pal = p.colors();
    let store = &app.store;
    let lists = 0..store.rows.len();
    let cy = y + tab_h / 2.0;
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);
    let updates = store.updates.iter().filter(|u| u.has_update()).count();
    let many = lists.len() > 1;
    let (lg, rg) = (chrome::glyph(app, "L").to_string(), chrome::glyph(app, "R").to_string());
    let (lw, rw) = (icons::pill_width(p, &lg, 26.0), icons::pill_width(p, &rg, 26.0));
    let (left, right) = if many { (MARGIN + lw + 18.0, p.w - MARGIN - rw - 18.0) } else { (MARGIN, p.w - MARGIN) };
    let labels: Vec<_> = store.rows.iter().map(|row| {
        let title = tab_title(app, row.kind);
        if row.kind == RowKind::Updates && updates > 0 { format!("{title} · {updates}") } else { title.to_string() }
    }).collect();
    let widths: Vec<_> = labels.iter().map(|title| (p.measure(title, 21.0, Weight::Bold) + 30.0).min(right - left)).collect();
    let gap = 6.0;
    let selected = store.tab;
    let end = widths[..=selected].iter().sum::<f32>() + gap * selected as f32;
    let mut x = left - (end - (right - left)).max(0.0);
    p.push_clip(rayui::geom::Rect::new(left, y, right - left, tab_h));
    for (index, (label, width)) in labels.iter().zip(widths).enumerate() {
        let on = index == selected;
        if on {
            p.rect(x, y + 2.0, width, tab_h - 4.0, (tab_h - 4.0) / 2.0, pal.on_surface);
        }
        let label = p.fit(label, width - 26.0, 21.0, Weight::Bold);
        p.text_center(&label, x + width / 2.0, y + tab_h / 2.0, 21.0, Weight::Bold, if on { pal.background_bottom } else { pal.on_surface_variant });
        x += width + gap;
    }
    p.pop_clip();
    if many {
        let first = store.tab == lists.start;
        let last = store.tab + 1 == lists.end;
        icons::pill_glyph(p, &lg, MARGIN + lw / 2.0, cy, 26.0, alpha(pal.on_surface_variant, if first { 0.35 } else { 0.9 }), hole);
        icons::pill_glyph(p, &rg, p.w - MARGIN - rw / 2.0, cy, 26.0, alpha(pal.on_surface_variant, if last { 0.35 } else { 0.9 }), hole);
    }
}

/// Secondary runtime platform bar shown under Games and Apps (`L2` / `R2` or D-pad `↑`).
/// Uses a subordinate accent tint while focus is in the grid, and switches to a solid
/// primary fill with a pulsing focus ring when the bar itself holds focus.
fn platform_tabs(ui: &mut Ui, p: &mut Painter, app: &App, filter: PlatformFilter, focused: bool, y: f32, dt: f32) {
    let pal = p.colors();
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);
    let cy = y + SUB_TAB_H / 2.0;
    let (lg, rg) = ("L2", "R2");
    let glyph_h = 22.0;
    let (lw, rw) = (icons::pill_width(p, lg, glyph_h), icons::pill_width(p, rg, glyph_h));
    let left = MARGIN + lw + 14.0;
    let right = p.w - MARGIN - rw - 14.0;
    let labels: Vec<&'static str> = PlatformFilter::ALL.iter().map(|f| app.t(f.label())).collect();
    let widths: Vec<f32> = labels
        .iter()
        .map(|l| (p.measure(l, 18.0, Weight::Bold) + 22.0).min(right - left))
        .collect();
    let gap = 5.0;
    let selected = PlatformFilter::ALL.iter().position(|&f| f == filter).unwrap_or(0);
    let pop = if focused { ui.button_pop.update((39, selected), dt) } else { 0.0 };
    let end = widths[..=selected].iter().sum::<f32>() + gap * selected as f32;
    let mut x = left - (end - (right - left)).max(0.0);
    let pill_h = SUB_TAB_H - 4.0;
    let pill_y = y + 2.0;
    let pill_r = pill_h / 2.0;
    // Allow headroom inside the clip so the compact chip focus ring never slices off
    // while keeping clear of the primary tabs above and L2/R2 glyphs on the sides.
    p.push_clip(rayui::geom::Rect::new(left - 7.0, y - 7.0, (right - left) + 14.0, SUB_TAB_H + 14.0));
    let sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
    let ring_c = mix(p.focus_color(), WHITE, sheen * 0.35);
    let ring_pad = 3.0 + pop * 1.5;
    for (index, (label, width)) in labels.iter().zip(widths).enumerate() {
        let on = index == selected;
        let fg = if on && focused {
            p.rect(x, pill_y, width, pill_h, pill_r, pal.primary);
            p.outline(
                x - ring_pad - 2.0,
                pill_y - ring_pad - 2.0,
                width + 2.0 * (ring_pad + 2.0),
                pill_h + 2.0 * (ring_pad + 2.0),
                pill_r + ring_pad + 2.0,
                2.5,
                alpha(ring_c, 0.24),
            );
            p.outline(
                x - ring_pad,
                pill_y - ring_pad,
                width + 2.0 * ring_pad,
                pill_h + 2.0 * ring_pad,
                pill_r + ring_pad,
                2.5,
                ring_c,
            );
            pal.on_primary
        } else if on {
            let tint_a = if pal.dark { 0.20 } else { 0.14 };
            p.rect(x, pill_y, width, pill_h, pill_r, alpha(pal.primary, tint_a));
            p.outline(x, pill_y, width, pill_h, pill_r, 1.5, alpha(pal.primary, 0.55));
            pal.primary
        } else {
            pal.on_surface_variant
        };
        let label = p.fit(label, width - 16.0, 18.0, Weight::Bold);
        p.text_center(&label, x + width / 2.0, cy, 18.0, Weight::Bold, fg);
        x += width + gap;
    }
    p.pop_clip();
    let first = selected == 0;
    let last = selected + 1 == PlatformFilter::ALL.len();
    icons::pill_glyph(p, lg, MARGIN + lw / 2.0, cy, glyph_h, alpha(pal.on_surface_variant, if first { 0.35 } else { 0.85 }), hole);
    icons::pill_glyph(p, rg, p.w - MARGIN - rw / 2.0, cy, glyph_h, alpha(pal.on_surface_variant, if last { 0.35 } else { 0.85 }), hole);
}

/// The tab shown as a grid of icons with a name and a line under each,
/// four across, sliding in from the side L or R came from.
/// Only rows within `shown`, the top and bottom of what shows, are drawn.
fn grid(ui: &mut Ui, p: &mut Painter, app: &App, top: f32, pop: f32, shown: (f32, f32), slots: Range<usize>) {
    let pal = p.colors();
    let Some(row) = app.store.shown() else { return };
    let size = GRID_TILE;
    let columns = STORE_COLUMNS;
    let step = ((p.w - MARGIN * 2.0 - size) / (columns - 1) as f32).min(GRID_STEP_MAX);
    let grid_w = (columns - 1) as f32 * step + size;
    let col = app.store.col();
    let tab_slide = 1.0 - ease_out(((app.time - ui.store_tab.1) / TAB_SLIDE) as f32);
    let plat_slide = 1.0 - ease_out(((app.time - ui.store_platform.1) / PLATFORM_SLIDE) as f32);
    let x0 = (p.w - grid_w) * 0.5 + tab_slide * 40.0 + plat_slide * 20.0;
    for slot in slots {
        let x = x0 + (slot % columns) as f32 * step;
        let ty = top + (slot / columns) as f32 * GRID_ROW;
        let cx = x + size / 2.0;
        let edge_max = (2.0 * (cx - 8.0).min(p.w - 16.0 - cx)).max(size);
        let label_max = (step - 6.0).min(edge_max);
        let on = !app.store.bar_focused && slot == col;
        let overhang = if on { 14.0 } else { 8.0 };
        let tile_visible = ty - overhang < shown.1 && ty + size + 12.0 > shown.0;
        let label_c = if on { pal.on_surface } else { pal.on_surface_variant };
        let shape = Tile { x, y: ty, size };
        let Some(g) = row.card(slot) else {
            // "Update all": a button the size of a tile.
            if tile_visible {
                shape.background(p, pal.primary);
                icons::restart(p, cx, ty + size / 2.0, size * 0.42, pal.on_primary);
                if on {
                    shape.focus(p, pop);
                }
            }
            let label = p.fit(app.t(T::StoreUpdateAll), label_max, 21.0, Weight::Regular);
            p.text_center(&label, cx, ty + size + 24.0, 21.0, Weight::Regular, label_c);
            continue;
        };
        if tile_visible && !tile(ui, p, app, g, &shape, 4.0, true) {
            badge(p, app, g, &shape);
            channel_badge(p, app, g, &shape);
            needs_update_badge(p, app, g, &shape);
        }
        if on {
            if tile_visible {
                shape.focus(p, pop);
            }
            ui.card_rect = Some((x, ty, size, size));
        }
        // The name, or what the Store is doing with it while it downloads or installs.
        let weight = if on { Weight::Bold } else { Weight::Regular };
        let (label, color) = match app.store.job_for(&g.repo) {
            Some((_, status)) => (status.label(app.lang()), pal.primary),
            None => (g.name_for(app.lang_code()).to_string(), label_c),
        };
        let label = p.fit(&label, label_max, 21.0, weight);
        p.text_center(&label, cx, ty + size + 24.0, 21.0, weight, color);
        // An update back to an older stable release says so under the name.
        let back = row.kind == RowKind::Updates && app.store.job_for(&g.repo).is_none()
            && app.store.update_for(&g.id).is_some_and(|u| u.is_downgrade());
        if back {
            let note = p.fit(app.t(T::StoreBackToStable), label_max, 17.0, Weight::Regular);
            p.text_center(&note, cx, ty + size + 46.0, 17.0, Weight::Regular, pal.warning);
        }
    }
}

/// A thin bar at the right edge, while the page is longer than the screen,
/// showing how far down it is scrolled.
fn scroll_bar(p: &mut Painter, top: f32, bottom: f32, scroll: f32, max: f32) {
    if max <= 0.0 {
        return;
    }
    let pal = p.colors();
    let (x, w, h) = (p.w - MARGIN / 2.0 - 2.0, 4.0, bottom - top);
    let thumb = (h * h / (h + max)).max(40.0).min(h);
    p.rect(x, top, w, h, w / 2.0, alpha(pal.on_surface_variant, 0.15));
    p.rect(x, top + (h - thumb) * (scroll / max).clamp(0.0, 1.0), w, thumb, w / 2.0, alpha(pal.on_surface_variant, 0.6));
}

/// Wraps header metadata chips onto rows starting at `start_x`, returning `(x, dy)` per chip
/// and the extra height beyond the first row (`0.0` for 0–1 rows).
fn wrap_meta_chips(widths: &[f32], start_x: f32, max_x: f32) -> (Vec<(f32, f32)>, f32) {
    let mut pos = Vec::with_capacity(widths.len());
    let (mut cx, mut row) = (start_x, 0usize);
    for &cw in widths {
        if cx > start_x && cx + cw > max_x {
            cx = start_x;
            row += 1;
        }
        pos.push((cx, row as f32 * 34.0));
        cx += cw + 10.0;
    }
    (pos, row as f32 * 34.0)
}

/// Keep the probe on the first line. Channel and license may wrap below it
/// while there is still enough height for the title, actions and ROM notice.
fn detail_chips(
    widths: &[f32], start: f32, right: f32, primary: usize, has_probe: bool, available: f32,
) -> (Vec<(f32, f32)>, f32, Option<f32>) {
    if !has_probe {
        let (pos, extra) = wrap_meta_chips(widths, start, right);
        return (pos, extra, None);
    }
    let (mut pos, _) = wrap_meta_chips(&widths[..primary], start, right);
    let probe_x = start + widths[..primary].iter().map(|w| w + 10.0).sum::<f32>();
    let (secondary, _) = wrap_meta_chips(&widths[primary..], start, right);
    for (x, dy) in secondary {
        let offset = dy + 34.0;
        if available - offset < TOP_H + 46.0 {
            break;
        }
        pos.push((x, offset));
    }
    let extra = pos.last().map_or(0.0, |&(_, dy)| dy);
    (pos, extra, Some(probe_x))
}

const ACTION_GAP: f32 = 18.0;

/// Update, Open, Manage, Uninstall and Channel can all appear at once. Keep their
/// normal sizes when possible, otherwise share the row proportionally with short labels.
fn action_layout(
    m: &mut dyn rayui::paint::Measure,
    lang: gizlet_base::settings::Language,
    offers: &[Offer],
    room: f32,
) -> Vec<(String, f32)> {
    let available = (room - ACTION_GAP * offers.len().saturating_sub(1) as f32).max(0.0);
    let mut buttons: Vec<_> = offers
        .iter()
        .enumerate()
        .map(|(i, offer)| {
            let mut label = offer_label(lang, offer);
            if label.contains(['\r', '\n']) {
                label = label.replace(['\r', '\n'], " ");
            }
            let min_w = if i == 0 { 210.0 } else { 150.0 };
            let width = (m.text_width(&label, 24.0, Weight::Bold) + 56.0).max(min_w);
            (label, width)
        })
        .collect();
    if buttons.iter().map(|(_, w)| w).sum::<f32>() > available && !offers.is_empty() {
        let short_buttons: Vec<(String, f32)> = offers
            .iter()
            .map(|offer| {
                let short = match offer {
                    Offer::Channel(Some(channel)) => channel_name(*channel),
                    Offer::Channel(None) => T::ChannelDevOnly,
                    _ => offer_verb(offer),
                };
                let text = short.get(lang).replace(['\r', '\n'], " ");
                let min_w = (m.text_width(&text, 24.0, Weight::Bold) + 20.0).ceil();
                (text, min_w)
            })
            .collect();
        let total_min: f32 = short_buttons.iter().map(|(_, w)| *w).sum();
        if total_min <= available {
            let extra = ((available - total_min) / offers.len() as f32).floor();
            buttons = short_buttons
                .into_iter()
                .map(|(text, min_w)| (text, min_w + extra))
                .collect();
        } else {
            let width = (available / offers.len() as f32).floor();
            let text_w = (width - 20.0).max(0.0);
            buttons = short_buttons
                .into_iter()
                .map(|(text, _)| (super::fit_line(m, &text, text_w, 24.0, Weight::Bold).into_owned(), width))
                .collect();
        }
    }
    buttons
}

#[allow(clippy::too_many_arguments)]
fn detail_actions(ui: &mut Ui, p: &mut Painter, app: &App, offers: &[Offer], y: f32, opacity: f32, dt: f32, draw: bool) -> f32 {
    let pal = p.colors();
    let mut x = MARGIN;
    let Some(view) = &app.store.detail else { return x };
    let focused = match view.focus {
        DetailFocus::Actions(index) if view.viewer.is_none() => Some(index),
        _ => None,
    };
    let pop = if draw { ui.list_pop.update((40, focused.unwrap_or(99)), dt) } else { 0.0 };
    if let Some((_, status)) = app.store.job_for(&view.repo) {
        // The main button turns into the download: a ring that fills around
        // a stop button, which A presses while the download can be cancelled.
        const BUTTON: f32 = ACTION_HEIGHT;
        let (cx, cy) = (x + BUTTON / 2.0, y + BUTTON / 2.0);
        let cancellable = matches!(offers.first(), Some(Offer::CancelDownload(_)));
        if draw {
            p.circle(cx, cy, BUTTON / 2.0, alpha(pal.surface_variant, opacity));
            p.ring(cx, cy, 20.0, 24.0, 0.0, 360.0, alpha(pal.outline, opacity));
            if let Some(fraction) = status.fraction() {
                p.ring(cx, cy, 20.0, 24.0, -90.0, -90.0 + fraction * 360.0, alpha(pal.primary, opacity));
            } else if status.spinning() {
                icons::spinner(p, cx, cy, 24.0, 4.0, alpha(pal.primary, opacity));
            }
            if cancellable {
                p.rect(cx - 8.0, cy - 8.0, 16.0, 16.0, 3.0, alpha(pal.primary, opacity));
                if focused == Some(0) {
                    focus_ring(p, x, y, BUTTON, BUTTON, BUTTON / 2.0, pop);
                }
            }
        }
        x += BUTTON + 30.0;
        let label = status.label(app.lang());
        let detail = match status {
            JobStatus::Downloading(bytes, total) => Some(format!("{} / {}", human_size(bytes.min(total)), human_size(total))),
            _ => None,
        };
        let label_y = if detail.is_some() { cy - 13.0 } else { cy };
        let mut width = if draw {
            p.text_mid(&label, x, label_y, 23.0, Weight::Bold, alpha(pal.on_surface, opacity))
        } else {
            p.measure(&label, 23.0, Weight::Bold)
        };
        if let Some(detail) = &detail {
            let dw = if draw {
                p.text_mid(detail, x, cy + 15.0, 19.0, Weight::Regular, alpha(pal.on_surface_variant, opacity))
            } else {
                p.measure(detail, 19.0, Weight::Regular)
            };
            width = width.max(dw);
        }
        return x + width + 18.0;
    }
    let room = p.w - MARGIN * 2.0;
    let buttons = action_layout(p, app.lang(), offers, room);
    for (index, (offer, (label, width))) in offers.iter().zip(buttons).enumerate() {
        let primary = index == 0;
        if draw {
            let (bg, fg) = match offer {
                Offer::Uninstall => (pal.surface_variant, pal.error),
                _ if primary => (pal.primary, pal.on_primary),
                _ => (pal.surface_variant, pal.on_surface),
            };
            p.rect(x, y, width, ACTION_HEIGHT, 28.0, alpha(bg, opacity));
            p.text_center(&label, x + width / 2.0, y + 28.0, 24.0, Weight::Bold, alpha(fg, opacity));
            if focused == Some(index) {
                super::glyphs::tight_ring(p, x, y, width, ACTION_HEIGHT, 28.0, pop);
            }
        }
        x += width + ACTION_GAP;
    }
    x
}

/// Cached StoreDetail text wraps and follow links so scrolling does not
/// re-wrap descriptions/controls or rebuild `follow_links()` every frame.
#[derive(Default)]
pub(super) struct DetailCache {
    key: (u64, &'static str, bool, u32),
    desc_lines: Vec<String>,
    control_lines: Vec<(String, Vec<String>)>,
    /// The permissions an app declares, each as a chip's label, and the note under them.
    permissions: Vec<String>,
    permission_note: Vec<String>,
    links: Vec<Link>,
}

/// True when `StoreDetail` has a full-screen opaque viewer (`viewer` or `qr`)
/// open so the caller can skip drawing the background behind it.
pub(super) fn fullscreen_viewer_open(app: &App) -> bool {
    app.store_fullscreen_viewer_open()
}

enum DetailMedia<'a> {
    Video(&'a StoreVideo),
    Screenshot(&'a str),
}

fn format_duration(duration_ms: u64) -> String {
    let secs = (duration_ms + 500) / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn draw_play_badge(p: &mut Painter, cx: f32, cy: f32, r: f32, a: f32) {
    p.circle(cx, cy, r, alpha(rgb(0x000000), 0.62 * a));
    p.ring(cx, cy, r - 1.5, r, 0.0, 360.0, alpha(WHITE, 0.72 * a));
    let tri = r * 0.44;
    let ox = cx + r * 0.07;
    p.triangle(
        (ox - tri * 0.75, cy - tri * 0.9),
        (ox - tri * 0.75, cy + tri * 0.9),
        (ox + tri * 0.95, cy),
        alpha(WHITE, 0.96 * a),
    );
}

fn draw_video_pill(p: &mut Painter, clip: &StoreVideo, x: f32, y: f32, a: f32) {
    let label = clip
        .duration_ms
        .filter(|&ms| ms > 0)
        .map(|ms| format!("▶ {}", format_duration(ms)))
        .unwrap_or_else(|| "▶ MP4".into());
    let w = p.measure(&label, 15.0, Weight::Bold) + 16.0;
    p.rect(x, y, w, 24.0, 12.0, alpha(rgb(0x000000), 0.68 * a));
    p.text_center(&label, x + w * 0.5, y + 12.0, 15.0, Weight::Bold, alpha(WHITE, 0.95 * a));
}

/// A gizlet's page: its cover, what it is, what can be done, and more about it.
pub fn detail(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let Some(view) = &app.store.detail else { return };
    let data = view.data.ready();
    let shots = data.map_or(&[][..], |d| d.device_screenshots.as_slice());
    let mp4_videos = data.map_or_else(Vec::new, |d| d.mp4_videos());
    let mut media: Vec<DetailMedia<'_>> = Vec::with_capacity(mp4_videos.len() + shots.len());
    for clip in &mp4_videos {
        media.push(DetailMedia::Video(clip));
    }
    for url in shots {
        media.push(DetailMedia::Screenshot(url.as_str()));
    }
    let poster_url = shots
        .first()
        .map(String::as_str)
        .or_else(|| view.summary().and_then(|s| s.device_cover_url.as_deref()));

    // Fast path: full-screen opaque media/QR viewers cover 100% of the viewport,
    // so skip laying out and drawing the entire underlying detail page.
    if let Some(index) = view.viewer {
        viewer(ui, p, app, &media, poster_url, index);
        return;
    }
    let lang = app.lang_code();
    let cache_key = (app.store.detail_revision, lang, data.is_some(), p.w.to_bits());
    if ui.detail_cache.key != cache_key {
        let full = p.w - MARGIN * 2.0;
        let desc_lines = view
            .summary()
            .and_then(|g| g.description_for(lang))
            .map(|d| p.wrap(d, full, 22.0, Weight::Regular))
            .unwrap_or_default();
        let control_lines = if let Some(controls) = data.map(|d| &d.controls).filter(|c| !c.is_empty()) {
            let glyph_w = controls
                .iter()
                .take(8)
                .map(|c| {
                    let label = control_glyph(app, &c.button);
                    if label.chars().count() == 1 { 30.0 } else { icons::pill_width(p, &label, 28.0) }
                })
                .fold(30.0, f32::max);
            let action_w = (full - glyph_w - 18.0).max(80.0);
            controls
                .iter()
                .take(8)
                .map(|c| (control_glyph(app, &c.button), p.wrap(c.action_for(lang), action_w, 22.0, Weight::Regular)))
                .collect()
        } else {
            Vec::new()
        };
        let permissions: Vec<String> = view
            .summary()
            .map(|g| g.declared_permissions())
            .unwrap_or_default()
            .into_iter()
            .map(|permission| app.t(crate::app::launcher::permission_title(permission)).to_string())
            .collect();
        let permission_note = if permissions.is_empty() { Vec::new() } else { p.wrap(app.t(T::StorePermissionsNote), full, 20.0, Weight::Regular) };
        let links = data.map(|d| d.follow_links()).unwrap_or_default();
        ui.detail_cache = DetailCache { key: cache_key, desc_lines, control_lines, permissions, permission_note, links };
    }
    if let Some(index) = view.qr {
        ui.video.stop();
        let links = ui.detail_cache.links.clone();
        qr_viewer(ui, p, app, &links, index);
        return;
    }

    let offers = app.store_offers();
    let Some(g) = view.summary() else {
        failed_or_loading(p, app, &view.data);
        detail_actions(ui, p, app, &offers, p.h - BOTTOM_H - 90.0, 1.0, dt, true);
        detail_hints(p, app, view.focus, &offers);
        return;
    };
    let installed = app.installed_kind(&g.id);
    let note = if app.store.other_source(installed) {
        Some(app.t(T::StoreOtherSource))
    } else if g.is_unlisted() {
        Some(app.t(T::StoreUnlistedNote))
    } else {
        None
    };
    let note_lines = note.map(|text| p.wrap(text, p.w - MARGIN * 2.0, 20.0, Weight::Regular)).unwrap_or_default();
    let opened = ui.expand.map_or(1.0, |(_, since)| ease_out(((app.time - since) / EXPAND as f64) as f32));
    let a = opened;
    let fg = alpha(pal.on_surface, a);
    let dim = alpha(pal.on_surface_variant, a);

    // Reserve the same space while probing and once results arrive. Neither the
    // width of a volume name nor a wrapped license should move Install on focus.
    let asset_probe = app.store_detail_asset_probe();
    let banner_space = if asset_probe.is_some() { ASSET_BANNER_SPACE } else { 0.0 };
    let compact_detail = p.h < 540.0;
    let icon = if compact_detail { 92.0 } else { 116.0 };
    let nx = MARGIN + icon + if compact_detail { 20.0 } else { 28.0 };
    let mut meta_chips: Vec<(String, Color, Color)> = Vec::with_capacity(4);
    if g.is_unlisted() {
        meta_chips.push((app.t(T::StoreUnlisted).to_string(), alpha(pal.warning, 0.2 * a), alpha(pal.warning, a)));
    }
    if g.is_service() {
        meta_chips.push((app.t(T::StoreService).to_string(), alpha(pal.primary, 0.2 * a), alpha(pal.primary, a)));
    } else if !g.is_runtime() {
        if let Some(plat) = PlatformFilter::non_native(g.platform.as_deref()) {
            meta_chips.push((app.t(plat.label()).to_string(), alpha(pal.primary, 0.2 * a), alpha(pal.primary, a)));
        }
    }
    let primary_count = meta_chips.len();
    if let Some(channels) = &g.channels {
        let label = match &channels.dev {
            _ if channels.dev_only() => Some(app.t(T::ChannelDevOnly).to_string()),
            Some(dev) => Some(T::ChannelDevVersion.fmt(app.lang(), &[&dev.version])),
            None => None,
        };
        if let Some(label) = label {
            meta_chips.push((label, alpha(pal.warning, 0.2 * a), alpha(pal.warning, a)));
        }
    }
    if let Some(license) = &g.license {
        meta_chips.push((license.clone(), alpha(pal.surface_variant, a), dim));
    }
    let right = p.w - MARGIN;
    let mut chip_widths = Vec::with_capacity(meta_chips.len());
    for (i, (label, _, _)) in meta_chips.iter_mut().enumerate() {
        // Keep the platform and unlisted labels on the first line beside the probe.
        let max_chip = if asset_probe.is_some() && i < primary_count {
            ((right - nx - 150.0) / primary_count as f32 - 10.0).floor()
        } else {
            right - nx
        };
        *label = super::fit_line(p, label, max_chip - 24.0, 19.0, Weight::Bold).into_owned();
        chip_widths.push(p.measure(label, 19.0, Weight::Bold) + 24.0);
    }
    let (chip_pos, chips_extra, probe_x) = detail_chips(
        &chip_widths, nx, right, primary_count, asset_probe.is_some(),
        detail_header_room(p.h - banner_space, note_lines.len()),
    );
    let (header_h, action_scroll) = detail_header_and_scroll(p.h, note_lines.len(), banner_space + chips_extra);

    // The card the page opened from grows into the header.
    let header: Rect = (0.0, 0.0, p.w, header_h);
    let from = ui.expand.map_or(header, |(rect, _)| rect);
    let lerp = |a: f32, b: f32| a + (b - a) * opened;
    let (hx, hy, hw, hh) = (lerp(from.0, header.0), lerp(from.1, header.1), lerp(from.2, header.2), lerp(from.3, header.3));
    let scroll_target = match view.focus {
        DetailFocus::Actions(_) => action_scroll,
        DetailFocus::Community(_) => {
            let (top, end) = ui.community_span;
            let bottom = p.h - BOTTOM_H - 18.0;
            if end <= bottom {
                action_scroll
            } else {
                (end - bottom).min((top - (TOP_H + 10.0)).max(0.0)).max(action_scroll)
            }
        }
        // Far enough to show the whole screenshot row above the hints,
        // without hiding its heading.
        DetailFocus::Shots(_) => {
            let (top, end) = ui.shots_span;
            210.0f32.max(end - (p.h - BOTTOM_H - 22.0)).min((top - (TOP_H + 10.0)).max(0.0))
        }
        // The About heading at the top, or as far as shows the end when it
        // all fits; past that Down scrolls a step at a time to the end.
        DetailFocus::About => {
            let end = (ui.about_end - (p.h - BOTTOM_H - 22.0)).max(0.0);
            let start = (ui.about_top - (TOP_H + 10.0)).max(0.0);
            let base = if media.is_empty() { 210.0f32 } else { 460.0 };
            let first = if end <= start { end.max(base.min(start)) } else { start };
            view.about_steps.set(((end - first) / ABOUT_STEP).ceil().max(0.0) as usize);
            (first + view.about_step as f32 * ABOUT_STEP).min(end.max(first))
        }
        DetailFocus::CommentsTeaser => {
            let (top, end) = ui.teaser_span;
            let bottom = p.h - BOTTOM_H - 22.0;
            (end - bottom).min((top - (TOP_H + 10.0)).max(0.0)).max(0.0)
        }
        // The developer and their links, at the end of the page: far enough
        // to show the QR code and the chosen chip, and no further than the
        // Developer heading when that is enough; a section taller than the
        // screen scrolls on to the chosen chip, which always stays in view.
        DetailFocus::Links(_) => {
            let (top, qr_end, chip_end) = ui.links_span;
            let bottom = p.h - BOTTOM_H - 22.0;
            let section = (qr_end.max(chip_end) - bottom).min(top - (TOP_H + 10.0));
            section.max(chip_end - bottom).max(0.0)
        }
    };
    ui.detail_y = approach(ui.detail_y, scroll_target, 12.0, dt);
    let sy = -ui.detail_y;

    // Header: only draw when visible in `[0, p.h]`.
    let base = base_color(p, g);
    let header_y = hy + sy;

    let header_visible = header_y + hh + 60.0 + chips_extra >= 0.0 && header_y <= p.h;
    if header_visible {
        let header_radius = 22.0 * (1.0 - opened);
        let backdrop = match app.store.art_path(g.device_cover_url.as_deref()) {
            Some(cover) => ui.art.get(cover, Shape::Frame, app.time).map(|(t, fade)| (t, ease_out(fade))),
            None => app.store.art_path(g.device_icon_url.as_deref()).and_then(|icon| ui.art.get(icon, Shape::Frame, app.time)).map(|(t, fade)| (t, ease_out(fade) * 0.55)),
        };
        if backdrop.is_none_or(|(_, shown)| shown < 1.0) {
            p.rect(hx, header_y, hw, hh, header_radius, mix(base, pal.background_bottom, 0.45));
        }
        if let Some((texture, shown)) = backdrop {
            ui.art.draw_frame(
                p,
                texture,
                FrameDraw {
                    x: hx,
                    y: header_y,
                    w: hw,
                    h: hh,
                    radius: header_radius,
                    scrim: true,
                    tint: tint(shown),
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: None,
                },
            );
        }
        if opened >= 1.0 {
            p.gradient_v(0.0, header_y + hh - 110.0, p.w, 110.0, alpha(pal.background_top, 0.0), mix(pal.background_top, pal.background_bottom, 0.25));
        }

        // Icon, name and what it is.
        let (ix, iy) = (MARGIN, header_y + header_h - icon * 0.58);
        if a > 0.01 {
            tile(ui, p, app, g, &Tile { x: ix, y: iy, size: icon }, icon * super::glyphs::CARD_CORNER, false);
            let title_sz = if compact_detail { 34.0 } else { 42.0 };
            let name_room = (p.w - nx - MARGIN).max(80.0);
            let name = super::fit_line(p, g.name_for(lang), name_room, title_sz, Weight::Display);
            p.text_mid(&name, nx, header_y + header_h - if compact_detail { 36.0 } else { 46.0 }, title_sz, Weight::Display, tint(a));
            let developer = data.and_then(|d| d.developer.as_ref());
            let by = developer
                .map(|d| d.display_name().to_string())
                .or_else(|| data.map(|d| d.owner.clone()).filter(|o| !o.is_empty()))
                .unwrap_or_else(|| owner_of(&view.repo));
            let version = g.version.as_deref().map(|v| format!(" · {v}")).unwrap_or_default();
            let ly = header_y + header_h + 6.0;
            let mut lx = nx;
            let meta_sz = if compact_detail { 19.0 } else { 22.0 };
            if let Some(dev) = developer {
                lx += avatar(ui, p, app, dev, lx, ly, if compact_detail { 24.0 } else { 28.0 }, a) + 8.0;
            }
            let max_meta_x = p.w - MARGIN;
            let by = super::fit_line(p, &by, ((max_meta_x - lx) * 0.55).max(40.0), meta_sz, Weight::Bold);
            lx += p.text_mid(&by, lx, ly, meta_sz, Weight::Bold, alpha(pal.on_surface, 0.9 * a));
            let suffix_raw = format!(" · {}{version}", kind_label(app, g));
            let suffix = super::fit_line(p, &suffix_raw, max_meta_x - lx, meta_sz, Weight::Regular);
            p.text_mid(&suffix, lx, ly, meta_sz, Weight::Regular, dim);
            let cy0 = header_y + header_h + if compact_detail { 36.0 } else { 40.0 };
            for ((label, bg, fg_c), &(cx, dy)) in meta_chips.iter().zip(&chip_pos) {
                chip(p, label, cx, cy0 + dy, *bg, *fg_c);
            }
            if let (Some(probe), Some(cx)) = (asset_probe, probe_x) {
                asset_readiness_chip(p, app, probe, cx, cy0, right - cx, a);
            }
        }
    }

    let ay = header_y + header_h + ACTION_OFFSET + chips_extra;
    let actions_visible = ay + 88.0 + note_lines.len() as f32 * NOTE_LINE >= 0.0 && ay <= p.h;
    // Always measure action widths to keep page layout height invariant when scrolled off-screen.
    let ax = detail_actions(ui, p, app, &offers, ay, a, dt, actions_visible);
    if actions_visible && offers.is_empty() && app.store.job_for(&view.repo).is_none() && data.is_some() && installed.is_none() {
        p.text_mid(app.t(T::StoreNoPackage), MARGIN, ay + 28.0, 23.0, Weight::Regular, dim);
    }
    let mut below = 0.0;
    if let Some(note) = note {
        if ax > MARGIN && p.measure(note, 20.0, Weight::Regular) <= p.w - ax - 6.0 - MARGIN {
            if actions_visible {
                p.text_mid(note, ax + 6.0, ay + 28.0, 20.0, Weight::Regular, dim);
            }
        } else {
            if actions_visible {
                for (index, line) in note_lines.iter().enumerate() {
                    p.text_mid(line, MARGIN, ay + ACTION_HEIGHT + 32.0 + index as f32 * NOTE_LINE, 20.0, Weight::Regular, dim);
                }
            }
            below = 8.0 + note_lines.len() as f32 * NOTE_LINE;
        }
    }
    if let Some(probe) = asset_probe {
        asset_readiness_banner(p, app, probe, ay + ASSET_BANNER_TOP + below, a);
        below += banner_space;
    }

    // Interactive community + facts strip (left 3 cells focusable: Like, Rate, Comments; right 2: Fame, Size).
    let fy = ay + ACTION_HEIGHT + if compact_detail { 16.0 } else { 26.0 } + below;
    let fact_h = if compact_detail { 76.0 } else { 84.0 };
    let size_text = data.and_then(|d| d.package_here()).and_then(|pkg| pkg.total_size()).map(human_size);
    super::store_community::facts_strip(
        ui,
        p,
        app,
        g,
        size_text.as_deref(),
        fy,
        fact_h,
        compact_detail,
        a,
        dt,
    );

    // Preview videos & screenshots, culled vertically when outside `[0, p.h]`.
    let mut y = fy + fact_h + 32.0;
    ui.shots_span = (y - 16.0 + ui.detail_y, y + 30.0 + 216.0 + ui.detail_y);
    if !media.is_empty() {
        let (sw, sh) = (288.0, 216.0);
        let step = sw + 22.0;
        let focus = match view.focus { DetailFocus::Shots(i) => i, _ => 0 };
        let row_w = media.len() as f32 * step - 22.0;
        let view_w = p.w - MARGIN * 2.0;
        let target = MARGIN - (focus as f32 * step + sw / 2.0 - view_w / 2.0).clamp(0.0, (row_w - view_w).max(0.0));
        ui.shots_x = if ui.shots_x.is_nan() { target } else { approach(ui.shots_x, target, 14.0, dt) };
        let strip_visible = y + 30.0 + sh + 20.0 >= 0.0 && y - 20.0 <= p.h;
        let card_onscreen = |idx: usize| -> bool {
            let x = ui.shots_x + idx as f32 * step;
            x + sw >= 0.0 && x <= p.w
        };
        let active_inline_video = if strip_visible && crate::ui::video::VideoPlayer::available() {
            let preferred = match media.get(focus) {
                Some(DetailMedia::Video(clip)) if card_onscreen(focus) => Some(*clip),
                _ => mp4_videos
                    .iter()
                    .enumerate()
                    .find(|(idx, _)| card_onscreen(*idx))
                    .map(|(_, clip)| clip),
            };
            preferred.and_then(|clip| {
                let path = app.store.video_path(&clip.url)?;
                ui.video.ensure(path);
                Some((clip.url.as_str(), path.as_path()))
            })
        } else {
            None
        };
        if active_inline_video.is_none() {
            ui.video.stop();
        }
        if strip_visible {
            let heading = match (!mp4_videos.is_empty(), !shots.is_empty()) {
                (true, true) => T::StoreMedia,
                (true, false) => T::StoreVideos,
                (false, _) => T::StoreScreenshots,
            };
            p.text_mid(app.t(heading), MARGIN, y, 26.0, Weight::Display, if matches!(view.focus, DetailFocus::Shots(_)) { p.focus_color() } else { fg });
            let pop = ui.button_pop.update((41, focus), dt);
            for (i, item) in media.iter().enumerate() {
                let x = ui.shots_x + i as f32 * step;
                let sy = y + 30.0;
                if x + sw < 0.0 || x > p.w {
                    continue;
                }
                match item {
                    DetailMedia::Video(clip) => {
                        let live_tex = active_inline_video
                            .filter(|(active_url, _)| *active_url == clip.url.as_str())
                            .and_then(|(_, path)| ui.video.texture_for(path));
                        if let Some(texture) = live_tex {
                            p.rect(x, sy, sw, sh, 16.0, alpha(rgb(0x0b0e14), a));
                            ui.art.draw_frame(
                                p,
                                texture,
                                FrameDraw {
                                    x,
                                    y: sy,
                                    w: sw,
                                    h: sh,
                                    radius: 16.0,
                                    scrim: false,
                                    tint: tint(a),
                                    window: None,
                                    parallax_x: 0.0,
                                    zoom: 1.0,
                                    border: None,
                                },
                            );
                        } else {
                            let poster = app.store.art_path(poster_url).and_then(|path| ui.art.get(path, Shape::Frame, app.time));
                            p.rect(x, sy, sw, sh, 16.0, alpha(pal.surface, a));
                            if let Some((texture, fade)) = poster {
                                let shown = ease_out(fade) * a;
                                ui.art.draw_frame(
                                    p,
                                    texture,
                                    FrameDraw {
                                        x,
                                        y: sy,
                                        w: sw,
                                        h: sh,
                                        radius: 16.0,
                                        scrim: true,
                                        tint: tint(shown),
                                        window: None,
                                        parallax_x: 0.0,
                                        zoom: 1.0,
                                        border: None,
                                    },
                                );
                            }
                            if app.store.video_loading(&clip.url) {
                                icons::spinner(p, x + sw / 2.0, sy + sh / 2.0, 14.0, 3.0, alpha(WHITE, 0.85 * a));
                            } else {
                                draw_play_badge(p, x + sw / 2.0, sy + sh / 2.0, 24.0, a);
                            }
                        }
                        draw_video_pill(p, clip, x + 10.0, sy + 10.0, a);
                    }
                    DetailMedia::Screenshot(url) => {
                        let art = app.store.art_path(Some(url)).and_then(|path| ui.art.get(path, Shape::Frame, app.time));
                        match art {
                            Some((texture, fade)) => {
                                let shown = ease_out(fade) * a;
                                if shown < 1.0 {
                                    p.rect(x, sy, sw, sh, 16.0, alpha(pal.surface, a));
                                }
                                ui.art.draw_frame(
                                    p,
                                    texture,
                                    FrameDraw {
                                        x,
                                        y: sy,
                                        w: sw,
                                        h: sh,
                                        radius: 16.0,
                                        scrim: false,
                                        tint: tint(shown),
                                        window: None,
                                        parallax_x: 0.0,
                                        zoom: 1.0,
                                        border: None,
                                    },
                                );
                            }
                            None => {
                                p.rect(x, sy, sw, sh, 16.0, alpha(pal.surface, a));
                                icons::spinner(p, x + sw / 2.0, sy + sh / 2.0, 14.0, 3.0, alpha(pal.on_surface_variant, 0.6 * a));
                            }
                        }
                    }
                }
                if view.focus == DetailFocus::Shots(i) && view.viewer.is_none() {
                    focus_ring(p, x, sy, sw, sh, 16.0, pop);
                }
            }
        }
        y += 30.0 + sh + 46.0;
    } else {
        ui.video.stop();
        ui.shots_x = f32::NAN;
    }

    // About + controls (using cached wrapped lines and per-line vertical culling).
    let about_c = if view.focus == DetailFocus::About { p.focus_color() } else { fg };
    let full = p.w - MARGIN * 2.0;
    if y + 26.0 >= 0.0 && y - 20.0 <= p.h {
        p.text_mid(app.t(T::StoreAbout), MARGIN, y, 26.0, Weight::Display, about_c);
    }
    ui.about_top = y - 16.0 + ui.detail_y;
    let mut ty = y + 38.0;
    for line in &ui.detail_cache.desc_lines {
        if ty + 20.0 >= 0.0 && ty - 20.0 <= p.h {
            p.text_mid(line, MARGIN, ty, 22.0, Weight::Regular, fg);
        }
        ty += 31.0;
    }
    if !g.tags.is_empty() {
        if ty + 30.0 >= 0.0 && ty - 10.0 <= p.h {
            let mut tx = MARGIN;
            for tag in g.tags.iter().take(6) {
                let label = format!("#{tag}");
                let w = p.measure(&label, 18.0, Weight::Regular) + 20.0;
                if tx + w > MARGIN + full {
                    break;
                }
                p.rect(tx, ty - 5.0, w, 28.0, 14.0, alpha(pal.surface_variant, a));
                p.text_center(&label, tx + w / 2.0, ty + 9.0, 18.0, Weight::Regular, dim);
                tx += w + 8.0;
            }
        }
        ty += 26.0;
    }
    // What an app may ask of the system, before it is installed: each a chip, wrapping, and
    // that installing grants none of them.
    if !ui.detail_cache.permissions.is_empty() {
        let top = ty + 30.0;
        if top + 26.0 >= 0.0 && top - 20.0 <= p.h {
            p.text_mid(app.t(T::StorePermissions), MARGIN, top, 26.0, Weight::Display, about_c);
        }
        let (mut tx, mut cy) = (MARGIN, top + 42.0);
        for label in &ui.detail_cache.permissions {
            let w = (p.measure(label, 18.0, Weight::Regular) + 34.0).min(full);
            if tx > MARGIN && tx + w > MARGIN + full {
                (tx, cy) = (MARGIN, cy + 38.0);
            }
            if cy + 20.0 >= 0.0 && cy - 20.0 <= p.h {
                p.rect(tx, cy - 14.0, w, 28.0, 14.0, alpha(pal.primary, 0.16 * a));
                p.circle(tx + 14.0, cy, 4.0, alpha(pal.primary, a));
                let label = p.fit(label, (w - 34.0).max(20.0), 18.0, Weight::Regular);
                p.text_mid(&label, tx + 24.0, cy, 18.0, Weight::Regular, fg);
            }
            tx += w + 8.0;
        }
        cy += 36.0;
        for line in &ui.detail_cache.permission_note {
            if cy + 20.0 >= 0.0 && cy - 20.0 <= p.h {
                p.text_mid(line, MARGIN, cy, 20.0, Weight::Regular, dim);
            }
            cy += 27.0;
        }
        ty = cy - 10.0;
    }
    let mut end = ty;
    if !ui.detail_cache.control_lines.is_empty() {
        let (cx, top) = (MARGIN, ty + 30.0);
        if top + 26.0 >= 0.0 && top - 20.0 <= p.h {
            p.text_mid(app.t(T::StoreControls), cx, top, 26.0, Weight::Display, about_c);
        }
        let hole = mix(pal.background_bottom, pal.background_top, 0.5);
        let glyph_w = ui.detail_cache.control_lines.iter().map(|(label, _)| {
            if label.chars().count() == 1 { 30.0 } else { icons::pill_width(p, label, 28.0) }
        }).fold(30.0, f32::max);
        let action_x = cx + glyph_w + 18.0;
        let mut cy = top + 42.0;
        for (label, lines) in &ui.detail_cache.control_lines {
            let row_h = 38.0 + lines.len().saturating_sub(1) as f32 * 29.0;
            if cy + row_h >= 0.0 && cy - 20.0 <= p.h {
                if label.chars().count() == 1 {
                    icons::button_glyph(p, label, cx + 15.0, cy, 15.0, alpha(pal.on_surface, a), hole);
                } else {
                    let gw = icons::pill_width(p, label, 28.0);
                    icons::pill_glyph(p, label, cx + gw / 2.0, cy, 28.0, alpha(pal.on_surface, a), hole);
                }
                for (index, line) in lines.iter().enumerate() {
                    p.text_mid(line, action_x, cy + index as f32 * 29.0, 22.0, Weight::Regular, fg);
                }
            }
            cy += row_h;
        }
        end = end.max(cy - 38.0 + 16.0);
    }
    if let Load::Failed(error) = &view.data {
        let err_lines = p.wrap(&app.store_error_text(error), full, 21.0, Weight::Regular);
        let mut ey = if ui.detail_cache.desc_lines.is_empty() && g.tags.is_empty() {
            y + 38.0
        } else {
            end + 14.0
        };
        for line in &err_lines {
            if ey + 20.0 >= 0.0 && ey - 20.0 <= p.h {
                p.text_mid(line, MARGIN, ey, 21.0, Weight::Regular, pal.error);
            }
            ey += 28.0;
        }
        end = end.max(ey - 10.0);
    }
    ui.about_end = end + ui.detail_y;
    // Two-comment preview card between About and Developer (shown once detail arrives, hidden for unpublished/blocked gizlets).
    if data.is_some() && view.community_enabled() {
        end = super::store_community::comments_teaser(ui, p, app, g, end + 46.0, a, dt);
    } else {
        ui.teaser_span = (0.0, 0.0);
    }
    // Who made it and where to follow them, with a QR code for a phone (culled when off-screen).
    let links = ui.detail_cache.links.clone();
    if let Some(d) = data.filter(|_| !links.is_empty()) {
        end = developer_section(ui, p, app, d, &links, end + 56.0, a, dt);
    }
    ui.detail_end = end + ui.detail_y;
    // The hint bar covers what scrolls under it.
    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, pal.background_bottom);

    detail_hints(p, app, view.focus, &offers);
}

/// A flame: a gizlet's fame, from its downloads, likes and comments.
fn flame(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, core: Color) {
    let (r, base) = (s * 0.3, cy + s * 0.17);
    p.circle(cx, base, r, c);
    p.triangle((cx - r * 0.98, base - r * 0.2), (cx + r * 0.2, cy - s * 0.5), (cx + r * 0.98, base - r * 0.2), c);
    let (cr, cb) = (r * 0.5, base + r * 0.25);
    p.circle(cx, cb, cr, core);
    p.triangle((cx - cr * 0.95, cb - cr * 0.25), (cx + cr * 0.1, cb - cr * 2.3), (cx + cr * 0.95, cb - cr * 0.25), core);
}

/// A developer's picture as a disc `size` wide at (x, cy), or their initial until it arrives. Returns its width.
#[allow(clippy::too_many_arguments)]
fn avatar(ui: &mut Ui, p: &mut Painter, app: &App, dev: &Developer, x: f32, cy: f32, size: f32, a: f32) -> f32 {
    let pal = p.colors();
    let r = size / 2.0;
    p.circle(x + r, cy, r, alpha(mix(pal.primary, pal.surface_variant, 0.5), a));
    let art = app.store.art_path(dev.avatar_url.as_deref()).and_then(|path| ui.art.get(path, Shape::Frame, app.time));
    let shown = art.map_or(0.0, |(_, fade)| ease_out(fade));
    if shown < 1.0 {
        let initial: String = dev.display_name().chars().take(1).flat_map(char::to_uppercase).collect();
        p.text_center(&initial, x + r, cy, initial_font_size(size), Weight::Display, tint(a * (1.0 - shown)));
    }
    if let Some((texture, _)) = art {
        ui.art.draw_frame(
            p,
            texture,
            FrameDraw {
                x,
                y: cy - r,
                w: size,
                h: size,
                radius: r,
                scrim: false,
                tint: tint(shown * a),
                window: None,
                parallax_x: 0.0,
                zoom: 1.0,
                border: None,
            },
        );
    }
    size
}

/// What a link is called on its chip.
fn link_label(app: &App, link: &Link) -> String {
    match link.kind.as_str() {
        "community" => app.t(T::StoreWebPage).into(),
        "website" => app.t(T::StoreWebsite).into(),
        _ if link.name.is_empty() => link.shown.clone(),
        _ => link.name.clone(),
    }
}

fn link_icon(p: &Painter, link: &Link, cx: f32, cy: f32, s: f32, c: Color, bg: Color) {
    match link.kind.as_str() {
        "community" => flame(p, cx, cy, s * 1.1, c, bg),
        "github" => icons::person(p, cx, cy, s, c),
        _ => icons::globe(p, cx, cy, s, c),
    }
}

/// The developer's picture, name and bio, the links to follow (one chosen with Left and Right),
/// and a QR code for the chosen one, or the gizlet's page, for a phone to open. Returns where it ends.
#[allow(clippy::too_many_arguments)]
fn developer_section(ui: &mut Ui, p: &mut Painter, app: &App, d: &Detail, links: &[Link], y: f32, a: f32, dt: f32) -> f32 {
    let pal = p.colors();
    let Some(view) = &app.store.detail else { return y };
    let (fg, dim) = (alpha(pal.on_surface, a), alpha(pal.on_surface_variant, a));
    let chosen = match view.focus {
        DetailFocus::Links(i) => Some(i.min(links.len() - 1)),
        _ => None,
    };
    let visible = y <= p.h + 20.0;
    if visible {
        p.text_mid(app.t(T::StoreDeveloper), MARGIN, y, 26.0, Weight::Display, if chosen.is_some() { p.focus_color() } else { fg });
    }
    let qr_side = 212.0;
    let right = p.w - MARGIN - qr_side - 48.0;
    let mut ly = y + 40.0;
    if let Some(dev) = &d.developer {
        if visible {
            avatar(ui, p, app, dev, MARGIN, ly + 32.0, 64.0, a);
            let nx = MARGIN + 82.0;
            let name = p.fit(dev.display_name(), right - nx, 28.0, Weight::Display);
            p.text_mid(&name, nx, ly + 16.0, 28.0, Weight::Display, fg);
            let mut facts = vec![format!("@{}", dev.login)];
            if dev.kind.as_deref() == Some("organization") {
                facts.push(app.t(T::StoreOrganization).into());
            }
            if let Some(n) = dev.followers {
                facts.push(T::StoreFollowers.fmt(app.lang(), &[&compact(n)]));
            }
            let line = p.fit(&facts.join(" · "), right - nx, 20.0, Weight::Regular);
            p.text_mid(&line, nx, ly + 48.0, 20.0, Weight::Regular, dim);
        }
        ly += 82.0;
        if let Some(bio) = dev.bio.as_deref().filter(|b| !b.trim().is_empty()) {
            let bio_lines = p.wrap(bio, right - MARGIN, 21.0, Weight::Regular);
            for line in bio_lines.iter().take(2) {
                if visible {
                    p.text_mid(line, MARGIN, ly + 12.0, 21.0, Weight::Regular, fg);
                }
                ly += 30.0;
            }
            ly += 6.0;
        }
    }
    let follow_lines = p.wrap(app.t(T::StoreFollowNote), right - MARGIN, 20.0, Weight::Regular);
    for line in follow_lines.iter().take(2) {
        if visible {
            p.text_mid(line, MARGIN, ly + 12.0, 20.0, Weight::Regular, dim);
        }
        ly += 28.0;
    }

    // The links as chips, wrapping; the gizlet's page, to like it and comment, in the accent colour.
    ui.links_span = (y - 16.0 + ui.detail_y, y + 12.0 + qr_side + 78.0 + ui.detail_y, 0.0);
    let pop = ui.tile_pop.update((43, chosen.unwrap_or(99)), dt);
    let h = 46.0;
    let (mut cx, mut cy) = (MARGIN, ly + 18.0 + h / 2.0);
    for (i, link) in links.iter().enumerate() {
        let label = link_label(app, link);
        let label = p.fit(&label, (right - MARGIN - 64.0).max(40.0), 20.0, Weight::Bold);
        let w = p.measure(&label, 20.0, Weight::Bold) + 64.0;
        if cx + w > right && cx > MARGIN {
            cx = MARGIN;
            cy += h + 12.0;
        }
        if visible && cy + h >= 0.0 && cy - h <= p.h {
            let page = link.kind == "community";
            let (bg, text_c) = if page { (pal.primary, pal.on_primary) } else { (pal.surface_variant, pal.on_surface) };
            p.rect(cx, cy - h / 2.0, w, h, h / 2.0, alpha(bg, a));
            link_icon(p, link, cx + 26.0, cy, 20.0, alpha(text_c, a), alpha(bg, a));
            p.text_mid(&label, cx + 46.0, cy, 20.0, Weight::Bold, alpha(text_c, a));
        }
        if chosen == Some(i) {
            ui.links_span.2 = cy + h / 2.0 + ui.detail_y;
            if visible && view.qr.is_none() {
                super::glyphs::tight_ring(p, cx, cy - h / 2.0, w, h, h / 2.0, pop);
            }
        }
        cx += w + 12.0;
    }
    let chips_end = cy + h / 2.0;

    let card_w = qr_side + 28.0;
    let card_x = p.w - MARGIN - card_w;
    let (qx, qy) = (card_x + 14.0, y + 12.0);
    if visible && qy + qr_side + 92.0 >= 0.0 && qy - 20.0 <= p.h {
        let link = &links[chosen.unwrap_or(0)];
        p.rect(card_x, qy - 14.0, card_w, qr_side + 92.0, 22.0, alpha(pal.surface, 0.8 * a));
        if a > 0.5 {
            if let Some(code) = crate::qr::cached(&mut ui.qr, &link.url) {
                code.draw(p, qx, qy, qr_side);
            }
        }
        let label = p.fit(&link_label(app, link), qr_side + 16.0, 20.0, Weight::Bold);
        p.text_center(&label, qx + qr_side / 2.0, qy + qr_side + 26.0, 20.0, Weight::Bold, fg);
        let shown = p.fit(&link.shown, qr_side + 16.0, 16.0, Weight::Regular);
        p.text_center(&shown, qx + qr_side / 2.0, qy + qr_side + 54.0, 16.0, Weight::Regular, dim);
    }
    chips_end.max(qy + qr_side + 78.0)
}

/// A link's QR code over the whole screen, big enough to scan from across a table.
fn qr_viewer(ui: &mut Ui, p: &mut Painter, app: &App, links: &[Link], index: usize) {
    p.rect(0.0, 0.0, p.w, p.h, 0.0, rgb(0x05060a));
    let Some(link) = links.get(index) else { return };
    let avail_h = (p.h - BOTTOM_H).max(200.0);
    let side = (avail_h - 132.0).min(p.w - 200.0).max(120.0);
    let total_h = side + 82.0;
    let (x, y) = ((p.w - side) / 2.0, ((avail_h - total_h) * 0.5).max(16.0));
    if let Some(code) = crate::qr::cached(&mut ui.qr, &link.url) {
        code.draw(p, x, y, side);
    }
    let label = format!("{} · {}", link_label(app, link), app.t(T::StoreScanPhone));
    let label = p.fit(&label, p.w - MARGIN * 2.0, 24.0, Weight::Display);
    p.text_center(&label, p.w / 2.0, y + side + 34.0, 24.0, Weight::Display, WHITE);
    let shown = p.fit(&link.shown, p.w - MARGIN * 2.0, 19.0, Weight::Regular);
    p.text_center(&shown, p.w / 2.0, y + side + 66.0, 19.0, Weight::Regular, alpha(WHITE, 0.72));
    if index > 0 {
        icons::chevron(p, x - 40.0, y + side / 2.0, 30.0, false, tint(0.8));
    }
    if index + 1 < links.len() {
        icons::chevron(p, x + side + 40.0, y + side / 2.0, 30.0, true, tint(0.8));
    }
    chrome::hints(p, app, &[("B", app.t(T::Close))]);
}


fn detail_hints(p: &mut Painter, app: &App, focus: DetailFocus, offers: &[Offer]) {
    let mut hints = vec![("B", app.t(T::Back))];
    if app.store.detail.as_ref().and_then(|detail| detail.summary()).is_some_and(|s| app.can_start_app(&s.id)) {
        hints.push(("Start", app.t(T::HintLaunch)));
    }
    let verb = match focus {
        DetailFocus::Actions(index) => offers.get(index).map(offer_verb),
        DetailFocus::Community(0) => app.store.detail.as_ref().filter(|d| d.community_enabled()).map(|d| {
            if app.store.is_liked(&d.repo) { T::StoreUnlike } else { T::StoreLike }
        }),
        DetailFocus::Community(1) => app.store.detail.as_ref().filter(|d| d.community_enabled()).map(|d| {
            if d.my_rating.is_some() { T::StoreRateEdit } else { T::StoreRate }
        }),
        DetailFocus::Community(2) | DetailFocus::CommentsTeaser => {
            app.store.detail.as_ref().filter(|d| d.community_enabled()).map(|_| T::StoreViewComments)
        }
        DetailFocus::Community(_) => None,
        DetailFocus::Shots(_) => Some(T::StoreFullScreen),
        DetailFocus::Links(_) => Some(T::StoreShowQr),
        DetailFocus::About => None,
    };
    if let Some(verb) = verb {
        hints.push(("A", app.t(verb)));
    }
    chrome::hints(p, app, &hints);
}

fn offer_verb(offer: &Offer) -> T {
    match offer {
        Offer::Install(Channel::Dev) => T::StoreInstallDev,
        Offer::Install(Channel::Stable) => T::StoreInstall,
        Offer::Update(_, true) => T::StoreBackToStable,
        Offer::Update(_, false) => T::StoreUpdate,
        Offer::Open => T::Open,
        Offer::Manage => T::StoreManage,
        Offer::Uninstall => T::StoreUninstall,
        Offer::CancelDownload(_) => T::StoreCancelDownload,
        Offer::Channel(_) => T::Change,
    }
}

/// What a button on a gizlet's page says.
fn offer_label(lang: gizlet_base::settings::Language, offer: &Offer) -> String {
    match offer {
        Offer::Update(version, false) => T::StoreUpdateTo.fmt(lang, &[version]),
        Offer::Update(version, true) => T::StoreBackToStableTo.fmt(lang, &[version]),
        // "Update channel: Dev", or "Dev only" for a gizlet nothing can switch yet.
        Offer::Channel(Some(channel)) => {
            let colon = if lang == gizlet_base::settings::Language::ZhCn { "：" } else { ": " };
            format!("{}{colon}{}", T::UpdateChannel.get(lang), channel_name(*channel).get(lang))
        }
        Offer::Channel(None) => T::ChannelDevOnly.get(lang).into(),
        _ => offer_verb(offer).get(lang).into(),
    }
}

pub(super) fn channel_name(channel: Channel) -> T {
    match channel {
        Channel::Stable => T::ChannelStable,
        Channel::Dev => T::ChannelDev,
    }
}

/// A preview video or screenshot over the whole screen.
fn viewer(ui: &mut Ui, p: &mut Painter, app: &App, media: &[DetailMedia<'_>], poster_url: Option<&str>, index: usize) {
    let pal = p.colors();
    p.rect(0.0, 0.0, p.w, p.h, 0.0, rgb(0x05060a));
    let usable_h = (p.h - BOTTOM_H).max(200.0);
    let (max_w, max_h) = (p.w - 120.0, (usable_h - 84.0).max(120.0));
    let aspect = match media.get(index) {
        Some(DetailMedia::Video(clip)) => match (clip.width, clip.height) {
            (Some(vw), Some(vh)) if vw > 0 && vh > 0 => (vw as f32 / vh as f32).clamp(0.5, 2.4),
            _ => 4.0 / 3.0,
        },
        _ => 4.0 / 3.0,
    };
    let (w, h) = if max_w / max_h > aspect { (max_h * aspect, max_h) } else { (max_w, max_w / aspect) };
    let block_h = h + 36.0;
    let (x, y) = ((p.w - w) / 2.0, ((usable_h - block_h) * 0.5).max(16.0));
    match media.get(index) {
        Some(DetailMedia::Video(clip)) => {
            if let Some(path) = app.store.video_path(&clip.url) {
                ui.video.ensure(path);
                if let Some(texture) = ui.video.texture_for(path) {
                    let tex_aspect = if texture.width > 0 && texture.height > 0 {
                        (texture.width as f32 / texture.height as f32).clamp(0.5, 2.4)
                    } else {
                        aspect
                    };
                    let (vw, vh) = if max_w / max_h > tex_aspect { (max_h * tex_aspect, max_h) } else { (max_w, max_w / tex_aspect) };
                    let (vx, vy) = ((p.w - vw) / 2.0, ((usable_h - (vh + 36.0)) * 0.5).max(16.0));
                    ui.art.draw_frame(
                        p,
                        texture,
                        FrameDraw {
                            x: vx,
                            y: vy,
                            w: vw,
                            h: vh,
                            radius: 12.0 * (vh / 216.0),
                            scrim: false,
                            tint: WHITE,
                            window: None,
                            parallax_x: 0.0,
                            zoom: 1.0,
                            border: None,
                        },
                    );
                } else {
                    if let Some((texture, _)) = app.store.art_path(poster_url).and_then(|path| ui.art.get(path, Shape::Frame, app.time)) {
                        ui.art.draw_frame(
                            p,
                            texture,
                            FrameDraw {
                                x,
                                y,
                                w,
                                h,
                                radius: 12.0 * (h / 216.0),
                                scrim: true,
                                tint: WHITE,
                                window: None,
                                parallax_x: 0.0,
                                zoom: 1.0,
                                border: None,
                            },
                        );
                    }
                    if !ui.video.failed_for(path) {
                        icons::spinner(p, p.w / 2.0, y + h / 2.0, 20.0, 4.0, pal.primary);
                    } else {
                        draw_play_badge(p, p.w / 2.0, y + h / 2.0, 34.0, 1.0);
                    }
                }
            } else {
                ui.video.stop();
                if let Some((texture, _)) = app.store.art_path(poster_url).and_then(|path| ui.art.get(path, Shape::Frame, app.time)) {
                    ui.art.draw_frame(
                        p,
                        texture,
                        FrameDraw {
                            x,
                            y,
                            w,
                            h,
                            radius: 12.0 * (h / 216.0),
                            scrim: true,
                            tint: WHITE,
                            window: None,
                            parallax_x: 0.0,
                            zoom: 1.0,
                            border: None,
                        },
                    );
                }
                icons::spinner(p, p.w / 2.0, y + h / 2.0, 20.0, 4.0, pal.primary);
            }
            if let Some(title) = clip.title.as_deref().filter(|t| !t.trim().is_empty()) {
                let fit = p.fit(title, w - 24.0, 19.0, Weight::Bold);
                p.text_center(&fit, p.w / 2.0, (y - 16.0).max(16.0), 19.0, Weight::Bold, alpha(WHITE, 0.88));
            }
        }
        Some(DetailMedia::Screenshot(url)) => {
            ui.video.stop();
            let art = app.store.art_path(Some(url)).and_then(|path| ui.art.get(path, Shape::Frame, app.time));
            match art {
                Some((texture, _)) => ui.art.draw_frame(
                    p,
                    texture,
                    FrameDraw {
                        x,
                        y,
                        w,
                        h,
                        radius: 12.0 * (h / 216.0),
                        scrim: false,
                        tint: WHITE,
                        window: None,
                        parallax_x: 0.0,
                        zoom: 1.0,
                        border: None,
                    },
                ),
                None => icons::spinner(p, p.w / 2.0, y + h / 2.0, 20.0, 4.0, pal.primary),
            }
        }
        None => {
            ui.video.stop();
        }
    }
    let n = media.len();
    for i in 0..n {
        let on = i == index;
        p.circle(p.w / 2.0 + (i as f32 - (n as f32 - 1.0) / 2.0) * 20.0, y + h + 30.0, if on { 6.0 } else { 4.0 }, tint(if on { 1.0 } else { 0.4 }));
    }
    if index > 0 {
        icons::chevron(p, x - 30.0, y + h / 2.0, 30.0, false, tint(0.8));
    }
    if index + 1 < n {
        icons::chevron(p, x + w + 30.0, y + h / 2.0, 30.0, true, tint(0.8));
    }
    chrome::hints(p, app, &[("B", app.t(T::Close))]);
}

fn failed_or_loading(p: &mut Painter, app: &App, data: &Load<gizlet_packages::store::Detail>) {
    let pal = p.colors();
    let usable_cy = (TOP_H + p.h - BOTTOM_H) * 0.5;
    match data {
        Load::Failed(error) => {
            let lines: Vec<String> = p
                .wrap(&app.store_error_text(error), p.w - MARGIN * 4.0, 21.0, Weight::Regular)
                .into_iter()
                .take(3)
                .collect();
            let block_h = 44.0 + (lines.len().saturating_sub(1) as f32) * 29.0;
            let title_y = usable_cy - block_h * 0.5;
            p.text_center(app.t(T::StorePageFailed), p.w / 2.0, title_y, 28.0, Weight::Display, pal.on_surface);
            for (i, line) in lines.iter().enumerate() {
                p.text_center(line, p.w / 2.0, title_y + 44.0 + i as f32 * 29.0, 21.0, Weight::Regular, pal.on_surface_variant);
            }
        }
        _ => icons::spinner(p, p.w / 2.0, usable_cy, 22.0, 5.0, pal.primary),
    }
}

/// A control's button as this handheld labels it.
fn control_glyph(app: &App, button: &str) -> String {
    match button {
        "a" | "b" => chrome::glyph(app, &button.to_ascii_uppercase()).to_string(),
        "dpad" => "D-PAD".into(),
        "start" => "START".into(),
        "select" => "SELECT".into(),
        other => other.to_ascii_uppercase(),
    }
}

fn owner_of(repo: &str) -> String {
    repo.split('/').nth(1).unwrap_or(repo).to_string()
}

/// 1234 as 1.2K, 2500000 as 2.5M.
fn compact(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}K", n as f64 / 1e3).replace(".0K", "K"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

/// Search results as a grid of icons, four across.
pub fn search(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let Some(search) = &app.store.search else { return };
    let mut hints = vec![("B", app.t(T::Back)), ("X", app.t(T::StoreLink)), ("Y", app.t(T::Search))];
    let usable_cy = (TOP_H + p.h - BOTTOM_H) * 0.5;
    let results = match &search.results {
        Some(Load::Ready(found)) if !found.is_empty() => found,
        Some(Load::Ready(_)) => {
            p.text_center(app.t(T::StoreNoResults), p.w / 2.0, usable_cy - 20.0, 28.0, Weight::Display, pal.on_surface);
            p.text_center(app.t(T::StoreNoResultsBody), p.w / 2.0, usable_cy + 20.0, 21.0, Weight::Regular, pal.on_surface_variant);
            chrome::hints(p, app, &hints);
            return;
        }
        Some(Load::Failed(error)) => {
            let lines: Vec<String> = p
                .wrap(&app.store_error_text(error), p.w - MARGIN * 4.0, 24.0, Weight::Display)
                .into_iter()
                .take(3)
                .collect();
            let first = usable_cy - (lines.len().saturating_sub(1) as f32) * 16.0;
            for (i, line) in lines.iter().enumerate() {
                p.text_center(line, p.w / 2.0, first + i as f32 * 32.0, 24.0, Weight::Display, pal.on_surface);
            }
            chrome::hints(p, app, &hints);
            return;
        }
        _ => {
            icons::spinner(p, p.w / 2.0, usable_cy, 22.0, 5.0, pal.primary);
            chrome::hints(p, app, &hints);
            return;
        }
    };
    let cells = GRID;
    let page_size = STORE_PAGE_SIZE;
    let page = search.focus / page_size;
    let first = page * page_size;
    let pages = results.len().div_ceil(page_size);
    let pop = ui.tile_pop.update((50, search.focus), dt);
    let compact_search = p.h < 540.0;
    let size = if compact_search { 96.0 } else { 108.0 };
    let name_size = if compact_search { 19.0 } else { 22.0 };
    let label_offset = 22.0;
    let row_h = if compact_search { 150.0 } else { 176.0 };
    let column_w = ((p.w - MARGIN * 2.0) / cells.columns as f32).min(168.0);
    let left = (p.w - column_w * cells.columns as f32) / 2.0;
    let shown_count = results.len().saturating_sub(first).min(page_size);
    let rows_shown = shown_count.div_ceil(cells.columns).max(1);
    let grid_h = (rows_shown.saturating_sub(1) as f32) * row_h + size + label_offset + 12.0;
    let band_top = TOP_H + 8.0;
    let band_bottom = p.h - BOTTOM_H - if pages > 1 { 34.0 } else { 8.0 };
    let grid_top = (band_top + ((band_bottom - band_top) - grid_h) * 0.5).max(band_top + 10.0);
    for (offset, g) in results.iter().enumerate().skip(first).take(page_size) {
        let slot = offset - first;
        let center = left + (slot % cells.columns) as f32 * column_w + column_w / 2.0;
        let top = grid_top + (slot / cells.columns) as f32 * row_h;
        let x = center - size / 2.0;
        let focused = offset == search.focus;
        let shape = Tile { x, y: top, size };
        if !tile(ui, p, app, g, &shape, 4.0, true) {
            badge(p, app, g, &shape);
            channel_badge(p, app, g, &shape);
            needs_update_badge(p, app, g, &shape);
        }
        if focused {
            super::glyphs::tight_ring(p, x, top, size, size, 4.0, pop);
            ui.card_rect = Some((x, top, size, size));
        }
        let name = p.fit(g.name_for(app.lang_code()), column_w - 14.0, name_size, Weight::Regular);
        p.text_center(&name, center, top + size + label_offset, name_size, Weight::Regular, if focused { pal.on_surface } else { pal.on_surface_variant });
    }
    if pages > 1 {
        p.text_center(&format!("{} / {pages}", page + 1), p.w / 2.0, p.h - BOTTOM_H - 16.0, 19.0, Weight::Regular, pal.on_surface_variant);
        hints.push(("L/R", app.t(T::ChangePage)));
    }
    hints.push(("A", app.t(T::StoreDetails)));
    chrome::hints(p, app, &hints);
}

/// Notes the card the page opens from, so the page grows out of it.
pub fn opened(ui: &mut Ui, app: &App, page: Page) {
    ui.expand = None;
    ui.detail_y = 0.0;
    ui.detail_end = 0.0;
    ui.about_end = 0.0;
    ui.shots_x = f32::NAN;
    if page != Page::StoreDetail {
        ui.video.stop();
    }
    if page == Page::StoreDetail {
        if let Some(rect) = ui.card_rect.take() {
            ui.expand = Some((rect, app.time));
        }
    } else if !matches!(page, Page::Store | Page::StoreSearch) {
        // Away from the Store, its last card is gone: a page opened from an
        // installed gizlet's details does not grow out of it.
        ui.card_rect = None;
    }
}

/// The page is still growing out of its card.
pub fn expanding(ui: &Ui, app: &App) -> bool {
    ui.expand.is_some_and(|(_, since)| app.time - since < EXPAND as f64)
}
