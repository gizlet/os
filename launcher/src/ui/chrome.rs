//! The background, status bar, page titles and button hints shared by every page.

use crate::app::App;
use crate::clock;
use crate::settings::Language;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix};

pub const TOP_H: f32 = 92.0;
pub const BOTTOM_H: f32 = 72.0;
pub const MARGIN: f32 = 64.0;

pub fn background(p: &mut Painter) {
    let pal = p.colors();
    p.gradient_v(0.0, 0.0, p.w, p.h, pal.background_top, pal.background_bottom);
    // A faint glow behind the content keeps large dark areas from looking flat.
    let glow = alpha(pal.primary, if pal.dark { 0.09 } else { 0.1 });
    p.circle_gradient(p.w * 0.5, -p.h * 0.15, p.h * 0.95, glow, alpha(pal.primary, 0.0));
}

/// The controller button for a hint. Hints name the confirm button "A" and
/// the back button "B"; when the resolved gamepad mapping swaps A and B they
/// are the other physical buttons.
pub fn glyph<'a>(app: &App, g: &'a str) -> &'a str {
    match (app.swap_ab_hints, g) {
        (true, "A") => "B",
        (true, "B") => "A",
        _ => g,
    }
}

/// The clock, Wi-Fi, ssh and battery at the top right. Returns the left edge used.
pub fn status(p: &mut Painter, app: &App) -> f32 {
    let pal = p.colors();
    let cy = TOP_H / 2.0;
    let mut x = p.w - MARGIN;
    let snap = app.snapshot.as_ref();

    if let Some(Ok(b)) = snap.map(|s| &s.battery) {
        let h = 18.0;
        x -= h * 2.0 + 6.0;
        let fill = if b.charging() {
            pal.success
        } else if b.percent <= 15 {
            pal.error
        } else {
            pal.on_surface
        };
        icons::battery(p, x, cy, h, b.percent, b.charging(), pal.on_surface, fill);
        if app.settings.battery_percent {
            let label = format!("{}%", b.percent);
            x -= p.measure(&label, 24.0, Weight::Regular) + 10.0;
            p.text_mid(&label, x, cy, 24.0, Weight::Regular, pal.on_surface);
        }
        x -= 26.0;
    }

    if let Some(Ok(w)) = snap.map(|s| &s.wifi) {
        if w.on && w.adapter {
            let bars = match (w.link.ssid.is_some(), w.link.signal) {
                (false, _) => 0,
                (true, Some(s)) => 1 + (s / 30).min(3),
                (true, None) => 4,
            };
            x -= 28.0;
            icons::wifi(p, x + 14.0, cy, 28.0, bars, pal.on_surface, alpha(pal.on_surface, 0.25));
            x -= 22.0;
        }
    }

    if let Some(Ok(bt)) = snap.map(|s| &s.bluetooth) {
        if bt.summary_name().is_some() {
            x -= 26.0;
            let color = if bt.audio_speaker().is_some() { pal.primary } else { pal.on_surface };
            bluetooth(p, x + 13.0, cy, 26.0, color);
            x -= 20.0;
        }
    }

    // Active AirPlay screen mirroring indicator.
    if app.cast.is_casting() {
        x -= 28.0;
        let color = if app.cast.status.phase == gizlet_launcher::cast::CastPhase::Reconnecting {
            pal.warning
        } else {
            pal.primary
        };
        cast_glyph(p, x + 14.0, cy, 26.0, color, mix(pal.background_top, pal.background_bottom, 0.3));
        x -= 22.0;
    }

    // Wi-Fi Access: computers (and browsers, once allowed) of the handheld's account can use it while this shows.
    if app.remote.running() {
        x -= 28.0;
        globe(p, x + 14.0, cy, 26.0, pal.primary);
        x -= 22.0;
    }

    if let Some(Ok(s)) = snap.map(|s| &s.ssh) {
        if s.running {
            x -= 28.0;
            icons::terminal(p, x + 14.0, cy, 28.0, pal.success, mix(pal.background_top, pal.background_bottom, 0.3));
            x -= 22.0;
        }
    }

    let time = clock::now().time(app.settings.clock_24h);
    x -= p.measure(&time, 28.0, Weight::Display);
    p.text_mid(&time, x, cy, 28.0, Weight::Display, pal.on_surface);
    x
}

/// Gizlet's mark and today's date at the top left.
pub fn brand(p: &mut Painter, app: &App) {
    let pal = p.colors();
    let cy = TOP_H / 2.0;
    icons::logo(p, MARGIN + 20.0, cy, 40.0, pal.primary, pal.on_primary);
    let x = MARGIN + 54.0;
    p.text_mid("Gizlet", x, cy - 11.0, 25.0, Weight::Display, pal.on_surface);
    let date = clock::now().date(app.lang() == Language::ZhCn);
    p.text_mid(&date, x, cy + 14.0, 20.0, Weight::Regular, pal.on_surface_variant);
}

/// A page title at the top left.
pub fn page_title(p: &mut Painter, title: &str) {
    let pal = p.colors();
    p.text_mid(title, MARGIN, TOP_H / 2.0 + 2.0, 34.0, Weight::Display, pal.on_surface);
}

pub fn divider(p: &mut Painter, y: f32) {
    let pal = p.colors();
    p.rect(MARGIN * 0.5, y, p.w - MARGIN, 1.5, 0.0, mix(pal.outline, pal.background_bottom, 0.2));
}

/// Button hints along the bottom right, listed left to right, and the controllers on the left.
pub fn hints(p: &mut Painter, app: &App, items: &[(&str, &str)]) {
    let pal = p.colors();
    let top = p.h - BOTTOM_H;
    divider(p, top);
    let cy = top + BOTTOM_H / 2.0;
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);

    let r = 14.0;
    let glyph_w = |p: &mut Painter, g: &str| {
        if g.chars().count() == 1 && g.chars().all(|c| c.is_ascii_alphabetic()) {
            r * 2.0
        } else {
            icons::pill_width(p, g, r * 2.0)
        }
    };
    let width = |p: &mut Painter, size: f32, gap: f32| -> f32 {
        items.iter().map(|(g, label)| p.measure(label, size, Weight::Regular) + 8.0 + glyph_w(p, glyph(app, g)) + gap).sum::<f32>() - gap
    };
    let controllers = if app.gamepads.is_empty() { String::new() } else { format!("× {}", app.gamepads.len()) };
    let controllers_end = MARGIN + 44.0 + p.measure(&controllers, 21.0, Weight::Regular) + 24.0;
    // Hints close up, then shrink, to keep clear of the controllers at the
    // left; past that the controllers make way.
    let room = p.w - MARGIN - controllers_end;
    let (mut size, mut gap) = (24.0, 30.0);
    while width(p, size, gap) > room && (gap > 16.0 || size > 19.0) {
        if gap > 16.0 {
            gap -= 2.0;
        } else {
            size -= 1.0;
        }
    }
    if width(p, size, gap) <= room {
        icons::gamepad(p, MARGIN + 18.0, cy, 34.0, pal.on_surface_variant, hole);
        if !controllers.is_empty() {
            p.text_mid(&controllers, MARGIN + 44.0, cy, 21.0, Weight::Regular, pal.on_surface_variant);
        }
    }

    let mut x = p.w - MARGIN;
    for (g, label) in items.iter().rev() {
        let g = glyph(app, g);
        x -= p.measure(label, size, Weight::Regular);
        p.text_mid(label, x, cy, size, Weight::Regular, pal.on_surface);
        x -= 8.0;
        let gw = glyph_w(p, g);
        if g.chars().count() == 1 && g.chars().all(|c| c.is_ascii_alphabetic()) {
            icons::button_glyph(p, g, x - r, cy, r, pal.on_surface, hole);
        } else {
            icons::pill_glyph(p, g, x - gw / 2.0, cy, r * 2.0, pal.on_surface, hole);
        }
        x -= gw + gap;
    }
}

/// A globe: Phosphor's, else rayui's.
fn globe(p: &mut Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color) {
    if p.fonts.has_phosphor() {
        p.phosphor('\u{e288}', cx, cy, s, Weight::Bold, c);
    } else {
        icons::globe(p, cx, cy, s, c);
    }
}

/// Bluetooth mark: Phosphor's, else our vector rune.
fn bluetooth(p: &mut Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color) {
    if p.fonts.has_phosphor() {
        p.phosphor('\u{e0da}', cx, cy, s, Weight::Bold, c);
    } else {
        super::settings::bluetooth_glyph(p, cx, cy, s, c);
    }
}

/// Crisp vector screen-cast icon (TV frame + broadcast corner waves).
pub(super) fn cast_glyph(p: &Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color, bg: rayui::ffi::Color) {
    let w = s * 0.96;
    let h = s * 0.72;
    let x = cx - w / 2.0;
    let y = cy - h / 2.0;
    let t = (s * 0.09).max(2.0);
    // Outer monitor frame
    p.rect(x, y, w, h, s * 0.14, c);
    p.rect(x + t, y + t, w - t * 2.0, h - t * 2.0, s * 0.08, bg);
    // Cut bottom-left corner for broadcast waves
    let cut_w = w * 0.56;
    let cut_h = h * 0.62;
    p.rect(x - 0.5, y + h - cut_h + 0.5, cut_w, cut_h, 0.0, bg);
    // Broadcast dot + two diagonal wave bars radiating from bottom-left
    let ox = x + t * 0.55;
    let oy = y + h - t * 0.55;
    p.circle(ox, oy, (s * 0.09).max(1.8), c);
    let r1 = s * 0.25;
    p.line(ox, oy - r1, ox + r1 * 0.72, oy - r1 * 0.72, t * 0.9, c);
    p.line(ox + r1 * 0.72, oy - r1 * 0.72, ox + r1, oy, t * 0.9, c);
    let r2 = s * 0.43;
    p.line(ox, oy - r2, ox + r2 * 0.72, oy - r2 * 0.72, t * 0.9, c);
    p.line(ox + r2 * 0.72, oy - r2 * 0.72, ox + r2, oy, t * 0.9, c);
}
