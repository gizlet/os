//! Frosted slide-in drawers orthogonal to [`Page`]:
//! - `Drawer::Quick` (`Fn`, 300 px left): unified scrolling column with "Quick Settings"
//!   4×4 (Kids 1×3) tiles followed by "Brightness & Volume" stacked sliders.
//! - `Drawer::Nav` (`Select`, 272 px right): 3/4 top-level modules.
//! - `Drawer::HomeNav` (`Y` on Home, 272 px right): Recent, All, and installed platforms.
//! - `Drawer::HomeFilter` (`X` on Home, 408 px right): kind + canonical tags + sort + columns.
//! - `Drawer::StoreNav` (`Y` on Store): Gizlets, Updates, and individual systems.
//! - `Drawer::StoreFilter` (`X` on Store, 408 px right): kind + canonical tags + columns + reset.
//!
//! While any drawer is open, the frosted page beside it shows the focused item's
//! icon, title, status chip, and description.

use super::art::ArtCache;
use super::chrome::TOP_H;
use super::glyphs::PlatformArt;
use super::glyphs::{
    approach_unit, draw_scrollbar, ease_out, equalizer, glyph, hairline, pop_at, ring, rounded_gradient,
    status_chip, tight_ring, tone, Glyph, BLACK, BLUE, BODY, CAPTION, GREEN, HEADLINE, LABEL, ORANGE, SMALL, WHITE,
};
use crate::app::{
    redesign::{home_tag_rows_for, store_genre_rows_for, store_genre_rows_for_section, StoreNavItem, ROMS_COLUMNS, STORE_MENU},
    App, Drawer, HomeNavItem, NavModule, QuickShortcut, QuickTile, QuickToggle, CANONICAL_TAGS, HOME_COLUMNS,
    KIDS_QUICK_TILES, QUICK_BRIGHTNESS, QUICK_COLS, QUICK_MUSIC_VOLUME, QUICK_TILES, QUICK_TILE_ROWS, QUICK_VOLUME,
};
use crate::assets::PLATFORMS;
use crate::i18n::T;
use crate::storefront::StoreKind;
use crate::system::PowerAction;
use rayui::geom::Rect;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const QUICK_W: f32 = 300.0;
const NAV_W: f32 = 272.0;
const FILTER_W: f32 = 408.0;
const QUICK_TOP_PAD: f32 = 16.0;
const QUICK_BOT: f32 = 20.0;
const TILE_S: f32 = 52.0;
const TILE_GAP_X: f32 = 16.0;
const TILE_GAP_Y: f32 = 16.0;
const TILE_R: f32 = 14.0;
const SLIDER_H: f32 = 34.0;
const SLIDER_GAP: f32 = 12.0;
const CHIP_H: f32 = 32.0;
const CHIP_GAP: f32 = 8.0;
const CHIP_PAD: f32 = 12.0;

#[derive(Default)]
pub struct PanelsUi {
    /// Open animation `0..=1` for `[Quick, Nav, HomeNav, HomeFilter, StoreNav, StoreFilter, Search, RomsFilter]`.
    pub t: [f32; 8],
    pub quick_scroll: f32,
    pub quick_target: f32,
    pub filter_scroll: f32,
    last_drawer: Drawer,
}

impl PanelsUi {
    pub fn slot(d: Drawer) -> Option<usize> {
        match d {
            Drawer::Quick => Some(0),
            Drawer::Nav => Some(1),
            Drawer::HomeNav => Some(2),
            Drawer::HomeFilter => Some(3),
            Drawer::StoreNav => Some(4),
            Drawer::StoreFilter => Some(5),
            Drawer::Search => Some(6),
            Drawer::RomsFilter => Some(7),
            Drawer::None => None,
        }
    }

    /// Backdrop blur/veil amount for frosted drawers (intentionally excludes
    /// `Drawer::Search` so the left dense list remains sharp while typing).
    pub fn cover(&self) -> f32 {
        ease_out(
            self.t[..6]
                .iter()
                .chain(std::iter::once(&self.t[7]))
                .copied()
                .fold(0.0, f32::max),
        )
    }

    pub fn search_t(&self) -> f32 {
        ease_out(self.t[6])
    }

    pub fn moving(&self) -> bool {
        let open = Self::slot(self.last_drawer);
        self.t.iter().enumerate().any(|(i, &v)| {
            let target = if open == Some(i) { 1.0 } else { 0.0 };
            (v - target).abs() > 0.002
        }) || (self.quick_scroll - self.quick_target).abs() > 0.2
    }

    pub fn tick(&mut self, app: &App, view_h: f32, dt: f32) {
        self.last_drawer = app.redesign.drawer;
        let open = Self::slot(app.redesign.drawer);
        for (i, v) in self.t.iter_mut().enumerate() {
            *v = approach_unit(*v, if open == Some(i) { 1.0 } else { 0.0 }, 15.0, dt);
        }
        let has_np = app.now_playing_shown() && !app.kids;
        let layout = QuickLayout::new(has_np, app.kids);
        let max_scroll = (layout.total_h - view_h).max(0.0);
        if app.redesign.drawer == Drawer::Quick {
            let (rt, rb) = layout.focus_span(app.redesign.quick_sel.0);
            if rt < self.quick_target {
                self.quick_target = rt;
            }
            if rb > self.quick_target + view_h {
                self.quick_target = rb - view_h;
            }
        }
        self.quick_target = self.quick_target.clamp(0.0, max_scroll);
        self.quick_scroll = approach_unit(self.quick_scroll, self.quick_target, 15.0, dt);
    }

    pub fn draw(&mut self, p: &mut Painter, app: &App, platforms: &PlatformArt, art: &mut ArtCache) {
        if let Some(slot) = Self::slot(app.redesign.drawer) {
            let a = ease_out(self.t[slot]);
            if a > 0.01 {
                draw_side(p, app, app.redesign.drawer, a, platforms, art);
            }
        }
        if self.t[0] > 0.002 {
            draw_quick(p, app, ease_out(self.t[0]), self.quick_scroll);
        }
        if self.t[1] > 0.002 {
            draw_nav(p, app, ease_out(self.t[1]));
        }
        if self.t[2] > 0.002 {
            draw_home_nav(p, app, ease_out(self.t[2]), platforms, art);
        }
        if self.t[3] > 0.002 {
            draw_home_filter(p, app, ease_out(self.t[3]));
        }
        if self.t[4] > 0.002 {
            draw_store_nav(p, app, ease_out(self.t[4]), platforms, art);
        }
        if self.t[5] > 0.002 {
            draw_store_filter(p, app, ease_out(self.t[5]));
        }
        if self.t[6] > 0.002 {
            super::dense_list::draw_search_drawer(p, app, self.t[6]);
        }
        if self.t[7] > 0.002 {
            draw_roms_filter(p, app, ease_out(self.t[7]));
        }
    }
}

/// Unified single-column scrolling layout for the `Fn` quick settings drawer:
/// "Quick Settings" heading → 4×4 (or Kids 1×3) tiles → divider → "Brightness & Volume" heading → sliders.
struct QuickLayout {
    controls_heading_cy: f32,
    grid_y0: f32,
    tile_rows: usize,
    divider_y: f32,
    levels_heading_cy: f32,
    slider0_y: f32,
    slider_h: f32,
    slider_step: f32,
    slider_count: usize,
    total_h: f32,
}

impl QuickLayout {
    fn new(user_music: bool, kids: bool) -> Self {
        let tile_rows = if kids { 1 } else { QUICK_TILE_ROWS };
        let controls_heading_cy = QUICK_TOP_PAD + 9.0;
        // Leave >= 18 px clear gap below heading bottom so row-0's 10 px focus ring never touches it.
        let grid_y0 = controls_heading_cy + 9.0 + 18.0;
        let grid_bot = grid_y0 + tile_rows as f32 * TILE_S + tile_rows.saturating_sub(1) as f32 * TILE_GAP_Y;
        let divider_y = grid_bot + 18.0;
        let levels_heading_cy = divider_y + 20.0;
        let slider0_y = levels_heading_cy + 16.0;
        let slider_h = SLIDER_H;
        let slider_step = slider_h + SLIDER_GAP;
        let slider_count: usize = if user_music && !kids { 3 } else { 2 };
        let sliders_bot = slider0_y + slider_count as f32 * slider_h + slider_count.saturating_sub(1) as f32 * SLIDER_GAP;
        let total_h = sliders_bot + QUICK_BOT;
        Self {
            controls_heading_cy,
            grid_y0,
            tile_rows,
            divider_y,
            levels_heading_cy,
            slider0_y,
            slider_h,
            slider_step,
            slider_count,
            total_h,
        }
    }

    fn tile_row_y(&self, row: usize) -> f32 {
        self.grid_y0 + row as f32 * (TILE_S + TILE_GAP_Y)
    }

    fn slider_cy(&self, index: usize) -> f32 {
        self.slider0_y + index as f32 * self.slider_step + self.slider_h * 0.5
    }

    fn focus_span(&self, row: usize) -> (f32, f32) {
        if row < self.tile_rows {
            let y = self.tile_row_y(row);
            let top = if row == 0 { 0.0 } else { (y - 14.0).max(0.0) };
            (top, y + TILE_S + 14.0)
        } else {
            let j = (row - self.tile_rows).min(self.slider_count.saturating_sub(1));
            let top = if j == 0 {
                (self.divider_y - 4.0).max(0.0)
            } else {
                self.slider0_y + j as f32 * self.slider_step - 8.0
            };
            let bot = self.slider0_y + j as f32 * self.slider_step + self.slider_h
                + if j + 1 == self.slider_count { QUICK_BOT } else { 10.0 };
            (top, bot)
        }
    }
}

fn sheet(p: &mut Painter, x: f32, w: f32, from_left: bool) {
    let pal = p.colors();
    let (y, h) = (TOP_H, p.h - TOP_H);
    p.frosted(x, y, w, h, 0.0, alpha(pal.surface, 0.86));
    let edge = if from_left { x + w } else { x };
    for i in 0..8 {
        let sx = if from_left { edge + i as f32 * 2.0 } else { edge - (i + 1) as f32 * 2.0 };
        p.rect(sx, y, 2.0, h, 0.0, alpha(BLACK, 0.16 * (1.0 - i as f32 / 8.0)));
    }
    p.rect(if from_left { edge - 1.0 } else { edge }, y, 1.0, h, 0.0, hairline(p));
}

pub fn toggle_glyph(t: QuickToggle) -> Glyph {
    match t {
        QuickToggle::Wifi => Glyph::Wifi,
        QuickToggle::Remote => Glyph::Globe,
        QuickToggle::Mute => Glyph::Mute,
        QuickToggle::Bgm => Glyph::Note,
        QuickToggle::UiSfx => Glyph::Bell,
        QuickToggle::Dark => Glyph::Contrast,
        QuickToggle::Ssh => Glyph::Terminal,
    }
}

fn shortcut_visual(sc: QuickShortcut) -> (Glyph, u32) {
    match sc {
        QuickShortcut::Bluetooth => (Glyph::Bluetooth, 0x5b5fe0),
        QuickShortcut::Cast => (Glyph::Cast, 0x16a2a0),
        QuickShortcut::Lan => (Glyph::Network, 0x8a5ce0),
        QuickShortcut::Downloads => (Glyph::Download, 0x346fd6),
        QuickShortcut::Runtimes => (Glyph::Chip, 0x22a397),
        QuickShortcut::Settings => (Glyph::Gear, 0xc9ced8),
    }
}

pub fn power_visual(a: PowerAction) -> (Glyph, u32) {
    match a {
        PowerAction::Sleep => (Glyph::Moon, 0x8c8ff5),
        PowerAction::Reboot => (Glyph::Restart, 0xf0a840),
        PowerAction::PowerOff => (Glyph::Power, 0xff5d63),
    }
}

pub fn module_glyph(m: NavModule) -> Glyph {
    match m {
        NavModule::Home => Glyph::Home,
        NavModule::Roms => Glyph::Storage,
        NavModule::NowPlaying => Glyph::Note,
        NavModule::Store => Glyph::Bag,
        NavModule::Settings => Glyph::Gear,
    }
}

fn home_nav_visual(item: HomeNavItem, l: gizlet_base::settings::Language) -> (Option<(Glyph, u32)>, &'static str, T) {
    match item {
        HomeNavItem::Shelf => (Some((Glyph::Clock, 0x2f9de8)), T::HomeTabRecent.get(l), T::HomeNavRecentBlurb),
        HomeNavItem::Games => (Some((Glyph::Gamepad, 0x2fae78)), T::StoreKindGame.get(l), T::StoreNavGamesBlurb),
        HomeNavItem::Apps => (Some((Glyph::Grid, 0x3488e8)), T::StoreKindApp.get(l), T::StoreNavAppsBlurb),
        HomeNavItem::Services => (Some((Glyph::Gear, 0x7b61d9)), T::StoreKindService.get(l), T::NavServicesBlurb),
        HomeNavItem::Launchers => (Some((Glyph::Home, 0x16a2a0)), T::TagLauncher.get(l), T::StoreNavLaunchersBlurb),
        HomeNavItem::Screenshots => (Some((Glyph::Images, 0xd65b8c)), T::HomeTabScreenshots.get(l), T::HomeNavScreenshotsBlurb),
        HomeNavItem::All => (Some((Glyph::Grid, 0x16a2a0)), T::StoreKindAll.get(l), T::HomeNavAllBlurb),
        HomeNavItem::Updates => (Some((Glyph::Download, 0xe07b24)), T::HomeTabUpdates.get(l), T::DownloadsStoreRow),
        HomeNavItem::Platform(i) => (None, PLATFORMS[i].display_name(l), T::HomeNavPlatformsBlurb),
    }
}

/// Platform artwork slot index for Store sidebar items that carry embedded 3D cover art.
pub(super) fn store_nav_art_index(item: StoreNavItem) -> Option<usize> {
    match item {
        StoreNavItem::Services => PLATFORMS.iter().position(|p| p.key == "service"),
        StoreNavItem::Launchers => PLATFORMS.iter().position(|p| p.key == crate::assets::LAUNCHER_CARD),
        _ => None,
    }
}

fn store_nav_visual(item: StoreNavItem) -> (Option<(Glyph, u32)>, T, T) {
    use StoreNavItem::*;
    match item {
        Featured => (Some((Glyph::Bag, 0xe5822b)), T::StoreSecFeatured, T::NavStoreBlurb),
        Games => (Some((Glyph::Gamepad, 0x2fae78)), T::StoreKindGame, T::StoreNavGamesBlurb),
        Apps => (Some((Glyph::Grid, 0x3488e8)), T::StoreKindApp, T::StoreNavAppsBlurb),
        Services => (None, T::StoreKindService, T::StoreNavServicesBlurb),
        Launchers => (None, T::TagLauncher, T::StoreNavLaunchersBlurb),
        Updates => (Some((Glyph::Download, 0xe07b24)), T::StoreSecUpdates, T::DownloadsStoreRow),
    }
}

fn draw_quick(p: &mut Painter, app: &App, t: f32, scroll: f32) {
    let pal = p.colors();
    let l = app.lang();
    let x0 = -QUICK_W * (1.0 - t);
    let view_h = (p.h - TOP_H).max(1.0);
    let user_music = app.now_playing_shown() && !app.kids;
    let layout = QuickLayout::new(user_music, app.kids);
    sheet(p, x0, QUICK_W, true);
    let focused_id = (app.redesign.drawer == Drawer::Quick).then(|| app.quick_focus_id());
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let (x, inner) = (x0 + 20.0, QUICK_W - 40.0);
    let well = mix(pal.surface, pal.on_surface, 0.08);
    let cols = if app.kids { KIDS_QUICK_TILES.len() } else { QUICK_COLS };
    let col_step = TILE_S + TILE_GAP_X;
    let cols_w = cols as f32 * TILE_S + (cols - 1) as f32 * TILE_GAP_X;
    let col_x0 = x + (inner - cols_w) * 0.5;

    let snap = app.snapshot.as_ref();
    let bt_conn = snap.and_then(|s| s.bluetooth.as_ref().ok()).is_some_and(|b| b.summary_name().is_some());
    let cast_on = app.cast.is_screen_casting();
    let lan_on = app.lan.is_connected();
    let active_jobs = app.store.busy();
    let store_ups = app.store.app_updates_count();
    let rt_ups = app.store.runtime_updates_count();
    let total_ups = store_ups + rt_ups;

    let tiles: &[QuickTile] = if app.kids { &KIDS_QUICK_TILES } else { &QUICK_TILES };
    p.push_clip(Rect::new(x0, TOP_H, QUICK_W, view_h));

    // Section 1: Quick Settings heading + 4×4 (Kids 1×3) tiles.
    let controls_cy = TOP_H + layout.controls_heading_cy - scroll;
    if controls_cy + 16.0 >= TOP_H && controls_cy - 16.0 <= p.h {
        p.text_mid(T::QuickSecControls.get(l), x, controls_cy, CAPTION, Weight::Bold, pal.on_surface_variant);
    }

    for (i, &tile) in tiles.iter().enumerate() {
        let sx = col_x0 + (i % cols) as f32 * col_step;
        let sy = TOP_H + layout.tile_row_y(i / cols) - scroll;
        if sy + TILE_S + 15.0 < TOP_H || sy - 15.0 > p.h {
            continue;
        }
        let (cx, cy) = (sx + TILE_S * 0.5, sy + TILE_S * 0.5);
        match tile {
            QuickTile::Toggle(tg) => {
                let on = app.quick_toggle_state(tg);
                let g = toggle_glyph(tg);
                if on {
                    rounded_gradient(
                        p, sx, sy, TILE_S, TILE_S, TILE_R,
                        mix(pal.primary, WHITE, 0.08),
                        mix(pal.primary, BLACK, 0.10),
                    );
                    glyph(p, g, cx, cy, 24.0, pal.on_primary, pal.primary);
                } else {
                    p.rect(sx, sy, TILE_S, TILE_S, TILE_R, well);
                    p.outline(sx, sy, TILE_S, TILE_S, TILE_R, 1.0, alpha(pal.on_surface, 0.10));
                    glyph(p, g, cx, cy, 24.0, pal.on_surface_variant, well);
                }
            }
            QuickTile::Shortcut(sc) => {
                let (g, hue) = shortcut_visual(sc);
                p.rect(sx, sy, TILE_S, TILE_S, TILE_R, well);
                p.outline(sx, sy, TILE_S, TILE_S, TILE_R, 1.0, alpha(pal.on_surface, 0.10));
                glyph(p, g, cx, cy, 22.0, tone(p, rgb(hue)), well);
                let dot = match sc {
                    QuickShortcut::Bluetooth if bt_conn => Some(rgb(GREEN)),
                    QuickShortcut::Cast if cast_on => Some(rgb(GREEN)),
                    QuickShortcut::Lan if lan_on => Some(rgb(GREEN)),
                    QuickShortcut::Downloads if active_jobs => Some(pal.primary),
                    QuickShortcut::Downloads if total_ups > 0 => Some(rgb(ORANGE)),
                    QuickShortcut::Runtimes if rt_ups > 0 => Some(rgb(ORANGE)),
                    _ => None,
                };
                if let Some(dot) = dot {
                    let (dx, dy) = (sx + TILE_S - 11.0, sy + 11.0);
                    p.circle(dx, dy, 6.0, well);
                    p.circle(dx, dy, 4.2, dot);
                }
            }
            QuickTile::Power(act) => {
                let (g, hue) = power_visual(act);
                let supported = app.power_action_supported(act);
                p.rect(sx, sy, TILE_S, TILE_S, TILE_R, if supported { well } else { alpha(well, 0.45) });
                p.outline(sx, sy, TILE_S, TILE_S, TILE_R, 1.0, alpha(pal.on_surface, if supported { 0.10 } else { 0.05 }));
                let fg = if supported { tone(p, rgb(hue)) } else { alpha(pal.on_surface_variant, 0.38) };
                glyph(p, g, cx, cy, 22.0, fg, well);
            }
        }
        if focused_id == Some(i) {
            ring(p, sx, sy, TILE_S, TILE_S, TILE_R, pop);
        }
    }

    // Section 2: Divider + Brightness & Volume heading + stacked sliders in the same scroll column.
    let div_y = TOP_H + layout.divider_y - scroll;
    if div_y >= TOP_H && div_y <= p.h {
        p.rect(x, div_y, inner, 1.0, 0.0, alpha(pal.on_surface, 0.10));
    }
    let levels_cy = TOP_H + layout.levels_heading_cy - scroll;
    if levels_cy + 16.0 >= TOP_H && levels_cy - 16.0 <= p.h {
        p.text_mid(T::QuickSecLevels.get(l), x, levels_cy, CAPTION, Weight::Bold, pal.on_surface_variant);
    }

    let speaker = if app.is_muted() { Glyph::Mute } else { Glyph::Speaker };
    let (rx, rw) = (x - 2.0, inner + 4.0);
    let mut levels = vec![
        (QUICK_BRIGHTNESS, Glyph::Sun, app.system_brightness().clamp(0.0, 1.0)),
        (QUICK_VOLUME, speaker, app.system_volume().clamp(0.0, 1.0)),
    ];
    if user_music {
        levels.push((QUICK_MUSIC_VOLUME, Glyph::Note, app.now_playing_volume().clamp(0.0, 1.0)));
    }
    let sh = layout.slider_h;
    for (j, (index, g, value)) in levels.into_iter().enumerate() {
        let cy = TOP_H + layout.slider_cy(j) - scroll;
        if cy + sh < TOP_H || cy - sh > p.h {
            continue;
        }
        if focused_id == Some(index) {
            p.rect(rx, cy - sh * 0.5, rw, sh, 12.0, alpha(pal.on_surface, 0.07));
            tight_ring(p, rx, cy - sh * 0.5, rw, sh, 12.0, pop);
        }
        let gs = if index == QUICK_MUSIC_VOLUME { 17.0 } else { 19.0 };
        glyph(p, g, x + 15.0, cy, gs, pal.on_surface, pal.surface);
        let (tx, tw) = (x + 40.0, inner - 56.0);
        p.rect(tx, cy - 3.0, tw, 6.0, 3.0, alpha(pal.on_surface, 0.16));
        p.rect(tx, cy - 3.0, tw * value, 6.0, 3.0, pal.primary);
        p.shadow(tx + tw * value - 8.5, cy - 8.5, 17.0, 17.0, 8.5, 4.0, 0.6);
        p.circle(tx + tw * value, cy, 8.5, WHITE);
    }
    p.pop_clip();

    if layout.total_h > view_h + 1.0 {
        draw_scrollbar(p, x0 + QUICK_W - 6.0, TOP_H + 8.0, (view_h - 16.0).max(1.0), scroll, layout.total_h - 16.0);
    }
}

fn draw_nav(p: &mut Painter, app: &App, t: f32) {
    let pal = p.colors();
    let (offset, mods) = app.nav_modules();
    let cur = NavModule::from_page(app.page());
    let x0 = p.w - NAV_W * t;
    sheet(p, x0, NAV_W, false);
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let total_items = offset + mods.len();
    let rh = if total_items >= 6 && p.h < 520.0 { 52.0 } else { 58.0 };
    let total = total_items as f32 * rh;
    let mut y = (TOP_H + (p.h - TOP_H - total) / 2.0).round();
    let np_playing = app.now_playing_is_playing();
    if offset > 0 {
        let (rx, ry, rw, ch) = (x0 + 18.0, y + 6.0, NAV_W - 36.0, rh - 12.0);
        let cy = y + rh / 2.0;
        let focused = app.redesign.drawer == Drawer::Nav && app.redesign.nav_sel == 0;
        if focused {
            p.rect(rx, ry, rw, ch, 14.0, alpha(pal.on_surface, 0.10));
        }
        let (s, hue) = (30.0, rgb(0x2fae78));
        rounded_gradient(p, rx + 10.0, cy - s / 2.0, s, s, 8.0, mix(hue, WHITE, 0.12), mix(hue, BLACK, 0.14));
        glyph(p, Glyph::Home, rx + 10.0 + s / 2.0, cy, 18.0, WHITE, hue);
        let caption = app.launcher_dock_caption();
        let label_fit = p.fit(&caption, rw - 68.0, BODY, Weight::Bold);
        p.text_mid(&label_fit, rx + 52.0, cy, BODY, Weight::Bold, pal.on_surface);
        if focused {
            ring(p, rx, ry, rw, ch, 14.0, pop);
        }
        y += rh;
    }
    for (i, &m) in mods.iter().enumerate() {
        let row_idx = offset + i;
        let (rx, ry, rw, ch) = (x0 + 18.0, y + 6.0, NAV_W - 36.0, rh - 12.0);
        let cy = y + rh / 2.0;
        let focused = app.redesign.drawer == Drawer::Nav && app.redesign.nav_sel == row_idx;
        if focused {
            p.rect(rx, ry, rw, ch, 14.0, alpha(pal.on_surface, 0.10));
        }
        let (s, hue) = (30.0, rgb(m.hue()));
        rounded_gradient(p, rx + 10.0, cy - s / 2.0, s, s, 8.0, mix(hue, WHITE, 0.12), mix(hue, BLACK, 0.14));
        glyph(p, module_glyph(m), rx + 10.0 + s / 2.0, cy, 18.0, WHITE, hue);
        let label_fit = p.fit(app.t(m.title()), rw - 82.0, BODY, Weight::Bold);
        p.text_mid(&label_fit, rx + 52.0, cy, BODY, Weight::Bold, pal.on_surface);
        if m == cur {
            p.circle(rx + rw - 16.0, cy, 4.0, pal.primary);
        } else if m == NavModule::NowPlaying {
            equalizer(
                p,
                rx + rw - 24.0,
                cy + 6.0,
                12.0,
                12.0,
                3,
                np_playing.then_some(app.time as f32),
                if np_playing { pal.primary } else { pal.faint },
            );
        }
        if focused {
            ring(p, rx, ry, rw, ch, 14.0, pop);
        }
        y += rh;
    }
}

/// Distances are measured from the heading's center to the edge of a chip.
/// Leave room for half the caption and the tight focus ring on either side.
struct FilterLayout {
    kind_h: f32,
    tag_h: f32,
    step: f32,
    control_h: f32,
    gap: f32,
    dense: bool,
    top_pad: f32,
}

impl FilterLayout {
    fn new(avail: f32, rows: usize, store: bool) -> Self {
        // Try regular and compact spacing before shrinking the labels.
        let sizes = if store {
            [(32.0, 42.0), (29.0, 35.0), (24.0, 30.0)]
        } else {
            [(30.0, 36.0), (26.0, 32.0), (22.0, 27.0)]
        };
        for (i, (tag_h, step)) in sizes.into_iter().enumerate() {
            let dense = i == 2;
            let mut layout = Self {
                kind_h: if dense { 28.0 } else { CHIP_H },
                tag_h,
                step,
                control_h: [30.0, 28.0, 26.0][i],
                gap: [19.0, 18.0, 17.0][i],
                dense,
                top_pad: 0.0,
            };
            let mut slack = avail - layout.height(rows, store);
            if dense && slack < 24.0 {
                // Spread any remaining deficit across the tag rows, keeping
                // headings clear and the last focus ring on screen.
                layout.gap = 16.0;
                layout.kind_h = 26.0;
                layout.control_h = 24.0;
                let shrink = ((24.0 - (avail - layout.height(rows, store))) / rows.max(1) as f32).max(0.0).ceil();
                layout.step -= shrink;
                layout.tag_h = layout.tag_h.min(layout.step - 4.0);
                slack = avail - layout.height(rows, store);
            }
            if dense || slack >= [48.0, 28.0][i] {
                // The top anchor is a caption center, the bottom an outer edge.
                layout.top_pad = ((slack + CAPTION * 0.5 - 4.0) * 0.5).round().max(12.0);
                return layout;
            }
        }
        unreachable!()
    }

    fn height(&self, rows: usize, store: bool) -> f32 {
        let last_tag = 2.0 * self.kind_gap() + self.tag_gap() + rows.saturating_sub(1) as f32 * self.step;
        if store {
            last_tag + self.tag_gap() + self.control_gap() + self.reset_after_cols_gap() + self.kind_h * 0.5
        } else {
            last_tag + self.tag_gap() + 3.0 * self.control_gap() + self.control_h * 0.5
        }
    }

    fn kind_gap(&self) -> f32 { self.kind_h * 0.5 + self.gap }
    fn tag_gap(&self) -> f32 { self.tag_h * 0.5 + self.gap }
    fn control_gap(&self) -> f32 { self.control_h * 0.5 + self.gap }
    fn reset_after_cols_gap(&self) -> f32 { (self.control_h + self.kind_h) * 0.5 + 10.0 }
}

fn home_nav_gap(items: &[HomeNavItem], index: usize) -> f32 {
    match items[index] {
        HomeNavItem::Platform(_) if index == 2 => 8.0,
        _ => 0.0,
    }
}

fn home_nav_layout(items: &[HomeNavItem], height: f32, selected: usize) -> (f32, f32, f32) {
    let gaps: f32 = (0..items.len()).map(|i| home_nav_gap(items, i)).sum();
    let row = ((height - gaps) / items.len().max(1) as f32).floor().clamp(34.0, 50.0);
    let total = items.len() as f32 * row + gaps;
    let end = (selected + 1) as f32 * row + (0..=selected).map(|i| home_nav_gap(items, i)).sum::<f32>();
    let scroll = (end - height).clamp(0.0, (total - height).max(0.0));
    (row, total, scroll)
}

fn draw_home_nav(p: &mut Painter, app: &App, t: f32, platforms: &PlatformArt, art: &mut ArtCache) {
    let pal = p.colors();
    let items = app.home_nav_items();
    let x0 = p.w - NAV_W * t;
    sheet(p, x0, NAV_W, false);
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let selected = app.redesign.home_nav_sel.min(items.len().saturating_sub(1));
    let top = TOP_H + 6.0;
    let height = (p.h - top - 6.0).max(1.0);
    let (row, total, scroll) = home_nav_layout(&items, height, selected);
    let side = (row - 10.0).min(30.0);
    let mut y = top + ((height - total) * 0.5).max(0.0).floor() - scroll;
    let l = app.lang();
    let shelf_cnt = app.home_shelf_items().len();
    let updates_cnt = app.store.app_updates_count();
    let mut pictures = Vec::with_capacity(items.len());
    p.push_clip(Rect::new(x0, top, NAV_W, height));
    for (i, &item) in items.iter().enumerate() {
        let gap = home_nav_gap(&items, i);
        if gap > 0.0 {
            p.rect(x0 + 20.0, y + gap * 0.5, NAV_W - 40.0, 1.0, 0.0, hairline(p));
            y += gap;
        }
        let cy = y + row * 0.5;
        y += row;
        if y <= top || y - row >= top + height {
            continue;
        }
        let (rx, ry, rw, h) = (x0 + 10.0, cy - row * 0.5 + 2.0, NAV_W - 20.0, row - 4.0);
        let focused = app.redesign.drawer == Drawer::HomeNav && selected == i;
        if focused {
            p.rect(rx, ry, rw, h, 10.0, alpha(pal.primary, if pal.dark { 0.20 } else { 0.12 }));
        }
        let (symbol, label_text, _) = home_nav_visual(item, l);
        let is_cur = item.matches_state(app.redesign.home_view, app.redesign.home_platform);
        let (x, iy) = (rx + 9.0, cy - side * 0.5);
        if let HomeNavItem::Platform(index) = item {
            if let Some(tex) = platforms.icon(index) {
                pictures.push((tex, x, iy));
            } else {
                p.rect(x, iy, side, side, 7.0, rgb(PLATFORMS[index].hue));
            }
        } else if let Some((g, hue_u32)) = symbol {
            let hue = rgb(hue_u32);
            rounded_gradient(p, x, iy, side, side, 8.0, mix(hue, WHITE, 0.12), mix(hue, BLACK, 0.14));
            glyph(p, g, x + side * 0.5, cy, side * 0.58, WHITE, hue);
        }
        let mut right = rx + rw - 12.0;
        if is_cur {
            p.circle(right - 4.0, cy, 4.0, pal.primary);
            right -= 18.0;
        } else {
            let count = match item {
                HomeNavItem::Shelf => shelf_cnt,
                HomeNavItem::Games => app
                    .apps
                    .iter()
                    .filter(|p| {
                        p.manifest.kind() != gizlet_packages::apps::Kind::Runtime
                            && !app.is_hidden_from_home(p)
                            && app.is_game(p)
                            && !crate::app::launcher_tagged(app.package_tags(p))
                    })
                    .count(),
                HomeNavItem::Apps => app
                    .apps
                    .iter()
                    .filter(|p| {
                        p.manifest.kind() != gizlet_packages::apps::Kind::Runtime
                            && !app.is_hidden_from_home(p)
                            && !app.is_game(p)
                            && !crate::app::launcher_tagged(app.package_tags(p))
                    })
                    .count(),
                HomeNavItem::Services => app.home_service_items().len(),
                HomeNavItem::Launchers => app
                    .apps
                    .iter()
                    .filter(|p| {
                        p.manifest.kind() != gizlet_packages::apps::Kind::Runtime
                            && !app.is_hidden_from_home(p)
                            && crate::app::launcher_tagged(app.package_tags(p))
                    })
                    .count(),
                HomeNavItem::Screenshots => app.screenshots.total_count(),
                HomeNavItem::All => app.home_packages().iter().filter(|p| !app.is_hidden_from_home(p)).count(),
                HomeNavItem::Updates => updates_cnt,
                HomeNavItem::Platform(pi) => app.home_platform_count(PLATFORMS[pi].key),
            };
            if count > 0 {
                let color = if item == HomeNavItem::Updates { tone(p, rgb(ORANGE)) } else { pal.faint };
                let badge = count.to_string();
                p.text_right(&badge, right, cy, CAPTION, Weight::Bold, color);
                right -= p.measure(&badge, CAPTION, Weight::Bold) + 10.0;
            }
        }
        let tx = x + side + 11.0;
        let label_fit = p.fit(label_text, (right - tx).max(24.0), LABEL, Weight::Bold);
        p.text_mid(&label_fit, tx, cy, LABEL, Weight::Bold, pal.on_surface);
        if focused {
            tight_ring(p, rx, ry, rw, h, 10.0, pop);
        }
    }
    art.draw_square_frames_batch(p, side, 7.0, &pictures);
    p.pop_clip();
    draw_scrollbar(p, x0 + NAV_W - 5.0, top, height, scroll, total);
}

fn draw_home_filter(p: &mut Painter, app: &App, t: f32) {
    let pal = p.colors();
    let f = app.redesign.home_filter;
    let kind = app.effective_home_filter_kind();
    let l = app.lang();
    let tag_rows = home_tag_rows_for(kind, l);
    let x0 = p.w - FILTER_W * t;
    sheet(p, x0, FILTER_W, false);
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let x = x0 + 18.0;
    let focus = (app.redesign.drawer == Drawer::HomeFilter).then_some(app.redesign.home_filter_sel);
    let layout = FilterLayout::new(p.h - TOP_H, tag_rows.len(), false);
    let ks = if layout.dense { CAPTION } else { LABEL };
    let tsize = if layout.dense { SMALL * 0.92 } else { SMALL };
    let (kh, ch, step) = (layout.kind_h, layout.tag_h, layout.step);
    let (sh, gh) = (layout.control_h, layout.control_h);

    let mut chips: Vec<(&str, f32, f32, f32, f32, f32, bool)> = Vec::with_capacity(32);
    let mut focus_rect: Option<(f32, f32, f32, f32)> = None;

    let mut y = TOP_H + layout.top_pad;
    p.text_mid(T::FilterKind.get(l), x, y, CAPTION, Weight::Bold, pal.on_surface_variant);
    y += layout.kind_gap();
    let kinds = [T::StoreKindAll, T::StoreKindGame, T::StoreKindApp];
    let mut cx = x;
    for (col, k) in kinds.iter().enumerate() {
        let lbl = k.get(l);
        let w = p.measure(lbl, ks, Weight::Bold) + 2.0 * CHIP_PAD;
        let picked = matches!((col, kind), (0, StoreKind::All) | (1, StoreKind::Game) | (2, StoreKind::App));
        chips.push((lbl, cx, y, w, kh, ks, picked));
        if focus == Some((0, col)) {
            focus_rect = Some((cx, y - kh * 0.5, w, kh));
        }
        cx += w + CHIP_GAP;
    }

    y += layout.kind_gap();
    p.text_mid(T::FilterTags.get(l), x, y, CAPTION, Weight::Bold, pal.on_surface_variant);
    y += layout.tag_gap();
    for (ri, row_tags) in tag_rows.iter().enumerate() {
        let mut tx = x;
        for (col, &ti) in row_tags.iter().enumerate() {
            let lbl = CANONICAL_TAGS[ti].label.get(l);
            let w = p.measure(lbl, tsize, Weight::Bold) + 16.0;
            let picked = f.tags & (1u32 << ti) != 0;
            chips.push((lbl, tx, y, w, ch, tsize, picked));
            if focus == Some((1 + ri, col)) {
                focus_rect = Some((tx, y - ch * 0.5, w, ch));
            }
            tx += w + 6.0;
        }
        y += step;
    }

    y += layout.tag_gap() - step;
    p.text_mid(T::FilterSort.get(l), x, y, CAPTION, Weight::Bold, pal.on_surface_variant);
    y += layout.control_gap();
    let sorts = [T::SortInstalled, T::SortRecent, T::SortName];
    let mut sx = x;
    let sort_row = 1 + tag_rows.len();
    for (col, s) in sorts.iter().enumerate() {
        let lbl = s.get(l);
        let w = p.measure(lbl, SMALL, Weight::Bold) + 22.0;
        chips.push((lbl, sx, y, w, sh, SMALL, f.sort == col as u8));
        if focus == Some((sort_row, col)) {
            focus_rect = Some((sx, y - sh * 0.5, w, sh));
        }
        sx += w + CHIP_GAP;
    }

    y += layout.control_gap();
    p.text_mid(T::FilterCols.get(l), x, y, CAPTION, Weight::Bold, pal.on_surface_variant);
    y += layout.control_gap();
    let mut gx = x;
    let col_row = sort_row + 1;
    const COL_LABELS: [&str; 3] = ["4", "5", "6"];
    for (col, &n) in HOME_COLUMNS.iter().enumerate() {
        let lbl = COL_LABELS.get(col).copied().unwrap_or("5");
        let w = p.measure(lbl, SMALL, Weight::Bold) + 28.0;
        chips.push((lbl, gx, y, w, gh, SMALL, f.cols == n));
        if focus == Some((col_row, col)) {
            focus_rect = Some((gx, y - gh * 0.5, w, gh));
        }
        gx += w + CHIP_GAP;
    }

    for &(_, cx, cy, w, h, _, picked) in &chips {
        draw_pill_chip_bg(p, cx, cy, w, h, picked);
    }
    if let Some((fx, fy, fw, fh)) = focus_rect {
        tight_ring(p, fx, fy, fw, fh, fh * 0.5, pop);
    }
    for &(lbl, cx, cy, w, _, size, picked) in &chips {
        draw_pill_chip_label(p, lbl, cx, cy, w, size, picked);
    }
}

fn store_nav_gap(index: usize) -> f32 {
    match STORE_MENU[index] {
        StoreNavItem::Updates => 8.0,
        _ => 0.0,
    }
}

/// At 480p Gizlets, all ten machines and All fit above the fold. Keep the ring
/// fully visible as focus moves into the shortcut group below them.
fn store_nav_layout(height: f32, selected: usize) -> (f32, f32, f32) {
    let gaps: f32 = (0..STORE_MENU.len()).map(store_nav_gap).sum();
    let row = ((height - gaps) / STORE_MENU.len() as f32).floor().clamp(34.0, 46.0);
    let total = STORE_MENU.len() as f32 * row + gaps;
    let end = (selected + 1) as f32 * row + (0..=selected).map(store_nav_gap).sum::<f32>();
    let scroll = (end - height).clamp(0.0, (total - height).max(0.0));
    (row, total, scroll)
}

fn draw_store_nav(p: &mut Painter, app: &App, t: f32, platforms: &PlatformArt, art: &mut ArtCache) {
    let pal = p.colors();
    let x0 = p.w - NAV_W * t;
    sheet(p, x0, NAV_W, false);
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let selected = app.redesign.store_nav_sel.min(STORE_MENU.len() - 1);
    let current = StoreNavItem::current(&app.store);
    let top = TOP_H + 6.0;
    let height = (p.h - top - 6.0).max(1.0);
    let (row, total, scroll) = store_nav_layout(height, selected);
    let side = (row - 10.0).min(30.0);
    let mut y = top + ((height - total) * 0.5).max(0.0).floor() - scroll;
    let mut pictures = Vec::with_capacity(STORE_MENU.len());
    p.push_clip(Rect::new(x0, top, NAV_W, height));
    for (i, &item) in STORE_MENU.iter().enumerate() {
        let gap = store_nav_gap(i);
        if gap > 0.0 {
            p.rect(x0 + 20.0, y + gap * 0.5, NAV_W - 40.0, 1.0, 0.0, hairline(p));
            y += gap;
        }
        let cy = y + row * 0.5;
        y += row;
        if y <= top || y - row >= top + height { continue; }
        let (rx, ry, rw, h) = (x0 + 10.0, cy - row * 0.5 + 2.0, NAV_W - 20.0, row - 4.0);
        let focused = app.redesign.drawer == Drawer::StoreNav && selected == i;
        if focused {
            p.rect(rx, ry, rw, h, 10.0, alpha(pal.primary, if pal.dark { 0.20 } else { 0.12 }));
        }
        let (symbol, label, _) = store_nav_visual(item);
        let (x, iy) = (rx + 9.0, cy - side * 0.5);
        if let Some(index) = store_nav_art_index(item) {
            if let Some(tex) = platforms.icon(index) {
                pictures.push((tex, x, iy));
            } else if let Some(spec) = super::glyphs::platform_art_spec(index) {
                p.rect(x, iy, side, side, 7.0, rgb(spec.hue));
            }
        } else if let Some((g, color)) = symbol {
            let hue = rgb(color);
            rounded_gradient(p, x, iy, side, side, 8.0, mix(hue, WHITE, 0.12), mix(hue, BLACK, 0.14));
            glyph(p, g, x + side * 0.5, cy, side * 0.58, WHITE, hue);
        }
        let mut right = rx + rw - 12.0;
        if item == current {
            p.circle(right - 4.0, cy, 4.0, pal.primary);
            right -= 18.0;
        } else {
            let count = match item {
                StoreNavItem::Updates => Some(app.store.app_updates_count()),
                _ => None,
            };
            if let Some(n) = count.filter(|&n| n > 0) {
                let color = if item == StoreNavItem::Updates { tone(p, rgb(ORANGE)) } else { pal.faint };
                let badge = n.to_string();
                p.text_right(&badge, right, cy, CAPTION, Weight::Bold, color);
                right -= p.measure(&badge, CAPTION, Weight::Bold) + 10.0;
            }
        }
        let tx = x + side + 11.0;
        let label = p.fit(app.t(label), right - tx, LABEL, Weight::Bold);
        p.text_mid(&label, tx, cy, LABEL, Weight::Bold, pal.on_surface);
        if focused { tight_ring(p, rx, ry, rw, h, 10.0, pop); }
    }
    art.draw_square_frames_batch(p, side, 7.0, &pictures);
    p.pop_clip();
    draw_scrollbar(p, x0 + NAV_W - 5.0, top, height, scroll, total);
}

fn draw_store_filter(p: &mut Painter, app: &App, t: f32) {
    let pal = p.colors();
    let kind = app.store.effective_filter_kind();
    let tags = app.store.store_tags;
    let l = app.lang();
    let genre_rows = store_genre_rows_for_section(app.store.section, kind, l);
    let genre_total: usize = genre_rows.iter().map(|r| r.len()).sum();
    let layout = FilterLayout::new(p.h - TOP_H, genre_rows.len(), true);
    let x0 = p.w - FILTER_W * t;
    sheet(p, x0, FILTER_W, false);
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let x = x0 + 18.0;
    let focus = (app.redesign.drawer == Drawer::StoreFilter).then_some(app.redesign.store_filter_sel);
    let (step, ch_tag, kh) = (layout.step, layout.tag_h, layout.kind_h);
    let tsize = if layout.dense { SMALL * 0.92 } else { SMALL };
    let ks = if layout.dense { CAPTION } else { LABEL };
    let y_category = TOP_H + layout.top_pad;
    let y_kind = y_category + layout.kind_gap();
    let y_tags = y_kind + layout.kind_gap();
    let y_tag0 = y_tags + layout.tag_gap();
    p.text_mid(T::StoreCategory.get(l), x, y_category, CAPTION, Weight::Bold, pal.on_surface_variant);
    let heading = T::StoreTagsMulti.fmt(l, &[&genre_total.to_string()]);
    p.text_mid(&heading, x, y_tags, CAPTION, Weight::Bold, pal.on_surface_variant);

    let mut chips: Vec<(&str, f32, f32, f32, f32, f32, bool)> = Vec::with_capacity(32);
    let mut focus_rect: Option<(f32, f32, f32, f32)> = None;

    let kind_labels = [T::StoreKindAll, T::StoreKindGame, T::StoreKindApp, T::StoreKindService];
    let mut kx = x;
    for (col, kl) in kind_labels.iter().enumerate() {
        let lbl = kl.get(l);
        let w = p.measure(lbl, ks, Weight::Bold) + 2.0 * CHIP_PAD;
        chips.push((lbl, kx, y_kind, w, kh, ks, StoreKind::ALL[col] == kind));
        if focus == Some((0, col)) {
            focus_rect = Some((kx, y_kind - kh * 0.5, w, kh));
        }
        kx += w + CHIP_GAP;
    }

    for (ri, row_tags) in genre_rows.iter().enumerate() {
        let cy = y_tag0 + ri as f32 * step;
        let mut tx = x;
        for (col, &ti) in row_tags.iter().enumerate() {
            let lbl = CANONICAL_TAGS[ti].label.get(l);
            let w = p.measure(lbl, tsize, Weight::Bold) + 16.0;
            let picked = tags & (1u32 << ti) != 0;
            chips.push((lbl, tx, cy, w, ch_tag, tsize, picked));
            if focus == Some((1 + ri, col)) {
                focus_rect = Some((tx, cy - ch_tag * 0.5, w, ch_tag));
            }
            tx += w + 6.0;
        }
    }

    let last_tag_y = y_tag0 + genre_rows.len().saturating_sub(1) as f32 * step;
    let cols_h_y = last_tag_y + layout.tag_gap();
    p.text_mid(T::FilterCols.get(l), x, cols_h_y, CAPTION, Weight::Bold, pal.on_surface_variant);
    let cols_y = cols_h_y + layout.control_gap();
    let gh = layout.control_h;
    let cols_row = 1 + genre_rows.len();
    let cur_cols = app.display_cols();
    const COL_LABELS: [&str; 3] = ["4", "5", "6"];
    let mut gx = x;
    for (col, &n) in HOME_COLUMNS.iter().enumerate() {
        let lbl = COL_LABELS.get(col).copied().unwrap_or("5");
        let w = p.measure(lbl, SMALL, Weight::Bold) + 28.0;
        chips.push((lbl, gx, cols_y, w, gh, SMALL, cur_cols == n));
        if focus == Some((cols_row, col)) {
            focus_rect = Some((gx, cols_y - gh * 0.5, w, gh));
        }
        gx += w + CHIP_GAP;
    }

    let ry = cols_y + layout.reset_after_cols_gap();
    let rlbl = T::StoreResetFilter.get(l);
    let rw = p.measure(rlbl, ks, Weight::Bold) + 2.0 * CHIP_PAD;
    chips.push((rlbl, x, ry, rw, kh, ks, kind == StoreKind::All && tags == 0));
    if focus == Some((2 + genre_rows.len(), 0)) {
        focus_rect = Some((x, ry - kh * 0.5, rw, kh));
    }

    // Two-pass batching: all chip fills/outlines/ring on ShapeAtlas, then all labels on FontAtlas.
    for &(_, cx, cy, w, h, _, picked) in &chips {
        draw_pill_chip_bg(p, cx, cy, w, h, picked);
    }
    if let Some((fx, fy, fw, fh)) = focus_rect {
        tight_ring(p, fx, fy, fw, fh, fh * 0.5, pop);
    }
    for &(lbl, cx, cy, w, _, size, picked) in &chips {
        draw_pill_chip_label(p, lbl, cx, cy, w, size, picked);
    }
}

fn draw_roms_filter(p: &mut Painter, app: &App, t: f32) {
    let pal = p.colors();
    let tags = app.roms.filter_tags;
    let l = app.lang();
    let genre_rows = store_genre_rows_for(StoreKind::Game, l);
    let genre_total: usize = genre_rows.iter().map(|r| r.len()).sum();
    let avail = (p.h - TOP_H).max(1.0);
    let (tag_h, step, control_h, gap, btn_h) = if genre_rows.len() <= 4 {
        (30.0f32, 38.0f32, 30.0f32, 19.0f32, CHIP_H)
    } else {
        (28.0f32, 35.0f32, 30.0f32, 18.0f32, CHIP_H)
    };
    let tag_gap = tag_h * 0.5 + gap;
    let control_gap = control_h * 0.5 + gap;
    let reset_gap = (control_h + btn_h) * 0.5 + 12.0;
    let content_h = tag_gap
        + genre_rows.len().saturating_sub(1) as f32 * step
        + tag_gap
        + control_gap
        + reset_gap
        + btn_h * 0.5;
    let slack = avail - content_h;
    let top_pad = ((slack + CAPTION * 0.5 - 4.0) * 0.5).round().max(16.0);

    let x0 = p.w - FILTER_W * t;
    sheet(p, x0, FILTER_W, false);
    let pop = pop_at(app.time, app.redesign.drawer_moved);
    let x = x0 + 18.0;
    let focus = (app.redesign.drawer == Drawer::RomsFilter).then_some(app.redesign.roms_filter_sel);

    let y_tags = TOP_H + top_pad;
    let y_tag0 = y_tags + tag_gap;
    let heading = T::StoreTagsMulti.fmt(l, &[&genre_total.to_string()]);
    p.text_mid(&heading, x, y_tags, CAPTION, Weight::Bold, pal.on_surface_variant);

    let mut chips: Vec<(&str, f32, f32, f32, f32, f32, bool)> = Vec::with_capacity(24);
    let mut focus_rect: Option<(f32, f32, f32, f32)> = None;

    for (ri, row_tags) in genre_rows.iter().enumerate() {
        let cy = y_tag0 + ri as f32 * step;
        let mut tx = x;
        for (col, &ti) in row_tags.iter().enumerate() {
            let lbl = CANONICAL_TAGS[ti].label.get(l);
            let w = p.measure(lbl, SMALL, Weight::Bold) + 16.0;
            let picked = tags & (1u32 << ti) != 0;
            chips.push((lbl, tx, cy, w, tag_h, SMALL, picked));
            if focus == Some((ri, col)) {
                focus_rect = Some((tx, cy - tag_h * 0.5, w, tag_h));
            }
            tx += w + 6.0;
        }
    }

    let last_tag_y = y_tag0 + genre_rows.len().saturating_sub(1) as f32 * step;
    let cols_h_y = last_tag_y + tag_gap;
    p.text_mid(T::FilterCols.get(l), x, cols_h_y, CAPTION, Weight::Bold, pal.on_surface_variant);
    let cols_y = cols_h_y + control_gap;
    let cols_row = genre_rows.len();
    let cur_cols = app.roms.cols_pref.clamp(3, 5);
    const COL_LABELS: [&str; 3] = ["3", "4", "5"];
    let mut gx = x;
    for (col, &n) in ROMS_COLUMNS.iter().enumerate() {
        let lbl = COL_LABELS.get(col).copied().unwrap_or("3");
        let w = p.measure(lbl, SMALL, Weight::Bold) + 28.0;
        chips.push((lbl, gx, cols_y, w, control_h, SMALL, cur_cols == n));
        if focus == Some((cols_row, col)) {
            focus_rect = Some((gx, cols_y - control_h * 0.5, w, control_h));
        }
        gx += w + CHIP_GAP;
    }

    let ry = cols_y + reset_gap;
    let rlbl = T::StoreResetFilter.get(l);
    let rw = p.measure(rlbl, LABEL, Weight::Bold) + 2.0 * CHIP_PAD;
    chips.push((rlbl, x, ry, rw, btn_h, LABEL, tags == 0));
    if focus == Some((cols_row + 1, 0)) {
        focus_rect = Some((x, ry - btn_h * 0.5, rw, btn_h));
    }

    for &(_, cx, cy, w, h, _, picked) in &chips {
        draw_pill_chip_bg(p, cx, cy, w, h, picked);
    }
    if let Some((fx, fy, fw, fh)) = focus_rect {
        tight_ring(p, fx, fy, fw, fh, fh * 0.5, pop);
    }
    for &(lbl, cx, cy, w, _, size, picked) in &chips {
        draw_pill_chip_label(p, lbl, cx, cy, w, size, picked);
    }
}

fn draw_pill_chip_bg(p: &mut Painter, x: f32, cy: f32, w: f32, h: f32, picked: bool) {
    let pal = p.colors();
    let y = cy - h * 0.5;
    if picked {
        p.rect(x, y, w, h, h * 0.5, pal.primary);
    } else {
        p.rect(x, y, w, h, h * 0.5, alpha(pal.on_surface, 0.09));
    }
}

fn draw_pill_chip_label(p: &mut Painter, text: &str, x: f32, cy: f32, w: f32, size: f32, picked: bool) {
    let pal = p.colors();
    let fg = if picked { pal.on_primary } else { pal.on_surface };
    p.text_center(text, x + w * 0.5, cy, size, if picked { Weight::Bold } else { Weight::Regular }, fg);
}

fn side_info(app: &App, drawer: Drawer) -> Option<(Option<(Glyph, u32)>, String, Option<(String, u32)>, String)> {
    let l = app.lang();
    let t = |k: T| k.get(l).to_string();
    let info = match drawer {
        Drawer::Quick => {
            let id = app.quick_focus_id();
            let tiles: &[QuickTile] = if app.kids { &KIDS_QUICK_TILES } else { &QUICK_TILES };
            let tile_rows = if app.kids { 1 } else { QUICK_TILE_ROWS };
            if app.redesign.quick_sel.0 < tile_rows {
                match tiles[id.min(tiles.len() - 1)] {
                    QuickTile::Toggle(tg) => {
                        let on = app.quick_toggle_state(tg);
                        if tg == QuickToggle::Wifi {
                            let wifi_snap = app.snapshot.as_ref().and_then(|s| s.wifi.as_ref().ok());
                            let adapter = wifi_snap.is_some_and(|w| w.adapter);
                            let ssid = wifi_snap.and_then(|w| w.link.ssid.as_deref());
                            let connecting = app
                                .wifi
                                .connecting
                                .as_deref()
                                .or_else(|| wifi_snap.and_then(|w| w.link.connecting.as_deref()));
                            let (st, desc) = if !adapter {
                                ((t(T::QuickOff), super::glyphs::GREY), t(T::WifiNoHardware))
                            } else if let Some(target) = app.wifi.switching {
                                (
                                    (if target { t(T::QuickOn) } else { t(T::QuickOff) }, BLUE),
                                    t(if target { T::WifiNotConnected } else { T::QuickOff }),
                                )
                            } else if on {
                                match (ssid, connecting) {
                                    (Some(name), _) => ((t(T::WifiConnected), BLUE), name.to_string()),
                                    (None, Some(name)) => ((t(T::WifiConnecting), BLUE), name.to_string()),
                                    (None, None) => ((t(T::QuickOn), BLUE), t(T::WifiNotConnected)),
                                }
                            } else {
                                ((t(T::QuickOff), super::glyphs::GREY), t(T::QuickOff))
                            };
                            (Some((toggle_glyph(tg), if on { BLUE } else { 0x5b6474 })), t(T::Wifi), Some(st), desc)
                        } else {
                            let (name, desc_on, desc_off) = match tg {
                                QuickToggle::Wifi => unreachable!(),
                                QuickToggle::Remote => (t(T::QuickRemote), t(T::QuickRemoteOnDesc), t(T::QuickRemoteOffDesc)),
                                QuickToggle::Mute => (t(T::QuickMute), t(T::QuickMuted), t(T::QuickNotMuted)),
                                QuickToggle::Bgm => (t(T::QuickBgm), t(T::QuickBgmOnDesc), t(T::QuickBgmOffDesc)),
                                QuickToggle::UiSfx => (t(T::QuickUiSfx), t(T::QuickUiSfxOnDesc), t(T::QuickUiSfxOffDesc)),
                                QuickToggle::Dark => (t(T::QuickDark), t(T::QuickDarkOnDesc), t(T::QuickDarkOffDesc)),
                                QuickToggle::Ssh => (t(T::CatSsh), t(T::QuickSshOnDesc), t(T::QuickSshOffDesc)),
                            };
                            let st = if tg == QuickToggle::Mute {
                                (if on { t(T::QuickMuted) } else { t(T::QuickNotMuted) }, if on { BLUE } else { super::glyphs::GREY })
                            } else {
                                (if on { t(T::QuickOn) } else { t(T::QuickOff) }, if on { BLUE } else { super::glyphs::GREY })
                            };
                            (Some((toggle_glyph(tg), if on { BLUE } else { 0x5b6474 })), name, Some(st), if on { desc_on } else { desc_off })
                        }
                    }
                    QuickTile::Shortcut(sc) => {
                        let (g, hue) = shortcut_visual(sc);
                        match sc {
                            QuickShortcut::Bluetooth => (Some((g, hue)), t(T::CatBluetooth), None, T::QuickOpenCatHint.fmt(l, &[T::CatBluetooth.get(l)])),
                            QuickShortcut::Cast => (Some((g, hue)), t(T::SysSvcCast), None, T::QuickOpenCatHint.fmt(l, &[T::CatDisplay.get(l)])),
                            QuickShortcut::Lan => (Some((g, hue)), t(T::QuickLan), None, T::QuickOpenCatHint.fmt(l, &[T::CatNets.get(l)])),
                            QuickShortcut::Downloads => {
                                let ups = app.store.app_updates_count() + app.store.runtime_updates_count();
                                let st = if app.store.busy() {
                                    (T::QuickDlActive.fmt(l, &[&app.store.active_jobs_count().to_string()]), BLUE)
                                } else if ups > 0 {
                                    (T::StoreUpdateCount.fmt(l, &[&ups.to_string()]), ORANGE)
                                } else {
                                    (t(T::QuickDlIdle), super::glyphs::GREY)
                                };
                                (Some((g, hue)), t(T::QuickDownloads), Some(st), T::QuickOpenCatHint.fmt(l, &[T::CatDownloads.get(l)]))
                            }
                            QuickShortcut::Runtimes => {
                                let st = (T::QuickRtCount.fmt(l, &[&app.runtimes.len().to_string()]), BLUE);
                                (Some((g, hue)), t(T::QuickRuntimes), Some(st), T::QuickOpenCatHint.fmt(l, &[T::CatRuntimes.get(l)]))
                            }
                            QuickShortcut::Settings if app.kids => {
                                (Some((g, 0x5b6474)), t(T::QuickKidsParents), None, t(T::QuickKidsParentsDesc))
                            }
                            QuickShortcut::Settings => (Some((g, 0x5b6474)), t(T::QuickAllSettings), None, t(T::QuickAllSettingsDesc)),
                        }
                    }
                    QuickTile::Power(act) => {
                        let (g, hue) = power_visual(act);
                        let (nt, dt) = match act {
                            PowerAction::Sleep => (T::Sleep, T::QuickSleepDesc),
                            PowerAction::Reboot => (T::Reboot, T::QuickRebootDesc),
                            PowerAction::PowerOff => (T::PowerOff, T::QuickPowerOffDesc),
                        };
                        if app.power_action_supported(act) {
                            (Some((g, hue)), t(nt), None, t(dt))
                        } else {
                            (
                                Some((g, 0x5b6474)),
                                t(nt),
                                Some((t(T::QuickOff), super::glyphs::GREY)),
                                t(T::QuickPowerUnavailable),
                            )
                        }
                    }
                }
            } else {
                match id {
                    QUICK_BRIGHTNESS => (
                        Some((Glyph::Sun, 0xe0961e)),
                        t(T::Brightness),
                        Some((format!("{}%", (app.system_brightness() * 100.0).round() as i32), BLUE)),
                        t(T::QuickBacklight),
                    ),
                    QUICK_VOLUME => (
                        Some((if app.is_muted() { Glyph::Mute } else { Glyph::Speaker }, 0xe0584b)),
                        t(T::Volume),
                        Some((format!("{}%", (app.system_volume() * 100.0).round() as i32), BLUE)),
                        t(T::QuickSpeaker),
                    ),
                    _ => (
                        Some((Glyph::Note, 0x6f7bf7)),
                        t(T::QuickMusicVol),
                        Some((format!("{}%", (app.now_playing_volume() * 100.0).round() as i32), BLUE)),
                        t(T::QuickMusicVolDesc),
                    ),
                }
            }
        }
        Drawer::Nav => {
            let (offset, mods) = app.nav_modules();
            if app.redesign.nav_sel < offset {
                (Some((Glyph::Home, 0x2fae78)), app.launcher_dock_caption(), None, t(T::NavReturnLauncherBlurb))
            } else {
                let idx = app.redesign.nav_sel.saturating_sub(offset);
                let m = mods.get(idx).copied().unwrap_or(NavModule::Home);
                (Some((module_glyph(m), m.hue())), t(m.title()), None, t(m.blurb()))
            }
        }
        Drawer::HomeNav => {
            let items = app.home_nav_items();
            let item = items
                .get(app.redesign.home_nav_sel)
                .copied()
                .unwrap_or(HomeNavItem::Shelf);
            let (symbol, title, blurb_tok) = home_nav_visual(item, l);
            let status = match item {
                HomeNavItem::Updates if app.store.app_updates_count() > 0 => {
                    Some((T::StoreUpdateCount.fmt(l, &[&app.store.app_updates_count().to_string()]), ORANGE))
                }
                HomeNavItem::Platform(pi) => {
                    let n = app.home_platform_count(PLATFORMS[pi].key);
                    (n > 0).then(|| (T::ShelfCount.fmt(l, &[&n.to_string()]), PLATFORMS[pi].hue))
                }
                _ => None,
            };
            (symbol, title.to_string(), status, t(blurb_tok))
        }
        Drawer::StoreNav => {
            let &item = STORE_MENU.get(app.redesign.store_nav_sel)?;
            let (symbol, title, blurb) = store_nav_visual(item);
            let status = if item == StoreNavItem::Updates && app.store.app_updates_count() > 0 {
                Some((T::StoreUpdateCount.fmt(l, &[&app.store.app_updates_count().to_string()]), ORANGE))
            } else { None };
            (symbol, t(title), status, t(blurb))
        }
        Drawer::HomeFilter => (Some((Glyph::Filter, 0x2f9de8)), t(T::FilterKind), None, t(T::HomeNoMatchHint)),
        Drawer::StoreFilter => (Some((Glyph::Filter, 0xe5822b)), t(T::StoreCategory), None, t(T::StoreNoMatchHint)),
        Drawer::RomsFilter => {
            let status = (app.roms.filter_tags != 0).then(|| {
                (T::ShelfCount.fmt(l, &[&app.roms.games.len().to_string()]), super::glyphs::TEAL)
            });
            (Some((Glyph::Filter, super::glyphs::TEAL)), t(T::FilterTags), status, t(T::HomeNoMatchHint))
        }
        Drawer::Search | Drawer::None => return None,
    };
    Some(info)
}

/// Prewarms text used by any currently open frosted drawer (side card title,
/// description, status chip, and menu/filter labels) before `Painter::begin_frame()`.
pub fn prewarm(p: &mut Painter, app: &App) {
    let drawer = app.redesign.drawer;
    if drawer == Drawer::None {
        return;
    }
    let l = app.lang();
    if let Some((_, title, status, meta)) = side_info(app, drawer) {
        let (x0, x1) = match drawer {
            Drawer::Quick => (QUICK_W + 36.0, p.w - 28.0),
            Drawer::Nav | Drawer::HomeNav | Drawer::StoreNav => (36.0, p.w - NAV_W - 28.0),
            Drawer::HomeFilter | Drawer::StoreFilter | Drawer::RomsFilter => (36.0, p.w - FILTER_W - 28.0),
            Drawer::Search | Drawer::None => (0.0, 0.0),
        };
        let room = (x1 - x0).max(80.0);
        let title_sz = if room < 190.0 { super::glyphs::TITLE } else { HEADLINE };
        p.prewarm_text(&title, title_sz, Weight::Bold);
        if let Some((st, _)) = &status {
            p.prewarm_text(st, SMALL, Weight::Bold);
        }
        p.prewarm_text(&meta, BODY, Weight::Regular);
    }
    match drawer {
        Drawer::Quick => {
            p.prewarm_text(T::QuickSecControls.get(l), CAPTION, Weight::Bold);
            p.prewarm_text(T::QuickSecLevels.get(l), CAPTION, Weight::Bold);
            p.prewarm_text(T::Brightness.get(l), CAPTION, Weight::Regular);
            p.prewarm_text(T::Volume.get(l), CAPTION, Weight::Regular);
            p.prewarm_text(T::QuickMusicVol.get(l), CAPTION, Weight::Regular);
        }
        Drawer::Nav => {
            for m in NavModule::visible(app.now_playing_shown()) {
                p.prewarm_text(m.title().get(l), LABEL, Weight::Regular);
                p.prewarm_text(m.title().get(l), LABEL, Weight::Bold);
            }
        }
        Drawer::HomeNav => {
            for item in app.home_nav_items() {
                let (_, label, _) = home_nav_visual(item, l);
                p.prewarm_text(label, LABEL, Weight::Regular);
                p.prewarm_text(label, LABEL, Weight::Bold);
            }
        }
        Drawer::StoreNav => {
            for &item in STORE_MENU.iter() {
                let (_, label, _) = store_nav_visual(item);
                p.prewarm_text(label.get(l), LABEL, Weight::Bold);
            }
        }
        Drawer::HomeFilter => {
            for tk in [T::FilterKind, T::FilterTags, T::FilterSort, T::FilterCols, T::StoreKindAll, T::StoreKindGame, T::StoreKindApp, T::SortInstalled, T::SortRecent, T::SortName] {
                p.prewarm_text(tk.get(l), CAPTION, Weight::Bold);
                p.prewarm_text(tk.get(l), LABEL, Weight::Regular);
                p.prewarm_text(tk.get(l), LABEL, Weight::Bold);
            }
            p.prewarm_text("456", SMALL, Weight::Bold);
            for tag in CANONICAL_TAGS {
                p.prewarm_text(tag.label.get(l), SMALL, Weight::Regular);
                p.prewarm_text(tag.label.get(l), SMALL, Weight::Bold);
            }
        }
        Drawer::StoreFilter => {
            for tk in [T::StoreCategory, T::StoreTagsMulti, T::FilterCols, T::StoreResetFilter, T::StoreKindAll, T::StoreKindGame, T::StoreKindApp, T::StoreKindService] {
                p.prewarm_text(tk.get(l), CAPTION, Weight::Bold);
                p.prewarm_text(tk.get(l), LABEL, Weight::Regular);
                p.prewarm_text(tk.get(l), LABEL, Weight::Bold);
            }
            p.prewarm_text("456", SMALL, Weight::Bold);
            for tag in CANONICAL_TAGS {
                p.prewarm_text(tag.label.get(l), SMALL, Weight::Regular);
                p.prewarm_text(tag.label.get(l), SMALL, Weight::Bold);
            }
        }
        Drawer::RomsFilter => {
            for tk in [T::FilterTags, T::StoreTagsMulti, T::FilterCols, T::StoreResetFilter] {
                p.prewarm_text(tk.get(l), CAPTION, Weight::Bold);
                p.prewarm_text(tk.get(l), LABEL, Weight::Regular);
                p.prewarm_text(tk.get(l), LABEL, Weight::Bold);
            }
            p.prewarm_text("345", SMALL, Weight::Bold);
            for row in store_genre_rows_for(StoreKind::Game, l) {
                for &ti in row {
                    p.prewarm_text(CANONICAL_TAGS[ti].label.get(l), SMALL, Weight::Regular);
                    p.prewarm_text(CANONICAL_TAGS[ti].label.get(l), SMALL, Weight::Bold);
                }
            }
        }
        Drawer::Search | Drawer::None => {}
    }
}

fn draw_side(p: &mut Painter, app: &App, drawer: Drawer, a: f32, platforms: &PlatformArt, art: &mut ArtCache) {
    let Some((glyph_hue, title, status, meta)) = side_info(app, drawer) else { return };

    let pal = p.colors();
    let (x0, x1) = match drawer {
        Drawer::Quick => (QUICK_W + 36.0, p.w - 28.0),
        Drawer::Nav | Drawer::HomeNav | Drawer::StoreNav => (36.0, p.w - NAV_W - 28.0),
        Drawer::HomeFilter | Drawer::StoreFilter | Drawer::RomsFilter => (36.0, p.w - FILTER_W - 28.0),
        Drawer::Search | Drawer::None => return,
    };
    let room = (x1 - x0).max(80.0);
    let lines: Vec<String> = meta.split('\n').flat_map(|ln| p.wrap(ln, room, BODY, Weight::Regular)).take(5).collect();
    let device = match drawer {
        Drawer::StoreNav => STORE_MENU
            .get(app.redesign.store_nav_sel)
            .copied()
            .and_then(store_nav_art_index),
        Drawer::HomeNav => match app.home_nav_items().get(app.redesign.home_nav_sel) {
            Some(&HomeNavItem::Platform(i)) => Some(i),
            _ => None,
        },
        _ => None,
    };
    let tile = if device.is_some() { 96.0 } else { 56.0 };
    let st_h = if status.is_some() { 42.0 } else { 0.0 };
    let total = tile + 20.0 + 44.0 + st_h + 6.0 + lines.len() as f32 * 34.0;
    let mut y = ((TOP_H + p.h - total) / 2.0).round();
    let before = p.opacity;
    p.opacity = before * a;
    if let Some(i) = device {
        if let Some(tex) = platforms.icon(i) {
            art.draw_square_frames_batch(p, tile, 18.0, &[(tex, x0, y)]);
        } else if let Some(spec) = super::glyphs::platform_art_spec(i) {
            p.rect(x0, y, tile, tile, 18.0, rgb(spec.hue));
        }
    } else if let Some((g, hue)) = glyph_hue {
        let c = rgb(hue);
        rounded_gradient(p, x0, y, tile, tile, 16.0, mix(c, WHITE, 0.12), mix(c, BLACK, 0.14));
        glyph(p, g, x0 + tile * 0.5, y + tile * 0.5, 30.0, WHITE, c);
    }
    y += tile + 20.0;
    let title_sz = if room < 190.0 { super::glyphs::TITLE } else { HEADLINE };
    let tf = p.fit(&title, room, title_sz, Weight::Bold);
    p.text_mid(&tf, x0, y + 20.0, title_sz, Weight::Bold, pal.on_surface);
    y += 44.0;
    if let Some((text, color)) = &status {
        status_chip(p, text, x0, y + 16.0, rgb(*color));
        y += st_h;
    }
    y += 6.0;
    for line in &lines {
        p.text_mid(line, x0, y + 17.0, BODY, Weight::Regular, pal.on_surface_variant);
        y += 34.0;
    }
    p.opacity = before;
}

#[cfg(test)]
mod tests {
    use super::{FilterLayout, QuickLayout, CAPTION, TOP_H};

    #[test]
    fn filter_density_follows_measured_fit_not_a_fixed_breakpoint() {
        assert!(FilterLayout::new(500.0 - TOP_H, 9, false).dense);
        assert_eq!(FilterLayout::new(720.0 - TOP_H, 9, false).step, 36.0);
        assert_eq!(FilterLayout::new(480.0 - TOP_H, 4, false).step, 36.0);
        for h in [480.0, 540.0, 560.0, 600.0, 640.0, 720.0, 768.0] {
            for rows in 1..=10 {
                for store in [false, true] {
                    let avail = h - TOP_H;
                    let layout = FilterLayout::new(avail, rows, store);
                    assert!(layout.top_pad >= 10.0);
                    assert!(layout.gap > CAPTION * 0.5 + 3.5);
                    assert!(layout.step >= layout.tag_h + 4.0);
                    assert!(layout.tag_h >= 18.0);
                    let bottom = layout.top_pad + layout.height(rows, store);
                    assert!(bottom + 4.0 <= avail, "h={h} rows={rows} store={store} bottom={bottom}");
                }
            }
        }
    }

    #[test]
    fn quick_layout_stacks_controls_and_sliders_with_focus_ring_clearance() {
        for &user_music in &[false, true] {
            for &kids in &[false, true] {
                if kids && user_music {
                    continue;
                }
                let l = QuickLayout::new(user_music, kids);
                // First tile's 10 px outward focus ring must clear the Quick Settings heading.
                assert!(
                    l.grid_y0 - 10.0 > l.controls_heading_cy + 9.0,
                    "row 0 focus ring overlaps Quick Settings heading"
                );
                let last_tile_bot = l.tile_row_y(l.tile_rows - 1) + super::TILE_S;
                assert!(
                    l.divider_y - last_tile_bot >= 14.0,
                    "last tile focus ring collides with divider"
                );
                assert!(
                    l.slider0_y > l.levels_heading_cy + 9.0,
                    "first slider collides with Brightness & Volume heading"
                );
                let expected_sliders = if user_music { 3 } else { 2 };
                assert_eq!(l.slider_count, expected_sliders);
                let last_slider_bot = l.slider_cy(expected_sliders - 1) + l.slider_h * 0.5;
                assert!(last_slider_bot < l.total_h);
                let mut prev_top = -1.0_f32;
                for row in 0..(l.tile_rows + l.slider_count) {
                    let (t, b) = l.focus_span(row);
                    assert!(t >= 0.0 && b <= l.total_h + 0.5, "row {row} span out of bounds");
                    assert!(t >= prev_top, "row {row} focus span went backwards");
                    prev_top = t;
                }
            }
        }
    }
}
