//! Button test: a handheld drawn from primitives whose parts light up with the
//! Gizlet buttons computed by `gizlet-device-input`.

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use crate::app::{App, TEST_EXIT_SECONDS};
use crate::i18n::T;
use crate::input::{Button, RawPad};
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

const BODY_W: f32 = 880.0;
const CHASSIS_OWNER: u64 = 0x4254_4e54_4553_5401;
const CHASSIS_KEY: (u64, u64) = (CHASSIS_OWNER, 1);
const CHASSIS_PAD: f32 = 28.0;
const BODY_H: f32 = 360.0;
const BODY_R: f32 = 104.0;
/// The darker lip under the body's face.
const LIP: f32 = 6.0;
/// How far the shoulder buttons rise above the body.
const SHOULDERS_H: f32 = 62.0;
/// The stick readouts under the body.
const READOUT_H: f32 = 50.0;
const SCREEN_W: f32 = 320.0;
const SCREEN_H: f32 = 240.0;
const BEZEL: f32 = 13.0;

/// The handheld's colors in the current theme.
struct Look {
    shell: Color,
    lip: Color,
    edge: Color,
    /// The recesses around the D-pad and the face buttons.
    well: Color,
    /// The deeper recesses the sticks sit in.
    deep: Color,
    key: Color,
    /// The triggers, behind the bumpers.
    key_back: Color,
    label: Color,
    drop: Color,
    on: Color,
    ink: Color,
}

impl Look {
    fn new(p: &Painter) -> Look {
        let pal = p.colors();
        let black = rgb(0x000000);
        if pal.dark {
            let shell = mix(pal.surface, pal.surface_variant, 0.45);
            let key = mix(pal.surface_variant, pal.on_surface, 0.07);
            Look {
                shell,
                lip: mix(shell, black, 0.45),
                edge: alpha(rgb(0xffffff), 0.07),
                well: mix(shell, pal.background_bottom, 0.4),
                deep: mix(shell, black, 0.45),
                key,
                key_back: mix(key, pal.background_bottom, 0.3),
                label: mix(pal.on_surface_variant, pal.on_surface, 0.3),
                drop: alpha(black, 0.4),
                on: p.focus_color(),
                ink: pal.on_primary,
            }
        } else {
            let key = mix(pal.outline, pal.on_surface, 0.62);
            Look {
                shell: pal.surface,
                lip: mix(pal.outline, pal.on_surface_variant, 0.12),
                edge: pal.outline,
                well: mix(pal.surface_variant, pal.outline, 0.45),
                deep: mix(pal.outline, pal.on_surface_variant, 0.2),
                key,
                key_back: mix(key, pal.outline, 0.35),
                label: alpha(pal.surface, 0.95),
                drop: alpha(pal.shadow, 0.6),
                on: p.focus_color(),
                ink: pal.on_primary,
            }
        }
    }

    fn key(&self, down: bool) -> Color {
        if down {
            self.on
        } else {
            self.key
        }
    }

    fn ink(&self, down: bool) -> Color {
        if down {
            self.ink
        } else {
            self.label
        }
    }
}

/// Pre-bakes the static handheld chassis (body shadow, lip, shell, edge, screen
/// bezel & reflection, D-pad/face wells, and stick recesses) into a cached FBO
/// before `BeginDrawing()`, eliminating 6 per-frame `RL_TRIANGLES` degenerations.
pub fn prepare_frame(p: &mut Painter) {
    let pal = p.colors();
    let look = Look::new(p);
    let bw = BODY_W.min(p.w - 80.0);
    let bh = BODY_H;
    let px = p.scale * p.dpi;
    let tw = ((bw + 2.0 * CHASSIS_PAD) * px).round().max(1.0) as u32;
    let th = ((bh + 2.0 * CHASSIS_PAD) * px).round().max(1.0) as u32;
    let mut h = DefaultHasher::new();
    (
        tw,
        th,
        px.to_bits(),
        bw.to_bits(),
        pal.dark,
        [pal.surface.r, pal.surface.g, pal.surface.b],
        [pal.surface_variant.r, pal.surface_variant.g, pal.surface_variant.b],
        [pal.outline.r, pal.outline.g, pal.outline.b],
        [pal.primary.r, pal.primary.g, pal.primary.b],
    )
        .hash(&mut h);
    let sig = h.finish();
    p.keep_target_owner(CHASSIS_OWNER);
    p.paint_target_cached(CHASSIS_KEY, tw, th, Some(sig), (CHASSIS_PAD, CHASSIS_PAD), px, |p| {
        let cx = bw / 2.0;
        let side = (bw - SCREEN_W - BEZEL * 2.0) / 4.0 + 6.0;
        let (lx, rx) = (side, bw - side);
        let (upper, lower) = (112.0, 266.0);
        p.shadow(0.0, 0.0, bw, bh, BODY_R, 24.0, 1.0);
        p.rect(0.0, 0.0, bw, bh, BODY_R, look.lip);
        p.rect(0.0, 0.0, bw, bh - LIP, BODY_R, look.shell);
        p.outline(0.0, 0.0, bw, bh - LIP, BODY_R, 1.5, look.edge);
        let (sx, sy) = (cx - SCREEN_W / 2.0, 24.0 + BEZEL);
        p.rect(sx - BEZEL, sy - BEZEL, SCREEN_W + BEZEL * 2.0, SCREEN_H + BEZEL * 2.0, 22.0, rgb(0x15181e));
        p.rect(sx, sy, SCREEN_W, SCREEN_H, 10.0, mix(rgb(0x10151c), pal.primary, 0.07));
        p.triangle((sx + 4.0, sy + 4.0), (sx + SCREEN_W * 0.62, sy + 4.0), (sx + 4.0, sy + SCREEN_H * 0.78), alpha(rgb(0xffffff), 0.035));
        p.circle(lx, upper, 76.0, look.well);
        p.circle(rx, upper, 45.0 + 25.0 + 10.0, look.well);
        for x in [lx, rx] {
            p.circle(x, lower, 56.0, look.deep);
            p.ring(x, lower, 53.0, 56.0, 0.0, 360.0, look.drop);
        }
    });
    p.mark_target_prepared(CHASSIS_KEY);
}

pub fn draw(p: &mut Painter, app: &App, pad: &RawPad) {
    let pal = p.colors();
    chrome::page_title(p, app.t(T::TestTitle));
    chrome::status(p, app);
    let look = Look::new(p);

    let bw = BODY_W.min(p.w - 80.0);
    let bh = BODY_H;
    let room = p.h - BOTTOM_H - TOP_H - SHOULDERS_H - bh - READOUT_H;
    let bx = p.w / 2.0 - bw / 2.0;
    let by = TOP_H + SHOULDERS_H + (room / 2.0).max(0.0);
    let cx = p.w / 2.0;

    shoulders(p, &look, pad, bx, by, bw);
    volume_keys(p, &look, pad, cx, by);

    let sy = by + 24.0 + BEZEL;
    let cached_chassis = p.take_prepared_target(CHASSIS_KEY);
    if let Some(tex) = cached_chassis {
        p.turned(tex, bx + bw / 2.0, by + bh / 2.0, bw + 2.0 * CHASSIS_PAD, bh + 2.0 * CHASSIS_PAD, 0.0, 1.0, 1000.0);
    } else {
        p.shadow(bx, by, bw, bh, BODY_R, 24.0, 1.0);
        p.rect(bx, by, bw, bh, BODY_R, look.lip);
        p.rect(bx, by, bw, bh - LIP, BODY_R, look.shell);
        p.outline(bx, by, bw, bh - LIP, BODY_R, 1.5, look.edge);
    }
    screen(p, app, pad, cx - SCREEN_W / 2.0, sy, cached_chassis.is_none());

    // The D-pad over the left stick, the face buttons over the right one.
    let side = (bw - SCREEN_W - BEZEL * 2.0) / 4.0 + 6.0;
    let (lx, rx) = (bx + side, bx + bw - side);
    let (upper, lower) = (by + 112.0, by + 266.0);
    dpad(p, &look, pad, lx, upper, cached_chassis.is_none());
    face_buttons(p, &look, pad, rx, upper, cached_chassis.is_none());
    stick(p, &look, lx, lower, (pad.axes[0], pad.axes[1]), pad.down(Button::L3), cached_chassis.is_none());
    stick(p, &look, rx, lower, (pad.axes[2], pad.axes[3]), pad.down(Button::R3), cached_chassis.is_none());
    system_keys(p, &look, pad, cx, sy + SCREEN_H + BEZEL + 32.0);

    for (left, x, ax, ay) in [(true, lx, 0, 1), (false, rx, 2, 3)] {
        let label = app.t(if left { T::LeftStick } else { T::RightStick });
        let values = format!("{:+.2}  {:+.2}", pad.axes[ax], pad.axes[ay]);
        let size = 19.0;
        let lw = p.measure(label, size, Weight::Regular);
        let vw = p.measure(&values, size, Weight::Regular);
        let tx = x - (lw + 12.0 + vw) / 2.0;
        let ty = by + bh + 30.0;
        p.text_mid(label, tx, ty, size, Weight::Regular, pal.on_surface_variant);
        p.text_mid(&values, tx + lw + 12.0, ty, size, Weight::Regular, pal.on_surface);
    }

    // The hint on the left of the bottom bar, progress toward leaving on the right.
    let top = p.h - BOTTOM_H;
    chrome::divider(p, top);
    let ey = top + BOTTOM_H / 2.0;
    let back = chrome::glyph(app, "B");
    let progress = (app.test_hold / TEST_EXIT_SECONDS).clamp(0.0, 1.0);
    let label = T::TestExit.fmt(app.lang(), &[back]);
    let lw = p.measure(&label, 23.0, Weight::Regular);
    let ex = p.w - MARGIN - lw;
    p.text_mid(&label, ex, ey, 23.0, Weight::Regular, pal.on_surface);
    let gx = ex - 26.0;
    p.ring(gx, ey, 15.0, 18.0, 0.0, 360.0, alpha(pal.outline, 0.8));
    if progress > 0.0 {
        p.ring(gx, ey, 14.0, 19.0, -90.0, -90.0 + 360.0 * progress, pal.primary);
    }
    p.text_center(back, gx, ey + 1.0, 19.0, Weight::Bold, pal.on_surface);
    let hint = p.fit(app.t(T::TestHint), gx - 18.0 - 32.0 - MARGIN, 21.0, Weight::Regular);
    p.text_mid(&hint, MARGIN, ey, 21.0, Weight::Regular, pal.on_surface_variant);
}

/// The bumpers along the top edge, with the triggers behind them filling as they are pulled.
fn shoulders(p: &mut Painter, look: &Look, pad: &RawPad, bx: f32, by: f32, bw: f32) {
    let (w, inset, r) = (200.0, 72.0, 16.0);
    for (left, bumper, trigger, axis, bumper_name, trigger_name) in
        [(true, Button::L1, Button::L2, 4, "L", "L2"), (false, Button::R1, Button::R2, 5, "R", "R2")]
    {
        let x = if left { bx + inset } else { bx + bw - inset - w };
        let (tx, tw, ty, th) = (x + 16.0, w - 32.0, by - SHOULDERS_H, 60.0);
        let pull = pad.axes[axis].max(if pad.down(trigger) { 1.0 } else { 0.0 }).clamp(0.0, 1.0);
        p.rect(tx, ty, tw, th, r, look.key_back);
        if pull > 0.0 {
            let fill = tw * pull;
            p.push_clip(rayui::geom::Rect::new(if left { tx } else { tx + tw - fill }, ty, fill, th));
            p.rect(tx, ty, tw, th, r, look.on);
            p.pop_clip();
        }
        p.text_center(trigger_name, tx + tw / 2.0, ty + 15.0, 18.0, Weight::Bold, look.ink(pull > 0.5));

        let down = pad.down(bumper);
        p.rect(x, by - 32.0, w, 64.0, r, look.key(down));
        p.text_center(bumper_name, x + w / 2.0, by - 16.0, 19.0, Weight::Bold, look.ink(down));
    }
}

/// The volume keys on the top edge, between the shoulders.
fn volume_keys(p: &mut Painter, look: &Look, pad: &RawPad, cx: f32, by: f32) {
    for (b, plus, dx) in [(Button::VolumeDown, false, -40.0), (Button::VolumeUp, true, 40.0)] {
        let down = pad.down(b);
        let (x, y) = (cx + dx, by - 12.0);
        p.rect(x - 30.0, by - 24.0, 60.0, 50.0, 14.0, look.key(down));
        let (len, thick) = (13.0, 3.0);
        let ink = look.ink(down);
        p.rect(x - len / 2.0, y - thick / 2.0, len, thick, 1.0, ink);
        if plus {
            p.rect(x - thick / 2.0, y - len / 2.0, thick, len, 1.0, ink);
        }
    }
}

/// The screen, showing the controller's name.
fn screen(p: &mut Painter, app: &App, pad: &RawPad, x: f32, y: f32, draw_backdrop: bool) {
    let pal = p.colors();
    let (w, h) = (SCREEN_W, SCREEN_H);
    if draw_backdrop {
        p.rect(x - BEZEL, y - BEZEL, w + BEZEL * 2.0, h + BEZEL * 2.0, 22.0, rgb(0x15181e));
        p.rect(x, y, w, h, 10.0, mix(rgb(0x10151c), pal.primary, 0.07));
        // A faint reflection across the glass.
        p.triangle((x + 4.0, y + 4.0), (x + w * 0.62, y + 4.0), (x + 4.0, y + h * 0.78), alpha(rgb(0xffffff), 0.035));
    }

    let name = pad.name.clone().unwrap_or_else(|| app.t(T::TestNoPad).to_string());
    let lines = p.wrap(&name, w - 48.0, 19.0, Weight::Regular);
    let lines = &lines[..lines.len().min(3)];
    let (logo, gap, line_h) = (46.0, 20.0, 26.0);
    let top = y + (h - logo - gap - line_h * lines.len() as f32) / 2.0;
    icons::logo(p, x + w / 2.0, top + logo / 2.0, logo, pal.primary, pal.on_primary);
    for (i, line) in lines.iter().enumerate() {
        let ly = top + logo + gap + line_h * (i as f32 + 0.5);
        p.text_center(line, x + w / 2.0, ly, 19.0, Weight::Regular, rgb(0xe6eaf0));
    }
}

fn dpad(p: &mut Painter, look: &Look, pad: &RawPad, cx: f32, cy: f32, draw_well: bool) {
    let (arm, thick, r) = (38.0, 42.0, 9.0);
    let reach = arm + thick / 2.0;
    if draw_well {
        p.circle(cx, cy, 76.0, look.well);
    }
    for (dy, c) in [(3.0, look.drop), (0.0, look.key)] {
        p.rect(cx - thick / 2.0, cy - reach + dy, thick, reach * 2.0, r, c);
        p.rect(cx - reach, cy - thick / 2.0 + dy, reach * 2.0, thick, r, c);
    }
    for (b, ox, oy) in
        [(Button::Up, 0.0, -1.0), (Button::Down, 0.0, 1.0), (Button::Left, -1.0, 0.0), (Button::Right, 1.0, 0.0)]
    {
        let (ax, ay) = (cx + ox * arm, cy + oy * arm);
        let down = pad.down(b);
        if down {
            p.rect(ax - thick / 2.0, ay - thick / 2.0, thick, thick, r, look.on);
        }
        let tip = 9.0;
        let (tx, ty) = (ax + ox * 4.0, ay + oy * 4.0);
        p.triangle(
            (tx + ox * tip, ty + oy * tip),
            (tx - oy * tip * 0.9 - ox * tip * 0.4, ty + ox * tip * 0.9 - oy * tip * 0.4),
            (tx + oy * tip * 0.9 - ox * tip * 0.4, ty - ox * tip * 0.9 - oy * tip * 0.4),
            if down { look.ink } else { alpha(look.label, 0.8) },
        );
    }
    p.circle(cx, cy, 9.0, mix(look.key, look.well, 0.45));
}

/// Face buttons by position: X top, A right, B bottom, Y left.
fn face_buttons(p: &mut Painter, look: &Look, pad: &RawPad, cx: f32, cy: f32, draw_well: bool) {
    let (d, r) = (45.0, 25.0);
    if draw_well {
        p.circle(cx, cy, d + r + 10.0, look.well);
    }
    for (b, label, ox, oy) in [
        (Button::X, "X", 0.0, -1.0),
        (Button::A, "A", 1.0, 0.0),
        (Button::B, "B", 0.0, 1.0),
        (Button::Y, "Y", -1.0, 0.0),
    ] {
        let down = pad.down(b);
        let (x, y) = (cx + ox * d, cy + oy * d);
        if down {
            p.ring(x, y, r + 3.0, r + 7.0, 0.0, 360.0, alpha(look.on, 0.35));
        } else {
            p.circle(x, y + 3.0, r, look.drop);
        }
        let y = if down { y + 1.5 } else { y };
        icons::button_glyph(p, label, x, y, r, look.key(down), look.ink(down));
    }
}

/// A stick in its recess: the cap follows the axes and is ringed while pushed, and lights up
/// when the stick is clicked.
fn stick(p: &mut Painter, look: &Look, cx: f32, cy: f32, (vx, vy): (f32, f32), pressed: bool, draw_well: bool) {
    let (well, cap) = (56.0, 30.0);
    let travel = well - cap - 4.0;
    if draw_well {
        p.circle(cx, cy, well, look.deep);
        p.ring(cx, cy, well - 3.0, well, 0.0, 360.0, look.drop);
    }

    let moved = vx.abs() > 0.15 || vy.abs() > 0.15;
    let len = (vx * vx + vy * vy).sqrt().max(1.0);
    let (kx, ky) = (cx + vx / len * travel, cy + vy / len * travel);
    let face = look.key(pressed);
    p.circle(kx, ky + 4.0, cap, look.drop);
    if moved && !pressed {
        p.circle(kx, ky, cap + 3.0, look.on);
    }
    p.circle(kx, ky, cap, face);
    p.circle(kx, ky, cap - 9.0, mix(face, rgb(0x000000), 0.14));
}

/// Select and Start under the screen, with the home key between them.
fn system_keys(p: &mut Painter, look: &Look, pad: &RawPad, cx: f32, cy: f32) {
    let (w, h) = (92.0, 26.0);
    for (b, label, dx) in [(Button::Select, "SELECT", -86.0), (Button::Start, "START", 86.0)] {
        let down = pad.down(b);
        let x = cx + dx - w / 2.0;
        let y = if down { cy - h / 2.0 + 1.5 } else { cy - h / 2.0 };
        if !down {
            p.rect(x, y + 3.0, w, h, h / 2.0, look.drop);
        }
        p.rect(x, y, w, h, h / 2.0, look.key(down));
        p.text_center(label, cx + dx, y + h / 2.0, 15.0, Weight::Bold, look.ink(down));
    }

    let down = pad.down(Button::Home);
    let r = 17.0;
    if !down {
        p.circle(cx, cy + 3.0, r, look.drop);
    }
    p.circle(cx, cy, r, look.key(down));
    let (s, ink) = (16.0, look.ink(down));
    p.triangle((cx, cy - s * 0.5), (cx - s * 0.55, cy - s * 0.04), (cx + s * 0.55, cy - s * 0.04), ink);
    p.rect(cx - s * 0.35, cy - s * 0.1, s * 0.7, s * 0.55, s * 0.06, ink);
}
