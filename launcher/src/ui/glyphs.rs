//! Shared 640×480 (ZOOM = 1.5) type tiers, focus rings, badges, chips, keycaps,
//! Phosphor glyphs (35 codepoints with crisp vector fallbacks), and embedded
//! platform cover/backdrop GPU texture cache.

use crate::assets::PLATFORMS;
use crate::storefront::JobStatus;
use rayui::ffi::{self, Color, Rectangle, Texture2D, Vector2};
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::ffi::CString;

/// rayui sizes text by its font's ascent plus descent: 1.316 em in Gizlet Sans.
pub const EM: f32 = 1.316;
pub const HEADLINE: f32 = 32.0 * EM;
pub const TITLE: f32 = 28.0 * EM;
pub const BODY: f32 = 24.0 * EM;
pub const LABEL: f32 = 20.0 * EM;
pub const CAPTION: f32 = 18.0 * EM;
pub const SMALL: f32 = 15.0 * EM;
pub const KEY: f32 = 16.0 * EM;
const KEY_D: f32 = 26.0;
const CHIP_H: f32 = 28.0;

pub const CARD_CORNER: f32 = 0.12;
pub const WHITE: Color = rgb(0xffffff);
pub const BLACK: Color = rgb(0x000000);
pub const INK: Color = rgb(0x15181e);
pub const BLUE: u32 = 0x34b6ff;
pub const TEAL: u32 = 0x1fb8a6;
pub const GREEN: u32 = 0x2fae78;
pub const ORANGE: u32 = 0xe5822b;
pub const GREY: u32 = 0x7b8494;
pub const RED: u32 = 0xe0484d;

pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

pub fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    let c1 = 1.70158;
    1.0 + (c1 + 1.0) * t * t * t + c1 * t * t
}

pub fn approach_unit(current: f32, target: f32, rate: f32, dt: f32) -> f32 {
    let v = current + (target - current) * (1.0 - (-rate * dt).exp());
    if (v - target).abs() < 0.002 { target } else { v }
}

pub fn pop_at(now: f64, since: f64) -> f32 {
    1.0 - ease_out(((now - since).max(0.0) as f32) / 0.22)
}

#[derive(Clone, Copy, Default)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub fn step(&mut self, (k, c): (f32, f32), dt: f32) {
        let h = dt.min(0.05) / 4.0;
        for _ in 0..4 {
            self.velocity += (k * (self.target - self.value) - c * self.velocity) * h;
            self.value += self.velocity * h;
        }
        if (self.target - self.value).abs() < 0.001 && self.velocity.abs() < 0.001 {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }

    pub fn moving(&self) -> bool {
        (self.target - self.value).abs() >= 0.001 || self.velocity.abs() >= 0.001
    }
}

/// Standard focus ring: 3 px stroke past a 4 px solid halo gap, with a 1.5 px
/// outer keyline on light themes (`Painter::focus_stroke`).
pub fn ring(p: &Painter, x: f32, y: f32, w: f32, h: f32, r: f32, pop: f32) {
    p.focus_stroke(x, y, w, h, r, 4.0 + pop.max(0.0) * 3.0, 3.0);
}

/// Tight focus ring for compact split-pane rows and scrollable lists.
pub fn tight_ring(p: &Painter, x: f32, y: f32, w: f32, h: f32, r: f32, pop: f32) {
    p.focus_stroke(x, y, w, h, r, pop.max(0.0) * 1.5, 2.5);
}

#[allow(clippy::too_many_arguments)]
pub fn rounded_gradient(p: &Painter, x: f32, y: f32, w: f32, h: f32, r: f32, top: Color, bottom: Color) {
    let r = r.min(w / 2.0).min(h / 3.0);
    if r <= 0.5 {
        p.gradient_v(x, y, w, h, top, bottom);
        return;
    }
    p.rect(x, y, w, r * 2.0, r, top);
    p.rect(x, y + h - r * 2.0, w, r * 2.0, r, bottom);
    p.gradient_v(x, y + r, w, (h - 2.0 * r).max(0.0), top, bottom);
}

#[allow(clippy::too_many_arguments)]
pub fn cover(p: &Painter, tex: Texture2D, focus: f32, x: f32, y: f32, w: f32, h: f32, tint: Color) {
    if tex.id == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let (tw, th) = (tex.width as f32, tex.height as f32);
    let src = if w / h < tw / th {
        let cw = th * w / h;
        Rectangle { x: (focus * tw - cw / 2.0).clamp(0.0, tw - cw), y: 0.0, width: cw, height: th }
    } else {
        let ch = tw * h / w;
        Rectangle { x: 0.0, y: (th - ch) / 2.0, width: tw, height: ch }
    };
    let s = p.scale;
    let dest = Rectangle { x: (x + p.origin.0) * s, y: (y + p.origin.1) * s, width: w * s, height: h * s };
    let tint = if p.opacity >= 1.0 { tint } else { alpha(tint, p.opacity) };
    unsafe { ffi::DrawTexturePro(tex, src, dest, Vector2 { x: 0.0, y: 0.0 }, 0.0, tint) };
}

pub fn draw_scrollbar(p: &Painter, x: f32, y: f32, h: f32, scroll: f32, total: f32) {
    if total <= h + 1.0 || h <= 1.0 {
        return;
    }
    let pal = p.colors();
    let th = (h * (h / total)).clamp(24.0_f32.min(h), h);
    let ty = y + (h - th) * (scroll / (total - h)).clamp(0.0, 1.0);
    p.rect(x, ty, 3.0, th, 1.5, alpha(pal.on_surface, 0.22));
}

pub fn chip_w(p: &mut dyn rayui::paint::Measure, text: &str) -> f32 {
    p.text_width(text, CAPTION, Weight::Bold) + 20.0
}

pub fn chip(p: &mut Painter, text: &str, x: f32, cy: f32, color: Color, filled: bool) -> f32 {
    let w = chip_w(p, text);
    let h = CHIP_H;
    if filled {
        p.rect(x, cy - h / 2.0, w, h, h / 2.0, color);
        p.text_center(text, x + w / 2.0, cy, CAPTION, Weight::Bold, ink_on(color));
    } else {
        p.rect(x, cy - h / 2.0, w, h, h / 2.0, alpha(color, 0.14));
        p.outline(x, cy - h / 2.0, w, h, h / 2.0, 1.0, alpha(color, 0.45));
        p.text_center(text, x + w / 2.0, cy, CAPTION, Weight::Bold, tone(p, color));
    }
    w
}

pub const STATUS_CHIP_PADDING: f32 = 34.0;

pub fn status_chip_w(p: &mut dyn rayui::paint::Measure, text: &str) -> f32 {
    p.text_width(text, CAPTION, Weight::Bold) + STATUS_CHIP_PADDING
}

pub fn status_chip(p: &mut Painter, text: &str, x: f32, cy: f32, color: Color) {
    let w = status_chip_w(p, text);
    p.rect(x, cy - CHIP_H / 2.0, w, CHIP_H, CHIP_H / 2.0, alpha(color, 0.16));
    p.circle(x + 14.0, cy, 4.0, color);
    p.text_mid(text, x + 24.0, cy, CAPTION, Weight::Bold, tone(p, color));
}

pub fn tone(p: &Painter, c: Color) -> Color {
    if p.colors().dark { mix(c, WHITE, 0.4) } else { mix(c, BLACK, 0.30) }
}

pub fn hairline(p: &Painter) -> Color {
    if p.colors().dark { alpha(WHITE, 0.09) } else { alpha(BLACK, 0.08) }
}

pub fn veil(p: &Painter, a: f32) -> Color {
    if p.colors().dark { alpha(BLACK, a) } else { alpha(WHITE, a) }
}

pub fn ink_on(c: Color) -> Color {
    let luma = 0.299 * c.r as f32 + 0.587 * c.g as f32 + 0.114 * c.b as f32;
    if luma > 165.0 { INK } else { WHITE }
}

pub fn card(p: &Painter, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let pal = p.colors();
    if pal.dark {
        p.rect(x, y, w, h, r, pal.surface);
    } else {
        p.shadow(x, y, w, h, r, 10.0, 0.45);
        p.rect(x, y, w, h, r, pal.surface);
    }
}

pub fn key_w(p: &mut Painter, g: &str) -> f32 {
    if matches!(g, "A" | "B" | "X" | "Y") {
        KEY_D
    } else {
        (p.measure(g, KEY, Weight::Bold) + 12.0).max(KEY_D)
    }
}

pub fn draw_key(p: &mut Painter, g: &str, x: f32, cy: f32, lit: bool) -> f32 {
    let pal = p.colors();
    let (bg, fg) = if lit { (pal.primary, pal.on_primary) } else { (alpha(pal.on_surface, 0.88), pal.surface) };
    let w = key_w(p, g);
    if matches!(g, "A" | "B" | "X" | "Y") {
        p.circle(x + w / 2.0, cy, w / 2.0, bg);
    } else {
        p.rect(x, cy - KEY_D / 2.0, w, KEY_D, 8.0, bg);
    }
    p.text_center(g, x + w / 2.0, cy, KEY, Weight::Bold, fg);
    w
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    Installed,
    Update,
}

pub fn badge(p: &Painter, cx: f32, cy: f32, fill: Color, mark: Badge) {
    let rim = if p.colors().dark { alpha(INK, 0.9) } else { WHITE };
    p.circle(cx, cy, 11.0, rim);
    p.circle(cx, cy, 9.0, fill);
    match mark {
        Badge::Installed => icons::check(p, cx, cy + 0.5, 13.0, WHITE),
        Badge::Update => {
            let t = 2.0;
            p.line(cx, cy + 5.0, cx, cy - 4.5, t, WHITE);
            p.line(cx - 4.0, cy - 0.5, cx, cy - 4.5, t, WHITE);
            p.line(cx + 4.0, cy - 0.5, cx, cy - 4.5, t, WHITE);
        }
    }
}

/// Dark scrim + circular progress ring / spinner overlay drawn over an app, service, or Store
/// tile while it is queued, downloading, unpacking, or installing.
pub fn draw_download_overlay(p: &mut Painter, x: f32, y: f32, s: f32, r: f32, status: JobStatus) {
    draw_download_overlay_rect(p, x, y, s, s, r, status);
}

/// Rectangular variant of [`draw_download_overlay`] for wide (e.g. 16:9) cards.
#[allow(clippy::too_many_arguments)]
pub fn draw_download_overlay_rect(p: &mut Painter, x: f32, y: f32, w: f32, h: f32, r: f32, status: JobStatus) {
    let s = w.min(h);
    p.rect(x, y, w, h, r, alpha(BLACK, 0.54));
    let pct = match status {
        JobStatus::Downloading(bytes, total) | JobStatus::Unpacking(bytes, total) if total > 0 => {
            Some(JobStatus::percent(bytes, total))
        }
        _ => None,
    };
    let icon = if status.is_unpacking() { Glyph::Package } else { Glyph::Download };
    let accent = if status.is_unpacking() { rgb(TEAL) } else { rgb(BLUE) };
    let cx = x + w * 0.5;
    let cy = y + h * 0.50;
    let rad = (s * 0.25).clamp(21.0, 44.0);
    let stroke = (rad * 0.16).clamp(3.0, 5.0);

    p.circle(cx, cy, rad + 2.0, alpha(INK, 0.84));
    p.ring(cx, cy, rad - stroke, rad, 0.0, 360.0, alpha(WHITE, 0.24));

    if let Some(frac) = status.fraction() {
        p.ring(
            cx,
            cy,
            rad - stroke,
            rad,
            -90.0,
            -90.0 + frac.clamp(0.02, 1.0) * 360.0,
            accent,
        );
        if let Some(pct) = pct {
            let lbl = format!("{pct}%");
            if s >= 180.0 {
                glyph(p, icon, cx, cy - 14.0, 18.0, alpha(WHITE, 0.88), INK);
                p.text_center(&lbl, cx, cy + 12.0, LABEL, Weight::Bold, WHITE);
            } else if s >= 130.0 {
                glyph(p, icon, cx, cy - 10.0, 15.0, alpha(WHITE, 0.88), INK);
                p.text_center(&lbl, cx, cy + 10.0, SMALL, Weight::Bold, WHITE);
            } else {
                let pct_sz = (rad * 0.68).clamp(14.0, SMALL);
                p.text_center(&lbl, cx, cy, pct_sz, Weight::Bold, WHITE);
            }
        } else {
            glyph(p, icon, cx, cy, (rad * 0.82).clamp(15.0, 28.0), WHITE, INK);
        }
    } else if status.spinning() {
        icons::spinner(p, cx, cy, rad, stroke, accent);
        glyph(p, icon, cx, cy, (rad * 0.72).clamp(14.0, 24.0), WHITE, INK);
    } else {
        glyph(p, icon, cx, cy, (rad * 0.82).clamp(15.0, 28.0), alpha(WHITE, 0.76), INK);
    }
}

/// Visual overlay category rendered on installed Home tiles that cannot currently launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnplayableOverlayKind {
    /// Required ROM / local asset is missing -> centered red prohibition sign `⊘`.
    MissingAsset,
    /// Required ROM / local asset lives on an unplugged TF2/removable card -> centered orange SD card icon.
    OfflineCard,
    /// Dropped `.gzl` waiting on a missing runtime while offline -> centered orange prohibition sign.
    MissingRuntime,
}

/// Converts `c` into a dimmed desaturated grayscale color for unplayable placeholder tiles.
pub fn grayscale_color(c: Color) -> Color {
    let luma = (0.299 * f32::from(c.r) + 0.587 * f32::from(c.g) + 0.114 * f32::from(c.b)) * 0.68;
    let v = luma.round().clamp(34.0, 148.0) as u8;
    Color { r: v, g: v, b: v, a: c.a }
}

/// Crisp vector prohibition sign `⊘` (circle + diagonal slash) centered at `(cx, cy)`.
pub fn draw_prohibit_icon(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let r = (s * 0.44).max(4.5);
    let t = (s * 0.14).clamp(2.0, 7.5);
    p.ring(cx, cy, (r - t).max(1.0), r, 0.0, 360.0, c);
    let d = (r - t * 0.45).max(2.0) * std::f32::consts::FRAC_1_SQRT_2;
    p.line(cx - d, cy - d, cx + d, cy + d, t, c);
}

/// Crisp vector microSD / TF card silhouette (chamfered top-right corner + 3 contact pins)
/// centered at `(cx, cy)`. Positive foreground fill works cleanly over translucent surfaces.
pub fn draw_sd_card_icon(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    let w = (s * 0.68).max(8.0);
    let h = (s * 0.84).max(10.0);
    let x = cx - w * 0.5;
    let y = cy - h * 0.5;
    let r = (s * 0.09).clamp(1.2, 4.5);
    let cut = (w * 0.34).max(3.0);

    // Top left block + lower full-width body + top-right chamfer triangle.
    p.rect(x, y, (w - cut + r).min(w), (cut + r).min(h), r, c);
    p.rect(x, y + cut, w, (h - cut).max(2.0), r, c);
    p.triangle(
        (x + w - cut, y),
        (x + w - cut, y + cut + 0.5),
        (x + w, y + cut + 0.5),
        c,
    );

    // Three contact grooves across the top face.
    let pin_w = (w * 0.115).max(1.3);
    let pin_h = (h * 0.20).max(2.4);
    let pin_gap = (w * 0.075).max(1.1);
    let px0 = x + w * 0.14;
    let py0 = y + h * 0.13;
    for i in 0..3 {
        let px = px0 + i as f32 * (pin_w + pin_gap);
        if px + pin_w <= x + w - cut - 0.5 {
            p.rect(px, py0, pin_w, pin_h, (pin_w * 0.35).min(1.5), hole);
        }
    }
}

/// Dim scrim + centered high-contrast badge drawn over an unplayable Home tile (`Missing` -> red `⊘`,
/// `Offline` -> orange TF/SD card icon, `MissingRuntime` -> orange `⊘`).
pub fn draw_unplayable_overlay(
    p: &mut Painter,
    x: f32,
    y: f32,
    s: f32,
    r: f32,
    kind: UnplayableOverlayKind,
) {
    // Subtle dark veil over the already-desaturated tile so the badge stays unmistakable on bright art.
    p.rect(x, y, s, s, r, alpha(BLACK, 0.30));
    let cx = x + s * 0.5;
    let cy = y + s * 0.5;
    let rad = (s * 0.24).clamp(19.0, 42.0);
    let accent = match kind {
        UnplayableOverlayKind::MissingAsset => rgb(RED),
        UnplayableOverlayKind::OfflineCard | UnplayableOverlayKind::MissingRuntime => rgb(ORANGE),
    };
    let disc = alpha(INK, 0.88);
    let rim = (rad * 0.09).clamp(1.8, 3.2);
    p.circle(cx, cy, rad + 2.0, disc);
    p.ring(cx, cy, rad - rim, rad, 0.0, 360.0, alpha(accent, 0.42));

    let icon_s = rad * 1.28;
    match kind {
        UnplayableOverlayKind::MissingAsset | UnplayableOverlayKind::MissingRuntime => {
            draw_prohibit_icon(p, cx, cy, icon_s, accent);
        }
        UnplayableOverlayKind::OfflineCard => {
            draw_sd_card_icon(p, cx, cy, icon_s * 0.96, accent, INK);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn equalizer(p: &Painter, x: f32, bottom: f32, w: f32, h: f32, bars: usize, beat: Option<f32>, c: Color) {
    const SPEED: [f32; 4] = [3.6, 5.4, 4.3, 6.2];
    const PHASE: [f32; 4] = [0.0, 1.9, 4.1, 2.7];
    const STILL: [f32; 4] = [0.42, 0.78, 0.56, 0.68];
    let bars = bars.clamp(1, 4);
    let bw = w / (bars as f32 * 1.65 - 0.65);
    for i in 0..bars {
        let level = match beat {
            Some(t) => 0.24 + 0.76 * (0.5 + 0.5 * (t * SPEED[i] + PHASE[i]).sin()),
            None => STILL[i],
        };
        let bh = (h * level).max(bw);
        p.rect(x + i as f32 * bw * 1.65, bottom - bh, bw, bh, bw * 0.4, c);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Home,
    Chip,
    Bag,
    Gear,
    Power,
    Wifi,
    Bluetooth,
    Cast,
    Mute,
    Sun,
    Speaker,
    Globe,
    Network,
    Terminal,
    Moon,
    Restart,
    Filter,
    Contrast,
    Printer,
    Gamepad,
    Battery,
    Storage,
    Person,
    Lock,
    Clock,
    Download,
    Package,
    Info,
    Star,
    Spark,
    Layers,
    Note,
    Bell,
    Search,
    Usb,
    Grid,
    List,
    Camera,
    Images,
}

impl Glyph {
    pub const fn phosphor(self) -> char {
        match self {
            Glyph::Home => '\u{e2c2}',
            Glyph::Chip => '\u{e610}',
            Glyph::Bag => '\u{e416}',
            Glyph::Gear => '\u{e272}',
            Glyph::Power => '\u{e3da}',
            Glyph::Wifi => '\u{e4ea}',
            Glyph::Bluetooth => '\u{e0da}',
            Glyph::Cast => '\u{e404}',
            Glyph::Mute => '\u{e45a}',
            Glyph::Sun => '\u{e472}',
            Glyph::Speaker => '\u{e44a}',
            Glyph::Globe => '\u{e288}',
            Glyph::Network => '\u{edde}',
            Glyph::Terminal => '\u{e47e}',
            Glyph::Moon => '\u{e330}',
            Glyph::Restart => '\u{e036}',
            Glyph::Filter => '\u{e266}',
            Glyph::Contrast => '\u{e18c}',
            Glyph::Printer => '\u{e3dc}',
            Glyph::Gamepad => '\u{e26e}',
            Glyph::Battery => PHOSPHOR_BATTERY_HIGH,
            Glyph::Storage => '\u{e29e}',
            Glyph::Person => '\u{e4c2}',
            Glyph::Lock => '\u{e2fa}',
            Glyph::Clock => '\u{e19a}',
            Glyph::Download => '\u{e20c}',
            Glyph::Package => '\u{e390}',
            Glyph::Info => '\u{e2ce}',
            Glyph::Star => '\u{e46a}',
            Glyph::Spark => '\u{e6a2}',
            Glyph::Layers => '\u{e466}',
            Glyph::Note => '\u{e340}',
            Glyph::Bell => '\u{e0ce}',
            Glyph::Search => '\u{e30c}',
            Glyph::Usb => '\u{e956}',
            Glyph::Grid => '\u{e464}',
            Glyph::List => '\u{e2f2}',
            Glyph::Camera => '\u{e10e}',
            Glyph::Images => '\u{e836}',
        }
    }

    pub const ALL: [Glyph; 39] = [
        Glyph::Home, Glyph::Chip, Glyph::Bag, Glyph::Gear, Glyph::Power, Glyph::Wifi,
        Glyph::Bluetooth, Glyph::Cast, Glyph::Mute, Glyph::Sun, Glyph::Speaker, Glyph::Globe,
        Glyph::Network, Glyph::Terminal, Glyph::Moon, Glyph::Restart, Glyph::Filter,
        Glyph::Contrast, Glyph::Printer, Glyph::Gamepad, Glyph::Battery, Glyph::Storage,
        Glyph::Person, Glyph::Lock, Glyph::Clock, Glyph::Download, Glyph::Package, Glyph::Info,
        Glyph::Star, Glyph::Spark, Glyph::Layers, Glyph::Note, Glyph::Bell, Glyph::Search,
        Glyph::Usb, Glyph::Grid, Glyph::List, Glyph::Camera, Glyph::Images,
    ];
}

pub const PHOSPHOR_BATTERY_CHARGING: char = '\u{e0ba}';
pub const PHOSPHOR_BATTERY_FULL: char = '\u{e0c0}';
pub const PHOSPHOR_BATTERY_HIGH: char = '\u{e0c2}';
pub const PHOSPHOR_BATTERY_LOW: char = '\u{e0c4}';
pub const PHOSPHOR_BATTERY_MEDIUM: char = '\u{e0c6}';
pub const PHOSPHOR_BATTERY_WARNING: char = '\u{e0c8}';
pub const PHOSPHOR_LIGHTNING: char = '\u{e2de}';

const EXTRA_PHOSPHOR: [char; 6] = [
    PHOSPHOR_BATTERY_CHARGING,
    PHOSPHOR_BATTERY_FULL,
    PHOSPHOR_BATTERY_LOW,
    PHOSPHOR_BATTERY_MEDIUM,
    PHOSPHOR_BATTERY_WARNING,
    PHOSPHOR_LIGHTNING,
];

pub fn phosphor_seed() -> String {
    Glyph::ALL.into_iter().map(Glyph::phosphor).chain(EXTRA_PHOSPHOR).collect()
}

#[allow(clippy::too_many_arguments)]
pub fn glyph(p: &mut Painter, g: Glyph, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    if p.fonts.has_phosphor() {
        p.phosphor(g.phosphor(), cx, cy, s * 1.28, Weight::Bold, c);
        return;
    }
    match g {
        Glyph::Note => note(p, cx, cy, s, c),
        Glyph::Bell => bell(p, cx, cy, s, c),
        Glyph::Search => search(p, cx, cy, s, c),
        Glyph::Usb => usb(p, cx, cy, s, c),
        Glyph::Grid => icons::grid(p, cx, cy, s * 0.9, c),
        Glyph::List => list_bullets(p, cx, cy, s, c),
        Glyph::Camera => {
            p.rect(cx - s * 0.42, cy - s * 0.24, s * 0.84, s * 0.56, s * 0.12, c);
            p.rect(cx - s * 0.16, cy - s * 0.36, s * 0.32, s * 0.16, s * 0.06, c);
            p.circle(cx, cy + s * 0.04, s * 0.18, hole);
            p.circle(cx, cy + s * 0.04, s * 0.10, c);
        }
        Glyph::Images => {
            p.rect(cx - s * 0.42, cy - s * 0.30, s * 0.84, s * 0.62, s * 0.10, c);
            p.rect(cx - s * 0.34, cy - s * 0.22, s * 0.68, s * 0.46, s * 0.05, hole);
            p.circle(cx - s * 0.16, cy - s * 0.08, s * 0.07, c);
            p.triangle(
                (cx - s * 0.28, cy + s * 0.20),
                (cx - s * 0.02, cy - s * 0.04),
                (cx + s * 0.22, cy + s * 0.20),
                c,
            );
        }
        Glyph::Printer => icons::printer(p, cx, cy, s, c, hole),
        Glyph::Gamepad => icons::gamepad(p, cx, cy, s * 1.05, c, hole),
        Glyph::Battery => {
            let h = s * 0.42;
            icons::battery(p, cx - h - s * 0.04, cy, h, 86, false, c, c);
        }
        Glyph::Storage => icons::storage(p, cx, cy, s, c, hole),
        Glyph::Person => icons::person(p, cx, cy, s, c),
        Glyph::Lock => icons::lock(p, cx, cy, s, c),
        Glyph::Clock => icons::clock(p, cx, cy, s, c),
        Glyph::Download => download(p, cx, cy, s, c),
        Glyph::Package => package(p, cx, cy, s, c),
        Glyph::Info => info(p, cx, cy, s, c),
        Glyph::Star => icons::star(p, cx, cy, s * 0.46, c),
        Glyph::Spark => spark(p, cx, cy, s, c),
        Glyph::Layers => layers(p, cx, cy, s, c, hole),
        Glyph::Home => home(p, cx, cy, s, c),
        Glyph::Chip => icons::chip(p, cx, cy, s * 0.92, c, hole),
        Glyph::Bag => icons::bag(p, cx, cy, s, c, hole),
        Glyph::Gear => icons::gear(p, cx, cy, s, c, hole),
        Glyph::Power => icons::power(p, cx, cy, s * 0.95, c),
        Glyph::Wifi => icons::wifi(p, cx, cy, s, 4, c, alpha(c, 0.3)),
        Glyph::Bluetooth => bluetooth(p, cx, cy, s, c),
        Glyph::Cast => cast(p, cx, cy, s, c),
        Glyph::Mute => {
            icons::speaker(p, cx - s * 0.12, cy, s * 0.9, c);
            let (x, k, t) = (cx + s * 0.30, s * 0.13, (s * 0.09).max(1.5));
            p.line(x - k, cy - k, x + k, cy + k, t, c);
            p.line(x - k, cy + k, x + k, cy - k, t, c);
        }
        Glyph::Sun => icons::sun(p, cx, cy, s, c),
        Glyph::Speaker => icons::speaker(p, cx, cy, s, c),
        Glyph::Globe => icons::globe(p, cx, cy, s, c),
        Glyph::Network => icons::network(p, cx, cy, s, c),
        Glyph::Terminal => icons::terminal(p, cx, cy, s, c, hole),
        Glyph::Moon => icons::moon(p, cx, cy, s, c, hole),
        Glyph::Restart => icons::restart(p, cx, cy, s, c),
        Glyph::Filter => funnel(p, cx, cy, s, c),
        Glyph::Contrast => {
            let r = s * 0.40;
            let t = (s * 0.09).max(1.5);
            p.ring(cx, cy, r - t, r, 0.0, 360.0, c);
            p.ring(cx, cy, 0.0, r - t * 0.5, 90.0, 270.0, c);
        }
    }
}

fn spark(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.14).max(1.8);
    let r = s * 0.36;
    p.line(cx - r, cy + s * 0.04, cx + r, cy + s * 0.04, t, c);
    p.line(cx, cy + s * 0.04 - r, cx, cy + s * 0.04 + r, t, c);
    let d = r * 0.42;
    p.line(cx - d, cy + s * 0.04 - d, cx + d, cy + s * 0.04 + d, t * 0.85, c);
    p.line(cx - d, cy + s * 0.04 + d, cx + d, cy + s * 0.04 - d, t * 0.85, c);
    p.circle(cx + s * 0.28, cy - s * 0.28, (s * 0.09).max(1.5), c);
}

fn layers(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    let (cw, ch) = (s * 0.44, s * 0.62);
    let r = (s * 0.09).max(1.5);
    p.rect(cx - s * 0.42, cy - ch * 0.42, cw * 0.72, ch * 0.84, r, alpha(c, 0.58));
    p.rect(cx + s * 0.42 - cw * 0.72, cy - ch * 0.42, cw * 0.72, ch * 0.84, r, alpha(c, 0.58));
    p.rect(cx - cw * 0.56 - 1.0, cy - ch * 0.5 - 1.0, cw * 1.12 + 2.0, ch + 2.0, r + 1.0, hole);
    p.rect(cx - cw * 0.56, cy - ch * 0.5, cw * 1.12, ch, r, c);
}

fn search(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.12).max(1.6);
    let r = s * 0.28;
    let (gx, gy) = (cx - s * 0.10, cy - s * 0.10);
    p.ring(gx, gy, r - t, r, 0.0, 360.0, c);
    let d = r * 0.72;
    p.line(gx + d, gy + d, cx + s * 0.36, cy + s * 0.36, t * 1.15, c);
}

fn usb(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.10).max(1.5);
    p.line(cx, cy - s * 0.36, cx, cy + s * 0.32, t, c);
    p.line(cx, cy - s * 0.40, cx - s * 0.13, cy - s * 0.22, t, c);
    p.line(cx, cy - s * 0.40, cx + s * 0.13, cy - s * 0.22, t, c);
    p.circle(cx, cy + s * 0.34, s * 0.10, c);
    p.line(cx, cy + s * 0.12, cx - s * 0.26, cy - s * 0.08, t, c);
    p.circle(cx - s * 0.26, cy - s * 0.12, s * 0.075, c);
    p.line(cx, cy + s * 0.04, cx + s * 0.26, cy - s * 0.16, t, c);
    p.rect(cx + s * 0.19, cy - s * 0.26, s * 0.14, s * 0.14, 1.5, c);
}

fn list_bullets(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.12).max(1.8);
    let r = (s * 0.08).max(1.5);
    let lx = cx - s * 0.34;
    let bx = cx - s * 0.14;
    let bw = s * 0.50;
    for dy in [-s * 0.26, 0.0, s * 0.26] {
        p.circle(lx, cy + dy, r, c);
        p.rect(bx, cy + dy - t * 0.5, bw, t, t * 0.5, c);
    }
}

fn bell(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let r = s * 0.25;
    p.circle(cx, cy - s * 0.34, s * 0.07, c);
    p.circle(cx, cy - s * 0.08, r, c);
    p.rect(cx - r, cy - s * 0.08, r * 2.0, s * 0.28, 0.0, c);
    let rim_h = (s * 0.11).max(1.8);
    p.rect(cx - s * 0.36, cy + s * 0.16, s * 0.72, rim_h, rim_h * 0.5, c);
    p.circle(cx, cy + s * 0.34, s * 0.09, c);
}

fn note(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.1).max(1.5);
    let r = s * 0.15;
    let (lx, rx) = (cx - s * 0.24, cx + s * 0.18);
    let (ly, ry) = (cy + s * 0.26, cy + s * 0.18);
    let (ty1, ty2) = (cy - s * 0.30, cy - s * 0.38);
    p.circle(lx, ly, r, c);
    p.circle(rx, ry, r, c);
    p.line(lx + r * 0.72, ly, lx + r * 0.72, ty1, t, c);
    p.line(rx + r * 0.72, ry, rx + r * 0.72, ty2, t, c);
    p.line(lx + r * 0.72, ty1, rx + r * 0.72, ty2, t * 1.4, c);
}

fn download(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.1).max(1.6);
    let tip = cy + s * 0.14;
    p.line(cx, cy - s * 0.40, cx, tip, t, c);
    p.line(cx - s * 0.22, tip - s * 0.22, cx, tip, t, c);
    p.line(cx + s * 0.22, tip - s * 0.22, cx, tip, t, c);
    p.rect(cx - s * 0.36, cy + s * 0.32, s * 0.72, t, t / 2.0, c);
}

fn package(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.095).max(1.5);
    let rx = s * 0.36;
    let ry = s * 0.20;
    let top = cy - s * 0.40;
    let mid = cy - s * 0.02;
    let bot = cy + s * 0.40;
    // Isometric parcel cube outline + top seam.
    p.line(cx, top, cx + rx, top + ry, t, c);
    p.line(cx, top, cx - rx, top + ry, t, c);
    p.line(cx - rx, top + ry, cx, mid, t, c);
    p.line(cx + rx, top + ry, cx, mid, t, c);
    p.line(cx - rx, top + ry, cx - rx, bot - ry, t, c);
    p.line(cx + rx, top + ry, cx + rx, bot - ry, t, c);
    p.line(cx - rx, bot - ry, cx, bot, t, c);
    p.line(cx + rx, bot - ry, cx, bot, t, c);
    p.line(cx, mid, cx, bot, t, c);
}

fn info(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let r = s * 0.42;
    let t = (s * 0.09).max(1.5);
    p.ring(cx, cy, r - t, r, 0.0, 360.0, c);
    p.circle(cx, cy - s * 0.17, t * 0.8, c);
    p.rect(cx - t / 2.0, cy - s * 0.06, t, s * 0.28, t / 2.0, c);
}

fn funnel(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.1).max(1.6);
    let (l, r, top, neck) = (cx - s * 0.40, cx + s * 0.40, cy - s * 0.32, cy + s * 0.06);
    p.line(l, top, r, top, t, c);
    p.line(l, top, cx - s * 0.08, neck, t, c);
    p.line(r, top, cx + s * 0.08, neck, t, c);
    p.line(cx - s * 0.08, neck, cx - s * 0.08, cy + s * 0.38, t, c);
    p.line(cx + s * 0.08, neck, cx + s * 0.08, cy + s * 0.26, t, c);
}

fn home(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.11).max(1.6);
    let (l, r, top, eave, base) = (cx - s * 0.36, cx + s * 0.36, cy - s * 0.40, cy - s * 0.04, cy + s * 0.38);
    p.line(l - t * 0.3, eave + t * 0.3, cx, top, t, c);
    p.line(cx, top, r + t * 0.3, eave + t * 0.3, t, c);
    let (bx, bw) = (cx - s * 0.26, s * 0.52);
    p.rect(bx, eave - t * 0.2, t, base - eave + t * 0.2, t * 0.4, c);
    p.rect(bx + bw - t, eave - t * 0.2, t, base - eave + t * 0.2, t * 0.4, c);
    p.rect(bx, base - t, bw, t, t * 0.4, c);
    p.rect(cx - s * 0.07, cy + s * 0.10, s * 0.14, base - cy - s * 0.10, s * 0.04, c);
}

fn bluetooth(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.09).max(1.5);
    let (top, bottom) = (cy - s * 0.42, cy + s * 0.42);
    let (rx, lx) = (cx + s * 0.22, cx - s * 0.22);
    p.line(cx, top, cx, bottom, t, c);
    p.line(cx, top, rx, cy - s * 0.21, t, c);
    p.line(rx, cy - s * 0.21, lx, cy + s * 0.2, t, c);
    p.line(cx, bottom, rx, cy + s * 0.21, t, c);
    p.line(rx, cy + s * 0.21, lx, cy - s * 0.2, t, c);
}

fn cast(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.09).max(1.5);
    let (w, h) = (s * 0.92, s * 0.66);
    let (x, y) = (cx - w / 2.0, cy - h / 2.0);
    p.line(x + w * 0.42, y, x + w, y, t, c);
    p.line(x + w, y, x + w, y + h, t, c);
    p.line(x + w, y + h, x + w * 0.62, y + h, t, c);
    p.line(x, y + h * 0.36, x, y, t, c);
    p.line(x, y, x + w * 0.42, y, t, c);
    let (ox, oy) = (x, y + h);
    p.circle(ox + t * 0.6, oy - t * 0.6, t * 0.9, c);
    p.ring(ox, oy, s * 0.24, s * 0.24 + t, 270.0, 360.0, c);
    p.ring(ox, oy, s * 0.44, s * 0.44 + t, 270.0, 360.0, c);
}

/// Lazy GPU texture cache for the embedded platform covers (rounded RGBA) and blurred backdrops.
///
/// Decoding a cover (JPEG, resize, RGBA) takes 10–20 ms on a Cortex-A35, so a
/// worker thread decodes every platform image, the visible ones first, and the
/// UI thread only uploads finished pixels, at most `budget` textures a frame.
#[derive(Default)]
pub struct PlatformArt {
    icons: Vec<Option<Texture2D>>,
    backdrops: Vec<Option<Texture2D>>,
    pending: bool,
    /// Whether the decoding worker was started.
    started: bool,
    /// Decoded images from the worker while it runs: `(is_icon, platform index, pixels)`.
    decoded: Option<std::sync::mpsc::Receiver<(bool, usize, Option<DecodedImage>)>>,
    /// Decoded images waiting for their upload.
    ready: Vec<(bool, usize, Option<DecodedImage>)>,
    /// How many images the worker has yet to send.
    outstanding: usize,
}

/// CPU pixels of a decoded platform image, ready to upload.
pub struct DecodedImage {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    format: i32,
    /// Failed uploads so far; an upload is tried [`UPLOAD_ATTEMPTS`] times.
    attempts: u8,
}

const UPLOAD_ATTEMPTS: u8 = 3;

impl PlatformArt {
    /// Starts decoding every platform image on a worker thread (once), in this
    /// order: the given icons, the given backdrops, then the rest.
    pub fn prefetch(&mut self, icons: &[usize], backdrops: &[usize]) {
        if self.started {
            return;
        }
        self.started = true;
        if self.icons.len() != PLATFORM_ART_COUNT {
            self.icons = vec![None; PLATFORM_ART_COUNT];
            self.backdrops = vec![None; PLATFORM_ART_COUNT];
        }
        let mut order: Vec<(bool, usize)> = Vec::with_capacity(PLATFORM_ART_COUNT * 2);
        let mut push = |icon: bool, i: usize| {
            if i < PLATFORM_ART_COUNT && !order.contains(&(icon, i)) {
                order.push((icon, i));
            }
        };
        icons.iter().for_each(|&i| push(true, i));
        backdrops.iter().for_each(|&i| push(false, i));
        (0..PLATFORM_ART_COUNT).for_each(|i| push(true, i));
        (0..PLATFORM_ART_COUNT).for_each(|i| push(false, i));
        order.retain(|&(icon, i)| if icon { self.icons[i].is_none() } else { self.backdrops[i].is_none() });
        let (tx, rx) = std::sync::mpsc::channel();
        let count = order.len();
        let spawned = std::thread::Builder::new().name("platform-art".into()).spawn(move || {
            for (icon, i) in order {
                let Some(pl) = platform_art_spec(i) else { continue };
                let image = if icon { decode_mem(".jpg", pl.icon, true) } else { decode_mem(".png", pl.backdrop, false) };
                if tx.send((icon, i, image)).is_err() {
                    return;
                }
            }
        });
        if spawned.is_ok() {
            self.decoded = Some(rx);
            self.outstanding = count;
        }
    }

    /// Uploads decoded platform icons and backdrops, the visible ones first, at
    /// most `budget` textures per frame. Decoding happens on the worker that
    /// [`Self::prefetch`] starts; this starts it if needed.
    pub fn ensure_visible(&mut self, icons: &[usize], backdrops: &[usize], budget: usize) {
        self.pending = false;
        if !unsafe { ffi::IsWindowReady() } {
            return;
        }
        self.prefetch(icons, backdrops);
        if let Some(rx) = &self.decoded {
            loop {
                match rx.try_recv() {
                    Ok(item) => {
                        self.outstanding = self.outstanding.saturating_sub(1);
                        self.ready.push(item);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.outstanding = 0;
                        break;
                    }
                }
            }
            if self.outstanding == 0 {
                self.decoded = None;
            }
        }
        let wanted = |icon: bool, i: usize| if icon { icons.contains(&i) } else { backdrops.contains(&i) };
        // Visible images first, in arrival order.
        self.ready.sort_by_key(|&(icon, i, _)| !wanted(icon, i));
        let mut loaded = 0usize;
        // Failed uploads, tried again on a later frame.
        let mut retry = Vec::new();
        while loaded < budget && !self.ready.is_empty() {
            let (icon, i, image) = self.ready.remove(0);
            let slot = if icon { &mut self.icons[i] } else { &mut self.backdrops[i] };
            if slot.is_some() {
                continue;
            }
            loaded += 1;
            // An embedded image that does not decode never will: its slot stays empty.
            let Some(mut image) = image else {
                *slot = Some(EMPTY_TEXTURE);
                continue;
            };
            match image.upload() {
                Some(tex) => *slot = Some(tex),
                None if image.attempts < UPLOAD_ATTEMPTS => retry.push((icon, i, Some(image))),
                None => *slot = Some(EMPTY_TEXTURE),
            }
        }
        self.ready.append(&mut retry);
        let missing = icons.iter().any(|&i| i < self.icons.len() && self.icons[i].is_none())
            || backdrops.iter().any(|&i| i < self.backdrops.len() && self.backdrops[i].is_none());
        self.pending = missing && (self.outstanding > 0 || !self.ready.is_empty());
    }

    pub fn has_pending(&self) -> bool {
        self.pending
    }

    pub fn clear_pending(&mut self) {
        self.pending = false;
    }

    pub fn icon(&self, idx: usize) -> Option<Texture2D> {
        self.icons.get(idx).copied().flatten().filter(|t| t.id != 0)
    }

    pub fn backdrop(&self, idx: usize) -> Option<Texture2D> {
        self.backdrops.get(idx).copied().flatten().filter(|t| t.id != 0)
    }
}

impl Drop for PlatformArt {
    fn drop(&mut self) {
        if !unsafe { ffi::IsWindowReady() } {
            return;
        }
        for t in self.icons.drain(..).chain(self.backdrops.drain(..)).flatten() {
            if t.id != 0 {
                unsafe { ffi::UnloadTexture(t) };
            }
        }
    }
}

const PLATFORM_ART_COUNT: usize = PLATFORMS.len();

pub fn platform_art_spec(index: usize) -> Option<&'static crate::assets::PlatformSpec> {
    PLATFORMS.get(index)
}
fn decode_mem(ext: &str, bytes: &[u8], square_icon: bool) -> Option<DecodedImage> {
    let cext = CString::new(ext).ok()?;
    unsafe {
        let mut img = ffi::LoadImageFromMemory(cext.as_ptr(), bytes.as_ptr(), bytes.len() as i32);
        if !ffi::IsImageValid(img) {
            return None;
        }
        if square_icon {
            let side = img.width.min(img.height).clamp(128, 256);
            if img.width != side || img.height != side {
                ffi::ImageResize(&mut img, side, side);
            }
            let rgba = ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32;
            ffi::ImageFormat(&mut img, rgba);
        }
        let len = ffi::GetPixelDataSize(img.width, img.height, img.format).max(0) as usize;
        let pixels = if len > 0 && !img.data.is_null() {
            std::slice::from_raw_parts(img.data.cast::<u8>(), len).to_vec()
        } else {
            Vec::new()
        };
        let decoded = DecodedImage { pixels, width: img.width, height: img.height, format: img.format, attempts: 0 };
        ffi::UnloadImage(img);
        (!decoded.pixels.is_empty()).then_some(decoded)
    }
}

const EMPTY_TEXTURE: Texture2D = Texture2D { id: 0, width: 0, height: 0, mipmaps: 0, format: 0 };

impl DecodedImage {
    /// Uploads the pixels, keeping them for another try if the upload fails.
    fn upload(&mut self) -> Option<Texture2D> {
        let image = ffi::Image {
            data: self.pixels.as_mut_ptr().cast(),
            width: self.width,
            height: self.height,
            mipmaps: 1,
            format: self.format,
        };
        unsafe {
            let tex = ffi::LoadTextureFromImage(image);
            if tex.id != 0 {
                ffi::SetTextureFilter(tex, ffi::TextureFilter::TEXTURE_FILTER_BILINEAR as i32);
                ffi::SetTextureWrap(tex, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
                Some(tex)
            } else {
                self.attempts = self.attempts.saturating_add(1);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PlatformArt;

    #[test]
    fn platform_art_clear_pending_resets_idle_gate() {
        let mut art = PlatformArt::default();
        art.pending = true;
        assert!(art.has_pending());
        art.clear_pending();
        assert!(!art.has_pending());
    }
}
