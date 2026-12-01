//! Home: the shelf of installed apps above the system buttons.

use super::chrome::{self, MARGIN};
use super::tile::Tile;
use super::{approach, Ui};
use crate::app::{App, HomeButton, HomeRow, KidsButton, Page};
use crate::apps::{App as Package, Kind};
use crate::fonts::Weight;
use crate::i18n::T;
use crate::icons;
use crate::painter::Painter;
use crate::settings::Layout;
use crate::theme::{alpha, mix};
use raylib_sys::Color;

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

/// The pulsing focus color; it settles midway as the pulse fades.
pub fn focus_color(p: &Painter) -> Color {
    let wave = (p.time * 3.2).sin() as f32 / 2.0;
    mix(p.pal.accent, p.pal.accent_hi, (0.5 + wave * p.pulse) * 0.75)
}

/// The focus ring around a rounded rectangle, with a short pop when focus arrives.
pub fn focus_ring(p: &Painter, x: f32, y: f32, w: f32, h: f32, radius: f32, pop: f32) {
    let gap = 5.0 + pop * 4.0;
    let thick = 5.0;
    let c = focus_color(p);
    if gap > 0.0 {
        // Cover the shadow inside the gap so the ring reads as separate.
        let bg = mix(p.pal.bg_top, p.pal.bg_bottom, 0.5);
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

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.pal;
    chrome::brand(p, app);
    chrome::status(p, app);
    let on_tiles = app.home_row == HomeRow::Tiles;

    let favorites = app.favorites();
    if favorites.is_empty() {
        empty_card(p, app, T::NoFavorites, T::NoFavoritesBody, icons::gamepad);
    } else {
        shelf(ui, p, app, &favorites, app.t(T::Favorites), on_tiles, dt);
    }

    // System buttons, centered.
    let n = HomeButton::ALL.len() as f32;
    let gap = ((p.w - MARGIN * 2.0 - n * BUTTON_D) / (n - 1.0)).clamp(0.0, BUTTON_GAP);
    let row_w = n * BUTTON_D + (n - 1.0) * gap;
    let cy = metrics(p, app).buttons_cy;
    let pop = ui.button_pop.update((1, app.home_button), dt);
    for (i, b) in HomeButton::ALL.iter().enumerate() {
        let cx = p.w / 2.0 - row_w / 2.0 + BUTTON_D / 2.0 + i as f32 * (BUTTON_D + gap);
        let focused = !on_tiles && app.home_button == i;
        let r = BUTTON_D / 2.0;
        p.shadow(cx - r, cy - r, BUTTON_D, BUTTON_D, r, 8.0, 0.5);
        p.circle(cx, cy, r, pal.surface);
        let (hole, s) = (pal.surface, 38.0);
        match b {
            HomeButton::Games => icons::gamepad(p, cx, cy, s, pal.accent, hole),
            HomeButton::Apps => icons::grid(p, cx, cy, s * 0.9, pal.accent),
            HomeButton::Learning => icons::book(p, cx, cy, s, pal.accent, hole),
            HomeButton::Services => icons::chip(p, cx, cy, s * 0.9, pal.dim, hole),
            HomeButton::Store => icons::bag(p, cx, cy, s, pal.warm, hole),
            HomeButton::ButtonTest => icons::gamepad(p, cx, cy, s * 1.05, pal.success, hole),
            HomeButton::Settings => icons::gear(p, cx, cy, s, pal.dim, hole),
            HomeButton::Power => icons::power(p, cx, cy, s * 0.95, pal.dim),
        }
        if focused {
            let g = 5.0 + pop * 3.0;
            let c = focus_color(p);
            p.ring(cx, cy, r + g, r + g + 5.0, 0.0, 360.0, c);
            p.ring(cx, cy, r + g + 5.0, r + g + 10.0, 0.0, 360.0, alpha(c, 0.18));
            p.text_center(app.t(b.title()), cx, cy + r + 34.0, 23.0, Weight::Regular, pal.text);
        }
    }

    chrome::hints(p, app, &[("A", app.t(T::Ok))]);
}

/// Kids mode: a greeting, the allowed apps, and big buttons for brightness,
/// volume, power and the parent.
pub fn kids(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.pal;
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
            KidsButton::Brightness => icons::sun(p, cx, cy, s, pal.warm),
            KidsButton::Volume => icons::speaker(p, cx, cy, s, pal.accent),
            KidsButton::Power => icons::power(p, cx, cy, s * 0.95, pal.dim),
            KidsButton::Parent => icons::lock(p, cx, cy, s * 0.9, pal.dim),
        }
        // The level fills the button's rim, clockwise from the top.
        if let Some(level) = level {
            p.ring(cx, cy, r - 6.0, r - 2.0, 0.0, 360.0, alpha(pal.line, 0.9));
            if level > 0.0 {
                p.ring(cx, cy, r - 6.0, r - 2.0, -90.0, -90.0 + level * 360.0, if *b == KidsButton::Brightness { pal.warm } else { pal.accent });
            }
        }
        let adjusting = app.kids_adjust == Some(*b);
        if focused {
            let g = 5.0 + pop * 3.0;
            let c = focus_color(p);
            p.ring(cx, cy, r + g, r + g + 5.0, 0.0, 360.0, c);
            p.ring(cx, cy, r + g + 5.0, r + g + 10.0, 0.0, 360.0, alpha(c, 0.18));
            let label = match level {
                Some(level) => format!("{} {}%", app.t(b.title()), (level * 100.0).round()),
                None => app.t(b.title()).to_string(),
            };
            p.text_center(&label, cx, cy + r + 34.0, 23.0, Weight::Regular, pal.text);
        }
        if adjusting {
            let c = focus_color(p);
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
    let pal = p.pal;
    let Metrics { tiles_y: y, tile, .. } = metrics(p, app);
    let card_h = tile.max(220.0);
    let w = (256.0 * 2.0 + GAP).min(p.w - MARGIN * 2.0);
    let x = (p.w - w) / 2.0;
    let radius = 28.0;
    p.rect(x, y, w, card_h, radius, alpha(pal.surface, 0.7));
    p.outline(x, y, w, card_h, radius, 2.0, alpha(pal.line, 0.8));
    let mid = y + card_h / 2.0;
    icon(p, x + w / 2.0, mid - 46.0, 84.0, alpha(pal.dim, 0.8), pal.surface);
    p.text_center(app.t(title), x + w / 2.0, mid + 26.0, 26.0, Weight::Display, pal.text);
    let lines = p.wrap(app.t(body), w - 60.0, 21.0, Weight::Regular);
    for (i, line) in lines.iter().take(2).enumerate() {
        p.text_center(line, x + w / 2.0, mid + 62.0 + i as f32 * 29.0, 21.0, Weight::Regular, pal.dim);
    }
}

pub fn grid(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let services = app.page() == Page::Services;
    let pal = p.pal;
    let title = match app.page() {
        Page::Games => T::Games,
        Page::Learning => T::Learning,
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
                icons::spinner(p, p.w / 2.0, tiles_y + 80.0, 18.0, 4.0, pal.accent);
                p.text_center(app.t(T::ServicesReading), p.w / 2.0, tiles_y + 142.0, 26.0, Weight::Display, pal.text);
            }
            (true, Some(Err(error))) => {
                p.text_center(app.t(T::ServicesUnavailable), p.w / 2.0, tiles_y + 80.0, 26.0, Weight::Display, pal.text);
                for (index, line) in p.wrap(error, p.w - MARGIN * 2.0, 21.0, Weight::Regular).iter().take(4).enumerate() {
                    p.text_center(line, p.w / 2.0, tiles_y + 125.0 + index as f32 * 26.0, 21.0, Weight::Regular, pal.dim);
                }
            }
            (true, _) => empty_card(p, app, T::NoServices, T::NoServicesBody, icons::chip),
            _ if app.page() == Page::Learning => empty_card(p, app, T::NoLearning, T::CategoryEmptyBody, icons::book),
            _ if app.page() == Page::Games => empty_card(p, app, T::NoGames, T::CategoryEmptyBody, icons::gamepad),
            _ => empty_card(p, app, T::EmptyTitle, T::EmptyBody, icons::gamepad),
        }
        chrome::hints(p, app, &hints);
        return;
    }

    let layout = app.settings.layout;
    let (columns, page_size) = (layout.grid_columns(), layout.grid_page_size());
    // Comfortable names may take a second line rather than being cut short.
    let (tile, column_width, row_height, name_lines) = match layout {
        Layout::Compact => (108.0, 168.0, 168.0, 1),
        Layout::Comfort => (112.0, ((p.w - MARGIN * 2.0) / columns as f32).min(200.0), 200.0, 2),
    };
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
        let color = if focused { pal.text } else { pal.dim };
        let name = package.manifest.name_for(app.lang_code());
        let mut lines = p.wrap(name, column_width - 14.0, 22.0, Weight::Regular);
        if lines.len() > name_lines {
            let rest = lines[name_lines - 1..].join(" ");
            lines.truncate(name_lines - 1);
            lines.push(rest);
        }
        for (index, line) in lines.iter().enumerate() {
            let line = p.fit(line, column_width - 14.0, 22.0, Weight::Regular);
            p.text_center(&line, center, top + tile + 25.0 + index as f32 * 27.0, 22.0, Weight::Regular, color);
        }
    }
    if pages > 1 {
        let current = format!("{} / {pages}", page + 1);
        p.text_center(&current, p.w / 2.0, p.h - chrome::BOTTOM_H - 18.0, 21.0, Weight::Regular, pal.dim);
        hints.push(("L/R", app.t(T::ChangePage)));
    }
    hints.push(("X", app.t(if selected_starred { T::Unstar } else { T::Star })));
    hints.push(("A", app.t(T::Open)));
    chrome::hints(p, app, &hints);
}

/// Favorites as square tiles in one row, scrolled to keep focus in view.
fn shelf(ui: &mut Ui, p: &mut Painter, app: &App, packages: &[&Package], heading: &str, on_tiles: bool, dt: f32) {
    let pal = p.pal;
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

    p.text_mid(heading, MARGIN, y - 32.0, 30.0, Weight::Display, if on_tiles { focus_color(p) } else { pal.dim });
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
            p.text_center(&name, x + size / 2.0, y + size + 30.0, 24.0, Weight::Display, pal.text);
        }
    }
}

fn package_tile(ui: &mut Ui, p: &mut Painter, app: &App, package: &Package, shape: &Tile) {
    let pal = p.pal;
    let Tile { x, y, size } = *shape;
    let base = package.manifest.rgb().map_or(pal.surface, |[r, g, b]| Color { r, g, b, a: 255 });
    shape.background(p, base);
    if let Some(texture) = package.icon().and_then(|path| ui.icons.get(&path)) {
        p.texture(texture, x, y, size, size, Color { r: 255, g: 255, b: 255, a: 255 });
    } else if package.manifest.kind() == Kind::Service {
        icons::chip(p, x + size / 2.0, y + size / 2.0, size * 0.48, pal.text, base);
    } else {
        let initial: String = package.manifest.name_for(app.lang_code()).chars().take(1).collect();
        p.text_center(&initial, x + size / 2.0, y + size / 2.0, size * 0.47, Weight::Display, pal.text);
    }
    shape.border(p);
}
