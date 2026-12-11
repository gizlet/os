//! The Now Playing page, and the dock's Now Playing button on Home.
//!
//! The page has the title with a chip per source at the top; on the left the
//! cover, the title, the progress, the playback buttons, the music volume and,
//! for an app in the background, Open and Close; on the right the app's list.

use super::chrome::{self, MARGIN};
use super::home::{focus_card, focus_ring};
use super::tile::Tile;
use super::art::{FrameDraw, Shape};
use super::{approach, initial_font_size, Ui};
use crate::app::now_playing::{controls, has_actions, list_items, list_selectable, seekable, Control, Row};
use crate::app::App;
use crate::i18n::T;
use gizlet_launcher::system_ui::client::Session;
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::path::Path;

const WHITE: Color = rgb(0xffffff);
const LIVE_RED: Color = rgb(0xff4d63);
/// Colors for apps and services that are not installed, as the fake sessions.
const SPARE_COLORS: [u32; 5] = [0x2f8fd8, 0xe8664a, 0x8b5cf6, 0x1f9d6b, 0xd99a1e];

const COVER: f32 = 112.0;
const TEXT_H: f32 = 62.0;
const ROW_GAP: f32 = 9.0;
const PROGRESS_H: f32 = 36.0;
const CONTROLS_H: f32 = 70.0;
const VOLUME_H: f32 = 44.0;
const ACTIONS_H: f32 = 44.0;
const LIST_ROW: f32 = 54.0;

/// "播放中" or "已暂停".
fn state_text(app: &App, session: &Session) -> &'static str {
    app.t(if session.playing() { T::NowPlayingPlaying } else { T::NowPlayingPaused })
}

/// What the session plays, or its app's name when it says nothing.
fn title(app: &App, session: &Session) -> String {
    if session.title.trim().is_empty() {
        app.package_name(&session.id)
    } else {
        session.title.clone()
    }
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Bars that jump while something plays (BEAT is some) and stand still while paused,
/// standing on BOTTOM from X across W.
#[allow(clippy::too_many_arguments)]
pub(super) fn equalizer(p: &Painter, x: f32, bottom: f32, w: f32, h: f32, bars: usize, beat: Option<u64>, c: Color) {
    const SPEED: [f32; 4] = [1.7, 2.9, 2.3, 3.4];
    const PHASE: [f32; 4] = [0.0, 1.9, 4.1, 2.7];
    const STILL: [f32; 4] = [0.45, 0.8, 0.6, 0.7];
    let bars = bars.clamp(1, 4);
    let bw = w / (bars as f32 * 1.6 - 0.6);
    for i in 0..bars {
        let level = match beat {
            Some(beat) => 0.25 + 0.75 * (0.5 + 0.5 * (beat as f32 * SPEED[i] + PHASE[i]).sin()),
            None => STILL[i],
        };
        let bh = (h * level).max(bw);
        p.rect(x + i as f32 * bw * 1.6, bottom - bh, bw, bh, bw * 0.35, c);
    }
}

/// The equalizers' step while SESSION plays.
fn beat(app: &App, session: &Session) -> Option<u64> {
    session.playing().then_some(app.now_playing.beat)
}

/// A spare color for app or service ID that is not installed.
fn spare_color(id: &str) -> Color {
    let hash = id.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    rgb(SPARE_COLORS[hash as usize % SPARE_COLORS.len()])
}

/// Two beamed notes, for something that plays without a cover or an icon.
fn notes(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let (r, stem) = (s * 0.13, (s * 0.07).max(1.5));
    let (lx, rx) = (cx - s * 0.2, cx + s * 0.26);
    let (ly, ry) = (cy + s * 0.3, cy + s * 0.22);
    p.circle(lx, ly, r, c);
    p.circle(rx, ry, r, c);
    let top = cy - s * 0.36;
    p.rect(lx + r - stem, top + s * 0.08, stem, ly - top - s * 0.08, 0.0, c);
    p.rect(rx + r - stem, top, stem, ry - top, 0.0, c);
    p.triangle((lx + r - stem, top + s * 0.08), (rx + r, top), (rx + r, top + s * 0.16), c);
    p.triangle((lx + r - stem, top + s * 0.08), (lx + r - stem, top + s * 0.24), (rx + r, top + s * 0.16), c);
}

/// The icon of app or service ID in a SIZE square at (X, Y), as the shelf
/// draws it; its color and initial while it loads or when it has none; a
/// note when it is not installed.
#[allow(clippy::too_many_arguments)]
pub(super) fn package_icon(ui: &mut Ui, p: &mut Painter, app: &App, id: &str, service: bool, x: f32, y: f32, size: f32) {
    let pal = p.colors();
    let package = app.installed_package(id);
    let texture = package.and_then(|package| package.icon_ref()).and_then(|(path, stamp)| ui.art.request_icon(path, stamp, true, app.time));
    if let Some(texture) = texture {
        p.texture(texture, x, y, size, size, WHITE);
        return;
    }
    let base = match package {
        Some(package) => package.manifest.rgb().map_or(pal.surface_variant, |[r, g, b]| Color { r, g, b, a: 255 }),
        None => spare_color(id),
    };
    let luma = 0.299 * base.r as f32 + 0.587 * base.g as f32 + 0.114 * base.b as f32;
    let fg = if luma < 165.0 { WHITE } else { pal.on_surface };
    p.rect(x, y, size, size, size * 0.27, base);
    let (cx, cy) = (x + size / 2.0, y + size / 2.0);
    match package {
        _ if service => icons::chip(p, cx, cy, size * 0.5, fg, base),
        Some(package) => {
            let initial: String = package.manifest.name_for(app.lang_code()).chars().take(1).collect();
            p.text_center(&initial, cx, cy, initial_font_size(size), Weight::Display, fg);
        }
        None => notes(p, cx, cy, size * 0.62, fg),
    }
}

/// The dock's Now Playing button inside its tile: the current session's
/// app or service icon, and an equalizer badge at its corner that jumps
/// while it plays.
pub(super) fn dock_button(ui: &mut Ui, p: &mut Painter, app: &App, shape: &Tile) {
    let Some(session) = app.now_playing_current() else { return };
    let pal = p.colors();
    let icon = shape.size * 0.6;
    let (cx, cy) = (shape.x + shape.size / 2.0, shape.y + shape.size / 2.0);
    package_icon(ui, p, app, &session.id, session.is_service(), cx - icon / 2.0, cy - icon / 2.0, icon);
    let r = shape.size * 0.2;
    let (bx, by) = (shape.x + shape.size - r * 0.7, shape.y + shape.size - r * 0.7);
    p.circle(bx, by, r + 2.0, pal.surface);
    p.circle(bx, by, r, pal.primary);
    let w = r * 1.05;
    equalizer(p, bx - w / 2.0, by + r * 0.5, w, r * 1.0, 3, beat(app, session), pal.on_primary);
}

/// The lines above the dock while Now Playing is focused: what plays, and from where.
pub(super) fn dock_caption(p: &mut Painter, app: &App, width: f32, bottom: f32) {
    let Some(session) = app.now_playing_current() else { return };
    let pal = p.colors();
    let title = p.fit(&title(app, session), width, 30.0, Weight::Display);
    p.text_center(&title, p.w * 0.5, bottom - 160.0, 30.0, Weight::Display, pal.on_surface);
    let source = format!("{} · {}", app.package_name(&session.id), state_text(app, session));
    let source = p.fit(&source, width, 21.0, Weight::Regular);
    p.text_center(&source, p.w * 0.5, bottom - 126.0, 21.0, Weight::Regular, pal.on_surface_variant);
}

/// Queues the text Home's caption and the page show, before the frame.
pub(super) fn prewarm(p: &mut Painter, app: &App) {
    let Some(session) = app.now_playing_current() else { return };
    p.prewarm_text(&title(app, session), 30.0, Weight::Display);
    p.prewarm_text(&format!("{} · {}", app.package_name(&session.id), state_text(app, session)), 21.0, Weight::Regular);
    if app.page() != crate::app::Page::NowPlaying {
        return;
    }
    for source in app.now_playing_sources() {
        p.prewarm_text(&app.package_name(&source.id), 19.0, Weight::Regular);
        p.prewarm_text(&app.package_name(&source.id), 19.0, Weight::Bold);
    }
    let Some(session) = app.now_playing_session() else { return };
    p.prewarm_text(&title(app, session), 28.0, Weight::Display);
    p.prewarm_text(&session.artist, 20.0, Weight::Regular);
    if let Some(list) = &session.list {
        p.prewarm_text(&list.heading, 21.0, Weight::Bold);
        for (title, subtitle) in list.items.iter().take(40) {
            p.prewarm_text(title, 20.0, Weight::Regular);
            p.prewarm_text(title, 20.0, Weight::Bold);
            p.prewarm_text(subtitle, 15.0, Weight::Regular);
        }
    }
}

/// The Now Playing page.
pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    chrome::page_title(p, app.t(T::NowPlaying));
    let status_left = chrome::battery(p, app);
    let Some(session) = app.now_playing_session() else {
        chrome::hints(p, app, &[("B", app.t(T::Back))]);
        return;
    };
    let np = &app.now_playing;
    let key = match np.row {
        Row::List => 5 * 1024 + np.item,
        row => row as usize * 1024 + np.index,
    };
    let pop = ui.button_pop.update((4, key), dt);
    sources(ui, p, app, session, status_left, pop);

    let top = chrome::TOP_H + 2.0;
    let bottom = p.h - chrome::BOTTOM_H - 10.0;
    let usable = p.w - MARGIN * 2.0;
    let has_list = !list_items(session).is_empty();
    let (lx, lw) = if has_list {
        (MARGIN, (usable * 0.54).min(430.0))
    } else {
        let w = usable.min(470.0);
        ((p.w - w) / 2.0, w)
    };
    left(ui, p, app, session, lx, lw, top, bottom, pop);
    if has_list {
        let x = lx + lw + 30.0;
        list(ui, p, app, session, x, top + 6.0, p.w - MARGIN - x, bottom - top - 6.0, dt);
    }

    let back = ("B", app.t(T::Back));
    let hints = match np.row {
        Row::Sources => vec![("←→", app.t(T::NowPlayingSource)), back],
        Row::Progress => vec![("←→", app.t(T::NowPlayingSeek)), back],
        Row::Volume => vec![("←→", app.t(T::Change)), back],
        Row::List => vec![back, ("A", app.t(T::NowPlayingSkipTo))],
        Row::Controls | Row::Actions => vec![back, ("A", app.t(T::Ok))],
    };
    chrome::hints(p, app, &hints);
}

/// A chip per source beside the title, in the order they first showed,
/// while there are two or more.
fn sources(ui: &mut Ui, p: &mut Painter, app: &App, session: &Session, status_left: f32, pop: f32) {
    let sources = app.now_playing_sources();
    if sources.len() < 2 {
        return;
    }
    let pal = p.colors();
    let focused = app.now_playing.row == Row::Sources;
    let (h, gap, icon, cy) = (40.0, 10.0, 26.0, chrome::TOP_H / 2.0 + 2.0);
    let start = MARGIN + p.measure(app.t(T::NowPlaying), 34.0, Weight::Display) + 26.0;
    let room = status_left - 22.0 - start;
    let budget = ((room - gap * (sources.len() - 1) as f32) / sources.len() as f32).max(96.0);
    let mut x = start;
    for source in sources {
        let shown = source.id == session.id;
        let state = state_text(app, source);
        let state_w = p.measure(state, 16.0, Weight::Regular) + 8.0;
        let name = app.package_name(&source.id);
        let weight = if shown { Weight::Bold } else { Weight::Regular };
        let fixed = 7.0 + icon + 8.0 + 14.0 + 6.0 + 16.0;
        // The state in words when the name fits beside it; the bars tell it anyway.
        let words = fixed + p.measure(&name, 19.0, weight) + state_w <= budget;
        let name = p.fit(&name, (budget - fixed - if words { state_w } else { 0.0 }).max(24.0), 19.0, weight);
        let w = fixed + p.measure(&name, 19.0, weight) + if words { state_w } else { 0.0 };
        let y = cy - h / 2.0;
        p.rect(x, y, w, h, h / 2.0, if shown { pal.surface_variant } else { alpha(pal.surface, 0.85) });
        if shown && focused {
            focus_ring(p, x, y, w, h, h / 2.0, pop);
        }
        package_icon(ui, p, app, &source.id, source.is_service(), x + 7.0, cy - icon / 2.0, icon);
        let mut tx = x + 7.0 + icon + 8.0;
        p.text_mid(&name, tx, cy, 19.0, weight, if shown { pal.on_surface } else { pal.on_surface_variant });
        tx += p.measure(&name, 19.0, weight) + 8.0;
        equalizer(p, tx, cy + 7.0, 14.0, 14.0, 3, beat(app, source), if source.playing() { pal.primary } else { pal.faint });
        if words {
            p.text_mid(state, tx + 22.0, cy, 16.0, Weight::Regular, pal.faint);
        }
        x += w + gap;
    }
}

/// The most pixels a cover may have to be decoded, as in the FN menu.
const COVER_PIXELS_MAX: u64 = 4096 * 4096;

/// The cover, or the app's icon when there is none to read.
fn cover(ui: &mut Ui, p: &mut Painter, app: &App, session: &Session, x: f32, y: f32, size: f32) {
    let radius = 18.0;
    p.shadow(x, y, size, size, radius, 10.0, 0.45);
    if !session.art.is_empty() {
        // Looked up once per path: a missing file would be asked for every frame.
        // One that says it is too big to decode is not drawn either.
        let exists = match &ui.np_art {
            Some((path, exists)) if *path == session.art => *exists,
            _ => {
                let path = Path::new(&session.art);
                let dimensions = gizlet_launcher::image_size::file_dimensions(path);
                let exists = path.is_file() && gizlet_launcher::image_size::fits(dimensions, COVER_PIXELS_MAX);
                ui.np_art = Some((session.art.clone(), exists));
                exists
            }
        };
        let art = exists.then(|| ui.art.get(Path::new(&session.art), Shape::Frame, app.time)).flatten();
        if let Some((texture, fade)) = art {
            p.rect(x, y, size, size, radius, p.theme.colors.surface_variant);
            let draw = FrameDraw {
                x,
                y,
                w: size,
                h: size,
                radius,
                scrim: false,
                tint: alpha(WHITE, fade),
                window: None,
                parallax_x: 0.0,
                zoom: 1.0,
            };
            ui.art.draw_frame(p, texture, draw);
            return;
        }
    }
    package_icon(ui, p, app, &session.id, session.is_service(), x, y, size);
}

#[allow(clippy::too_many_arguments)]
fn left(ui: &mut Ui, p: &mut Painter, app: &App, session: &Session, lx: f32, lw: f32, top: f32, bottom: f32, pop: f32) {
    let pal = p.colors();
    let np = &app.now_playing;
    let buttons = controls(session);
    let actions = has_actions(session);
    let heights = [
        Some(TEXT_H),
        session.duration.map(|_| PROGRESS_H),
        (!buttons.is_empty()).then_some(CONTROLS_H),
        Some(VOLUME_H),
        actions.then_some(ACTIONS_H),
    ];
    let total = COVER + heights.iter().flatten().map(|h| h + ROW_GAP).sum::<f32>();
    let mut y = top + ((bottom - top - total) / 2.0).max(4.0);

    // The cover, and under it what plays and from where.
    let cx = lx + lw / 2.0;
    cover(ui, p, app, session, cx - COVER / 2.0, y, COVER);
    y += COVER + ROW_GAP;
    let name = p.fit(&title(app, session), lw, 28.0, Weight::Display);
    p.text_center(&name, cx, y + 18.0, 28.0, Weight::Display, pal.on_surface);
    let artist = if session.artist.is_empty() { &session.album } else { &session.artist };
    let source = app.package_name(&session.id);
    let line = if artist.is_empty() { source } else { format!("{artist} · {source}") };
    let line = p.fit(&line, lw, 19.0, Weight::Regular);
    p.text_center(&line, cx, y + 48.0, 19.0, Weight::Regular, pal.on_surface_variant);
    y += TEXT_H + ROW_GAP;

    // Progress: a bar with times, a live mark, or nothing when the length is unknown.
    if let Some(duration) = session.duration {
        let cy = y + PROGRESS_H / 2.0;
        if session.live() {
            let label = app.t(T::NowPlayingLive);
            let w = p.measure(label, 19.0, Weight::Bold) + 22.0;
            let x = lx + (lw - w) / 2.0;
            p.circle(x + 5.0, cy, 10.0, alpha(LIVE_RED, 0.22));
            p.circle(x + 5.0, cy, 5.5, LIVE_RED);
            p.text_mid(label, x + 22.0, cy, 19.0, Weight::Bold, mix(LIVE_RED, WHITE, 0.25));
        } else {
            let focused = np.row == Row::Progress;
            if focused {
                focus_card(p, lx, y, lw, PROGRESS_H, 14.0);
            }
            let position = app.now_playing_position(session).unwrap_or(0.0).min(duration);
            let (left, right) = (clock(position), clock(duration));
            let inset = 14.0;
            p.text_mid(&left, lx + inset, cy, 18.0, Weight::Regular, pal.on_surface_variant);
            p.text_right(&right, lx + lw - inset, cy, 18.0, Weight::Regular, pal.on_surface_variant);
            let bx = lx + inset + p.measure(&left, 18.0, Weight::Regular).max(p.measure(&right, 18.0, Weight::Regular)) + 14.0;
            let bw = (lx + lw - inset - p.measure(&right, 18.0, Weight::Regular) - 14.0 - bx).max(20.0);
            let fraction = (position / duration).clamp(0.0, 1.0) as f32;
            p.rect(bx, cy - 3.0, bw, 6.0, 3.0, pal.outline);
            p.rect(bx, cy - 3.0, (bw * fraction).max(6.0), 6.0, 3.0, pal.primary);
            let knob = if focused { p.focus_color() } else if seekable(session) { pal.on_surface } else { pal.primary };
            p.circle(bx + bw * fraction, cy, if focused { 9.0 } else { 6.0 }, knob);
        }
        y += PROGRESS_H + ROW_GAP;
    }

    // ⏮ ⏯ ⏭ ⏹: only what the app accepts.
    if !buttons.is_empty() {
        let (main, other, gap) = (62.0, 48.0, 22.0);
        let row_w = buttons.iter().map(|b| if *b == Control::PlayPause { main } else { other }).sum::<f32>() + gap * (buttons.len() - 1) as f32;
        let cy = y + CONTROLS_H / 2.0;
        let mut x = lx + (lw - row_w) / 2.0;
        for (i, button) in buttons.iter().enumerate() {
            let d = if *button == Control::PlayPause { main } else { other };
            let (cx, r) = (x + d / 2.0, d / 2.0);
            let primary = *button == Control::PlayPause;
            p.shadow(cx - r, cy - r, d, d, r, 6.0, 0.35);
            p.circle(cx, cy, r, if primary { pal.primary } else { pal.surface_variant });
            let fg = if primary { pal.on_primary } else { pal.on_surface };
            glyph(p, *button, session.playing(), cx, cy, d * 0.42, fg);
            if np.row == Row::Controls && np.index == i {
                let g = 4.0 + pop * 3.0;
                let c = p.focus_color();
                p.ring(cx, cy, r + g, r + g + 4.5, 0.0, 360.0, c);
                p.ring(cx, cy, r + g + 4.5, r + g + 9.0, 0.0, 360.0, alpha(c, 0.18));
            }
            x += d + gap;
        }
        y += CONTROLS_H + ROW_GAP;
    }

    // The music volume of this app or service.
    {
        let focused = np.row == Row::Volume;
        let cy = y + VOLUME_H / 2.0;
        if focused {
            focus_card(p, lx, y, lw, VOLUME_H, 14.0);
        }
        icons::speaker(p, lx + 28.0, cy, 22.0, pal.on_surface_variant);
        let label = app.t(T::NowPlayingVolume);
        p.text_mid(label, lx + 50.0, cy, 21.0, Weight::Regular, pal.on_surface);
        let value = session.volume.to_string();
        p.text_right(&value, lx + lw - 14.0, cy, 19.0, Weight::Bold, if focused { pal.primary } else { pal.on_surface_variant });
        let bx = lx + 50.0 + p.measure(label, 21.0, Weight::Regular) + 18.0;
        let bw = (lx + lw - 14.0 - p.measure("100", 19.0, Weight::Bold) - 16.0 - bx).max(20.0);
        let fraction = f32::from(session.volume.min(100)) / 100.0;
        p.rect(bx, cy - 4.0, bw, 8.0, 4.0, pal.outline);
        p.rect(bx, cy - 4.0, (bw * fraction).max(8.0), 8.0, 4.0, pal.primary);
        p.circle(bx + bw * fraction, cy, if focused { 10.0 } else { 7.0 }, if focused { p.focus_color() } else { pal.on_surface });
        y += VOLUME_H + ROW_GAP;
    }

    // Open and Close, for an app in the background.
    if actions {
        let cy = y + ACTIONS_H / 2.0;
        let (h, pad, gap) = (42.0, 22.0, 16.0);
        let close = app.t(T::Close);
        let close_w = p.measure(close, 21.0, Weight::Regular) + pad * 2.0;
        let open = T::NowPlayingOpen.fmt(app.lang(), &[&app.package_name(&session.id)]);
        let open = p.fit(&open, lw - close_w - gap - pad * 2.0, 21.0, Weight::Bold);
        let open_w = p.measure(&open, 21.0, Weight::Bold) + pad * 2.0;
        let mut x = lx + (lw - open_w - gap - close_w) / 2.0;
        for (i, (label, w, weight, color)) in
            [(open.as_str(), open_w, Weight::Bold, pal.primary), (close, close_w, Weight::Regular, pal.on_surface)].into_iter().enumerate()
        {
            p.rect(x, cy - h / 2.0, w, h, h / 2.0, pal.surface);
            p.outline(x, cy - h / 2.0, w, h, h / 2.0, 1.5, alpha(pal.outline, 0.8));
            if np.row == Row::Actions && np.index == i {
                focus_ring(p, x, cy - h / 2.0, w, h, h / 2.0, pop);
            }
            p.text_center(label, x + w / 2.0, cy, 21.0, weight, color);
            x += w + gap;
        }
    }
}

/// ⏮ ⏯ ⏭ ⏹ drawn in an S square around (CX, CY).
fn glyph(p: &Painter, control: Control, playing: bool, cx: f32, cy: f32, s: f32, c: Color) {
    let h = s * 0.5;
    let play = |x: f32, w: f32, right: bool| {
        let (back, tip) = if right { (x, x + w) } else { (x + w, x) };
        p.triangle((back, cy - h), (back, cy + h), (tip, cy), c);
    };
    match control {
        Control::PlayPause if playing => {
            let w = s * 0.24;
            p.rect(cx - s * 0.32, cy - h, w, h * 2.0, w * 0.25, c);
            p.rect(cx + s * 0.08, cy - h, w, h * 2.0, w * 0.25, c);
        }
        // The triangle's middle sits a little right of its box's, so it looks centered.
        Control::PlayPause => play(cx - s * 0.34, s * 0.8, true),
        Control::Previous => {
            p.rect(cx - s * 0.42, cy - h, s * 0.14, h * 2.0, s * 0.04, c);
            play(cx - s * 0.3, s * 0.68, false);
        }
        Control::Next => {
            p.rect(cx + s * 0.28, cy - h, s * 0.14, h * 2.0, s * 0.04, c);
            play(cx - s * 0.38, s * 0.68, true);
        }
        Control::Stop => p.rect(cx - h * 0.85, cy - h * 0.85, h * 1.7, h * 1.7, s * 0.08, c),
    }
}

/// The app's list in a panel: the current item with an equalizer, the
/// focused one in a card, scrolled to keep it in view.
#[allow(clippy::too_many_arguments)]
fn list(ui: &mut Ui, p: &mut Painter, app: &App, session: &Session, x: f32, y: f32, w: f32, h: f32, dt: f32) {
    let Some(list) = &session.list else { return };
    let pal = p.colors();
    let np = &app.now_playing;
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, 0.55));
    p.outline(x, y, w, h, 22.0, 1.5, alpha(pal.outline, 0.7));
    let count = list.items.len().to_string();
    let count_w = p.measure(&count, 18.0, Weight::Regular);
    let heading = p.fit(&list.heading, w - 40.0 - count_w - 12.0, 21.0, Weight::Bold);
    p.text_mid(&heading, x + 20.0, y + 30.0, 21.0, Weight::Bold, pal.on_surface_variant);
    p.text_right(&count, x + w - 20.0, y + 30.0, 18.0, Weight::Regular, pal.faint);

    let (top, bottom) = (y + 56.0, y + h - 10.0);
    let view = bottom - top;
    let total = list.items.len() as f32 * LIST_ROW;
    let in_list = np.row == Row::List && list_selectable(session);
    // Keep the focused item in view, or what plays while the focus is elsewhere.
    let follow = if in_list { Some(np.item) } else { session.current };
    let mut target = ui.np_list_y;
    if let Some(index) = follow {
        let (fy, fb) = (index as f32 * LIST_ROW, (index + 1) as f32 * LIST_ROW);
        let margin = if view > LIST_ROW * 3.0 { LIST_ROW * 0.6 } else { 0.0 };
        if fy - margin < target {
            target = fy - margin;
        }
        if fb + margin > target + view {
            target = fb + margin - view;
        }
    }
    target = target.clamp(0.0, (total - view).max(0.0));
    ui.np_list_y = approach(ui.np_list_y, target, 18.0, dt);

    p.push_clip(rayui::geom::Rect::new(x, top - 4.0, w, view + 8.0));
    for (i, (name, subtitle)) in list.items.iter().enumerate() {
        let ry = top + i as f32 * LIST_ROW - ui.np_list_y;
        if ry > bottom || ry + LIST_ROW < top {
            continue;
        }
        let (rx, rw) = (x + 10.0, w - 20.0);
        if in_list && np.item == i {
            focus_card(p, rx, ry + 3.0, rw, LIST_ROW - 6.0, 14.0);
        }
        let cy = ry + LIST_ROW / 2.0;
        let current = session.current == Some(i);
        if current {
            equalizer(p, rx + 14.0, cy + 9.0, 18.0, 18.0, 4, beat(app, session), pal.primary);
        } else {
            p.text_center(&(i + 1).to_string(), rx + 23.0, cy, 17.0, Weight::Regular, pal.faint);
        }
        let tx = rx + 48.0;
        let tw = rx + rw - 12.0 - tx;
        let weight = if current { Weight::Bold } else { Weight::Regular };
        let color = if current { mix(pal.primary, pal.on_surface, 0.2) } else { pal.on_surface };
        let name = p.fit(name, tw, 20.0, weight);
        if subtitle.is_empty() {
            p.text_mid(&name, tx, cy, 20.0, weight, color);
        } else {
            p.text_mid(&name, tx, cy - 10.0, 20.0, weight, color);
            let subtitle = p.fit(subtitle, tw, 15.0, Weight::Regular);
            p.text_mid(&subtitle, tx, cy + 13.0, 15.0, Weight::Regular, pal.on_surface_variant);
        }
    }
    p.pop_clip();
    if total > view {
        let scale = view / total;
        p.rect(x + w - 7.0, top, 3.0, view, 1.5, alpha(pal.outline, 0.6));
        p.rect(x + w - 7.0, top + ui.np_list_y * scale, 3.0, view * scale, 1.5, pal.faint);
    }
}
