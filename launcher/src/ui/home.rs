//! Home (recent apps 3D carousel + centered Dock) and kids mode's Home.

use super::chrome::{self, MARGIN};
use super::tile::Tile;
use super::{approach, Ui};
use crate::app::{App, HomeButton, HomeRow, KidsButton, CAROUSEL_JUMP};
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
            HomeButton::Library => ('\u{e464}', pal.primary),
            HomeButton::Services => ('\u{e610}', pal.on_surface_variant),
            HomeButton::Store => ('\u{e470}', pal.warning),
            HomeButton::Settings => ('\u{e272}', pal.on_surface_variant),
            HomeButton::Power => ('\u{e3da}', pal.on_surface_variant),
            HomeButton::NowPlaying => return,
        };
        p.phosphor(glyph, cx, cy, size * 1.15, Weight::Bold, color);
    } else {
        match button {
            HomeButton::Library => icons::grid(p, cx, cy, size * 0.9, pal.primary),
            HomeButton::Services => icons::chip(p, cx, cy, size * 0.9, pal.on_surface_variant, hole),
            HomeButton::Store => icons::bag(p, cx, cy, size, pal.warning, hole),
            HomeButton::Settings => icons::gear(p, cx, cy, size, pal.on_surface_variant, hole),
            HomeButton::Power => icons::power(p, cx, cy, size * 0.95, pal.on_surface_variant),
            HomeButton::NowPlaying => {}
        }
    }
}

/// Home's hints: L/R fast-jump when >4 slots, Y details on app cards, A open. On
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
            if !app.home_is_view_all() {
                hints.push(("Y", app.t(T::StoreDetails)));
            }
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

/// Home: compact `184²` SquareIcon 3D carousel for recent apps (up to 8 + View All card)
/// with Dock focus yield, unified 32 lu title, and 5 centered spring-lifted Dock buttons
/// (6 with Now Playing).
pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    chrome::brand(p, app);
    chrome::status(p, app);
    let on_tiles = app.home_row == HomeRow::Tiles;
    let on_buttons = app.home_row == HomeRow::Buttons;
    let slots = app.home_slot_count();
    let total = app.home_packages().len();
    let width = p.w - MARGIN * 2.0;
    let bottom = p.h - chrome::BOTTOM_H;
    let mut heading_end = MARGIN;

    let yield_target = if on_tiles && slots > 0 { 0.0 } else { 1.0 };
    ui.dock_yield = approach(ui.dock_yield, yield_target, 16.0, dt);

    let launch_zoom = app.launch_progress();
    if slots == 0 {
        empty_card(p, app, T::NoInstalledApps, T::NoInstalledAppsBody, icons::gamepad);
    } else {
        let selected = app.home_tile.min(slots - 1);
        let heading = if app.home_is_view_all() {
            T::AllLibrary.fmt(app.lang(), &[&total.to_string()])
        } else {
            format!("{}  ·  {} / {}", app.t(T::Recent), selected + 1, total)
        };
        let heading_cy = chrome::TOP_H + 26.0;
        p.text_mid(&heading, MARGIN, heading_cy, 21.0, Weight::Bold, pal.on_surface_variant);
        heading_end = MARGIN + p.measure(&heading, 21.0, Weight::Bold);

        let pop = ui.tile_pop.update((2, selected), dt);
        ui.carousel.draw_with_fx(p, app, pop, ui.dock_yield, launch_zoom);

        if on_tiles {
            if app.home_is_view_all() {
                let name = p.fit(app.t(T::ViewAll), width, 32.0, Weight::Display);
                p.text_center(&name, p.w * 0.5, bottom - 154.0, 32.0, Weight::Display, pal.on_surface);
                let sub = T::ViewAllCaption.fmt(app.lang(), &[&total.to_string()]);
                let sub = p.fit(&sub, width, 18.0, Weight::Regular);
                p.text_center(&sub, p.w * 0.5, bottom - 122.0, 18.0, Weight::Regular, pal.on_surface_variant);
            } else if let Some(package) = app.home_package_at(selected) {
                let name = p.fit(package.manifest.name_for(app.lang_code()), width, 32.0, Weight::Display);
                match app.app_playability(package.id()) {
                    gizlet_launcher::local_assets::AppPlayability::Ready => {
                        p.text_center(&name, p.w * 0.5, bottom - 146.0, 32.0, Weight::Display, pal.on_surface);
                    }
                    gizlet_launcher::local_assets::AppPlayability::Offline { volume_label, .. } => {
                        p.text_center(&name, p.w * 0.5, bottom - 154.0, 32.0, Weight::Display, pal.on_surface);
                        let sub = T::HomeHintInsertCard.fmt(app.lang(), &[volume_label]);
                        let sub = p.fit(&sub, width, 18.0, Weight::Bold);
                        p.text_center(&sub, p.w * 0.5, bottom - 122.0, 18.0, Weight::Bold, pal.warning);
                    }
                    gizlet_launcher::local_assets::AppPlayability::Missing { slot_title } => {
                        p.text_center(&name, p.w * 0.5, bottom - 154.0, 32.0, Weight::Display, pal.on_surface);
                        let sub = T::HomeHintMissingAsset.fmt(app.lang(), &[slot_title]);
                        let sub = p.fit(&sub, width, 18.0, Weight::Bold);
                        p.text_center(&sub, p.w * 0.5, bottom - 122.0, 18.0, Weight::Bold, pal.error);
                    }
                }
            }
        }
    }
    let dock = app.dock();
    let focused_button = app.dock_button();
    if on_buttons {
        let name = p.fit(app.t(focused_button.title()), width, 32.0, Weight::Display);
        p.text_center(&name, p.w * 0.5, bottom - 146.0, 32.0, Weight::Display, pal.on_surface);
    }

    // Centered compact Dock: 5 buttons (6 with Now Playing) at fixed 60 lu side + 26 lu gap
    // centered on `p.w * 0.5` (clamped gracefully on narrow screens), with 1.14x spring lift.
    let base_side = 60.0f32;
    let max_span = (p.w - 64.0).max(base_side);
    let n = dock.len() as f32;
    let step = if dock.len() > 1 {
        ((max_span - base_side) / (n - 1.0)).min(base_side + 26.0)
    } else {
        0.0
    };
    let row_w = base_side + step * (n - 1.0);
    let start_cx = p.w * 0.5 - row_w * 0.5 + base_side * 0.5;
    let pop = ui.button_pop.update((1, focused_button as usize), dt);
    let fill = pal.surface;
    let base_icon = 30.0f32;
    let dock_mask = ui.tiles.get(base_side as usize);
    for (index, button) in dock.iter().enumerate() {
        let center = start_cx + index as f32 * step;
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
        dock_icon(p, *button, center, cy, base_icon * scale, fill);
    }
    inbox_banner(p, app, heading_end);
    needs_update_banner(p, app, heading_end);
    tile_hints(p, app, slots);
}

/// The installed gizlets that need an update to run without root, beside the favorites'
/// heading, with Update All, which Up reaches. It shows once a boot, until put away.
fn needs_update_banner(p: &mut Painter, app: &App, heading_end: f32) {
    if !app.needs_update_banner() {
        return;
    }
    let pal = p.colors();
    let focused = app.home_row == HomeRow::Banner;
    let (size, h, cy) = (20.0, 44.0, chrome::TOP_H + 26.0);
    let right = p.w - MARGIN;
    let room = (right - heading_end - 24.0).max(0.0);
    let label = app.t(T::StoreUpdateAll);
    let button_w = p.measure(label, 19.0, Weight::Bold) + 30.0;
    let icon = 32.0;
    let fixed = 10.0 + icon + 8.0 + 16.0 + button_w + 8.0;
    if room < fixed {
        return;
    }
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
    let (size, h, cy) = (20.0, 40.0, chrome::TOP_H + 26.0);
    let right = p.w - MARGIN;
    let room = (right - heading_end - 24.0).max(0.0);
    let pad_l = 12.0;
    let icon_d = 22.0;
    let gap = 8.0;
    let pad_r = 14.0;
    let fixed = pad_l + icon_d + gap + pad_r;
    if room < fixed + 20.0 {
        return;
    }
    let text = p.fit(&text, (room - fixed).max(0.0), size, Weight::Regular);
    let w = (p.measure(&text, size, Weight::Regular) + fixed).min(room);
    let (x, y) = (right - w, cy - h / 2.0);
    let accent = if warn { pal.warning } else { pal.primary };
    p.rect(x, y, w, h, h / 2.0, alpha(pal.surface, 0.92));
    if let Some(fraction) = progress {
        p.rect(x, y, (w * fraction.clamp(0.0, 1.0)).max(h).min(w), h, h / 2.0, alpha(pal.primary, 0.2));
    }
    p.outline(x, y, w, h, h / 2.0, 1.5, alpha(accent, 0.7));
    let (icx, r) = (x + pad_l + icon_d / 2.0, 9.0);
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
    p.text_mid(&text, x + pad_l + icon_d + gap, cy, size, Weight::Regular, pal.on_surface);
}

/// Kids mode: a greeting, allowed apps in the unified `184²` 3D carousel, and
/// big buttons for brightness, volume, power and the parent.
pub fn kids(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let status_left = chrome::status(p, app);
    let hello = T::KidsHello.fmt(app.lang(), &[&app.current_profile_label()]);
    let hello = p.fit(&hello, (status_left - MARGIN - 24.0).max(60.0), 26.0, Weight::Display);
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

pub(super) fn empty_card(p: &mut Painter, app: &App, title: T, body: T, icon: fn(&Painter, f32, f32, f32, Color, Color)) {
    let pal = p.colors();
    let Metrics { buttons_cy, .. } = metrics(p);
    let top_bound = chrome::TOP_H + 14.0;
    // Stay clear of both Home Dock buttons and Kids mode circular buttons on 480 px screens.
    let kids_top = buttons_cy - BUTTON_D * 1.1 * 0.5 - 18.0;
    let dock_top = p.h - chrome::BOTTOM_H - 110.0;
    let bottom_bound = kids_top.min(dock_top) - 10.0;
    let avail_h = (bottom_bound - top_bound).max(168.0);
    let card_h = avail_h.min(240.0);
    let y = top_bound + (avail_h - card_h) * 0.5;
    let w = (256.0 * 2.0 + GAP).min(p.w - MARGIN * 2.0);
    let x = (p.w - w) / 2.0;
    let radius = 28.0;
    p.rect(x, y, w, card_h, radius, alpha(pal.surface, 0.7));
    p.outline(x, y, w, card_h, radius, 2.0, alpha(pal.outline, 0.8));

    let icon_s = (card_h * 0.32).clamp(56.0, 76.0);
    let gap1 = if card_h < 210.0 { 12.0 } else { 16.0 };
    let title_s = p.fit(app.t(title), (w - 48.0).max(80.0), 26.0, Weight::Display);
    let lines = p.wrap(app.t(body), (w - 60.0).max(80.0), 20.0, Weight::Regular);
    let body_count = lines.len().min(2);
    let body_h = if body_count > 0 { 10.0 + 20.0 + (body_count - 1) as f32 * 26.0 } else { 0.0 };
    let content_h = icon_s + gap1 + 26.0 + body_h;
    let start_y = y + (card_h - content_h) * 0.5;
    let cx = x + w * 0.5;

    icon(p, cx, start_y + icon_s * 0.5, icon_s, alpha(pal.on_surface_variant, 0.8), pal.surface);
    let title_cy = start_y + icon_s + gap1 + 13.0;
    p.text_center(&title_s, cx, title_cy, 26.0, Weight::Display, pal.on_surface);
    let body0_cy = title_cy + 13.0 + 10.0 + 10.0;
    for (i, line) in lines.iter().take(2).enumerate() {
        p.text_center(line, cx, body0_cy + i as f32 * 26.0, 20.0, Weight::Regular, pal.on_surface_variant);
    }
}

pub(super) fn scroll_indicator(p: &Painter, top: f32, view: f32, scroll: f32, total: f32) {
    if total > view && view > 0.0 {
        let x = p.w - MARGIN / 2.0;
        let thumb_h = (view * (view / total)).clamp(20.0_f32.min(view), view);
        let frac = (scroll / (total - view)).clamp(0.0, 1.0);
        let thumb_y = top + (view - thumb_h) * frac;
        p.rect(x, top, 4.0, view, 2.0, p.theme.colors.outline);
        p.rect(x, thumb_y, 4.0, thumb_h, 2.0, p.theme.colors.faint);
    }
}
