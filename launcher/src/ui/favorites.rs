//! The two-row Home favorites editor. Draw the lifted piece last as its neighbors make room.

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::tile::Tile;
use super::{ease_out, Ui};
use crate::app::{App, GRID_COLUMNS};
use crate::i18n::T;
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::rgb;

const GOLD: Color = rgb(0xffc23d);
const INK: Color = rgb(0x06121c);

pub fn prewarm(p: &mut Painter, app: &App) {
    let draft = &app.favorite_order;
    p.prewarm_text(app.t(T::ReorderFavorites), 32.0, Weight::Display);
    p.prewarm_text("0123456789", 19.0, Weight::Bold);
    for i in draft.visible() {
        if let Some(package) = app.installed_package(draft.id(i)) {
            let name = package.manifest.name_for(app.lang_code());
            if i == draft.focus {
                p.prewarm_text(name, 32.0, Weight::Display);
            }
            if let Some(first) = name.chars().next() {
                p.prewarm_text(first.encode_utf8(&mut [0; 4]), 44.0, Weight::Display);
            }
        }
    }
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let draft = &app.favorite_order;
    let pal = p.colors();
    let header = TOP_H / 2.0;
    let center = p.w / 2.0;
    let bottom = p.h - BOTTOM_H;
    icons::star(p, MARGIN + 15.0, header, 16.0, GOLD);
    p.text_mid(app.t(T::ReorderFavorites), MARGIN + 44.0, header, 32.0, Weight::Display, pal.on_surface);
    if draft.len() == 0 {
        p.text_center(app.t(T::NoFavorites), center, p.h / 2.0, 28.0, Weight::Display, pal.on_surface_variant);
        chrome::hints(p, app, &[("B", app.t(T::Back))]);
        return;
    }
    let position = T::FavoritePosition.fmt(app.lang(), &[&(draft.focus + 1).to_string(), &draft.len().to_string()]);
    let x = p.w - MARGIN - p.measure(&position, 22.0, Weight::Bold);
    p.text_mid(&position, x, header, 22.0, Weight::Bold, pal.on_surface_variant);
    let accent = if pal.dark { GOLD } else { pal.warning };
    if draft.changed() {
        let text = app.t(T::Unsaved);
        let x = x - 22.0 - p.measure(text, 22.0, Weight::Bold);
        p.text_mid(text, x, header, 22.0, Weight::Bold, accent);
    }

    let visible = draft.visible();
    let columns = GRID_COLUMNS.min(visible.len());
    let rows = visible.len().div_ceil(GRID_COLUMNS);
    let step = ((p.w - MARGIN) / GRID_COLUMNS as f32).min(202.0);
    let slot = |i: usize| {
        let index = i - visible.start;
        let cx = center + ((index % GRID_COLUMNS) as f32 - (columns - 1) as f32 / 2.0) * step;
        let cy = (TOP_H + bottom - 76.0) / 2.0 + ((index / GRID_COLUMNS) as f32 - (rows - 1) as f32 / 2.0) * 174.0;
        (cx, cy)
    };
    let pop = ui.tile_pop.update((60, draft.focus), dt);
    let carrying = draft.carrying();
    let ring = if carrying { GOLD } else { p.focus_color() };
    for i in visible.clone().filter(|&i| i != draft.focus).chain([draft.focus]) {
        let Some(package) = app.installed_package(draft.id(i)) else { continue };
        let selected = i == draft.focus;
        let lifted = selected && carrying;
        let (mut cx, mut cy) = slot(i);
        if let Some((from, to, started)) = draft.shift {
            let t = 1.0 - ease_out((app.time - started) as f32 / 0.19);
            if t > 0.0 && (from.min(to)..=from.max(to)).contains(&i) {
                let previous = if i == to { from } else if from < to { i + 1 } else { i - 1 };
                let (x, y) = slot(previous);
                cx += (x - cx) * t;
                cy += (y - cy) * t;
            }
        }
        let size = if lifted { 144.0 } else { 136.0 };
        if lifted {
            cy -= 7.0;
        }
        let shape = Tile { x: cx - size / 2.0, y: cy - size / 2.0, size };
        let base = package.manifest.rgb().map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 });
        let mask = ui.tiles.get(size as usize);
        if let Some(mask) = mask {
            mask.background(p, &shape, base);
        } else {
            shape.background(p, base);
        }
        let icon = package.icon_ref().and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
        if let Some(texture) = icon {
            p.texture(texture, shape.x, shape.y, size, size, rgb(0xffffff));
        } else {
            let ink = if u16::from(base.r) + 2 * u16::from(base.g) + u16::from(base.b) > 600 { INK } else { rgb(0xffffff) };
            if package.manifest.kind() == crate::apps::Kind::Service {
                icons::chip(p, cx, cy, size * 0.48, ink, base);
            } else {
                let initial: String = package.manifest.name_for(app.lang_code()).chars().take(1).collect();
                p.text_center(&initial, cx, cy, 44.0, Weight::Display, ink);
            }
        }
        if selected {
            shape.focus_with(p, pop, ring);
        } else if let Some(mask) = mask {
            mask.border(p, &shape);
        } else {
            shape.border(p);
        }
        let rank = (i + 1).to_string();
        let width = (p.measure(&rank, 19.0, Weight::Bold) + 14.0).max(34.0);
        let (x, y) = (shape.x - 6.0, shape.y - 6.0);
        p.rect(x - 3.0, y - 3.0, width + 6.0, 40.0, 20.0, pal.background_bottom);
        p.rect(x, y, width, 34.0, 17.0, if selected { ring } else { pal.surface_variant });
        let ink = if lifted { INK } else if selected { pal.on_primary } else { pal.on_surface };
        p.text_center(&rank, x + width / 2.0, y + 17.0, 19.0, Weight::Bold, ink);
    }

    if let Some(package) = app.installed_package(draft.id(draft.focus)) {
        let label = app.t(T::Moving);
        let prefix = if carrying { p.measure(label, 22.0, Weight::Bold) + 22.0 } else { 0.0 };
        let name = p.fit(package.manifest.name_for(app.lang_code()), p.w - MARGIN * 2.0 - prefix, 32.0, Weight::Display);
        let x = center - (prefix + p.measure(&name, 32.0, Weight::Display)) / 2.0;
        if carrying {
            p.text_mid(label, x, bottom - 38.0, 22.0, Weight::Bold, accent);
        }
        p.text_mid(&name, x + prefix, bottom - 38.0, 32.0, Weight::Display, pal.on_surface);
    }
    if draft.len() < 2 {
        chrome::hints(p, app, &[("B", app.t(T::Back))]);
    } else {
        chrome::hints(p, app, &[
            ("D-pad", app.t(if carrying { T::Move } else { T::Select })),
            ("B", app.t(if carrying { T::Undo } else { T::Cancel })),
            ("X", app.t(T::MoveToTop)),
            ("A", app.t(if carrying { T::PutDown } else { T::PickUp })),
            ("Start", app.t(T::Save)),
        ]);
    }
}
