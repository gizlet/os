//! Home, the Games, Apps and Services 3D carousels, and kids mode's Home.

use super::chrome::{self, MARGIN};
use super::tile::Tile;
use super::{approach, Ui};
use crate::app::{App, HomeButton, HomeRow, KidsButton, Page, PlatformFilter, CAROUSEL_JUMP};
use crate::i18n::T;
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const GAP: f32 = 22.0;

#[derive(Clone, Copy)]
struct Metrics {
    tiles_y: f32,
    tile: f32,
    buttons_cy: f32,
}

fn metrics(p: &Painter) -> Metrics {
    let tiles_y: f32 = 140.0;
    let buttons_cy = (tiles_y + 256.0 + 94.0).min(p.h - chrome::BOTTOM_H - 108.0);
    Metrics { tiles_y, tile: buttons_cy - 94.0 - tiles_y, buttons_cy }
}

const BUTTON_D: f32 = 76.0;
const BUTTON_GAP: f32 = 30.0;

/// The focused row of a list: a card with a ring around it.
pub(super) fn focus_card(p: &Painter, x: f32, y: f32, width: f32, height: f32, radius: f32) {
    p.rect(x, y, width, height, radius, p.theme.colors.surface_variant);
    p.outline(x - 4.0, y - 4.0, width + 8.0, height + 8.0, radius + 4.0, 5.0, alpha(p.focus_color(), 0.18));
    p.outline(x, y, width, height, radius, 3.0, p.focus_color());
}

/// The focus ring around a rounded rectangle, with a short pop and one-shot
/// arrival gleam when focus lands.
pub fn focus_ring(p: &Painter, x: f32, y: f32, w: f32, h: f32, radius: f32, pop: f32) {
    let gap = 5.0 + pop * 4.0;
    let thick = 5.0;
    let sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
    let c = mix(p.focus_color(), rgb(0xffffff), sheen * 0.35);
    if gap > 0.0 {
        // Cover the shadow inside the gap so the ring reads as separate.
        let bg = mix(p.theme.colors.background_top, p.theme.colors.background_bottom, 0.5);
        p.outline(x - gap, y - gap, w + 2.0 * gap, h + 2.0 * gap, radius + gap, gap + 0.5, bg);
    }
    let (x, y, w, h, r) = (
        x - gap - thick,
        y - gap - thick,
        w + 2.0 * (gap + thick),
        h + 2.0 * (gap + thick),
        radius + gap + thick,
    );
    p.outline(x - 4.0, y - 4.0, w + 8.0, h + 8.0, r + 4.0, 6.0, alpha(c, 0.18));
    p.outline(x, y, w, h, r, thick, c);
}

fn dock_icon(p: &mut Painter, button: HomeButton, cx: f32, cy: f32, size: f32, hole: Color) {
    let pal = p.colors();
    if p.fonts.has_phosphor() {
        let (glyph, color) = match button {
            HomeButton::Games => ('\u{e26e}', pal.primary),
            HomeButton::Apps => ('\u{e464}', pal.primary),
            HomeButton::Services => ('\u{e610}', pal.on_surface_variant),
            HomeButton::Store => ('\u{e470}', pal.warning),
            HomeButton::Settings => ('\u{e272}', pal.on_surface_variant),
            HomeButton::Power => ('\u{e3da}', pal.on_surface_variant),
            HomeButton::NowPlaying => return,
        };
        p.phosphor(glyph, cx, cy, size * 1.15, Weight::Bold, color);
    } else {
        match button {
            HomeButton::Games => icons::gamepad(p, cx, cy, size, pal.primary, hole),
            HomeButton::Apps => icons::grid(p, cx, cy, size * 0.9, pal.primary),
            HomeButton::Services => icons::chip(p, cx, cy, size * 0.9, pal.on_surface_variant, hole),
            HomeButton::Store => icons::bag(p, cx, cy, size, pal.warning, hole),
            HomeButton::Settings => icons::gear(p, cx, cy, size, pal.on_surface_variant, hole),
            HomeButton::Power => icons::power(p, cx, cy, size * 0.95, pal.on_surface_variant),
            HomeButton::NowPlaying => {}
        }
    }
}

/// Home's hints: L/R fast-jump when >4 favorites, X reorder when >1, Y details, A open. On
/// the banner of the gizlets that need an update, B to put it away and A to update them, which Up reaches.
fn tile_hints(p: &mut Painter, app: &App, count: usize) {
    let mut hints = Vec::with_capacity(4);
    match app.home_row {
        HomeRow::Banner => {
            hints.push(("B", app.t(T::NeedsUpdateLater)));
            hints.push(("A", app.t(T::StoreUpdateAll)));
        }
        HomeRow::Tiles if count > 0 => {
            if app.needs_update_banner() {
                hints.push(("↑", app.t(T::StoreUpdateAll)));
            }
            if count > CAROUSEL_JUMP {
                hints.push(("L/R", app.t(T::ChangePage)));
            }
            if count >= 2 {
                hints.push(("X", app.t(T::Reorder)));
            }
            hints.push(("Y", app.t(T::StoreDetails)));
            hints.push(("A", app.t(T::Open)));
        }
        _ => {
            if app.needs_update_banner() && count == 0 {
                hints.push(("↑", app.t(T::StoreUpdateAll)));
            }
            let open = app.dock_button() == HomeButton::NowPlaying;
            hints.push(("A", app.t(if open { T::Open } else { T::Ok })));
        }
    }
    chrome::hints(p, app, &hints);
}

/// Home: compact `184²` SquareIcon 3D carousel for favorites with Dock focus yield,
/// unified 32 lu title, and 6 spring-lifted Dock buttons along the bottom, 7 with Now Playing.
pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    chrome::brand(p, app);
    chrome::status(p, app);
    let on_tiles = app.home_row == HomeRow::Tiles;
    let on_buttons = app.home_row == HomeRow::Buttons;
    let favorites = app.favorites();
    let width = p.w - MARGIN * 2.0;
    let bottom = p.h - chrome::BOTTOM_H;
    let mut heading_end = MARGIN;

    let yield_target = if on_tiles && !favorites.is_empty() { 0.0 } else { 1.0 };
    ui.dock_yield = approach(ui.dock_yield, yield_target, 16.0, dt);

    let launch_zoom = app.launch_progress();
    if favorites.is_empty() {
        empty_card(p, app, T::NoFavorites, T::NoFavoritesBody, icons::gamepad);
    } else {
        let selected = app.home_tile.min(favorites.len() - 1);
        let heading = format!("{}  ·  {} / {}", app.t(T::Favorites), selected + 1, favorites.len());
        p.text_mid(&heading, MARGIN, 102.0, 21.0, Weight::Bold, pal.on_surface_variant);
        heading_end = MARGIN + p.measure(&heading, 21.0, Weight::Bold);

        let pop = ui.tile_pop.update((2, selected), dt);
        ui.carousel.draw_with_fx(p, app, pop, ui.dock_yield, launch_zoom);

        if on_tiles {
            let package = favorites[selected];
            let name = p.fit(package.manifest.name_for(app.lang_code()), width, 32.0, Weight::Display);
            p.text_center(&name, p.w * 0.5, bottom - 146.0, 32.0, Weight::Display, pal.on_surface);
        }
    }
    let dock = app.dock();
    let focused_button = app.dock_button();
    if on_buttons {
        match focused_button {
            #[cfg(unix)]
            HomeButton::NowPlaying => super::now_playing::dock_caption(p, app, width, bottom),
            button => {
                let name = p.fit(app.t(button.title()), width, 32.0, Weight::Display);
                p.text_center(&name, p.w * 0.5, bottom - 146.0, 32.0, Weight::Display, pal.on_surface);
            }
        }
    }

    // The Dock, 6 buttons or 7 with Now Playing, with 1.14x magnetic spring lift + 4v focus ring
    // sheen. Lifts and pops follow the buttons, not their places, which Now Playing moves.
    let dock_margin = 44.0;
    let gap = 10.0;
    let cell = (p.w - dock_margin * 2.0 - gap * (dock.len() - 1) as f32) / dock.len() as f32;
    let pop = ui.button_pop.update((1, focused_button as usize), dt);
    let base_side = 60.0f32;
    let fill = pal.surface;
    let base_icon = 30.0f32;
    let dock_mask = ui.tiles.get(base_side as usize);
    for (index, button) in dock.iter().enumerate() {
        let center = dock_margin + index as f32 * (cell + gap) + cell * 0.5;
        let focused = on_buttons && app.home_button == index;
        let lift_target = if focused { 1.0 } else { 0.0 };
        let slot = *button as usize;
        let lift = approach(ui.dock_lifts[slot], lift_target, 18.0, dt);
        ui.dock_lifts[slot] = lift;

        let scale = 1.0 + 0.14 * lift;
        let side = base_side * scale;
        let cy = bottom - 54.0 - 5.0 * lift;
        let shape = Tile { x: center - side * 0.5, y: cy - side * 0.5, size: side };
        if let Some(mask) = dock_mask {
            mask.shade(p, &shape, fill);
            mask.border(p, &shape);
            if focused {
                mask.focus(p, &shape, pop);
            }
        } else {
            shape.shade(p, fill);
            shape.border(p);
            if focused {
                shape.focus(p, pop);
            }
        }
        match button {
            #[cfg(unix)]
            HomeButton::NowPlaying => super::now_playing::dock_button(ui, p, app, &shape),
            _ => dock_icon(p, *button, center, cy, base_icon * scale, fill),
        }
    }
    inbox_banner(p, app, heading_end);
    needs_update_banner(p, app, heading_end);
    tile_hints(p, app, favorites.len());
}

/// The installed gizlets that need an update to run without root, beside the favorites'
/// heading, with Update All, which Up reaches. It shows once a boot, until put away.
fn needs_update_banner(p: &mut Painter, app: &App, heading_end: f32) {
    if !app.needs_update_banner() {
        return;
    }
    let pal = p.colors();
    let focused = app.home_row == HomeRow::Banner;
    let (size, h, cy) = (20.0, 44.0, 102.0);
    let right = p.w - MARGIN;
    let room = right - heading_end - 24.0;
    let label = app.t(T::StoreUpdateAll);
    let button_w = p.measure(label, 19.0, Weight::Bold) + 30.0;
    let icon = 32.0;
    let fixed = 10.0 + icon + 8.0 + 16.0 + button_w + 8.0;
    let text = p.fit(&app.needs_update_text(), (room - fixed).max(0.0), size, Weight::Regular);
    let w = (p.measure(&text, size, Weight::Regular) + fixed).min(room);
    let (x, y) = (right - w, cy - h / 2.0);
    let red = rgb(NEEDS_UPDATE_RED);
    p.rect(x, y, w, h, h / 2.0, alpha(pal.surface, 0.94));
    p.outline(x, y, w, h, h / 2.0, 1.5, alpha(red, 0.75));
    let icx = x + 10.0 + icon / 2.0;
    p.circle(icx, cy, 11.0, red);
    p.text_center("!", icx, cy, 17.0, Weight::Bold, rgb(0xffffff));
    p.text_mid(&text, x + 10.0 + icon + 8.0, cy, size, Weight::Regular, pal.on_surface);
    let bh = h - 12.0;
    let (bx, by) = (right - 8.0 - button_w, cy - bh / 2.0);
    if focused {
        p.outline(bx - 3.0, by - 3.0, button_w + 6.0, bh + 6.0, bh / 2.0 + 3.0, 2.5, p.focus_color());
    }
    p.rect(bx, by, button_w, bh, bh / 2.0, if focused { pal.primary } else { pal.surface_variant });
    p.text_center(label, bx + button_w / 2.0, cy, 19.0, Weight::Bold, if focused { pal.on_primary } else { pal.on_surface });
}

/// The Needs update badge's color, in either theme, apart from DEV's orange.
pub(super) const NEEDS_UPDATE_RED: u32 = 0xe5484d;

/// The changes a computer left on the card, beside the favorites' heading: how far they are
/// while they are made, then a short summary.
fn inbox_banner(p: &mut Painter, app: &App, heading_end: f32) {
    let Some((text, progress, warn)) = app.inbox_banner_text() else { return };
    let pal = p.colors();
    let (size, h, cy) = (20.0, 40.0, 102.0);
    let right = p.w - MARGIN;
    let room = right - heading_end - 24.0;
    let icon = 34.0;
    let text = p.fit(&text, room - icon - 26.0, size, Weight::Regular);
    let w = (p.measure(&text, size, Weight::Regular) + icon + 26.0).min(room);
    let (x, y) = (right - w, cy - h / 2.0);
    let accent = if warn { pal.warning } else { pal.primary };
    p.rect(x, y, w, h, h / 2.0, alpha(pal.surface, 0.92));
    if let Some(fraction) = progress {
        p.rect(x, y, (w * fraction.clamp(0.0, 1.0)).max(h), h, h / 2.0, alpha(pal.primary, 0.2));
    }
    p.outline(x, y, w, h, h / 2.0, 1.5, alpha(accent, 0.7));
    let (icx, r) = (x + 10.0 + icon / 2.0, 9.0);
    match progress {
        // A still ring that fills as changes finish: Home is not redrawn for an animation.
        Some(fraction) => {
            p.ring(icx, cy, r - 3.0, r, 0.0, 360.0, alpha(pal.outline, 0.9));
            p.ring(icx, cy, r - 3.0, r, -90.0, -90.0 + fraction.clamp(0.02, 1.0) * 360.0, pal.primary);
        }
        None if warn => {
            p.circle(icx, cy, r + 2.0, alpha(pal.warning, 0.22));
            p.text_center("!", icx, cy, 18.0, Weight::Bold, pal.warning);
        }
        None => icons::check(p, icx, cy, 20.0, pal.success),
    }
    p.text_mid(&text, x + 10.0 + icon + 6.0, cy, size, Weight::Regular, pal.on_surface);
}

/// Kids mode: a greeting, allowed apps in the unified `184²` 3D carousel, and
/// big buttons for brightness, volume, power and the parent.
pub fn kids(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let status_left = chrome::status(p, app);
    let hello = T::KidsHello.fmt(app.lang(), &[&app.current_profile_label()]);
    let hello = p.fit(&hello, status_left - MARGIN - 24.0, 34.0, Weight::Display);
    chrome::page_title(p, &hello);
    let on_tiles = app.home_row == HomeRow::Tiles;
    let bottom = p.h - chrome::BOTTOM_H;

    let apps = app.kids_apps();
    let yield_target = if on_tiles && !apps.is_empty() { 0.0 } else { 1.0 };
    ui.dock_yield = approach(ui.dock_yield, yield_target, 16.0, dt);

    let launch_zoom = app.launch_progress();
    if apps.is_empty() {
        empty_card(p, app, T::KidsEmptyTitle, T::KidsEmptyBody, icons::gamepad);
    } else {
        let selected = app.home_tile.min(apps.len() - 1);
        let pop = ui.tile_pop.update((2, selected), dt);
        ui.carousel.draw_with_fx(p, app, pop, ui.dock_yield, launch_zoom);
        if on_tiles {
            let name = p.fit(apps[selected].manifest.name_for(app.lang_code()), p.w - MARGIN * 2.0, 28.0, Weight::Display);
            p.text_center(&name, p.w * 0.5, bottom - 178.0, 28.0, Weight::Display, pal.on_surface);
        }
    }

    let n = KidsButton::ALL.len() as f32;
    let d = BUTTON_D * 1.1;
    let gap = BUTTON_GAP * 1.6;
    let row_w = n * d + (n - 1.0) * gap;
    let cy = metrics(p).buttons_cy;
    let pop = ui.button_pop.update((3, app.home_button), dt);
    let snapshot = app.snapshot.as_ref();
    for (i, b) in KidsButton::ALL.iter().enumerate() {
        let cx = p.w / 2.0 - row_w / 2.0 + d / 2.0 + i as f32 * (d + gap);
        let focused = !on_tiles && app.home_button == i;
        let r = d / 2.0;
        p.shadow(cx - r, cy - r, d, d, r, 8.0, 0.5);
        p.circle(cx, cy, r, pal.surface);
        let level = match b {
            KidsButton::Brightness => snapshot.and_then(|s| s.brightness.as_ref().ok()).copied(),
            KidsButton::Volume => snapshot.and_then(|s| s.volume.as_ref().ok()).copied(),
            _ => None,
        };
        let s = 40.0;
        match b {
            KidsButton::Brightness => icons::sun(p, cx, cy, s, pal.warning),
            KidsButton::Volume => icons::speaker(p, cx, cy, s, pal.primary),
            KidsButton::Power => icons::power(p, cx, cy, s * 0.95, pal.on_surface_variant),
            KidsButton::Profiles => icons::person(p, cx, cy, s * 0.9, pal.primary),
        }
        // The level fills the button's rim, clockwise from the top.
        if let Some(level) = level {
            p.ring(cx, cy, r - 6.0, r - 2.0, 0.0, 360.0, alpha(pal.outline, 0.9));
            if level > 0.0 {
                p.ring(cx, cy, r - 6.0, r - 2.0, -90.0, -90.0 + level * 360.0, if *b == KidsButton::Brightness { pal.warning } else { pal.primary });
            }
        }
        let adjusting = app.kids_adjust == Some(*b);
        if focused {
            let g = 5.0 + pop * 3.0;
            let c = p.focus_color();
            p.ring(cx, cy, r + g, r + g + 5.0, 0.0, 360.0, c);
            p.ring(cx, cy, r + g + 5.0, r + g + 10.0, 0.0, 360.0, alpha(c, 0.18));
            let label = match level {
                Some(level) => format!("{} {}%", app.t(b.title()), (level * 100.0).round()),
                None => app.t(b.title()).to_string(),
            };
            p.text_center(&label, cx, cy + r + 34.0, 23.0, Weight::Regular, pal.on_surface);
        }
        if adjusting {
            let c = p.focus_color();
            icons::chevron(p, cx - r - 30.0, cy, 18.0, false, c);
            icons::chevron(p, cx + r + 30.0, cy, 18.0, true, c);
        }
    }

    if app.kids_adjust.is_some() {
        chrome::hints(p, app, &[("←→", app.t(T::Change)), ("A", app.t(T::KidsDone))]);
    } else {
        chrome::hints(p, app, &[("A", app.t(T::Ok))]);
    }
}

fn empty_card(p: &mut Painter, app: &App, title: T, body: T, icon: fn(&Painter, f32, f32, f32, Color, Color)) {
    let pal = p.colors();
    let Metrics { tiles_y: y, tile, .. } = metrics(p);
    let card_h = tile.max(220.0);
    let w = (256.0 * 2.0 + GAP).min(p.w - MARGIN * 2.0);
    let x = (p.w - w) / 2.0;
    let radius = 28.0;
    p.rect(x, y, w, card_h, radius, alpha(pal.surface, 0.7));
    p.outline(x, y, w, card_h, radius, 2.0, alpha(pal.outline, 0.8));
    let mid = y + card_h / 2.0;
    icon(p, x + w / 2.0, mid - 46.0, 84.0, alpha(pal.on_surface_variant, 0.8), pal.surface);
    p.text_center(app.t(title), x + w / 2.0, mid + 26.0, 26.0, Weight::Display, pal.on_surface);
    let lines = p.wrap(app.t(body), w - 60.0, 21.0, Weight::Regular);
    for (i, line) in lines.iter().take(2).enumerate() {
        p.text_center(line, x + w / 2.0, mid + 62.0 + i as f32 * 29.0, 21.0, Weight::Regular, pal.on_surface_variant);
    }
}

fn platform_tabs(p: &mut Painter, app: &App, filter: PlatformFilter, y: f32) {
    const CHIP_H: f32 = 36.0;
    let pal = p.colors();
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);
    let cy = y + CHIP_H / 2.0;
    let (lg, rg) = (chrome::glyph(app, "L").to_string(), chrome::glyph(app, "R").to_string());
    let (lw, rw) = (icons::pill_width(p, &lg, 24.0), icons::pill_width(p, &rg, 24.0));
    let left = MARGIN + lw + 14.0;
    let right = p.w - MARGIN - rw - 14.0;
    let labels: Vec<&'static str> = PlatformFilter::ALL.iter().map(|f| app.t(f.label())).collect();
    let widths: Vec<f32> = labels.iter().map(|l| (p.measure(l, 19.0, Weight::Bold) + 26.0).min(right - left)).collect();
    let gap = 6.0;
    let selected = PlatformFilter::ALL.iter().position(|f| *f == filter).unwrap_or(0);
    let end = widths[..=selected].iter().sum::<f32>() + gap * selected as f32;
    let mut x = left - (end - (right - left)).max(0.0);
    p.push_clip(rayui::geom::Rect::new(left, y, right - left, CHIP_H));
    for (index, (label, width)) in labels.iter().zip(widths).enumerate() {
        let on = index == selected;
        if on {
            p.rect(x, y + 2.0, width, CHIP_H - 4.0, (CHIP_H - 4.0) / 2.0, pal.on_surface);
        }
        let label = p.fit(label, width - 20.0, 19.0, Weight::Bold);
        p.text_center(&label, x + width / 2.0, cy, 19.0, Weight::Bold, if on { pal.background_bottom } else { pal.on_surface_variant });
        x += width + gap;
    }
    p.pop_clip();
    let first = selected == 0;
    let last = selected + 1 == PlatformFilter::ALL.len();
    icons::pill_glyph(p, &lg, MARGIN + lw / 2.0, cy, 24.0, alpha(pal.on_surface_variant, if first { 0.35 } else { 0.9 }), hole);
    icons::pill_glyph(p, &rg, p.w - MARGIN - rw / 2.0, cy, 24.0, alpha(pal.on_surface_variant, if last { 0.35 } else { 0.9 }), hole);
}

pub fn grid(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let page = app.page();
    let services = page == Page::Services;
    let games = page == Page::Games;
    let platform_filter = app.platform_filter(page);
    let pal = p.colors();
    let title = match page {
        Page::Games => T::Games,
        Page::Services => T::Services,
        _ => T::Apps,
    };
    chrome::page_title(p, app.t(title));
    chrome::status(p, app);
    if let Some(filter) = platform_filter {
        platform_tabs(p, app, filter, chrome::TOP_H - 6.0);
    }
    let count = app.grid_packages().count();
    let tiles_y = metrics(p).tiles_y;
    if count == 0 {
        match (services, &app.services.list) {
            (true, None) => {
                icons::spinner(p, p.w / 2.0, tiles_y + 80.0, 18.0, 4.0, pal.primary);
                p.text_center(app.t(T::ServicesReading), p.w / 2.0, tiles_y + 142.0, 26.0, Weight::Display, pal.on_surface);
            }
            (true, Some(Err(error))) => {
                p.text_center(app.t(T::ServicesUnavailable), p.w / 2.0, tiles_y + 80.0, 26.0, Weight::Display, pal.on_surface);
                for (index, line) in p.wrap(error, p.w - MARGIN * 2.0, 21.0, Weight::Regular).iter().take(4).enumerate() {
                    p.text_center(line, p.w / 2.0, tiles_y + 125.0 + index as f32 * 26.0, 21.0, Weight::Regular, pal.on_surface_variant);
                }
            }
            (true, _) => empty_card(p, app, T::NoServices, T::NoServicesBody, icons::chip),
            _ if games && platform_filter != Some(PlatformFilter::All) => {
                empty_card(p, app, T::NoGamesForPlatform, T::NoGamesForPlatformBody, icons::gamepad);
            }
            _ if page == Page::Apps && platform_filter != Some(PlatformFilter::All) => {
                empty_card(p, app, T::NoAppsForPlatform, T::NoAppsForPlatformBody, icons::gamepad);
            }
            _ if games => empty_card(p, app, T::NoGames, T::CategoryEmptyBody, icons::gamepad),
            _ => empty_card(p, app, T::EmptyTitle, T::EmptyBody, icons::gamepad),
        }
        let mut hints = vec![("B", app.t(T::Back))];
        if platform_filter.is_some() {
            hints.push(("L/R", app.t(T::FilterPlatform)));
        }
        chrome::hints(p, app, &hints);
        return;
    }

    let title_str = app.t(title);
    let focused = app.grid_tile.min(count - 1);
    let count_label = format!("{} / {count}", focused + 1);
    let counter_x = MARGIN + p.measure(title_str, 34.0, Weight::Display) + 14.0;
    let counter_w = p.measure(&count_label, 18.0, Weight::Bold) + 22.0;
    p.rect(counter_x, 31.0, counter_w, 30.0, 15.0, pal.surface);
    p.text_center(&count_label, counter_x + counter_w / 2.0, 46.0, 18.0, Weight::Bold, pal.on_surface_variant);

    let pop = ui.tile_pop.update((if services { 21 } else { 20 }, focused), dt);
    ui.carousel.draw_with_fx(p, app, pop, 0.0, app.launch_progress());

    let starred = app.grid_packages().nth(focused).is_some_and(|package| app.starred(package.id()));
    let mut hints = vec![("B", app.t(T::Back))];
    if platform_filter.is_some() {
        hints.push(("L/R", app.t(T::FilterPlatform)));
    } else if count > CAROUSEL_JUMP {
        hints.push(("L/R", app.t(T::ChangePage)));
    }
    hints.extend([
        ("Y", app.t(T::StoreDetails)),
        ("X", app.t(if starred { T::Unstar } else { T::Star })),
        ("A", app.t(if services { T::StoreManage } else { T::Open })),
    ]);
    chrome::hints(p, app, &hints);
}

pub(super) fn scroll_indicator(p: &Painter, top: f32, view: f32, scroll: f32, total: f32) {
    if total > view {
        let x = p.w - MARGIN / 2.0;
        let scale = view / total;
        p.rect(x, top, 4.0, view, 2.0, p.theme.colors.outline);
        p.rect(x, top + scroll * scale, 4.0, view * scale, 2.0, p.theme.colors.faint);
    }
}
