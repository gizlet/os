//! Home: the shelf of installed apps above the system buttons.

use super::chrome::{self, MARGIN};
use super::tile::Tile;
use super::{approach, Ui};
use crate::app::{App, HomeButton, HomeRow, KidsButton, Page};
use crate::apps::{App as Package, Kind};
use crate::i18n::T;
use crate::settings::Layout;
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix};

const GAP: f32 = 22.0;
/// Where Home's shelf starts, how large its tiles are, and the middle of the
/// system buttons under it: as large as fit above the hints, up to the compact size.
#[derive(Clone, Copy)]
struct Metrics {
    tiles_y: f32,
    tile: f32,
    buttons_cy: f32,
}

fn metrics(p: &Painter, app: &App) -> Metrics {
    let tiles_y: f32 = match app.settings.layout {
        Layout::Compact => 182.0,
        Layout::Comfort => 140.0,
    };
    let buttons_cy = (tiles_y + 256.0 + 94.0).min(p.h - chrome::BOTTOM_H - 108.0);
    Metrics { tiles_y, tile: buttons_cy - 94.0 - tiles_y, buttons_cy }
}
const BUTTON_D: f32 = 76.0;
const BUTTON_GAP: f32 = 30.0;

pub(super) fn comfort_focus(p: &Painter, x: f32, y: f32, width: f32, height: f32, radius: f32) {
    p.rect(x, y, width, height, radius, p.theme.colors.surface_variant);
    p.outline(x - 4.0, y - 4.0, width + 8.0, height + 8.0, radius + 4.0, 5.0, alpha(p.focus_color(), 0.18));
    p.outline(x, y, width, height, radius, 3.0, p.focus_color());
}

/// The focus ring around a rounded rectangle, with a short pop when focus arrives.
pub fn focus_ring(p: &Painter, x: f32, y: f32, w: f32, h: f32, radius: f32, pop: f32) {
    let gap = 5.0 + pop * 4.0;
    let thick = 5.0;
    let c = p.focus_color();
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
            HomeButton::Store => ('\u{e416}', pal.warning),
            HomeButton::ButtonTest => ('\u{ea5e}', pal.success),
            HomeButton::Settings => ('\u{e272}', pal.on_surface_variant),
            HomeButton::Power => ('\u{e3da}', pal.on_surface_variant),
        };
        p.phosphor(glyph, cx, cy, size * 1.15, Weight::Bold, color);
    } else {
        match button {
            HomeButton::Games => icons::gamepad(p, cx, cy, size, pal.primary, hole),
            HomeButton::Apps => icons::grid(p, cx, cy, size * 0.9, pal.primary),
            HomeButton::Services => icons::chip(p, cx, cy, size * 0.9, pal.on_surface_variant, hole),
            HomeButton::Store => icons::bag(p, cx, cy, size, pal.warning, hole),
            HomeButton::ButtonTest => icons::gamepad(p, cx, cy, size * 1.05, pal.success, hole),
            HomeButton::Settings => icons::gear(p, cx, cy, size, pal.on_surface_variant, hole),
            HomeButton::Power => icons::power(p, cx, cy, size * 0.95, pal.on_surface_variant),
        }
    }
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    chrome::brand(p, app);
    chrome::status(p, app);
    let on_tiles = app.home_row == HomeRow::Tiles;

    let favorites = app.favorites();
    if app.settings.layout == Layout::Comfort {
        return comfort_home(ui, p, app, &favorites, on_tiles, dt);
    }
    if favorites.is_empty() {
        empty_card(p, app, T::NoFavorites, T::NoFavoritesBody, icons::gamepad);
    } else {
        shelf(ui, p, app, &favorites, app.t(T::Favorites), on_tiles, dt);
    }

    // System buttons, centered, in the app icons' shape.
    let n = HomeButton::ALL.len() as f32;
    let gap = ((p.w - MARGIN * 2.0 - n * BUTTON_D) / (n - 1.0)).clamp(0.0, BUTTON_GAP);
    let row_w = n * BUTTON_D + (n - 1.0) * gap;
    let Metrics { tiles_y, tile, buttons_cy: cy } = metrics(p, app);
    let pop = ui.button_pop.update((1, app.home_button), dt);
    let dock_mask = ui.tiles.get(BUTTON_D as usize, pal.shadow.a);
    for (i, b) in HomeButton::ALL.iter().enumerate() {
        let cx = p.w / 2.0 - row_w / 2.0 + BUTTON_D / 2.0 + i as f32 * (BUTTON_D + gap);
        let focused = !on_tiles && app.home_button == i;
        let shape = Tile { x: cx - BUTTON_D / 2.0, y: cy - BUTTON_D / 2.0, size: BUTTON_D };
        if let Some(mask) = dock_mask {
            mask.background(p, &shape, pal.surface);
            mask.border(p, &shape);
        } else {
            shape.background(p, pal.surface);
            shape.border(p);
        }
        dock_icon(p, *b, cx, cy, 38.0, pal.surface);
        if focused {
            shape.focus(p, pop);
            // Between the favorites and the buttons, where a focused favorite's name shows, as in Comfort.
            p.text_center(app.t(b.title()), cx, tiles_y + tile + 30.0, 24.0, Weight::Display, pal.on_surface);
        }
    }

    tile_hints(p, app, on_tiles && !favorites.is_empty());
}

/// Home's hints: Y opens a focused favorite's details, A opens it.
fn tile_hints(p: &mut Painter, app: &App, on_tiles: bool) {
    if on_tiles {
        chrome::hints(p, app, &[("Y", app.t(T::StoreDetails)), ("A", app.t(T::Open))]);
    } else {
        chrome::hints(p, app, &[("A", app.t(T::Ok))]);
    }
}

fn comfort_home(ui: &mut Ui, p: &mut Painter, app: &App, favorites: &[&Package], on_tiles: bool, dt: f32) {
    let pal = p.colors();
    let width = p.w - MARGIN * 2.0;
    let bottom = p.h - chrome::BOTTOM_H;
    if favorites.is_empty() {
        empty_card(p, app, T::NoFavorites, T::NoFavoritesBody, icons::gamepad);
    } else {
        let selected = app.home_tile.min(favorites.len() - 1);
        let first = selected / 4 * 4;
        let end = (first + 4).min(favorites.len());
        let heading = if favorites.len() > 4 {
            format!("{}  ·  {}–{} / {}", app.t(T::Favorites), first + 1, end, favorites.len())
        } else {
            format!("{}  ·  {}", app.t(T::Favorites), favorites.len())
        };
        p.text_mid(&heading, MARGIN, 102.0, 21.0, Weight::Bold, pal.on_surface_variant);
        let mut left = MARGIN + 8.0;
        let baseline = bottom - 186.0;
        let pop = ui.tile_pop.update((2, selected), dt);
        for (offset, package) in favorites[first..end].iter().enumerate() {
            let focused = on_tiles && first + offset == selected;
            let size = if focused { 162.0 } else { 120.0 };
            let shape = Tile { x: left, y: baseline - size, size };
            package_tile(ui, p, app, package, &shape);
            if focused {
                shape.focus(p, pop * 0.5);
            }
            left += size + 22.0;
        }
        if on_tiles {
            let package = favorites[selected];
            let name = p.fit(package.manifest.name_for(app.lang_code()), width, 32.0, Weight::Display);
            p.text_mid(&name, MARGIN, baseline + 39.0, 32.0, Weight::Display, pal.on_surface);
        }
    }
    if !on_tiles {
        let button = HomeButton::ALL[app.home_button.min(HomeButton::ALL.len() - 1)];
        let label = if button == HomeButton::ButtonTest { T::HomeTest } else { button.title() };
        let name = p.fit(app.t(label), width, 32.0, Weight::Display);
        p.text_mid(&name, MARGIN, bottom - 147.0, 32.0, Weight::Display, pal.on_surface);
    }

    let dock_margin = 44.0;
    let gap = 10.0;
    let cell = (p.w - dock_margin * 2.0 - gap * (HomeButton::ALL.len() - 1) as f32) / HomeButton::ALL.len() as f32;
    let pop = ui.button_pop.update((1, app.home_button), dt);
    let (side, fill, size) = (60.0, pal.surface, 30.0);
    let dock_mask = ui.tiles.get(side as usize, pal.shadow.a);
    for (index, button) in HomeButton::ALL.iter().enumerate() {
        let center = dock_margin + index as f32 * (cell + gap) + cell / 2.0;
        let focused = !on_tiles && app.home_button == index;
        let cy = bottom - 54.0;
        // In the app icons' shape, with their focus ring around the focused one.
        let shape = Tile { x: center - side / 2.0, y: cy - side / 2.0, size: side };
        if let Some(mask) = dock_mask {
            mask.shade(p, &shape, fill);
            mask.border(p, &shape);
        } else {
            shape.shade(p, fill);
            shape.border(p);
        }
        if focused {
            shape.focus(p, pop);
        }
        dock_icon(p, *button, center, cy, size, fill);
    }
    tile_hints(p, app, on_tiles && !favorites.is_empty());
}

/// Kids mode: a greeting, the allowed apps, and big buttons for brightness,
/// volume, power and the parent.
pub fn kids(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let status_left = chrome::status(p, app);
    let hello = T::KidsHello.fmt(app.lang(), &[&app.current_profile_label()]);
    let hello = p.fit(&hello, status_left - MARGIN - 24.0, 34.0, Weight::Display);
    chrome::page_title(p, &hello);
    let on_tiles = app.home_row == HomeRow::Tiles;

    let apps = app.kids_apps();
    if apps.is_empty() {
        empty_card(p, app, T::KidsEmptyTitle, T::KidsEmptyBody, icons::gamepad);
    } else {
        shelf(ui, p, app, &apps, app.t(T::Apps), on_tiles, dt);
    }

    let n = KidsButton::ALL.len() as f32;
    let d = BUTTON_D * 1.1;
    let gap = BUTTON_GAP * 1.6;
    let row_w = n * d + (n - 1.0) * gap;
    let cy = metrics(p, app).buttons_cy;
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
    let Metrics { tiles_y: y, tile, .. } = metrics(p, app);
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

pub fn grid(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let services = app.page() == Page::Services;
    let pal = p.colors();
    let title = match app.page() {
        Page::Games => T::Games,
        Page::Services => T::Services,
        _ => T::Apps,
    };
    chrome::page_title(p, app.t(title));
    chrome::status(p, app);
    let mut hints = vec![("B", app.t(T::Back))];
    let count = app.grid_packages().count();
    let tiles_y = metrics(p, app).tiles_y;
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
            _ if app.page() == Page::Games => empty_card(p, app, T::NoGames, T::CategoryEmptyBody, icons::gamepad),
            _ => empty_card(p, app, T::EmptyTitle, T::EmptyBody, icons::gamepad),
        }
        chrome::hints(p, app, &hints);
        return;
    }

    let layout = app.settings.layout;
    if layout == Layout::Comfort {
        return comfort_grid(ui, p, app, dt, count, title);
    }
    let (columns, page_size) = (layout.grid_columns(), layout.grid_page_size());
    let (tile, column_width, row_height) = (108.0, 168.0, 168.0);
    let page = app.grid_tile / page_size;
    let first = page * page_size;
    let pages = count.div_ceil(page_size);
    let left = (p.w - column_width * columns as f32) / 2.0;
    let pop = ui.tile_pop.update((if services { 21 } else { 20 }, app.grid_tile), dt);
    let mut selected_starred = false;
    for (offset, package) in app.grid_packages().skip(first).take(page_size).enumerate() {
        let center = left + (offset % columns) as f32 * column_width + column_width / 2.0;
        let top = 118.0 + (offset / columns) as f32 * row_height;
        let x = center - tile / 2.0;
        let focused = first + offset == app.grid_tile;
        let starred = app.starred(package.id());
        let shape = Tile { x, y: top, size: tile };
        package_tile(ui, p, app, package, &shape);
        if focused {
            selected_starred = starred;
            shape.focus(p, pop);
        }
        if starred {
            icons::star_badge(p, x + tile - 18.0, top + 18.0, 13.0);
        }
        let color = if focused { pal.on_surface } else { pal.on_surface_variant };
        let name = p.fit(package.manifest.name_for(app.lang_code()), column_width - 14.0, 22.0, Weight::Regular);
        p.text_center(&name, center, top + tile + 25.0, 22.0, Weight::Regular, color);
    }
    if pages > 1 {
        let current = format!("{} / {pages}", page + 1);
        p.text_center(&current, p.w / 2.0, p.h - chrome::BOTTOM_H - 18.0, 21.0, Weight::Regular, pal.on_surface_variant);
        hints.push(("L/R", app.t(T::ChangePage)));
    }
    hints.push(("Y", app.t(T::StoreDetails)));
    hints.push(("X", app.t(if selected_starred { T::Unstar } else { T::Star })));
    hints.push(("A", app.t(T::Open)));
    chrome::hints(p, app, &hints);
}

fn comfort_grid(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, count: usize, title: T) {
    let pal = p.colors();
    let columns = app.settings.layout.grid_columns();
    let gap = 12.0;
    let width = (p.w - MARGIN * 2.0 - gap * (columns - 1) as f32) / columns as f32;
    let step = 170.0;
    let top = chrome::TOP_H + 2.0;
    let view = p.h - chrome::BOTTOM_H - top;
    let rows = count.div_ceil(columns);
    let visible_rows = (view / step).floor().max(1.0) as usize;
    let last_first_row = rows.saturating_sub(visible_rows);
    let selected_row = app.grid_tile / columns;
    ui.grid_scroll.0 = ui.grid_scroll.0
        .clamp(selected_row.saturating_sub(visible_rows - 1), selected_row)
        .min(last_first_row);
    let target = ui.grid_scroll.0 as f32 * step;
    ui.grid_scroll.1 = approach(ui.grid_scroll.1.min(last_first_row as f32 * step), target, 22.0, dt);
    let scroll = ui.grid_scroll.1;

    let title = app.t(title);
    let count_label = count.to_string();
    let counter_x = MARGIN + p.measure(title, 34.0, Weight::Display) + 14.0;
    let counter_w = p.measure(&count_label, 18.0, Weight::Bold) + 22.0;
    p.rect(counter_x, 31.0, counter_w, 30.0, 15.0, pal.surface);
    p.text_center(&count_label, counter_x + counter_w / 2.0, 46.0, 18.0, Weight::Bold, pal.on_surface_variant);

    let first = (scroll / step).floor() as usize * columns;
    let end = (((scroll + view) / step).ceil() as usize * columns).min(count);
    let pop = ui.tile_pop.update((if app.page() == Page::Services { 21 } else { 20 }, app.grid_tile), dt);
    p.push_clip(rayui::geom::Rect::new(0.0, top, p.w, view));
    for (offset, package) in app.grid_packages().skip(first).take(end.saturating_sub(first)).enumerate() {
        let index = first + offset;
        let x = MARGIN + (index % columns) as f32 * (width + gap);
        let y = top + 6.0 + (index / columns) as f32 * step - scroll;
        let center = x + width / 2.0;
        let focused = index == app.grid_tile;
        let tile = Tile { x: center - 50.0, y: y + 18.0, size: 100.0 };
        package_tile(ui, p, app, package, &tile);
        if focused {
            tile.focus(p, pop);
        }
        if app.starred(package.id()) {
            let (cx, cy) = tile.badge_center(14.0);
            icons::star_badge(p, cx, cy, 12.0);
        }
        let name = package.manifest.name_for(app.lang_code());
        let lines = p.wrap(name, width - 14.0, 20.0, Weight::Bold);
        let color = if focused { pal.on_surface } else { pal.on_surface_variant };
        for (line_index, line) in lines.iter().take(2).enumerate() {
            let clipped = if line_index == 1 && lines.len() > 2 { lines[1..].join(" ") } else { line.clone() };
            let fitted = p.fit(&clipped, width - 14.0, 20.0, Weight::Bold);
            p.text_center(&fitted, center, y + 146.0 + line_index as f32 * 23.0, 20.0, Weight::Bold, color);
        }
    }
    p.pop_clip();
    scroll_indicator(p, top, view, scroll, view + last_first_row as f32 * step);
    let starred = app.grid_packages().nth(app.grid_tile).is_some_and(|package| app.starred(package.id()));
    let mut hints = vec![("B", app.t(T::Back))];
    if count > app.settings.layout.grid_page_size() {
        hints.push(("L/R", app.t(T::ChangePage)));
    }
    hints.extend([("Y", app.t(T::StoreDetails)), ("X", app.t(if starred { T::Unstar } else { T::Star })), ("A", app.t(T::Open))]);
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

/// Favorites as square tiles in one row, scrolled to keep focus in view.
fn shelf(ui: &mut Ui, p: &mut Painter, app: &App, packages: &[&Package], heading: &str, on_tiles: bool, dt: f32) {
    let pal = p.colors();
    let Metrics { tiles_y: y, tile: size, .. } = metrics(p, app);
    let n = packages.len();
    let step = size + GAP;
    let row_w = n as f32 * step - GAP;
    let view_w = p.w - MARGIN * 2.0;
    // Centered when the row fits; otherwise the focused tile stays in view.
    let target = if row_w <= view_w {
        (p.w - row_w) / 2.0
    } else {
        let focus_x = app.home_tile as f32 * step;
        MARGIN - (focus_x + size / 2.0 - view_w / 2.0).clamp(0.0, row_w - view_w)
    };
    ui.shelf_x = if ui.shelf_x == 0.0 { target } else { approach(ui.shelf_x, target, 14.0, dt) };
    let pop = ui.tile_pop.update((2, app.home_tile), dt);
    let lang = app.lang_code();

    p.text_mid(heading, MARGIN, y - 32.0, 30.0, Weight::Display, if on_tiles { p.focus_color() } else { pal.on_surface_variant });
    for (i, a) in packages.iter().enumerate() {
        let x = ui.shelf_x + i as f32 * step;
        if x + size < 0.0 || x > p.w {
            continue;
        }
        let shape = Tile { x, y, size };
        package_tile(ui, p, app, a, &shape);
        let focused = on_tiles && app.home_tile == i;
        if focused {
            shape.focus(p, pop);
            let name = p.fit(a.manifest.name_for(lang), (size + GAP * 2.0).max(320.0), 24.0, Weight::Display);
            p.text_center(&name, x + size / 2.0, y + size + 30.0, 24.0, Weight::Display, pal.on_surface);
        }
    }
}

fn package_tile(ui: &mut Ui, p: &mut Painter, app: &App, package: &Package, shape: &Tile) {
    let pal = p.colors();
    let Tile { x, y, size } = *shape;
    let base = package.manifest.rgb().map_or(pal.surface, |[r, g, b]| Color { r, g, b, a: 255 });
    let mask = ui.tiles.get(size.round() as usize, pal.shadow.a);
    if let Some(mask) = mask {
        mask.background(p, shape, base);
    } else {
        shape.background(p, base);
    }
    if let Some(texture) = package.icon().and_then(|path| ui.icons.get(&path)) {
        p.texture(texture, x, y, size, size, Color { r: 255, g: 255, b: 255, a: 255 });
    } else if package.manifest.kind() == Kind::Service {
        icons::chip(p, x + size / 2.0, y + size / 2.0, size * 0.48, pal.on_surface, base);
    } else {
        let initial: String = package.manifest.name_for(app.lang_code()).chars().take(1).collect();
        p.text_center(&initial, x + size / 2.0, y + size / 2.0, size * 0.47, Weight::Display, pal.on_surface);
    }
    if let Some(mask) = mask {
        mask.border(p, shape);
    } else {
        shape.border(p);
    }
    // Kids mode leaves out what only the gizlet's menu changes.
    if app.page() != Page::Kids && app.follows_dev(package.id()) {
        shape.label_badge(p, "DEV");
    }
}
