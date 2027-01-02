//! Draws the FN system menu into a premultiplied ARGB canvas the size of the
//! screen, on the CPU: the overlay plane has no GPU.
//!
//! The menu is a sheet along the right edge of the screen, as tall as the
//! screen, in the Launcher's colours: rayui's dark or light scheme as the theme
//! setting chooses, and kids mode's greener pair. It is laid out in logical
//! pixels scaled by min(w / 640, h / 480): 300 wide and 10 from the edges, so
//! the left half or more of the game stays in sight under a scrim that darkens
//! towards the sheet. Top to bottom it has the app in front and the status, the
//! app's actions, the session, the download, a card of levels, and, kept at the
//! bottom, the power actions and the button hints. Restart and Power Off ask
//! first in the same sheet, starting on Cancel.
//!
//! The scrim, the sheet with its shadow and its dividers change only with the
//! screen, the colours and the rows, so they are drawn once and copied under
//! every frame; the rows, text and icons go on top, filling rounded rectangles
//! a row span at a time and evaluating the SDF only near their edges. Nothing
//! is blurred.
//!
//! Text and Phosphor icons come from the Runtime's Gizlet Sans
//! (`$GIZLET_FONT_DIR`), memory-mapped once and rasterized by raylib's
//! `LoadFontData` into a glyph cache. Without the fonts the menu draws
//! everything but its text and icons. Covers are decoded with raylib, cropped
//! to a square, resized to the art size and cached by path and mtime.

// Only the Gizlet OS service draws the menu; desktop builds compile it for its tests.
#![cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]

use super::menu::{Button, Context, Menu, NowPlaying, Power, Row, SwapTile, Update};
use gizlet_device::osd::{sd_round_rect, Canvas};
use rayui::ffi;
use rayui::theme::ColorScheme;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// ---------------------------------------------------------------------------
// Look, in logical pixels
// ---------------------------------------------------------------------------

const LOGICAL_W: f32 = 640.0;
const LOGICAL_H: f32 = 480.0;
/// The sheet: this wide and at least this far from the screen's edges.
const SHEET_W: f32 = 300.0;
const SHEET_M: f32 = 10.0;
/// The shortest sheet, which leaves the question to restart or power off its room.
const SHEET_MIN_H: f32 = 360.0;
const SHEET_R: f32 = 18.0;
/// Between the sheet's edge or a divider and what is inside.
const PAD: f32 = 8.0;
const HEAD_H: f32 = 40.0;
const FOOT_H: f32 = 28.0;
/// Between the groups: the actions, the session, the download and the levels.
const GAP: f32 = 6.0;
const ROW_H: f32 = 30.0;
const ROW_R: f32 = 9.0;
const ROW_PAD: f32 = 8.0;
/// The rounded square behind an action's icon.
const BADGE: f32 = 22.0;
const BADGE_R: f32 = 6.0;
const ICON_EM: f32 = 14.0;
const LABEL_X: f32 = ROW_PAD + BADGE + 9.0;
const CARD_R: f32 = 12.0;
/// The session: a cover, two lines and its buttons.
const NP_H: f32 = 66.0;
const ART: f32 = 50.0;
const ART_R: f32 = 10.0;
const ART_ICON_EM: f32 = 22.0;
const NP_TEXT_X: f32 = ROW_PAD + ART + 10.0;
const BUTTON_Y: f32 = 38.0;
const BUTTON_W: f32 = 28.0;
const BUTTON_H: f32 = 22.0;
const BUTTON_R: f32 = 6.0;
const BUTTON_PAD: f32 = 7.0;
const BUTTON_GAP: f32 = 4.0;
const BUTTON_EM: f32 = 13.0;
/// The download: two lines over a thin progress track.
const DOWNLOAD_H: f32 = 48.0;
const DL_PAD: f32 = 9.0;
const DL_BAR_Y: f32 = 38.0;
const DL_BAR_H: f32 = 4.0;
/// The levels' card, around its slider rows.
const CARD_PAD: f32 = 3.0;
const SLIDER_H: f32 = 28.0;
const SLIDER_R: f32 = 8.0;
const SLIDER_ICON_X: f32 = 14.0;
const SLIDER_LABEL_X: f32 = 28.0;
const LABEL_W_ZH: f32 = 52.0;
const LABEL_W_EN: f32 = 66.0;
const VALUE_W: f32 = 34.0;
const BAR_H: f32 = 6.0;
const KNOB: f32 = 12.0;
/// The power row, at the bottom of the sheet.
const POWER_H: f32 = 40.0;
/// From the last row to the power row: a gap, the divider and a gap.
const POWER_ABOVE: f32 = 15.0;
const POWER_GAP: f32 = 6.0;
const POWER_R: f32 = 10.0;
const POWER_EM: f32 = 15.0;
const RING_W: f32 = 2.0;
const KEYCAP_H: f32 = 14.0;
const KEYCAP_PAD: f32 = 4.5;
const KEYCAP_R: f32 = 4.0;
const HINT_GAP: f32 = 12.0;
/// The question before restarting or powering off.
const ASK_ICON: f32 = 46.0;
const ASK_ICON_R: f32 = 14.0;
const NOTE_LINE: f32 = 16.0;
const NOTE_PAD_Y: f32 = 5.0;
const ASK_BUTTON_H: f32 = 36.0;
/// The sheet's drop shadow: small and soft, drawn once into the base.
const SHADOW_Y: f32 = 6.0;
const SHADOW_BLUR: f32 = 24.0;

/// A colour with straight alpha, `0xAARRGGBB`.
type Paint = u32;

const fn opaque(c: ffi::Color) -> Paint {
    0xff00_0000 | ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32)
}

const fn with_alpha(c: ffi::Color, a: u32) -> Paint {
    (a << 24) | ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32)
}

/// The menu's colours, after the Launcher's.
#[derive(Debug, PartialEq, Eq)]
struct Palette {
    /// The scrim at the screen's left edge and beside the sheet.
    scrim_far: Paint,
    scrim_near: Paint,
    /// How dark the sheet's shadow is at its darkest, 0–255.
    shadow: u32,
    sheet: Paint,
    rim: Paint,
    divider: Paint,
    /// Cards, idle power actions and badges; keys and buttons are stronger.
    well: Paint,
    well_strong: Paint,
    text: Paint,
    dim: Paint,
    faint: Paint,
    primary: Paint,
    primary_soft: Paint,
    on_primary: Paint,
    /// Text in the primary hue: 回主页，继续播放 and the launcher badge.
    accent: Paint,
    focus: Paint,
    /// Outer keyline around focused rows on light palettes (`0` on dark).
    focus_keyline: Paint,
    focus_fill: Paint,
    track: Paint,
    muted: Paint,
    knob: Paint,
    sleep: Paint,
    restart: Paint,
    power_off: Paint,
    success: Paint,
    warning: Paint,
    key: Paint,
    key_text: Paint,
    tile: Paint,
    tile_icon: Paint,
}

const DARK_SCHEME: ColorScheme = ColorScheme::dark();
const LIGHT_SCHEME: ColorScheme = ColorScheme::light();

/// rayui's `ColorScheme::dark()`.
const DARK: Palette = Palette {
    scrim_far: 0x5c06_080c,
    scrim_near: 0xa306_080c,
    shadow: 115,
    sheet: 0xf71e_222a,
    rim: 0x1fff_ffff,
    divider: 0x17ff_ffff,
    well: 0x10ff_ffff,
    well_strong: 0x1cff_ffff,
    text: opaque(DARK_SCHEME.on_surface),
    dim: opaque(DARK_SCHEME.on_surface_variant),
    faint: opaque(DARK_SCHEME.faint),
    primary: opaque(DARK_SCHEME.primary),
    primary_soft: with_alpha(DARK_SCHEME.primary, 0x29),
    on_primary: opaque(DARK_SCHEME.on_primary),
    accent: 0xff8f_d6ff,
    focus: opaque(DARK_SCHEME.focus),
    focus_keyline: 0,
    focus_fill: with_alpha(DARK_SCHEME.focus, 0x21),
    track: 0x29ff_ffff,
    muted: opaque(DARK_SCHEME.faint),
    knob: 0xffff_ffff,
    sleep: 0xff8c_8ff5,
    restart: 0xfff0_a840,
    power_off: opaque(DARK_SCHEME.error),
    success: opaque(DARK_SCHEME.success),
    warning: opaque(DARK_SCHEME.warning),
    key: 0x1fff_ffff,
    key_text: 0xffe8_ecf2,
    tile: 0xff2e_3e56,
    tile_icon: 0xffd7_e5f8,
};

/// rayui's `ColorScheme::light()`, the Launcher's default.
const LIGHT: Palette = Palette {
    scrim_far: 0x3314_1820,
    scrim_near: 0x6b14_1820,
    shadow: 60,
    sheet: 0xf8f9_fafc,
    rim: 0x241a_1d23,
    divider: 0x171a_1d23,
    well: 0x0e1a_1d23,
    well_strong: 0x1a1a_1d23,
    text: opaque(LIGHT_SCHEME.on_surface),
    dim: opaque(LIGHT_SCHEME.on_surface_variant),
    faint: opaque(LIGHT_SCHEME.faint),
    primary: opaque(LIGHT_SCHEME.primary),
    primary_soft: with_alpha(LIGHT_SCHEME.primary, 0x1f),
    on_primary: opaque(LIGHT_SCHEME.on_primary),
    accent: opaque(LIGHT_SCHEME.primary),
    focus: opaque(LIGHT_SCHEME.focus),
    focus_keyline: opaque(LIGHT_SCHEME.focus_keyline),
    focus_fill: with_alpha(LIGHT_SCHEME.focus, 0x28),
    track: 0x261a_1d23,
    muted: opaque(LIGHT_SCHEME.faint),
    knob: 0xffff_ffff,
    sleep: 0xff56_5bc8,
    restart: 0xffc4_7612,
    power_off: opaque(LIGHT_SCHEME.error),
    success: opaque(LIGHT_SCHEME.success),
    warning: opaque(LIGHT_SCHEME.warning),
    key: 0x191a_1d23,
    key_text: 0xff26_2b35,
    tile: 0xffdb_e6f4,
    tile_icon: 0xff27_4a75,
};

/// Kids mode's dark colours (`theme.rs`).
const KIDS_DARK: Palette = Palette {
    scrim_far: 0x5c08_1618,
    scrim_near: 0xa308_1618,
    sheet: 0xf71b_3f43,
    rim: 0x3d68_dfc3,
    divider: 0x2668_dfc3,
    well: 0x1768_dfc3,
    well_strong: 0x2968_dfc3,
    primary: 0xff68_dfc3,
    primary_soft: 0x3368_dfc3,
    on_primary: 0xff0b_2426,
    accent: 0xffac_eddc,
    warning: 0xffff_bb70,
    tile: 0xff30_5b5d,
    tile_icon: 0xffac_eddc,
    ..DARK
};

/// Kids mode's light colours (`theme.rs`).
const KIDS_LIGHT: Palette = Palette {
    scrim_far: 0x3310_2c26,
    scrim_near: 0x6b10_2c26,
    sheet: 0xf8f4_fcf8,
    rim: 0x3808_7b6c,
    divider: 0x1f08_7b6c,
    well: 0x1308_7b6c,
    well_strong: 0x2108_7b6c,
    primary: 0xff08_7b6c,
    primary_soft: 0x2108_7b6c,
    on_primary: 0xffff_ffff,
    accent: 0xff06_6357,
    warning: 0xffb9_5d16,
    tile: 0xffe3_f6ed,
    tile_icon: 0xff08_7b6c,
    ..LIGHT
};

/// The colours for CTX, and a number that tells them apart for the base cache.
fn palette(ctx: &Context) -> (u8, &'static Palette) {
    match (ctx.kids, ctx.dark) {
        (false, true) => (0, &DARK),
        (false, false) => (1, &LIGHT),
        (true, true) => (2, &KIDS_DARK),
        (true, false) => (3, &KIDS_LIGHT),
    }
}

/// C with its alpha replaced by A (0–255).
const fn tint(c: Paint, a: u32) -> Paint {
    (a << 24) | (c & 0x00ff_ffff)
}

/// Dark or white text, whichever reads on C.
fn ink_on(c: Paint) -> Paint {
    let (r, g, b) = ((c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
    if 299 * r + 587 * g + 114 * b > 150_000 { 0xff10_141a } else { 0xffff_ffff }
}

/// Phosphor icons in Gizlet Sans.
mod icon {
    pub const PLAY: char = '\u{e3d0}';
    pub const PAUSE: char = '\u{e39e}';
    pub const SKIP_BACK: char = '\u{e5a4}';
    pub const SKIP_FORWARD: char = '\u{e5a6}';
    pub const STOP: char = '\u{e46c}';
    pub const HOUSE: char = '\u{e2c2}';
    pub const CAMERA: char = '\u{e10e}';
    pub const GAMEPAD: char = '\u{e26e}';
    pub const X: char = '\u{e4f6}';
    pub const SPEAKER_HIGH: char = '\u{e44a}';
    pub const SPEAKER_X: char = '\u{e45c}';
    pub const SUN: char = '\u{e472}';
    pub const MUSIC_NOTE: char = '\u{e33c}';
    pub const ARROW_SQUARE_OUT: char = '\u{e5de}';
    pub const MOON: char = '\u{e330}';
    pub const RESTART: char = '\u{e036}';
    pub const POWER: char = '\u{e3da}';
    pub const BATTERY_CHARGING: char = '\u{e0ba}';
    pub const BATTERY_FULL: char = '\u{e0c0}';
    pub const BATTERY_HIGH: char = '\u{e0c2}';
    pub const BATTERY_LOW: char = '\u{e0c4}';
    pub const BATTERY_MEDIUM: char = '\u{e0c6}';
    pub const BATTERY_WARNING: char = '\u{e0c8}';
}

/// Gizlet Sans centres capitals and Han characters about 0.375 em above the
/// baseline, and its Phosphor icons 0.437 em above it (as rayui does).
const TEXT_MIDLINE: f32 = 0.375;
const ICON_MIDLINE: f32 = 0.437;
const ELLIPSIS: char = '…';
/// Caches stop growing here and start again (titles change, CJK has many glyphs).
const GLYPH_CACHE_MAX: usize = 4096;
const ART_CACHE_MAX: usize = 8;
/// Covers above this many pixels are not decoded.
const ART_PIXELS_MAX: u64 = 4096 * 4096;
const ART_BYTES_MAX: u64 = 8 << 20;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// An axis-aligned rectangle in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    fn w(&self) -> f32 {
        self.x1 - self.x0
    }

    fn h(&self) -> f32 {
        self.y1 - self.y0
    }

    fn cx(&self) -> f32 {
        (self.x0 + self.x1) * 0.5
    }

    fn cy(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }
}

/// Logical pixels to screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    s: f32,
}

impl Frame {
    fn new(w: u32, h: u32) -> Frame {
        Frame { s: (w as f32 / LOGICAL_W).min(h as f32 / LOGICAL_H) }
    }

    /// A logical rectangle, with its edges on whole pixels.
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            x0: (x * self.s).round(),
            y0: (y * self.s).round(),
            x1: ((x + w) * self.s).round(),
            y1: ((y + h) * self.s).round(),
        }
    }

    /// A 1 logical px line, at least one pixel thick.
    fn line(&self, x: f32, y: f32, w: f32) -> Rect {
        let mut r = self.rect(x, y, w, 1.0);
        r.y1 = r.y0 + self.s.round().max(1.0);
        r
    }

    fn y(&self, y: f32) -> f32 {
        y * self.s
    }
}

/// Where the menu's parts go on a screen, in pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Screen pixels per logical pixel.
    pub scale: f32,
    pub sheet: Rect,
    /// The header's text box: the title starts at its left, the status ends at its right.
    pub head: Rect,
    pub head_line: Rect,
    /// Between the header and the footer: the rows, or the question to restart or power off.
    pub body: Rect,
    /// Each row's box: what the focus fills and rings. The power row is the strip of its actions.
    pub rows: Vec<(Row, Rect)>,
    /// The card behind the level rows.
    pub levels: Rect,
    /// The divider above the power row, with one.
    pub power_line: Option<Rect>,
    pub foot_line: Rect,
    /// The vertical centre of the footer's hints.
    pub foot_cy: f32,
}

/// The groups rows come in, a gap apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Actions,
    Session,
    Download,
    Levels,
}

fn group(row: Row) -> Group {
    match row {
        Row::Continue | Row::Screenshot | Row::Home | Row::Exit | Row::ReturnHome | Row::AppSwap | Row::DpadStick | Row::Power => Group::Actions,
        Row::NowPlaying => Group::Session,
        Row::Download => Group::Download,
        Row::Volume | Row::Brightness | Row::MusicVolume => Group::Levels,
    }
}

fn layout_rows(rows: &[Row], row_h: f32, slider_h: f32, gap: f32) -> (Vec<(Row, f32, f32, f32)>, Option<(f32, f32)>, f32) {
    let mut y = 0.0;
    let mut last = None;
    let mut levels: Option<(f32, f32)> = None;
    let mut placed: Vec<(Row, f32, f32, f32)> = Vec::with_capacity(rows.len());
    for &row in rows.iter().filter(|&&r| r != Row::Power) {
        let g = group(row);
        if last.is_some_and(|l| l != g) {
            if last == Some(Group::Levels) {
                y += CARD_PAD;
            }
            y += gap;
        }
        if g == Group::Levels {
            let top = *levels.get_or_insert_with(|| {
                y += CARD_PAD;
                (y - CARD_PAD, 0.0)
            });
            placed.push((row, CARD_PAD, y, slider_h));
            y += slider_h;
            levels = Some((top.0, y + CARD_PAD));
        } else {
            let h = match row {
                Row::NowPlaying => NP_H,
                Row::Download => DOWNLOAD_H,
                _ => row_h,
            };
            placed.push((row, 0.0, y, h));
            y += h;
        }
        last = Some(g);
    }
    if last == Some(Group::Levels) {
        y += CARD_PAD;
    }
    (placed, levels, y)
}

impl Layout {
    /// Lays out ROWS on a W×H screen.
    pub fn new(rows: &[Row], w: u32, h: u32) -> Layout {
        let f = Frame::new(w, h);
        let (lw, lh) = (w as f32 / f.s, h as f32 / f.s);
        let power = rows.contains(&Row::Power);
        let max_sh = lh - 2.0 * SHEET_M;

        let (mut placed, mut levels, mut y) = layout_rows(rows, ROW_H, SLIDER_H, GAP);
        let mut pad = PAD;
        let mut power_above = POWER_ABOVE;
        let mut power_h = POWER_H;
        // As tall as what it holds (but room for the question), centred on the right edge.
        let mut content = HEAD_H + 1.0 + pad + y + if power { power_above + power_h } else { 0.0 } + pad + FOOT_H;
        // When every optional row is present at once on 480p / 320p displays, smoothly compress
        // only the flexible row heights and vertical gaps so cards never clip or hit the power row.
        if content > max_sh {
            let fixed_rows: f32 = placed
                .iter()
                .filter_map(|&(row, _, _, rh)| matches!(row, Row::NowPlaying | Row::Download).then_some(rh))
                .sum();
            let fixed_card = if levels.is_some() { 2.0 * CARD_PAD } else { 0.0 };
            let fixed = HEAD_H + 1.0 + FOOT_H + fixed_rows + fixed_card;
            let flex = (content - fixed).max(1.0);
            let k = ((max_sh - fixed).max(0.0) / flex).clamp(0.65, 1.0);
            pad = PAD * k;
            power_above = POWER_ABOVE * k;
            power_h = POWER_H * k;
            (placed, levels, y) = layout_rows(rows, ROW_H * k, SLIDER_H * k, GAP * k);
            content = HEAD_H + 1.0 + pad + y + if power { power_above + power_h } else { 0.0 } + pad + FOOT_H;
        }

        let sh = content.max(SHEET_MIN_H).min(max_sh);
        let (sx, sy) = (lw - SHEET_M - SHEET_W, (lh - sh) * 0.5);
        let (cx, cw) = (sx + PAD, SHEET_W - 2.0 * PAD);
        let top = sy + HEAD_H + 1.0 + pad;
        let bottom = sy + sh - FOOT_H - pad;
        let power_div = ((power_above - 1.0) * 0.5).max(2.0);

        let mut rects: Vec<(Row, Rect)> =
            placed.into_iter().map(|(row, inset, y, h)| (row, f.rect(cx + inset, top + y, cw - 2.0 * inset, h))).collect();
        let levels = levels.map_or_else(Rect::default, |(t, b)| f.rect(cx, top + t, cw, b - t));
        let power_line = power.then(|| {
            rects.push((Row::Power, f.rect(cx, bottom - power_h, cw, power_h)));
            f.line(cx, bottom - power_h - power_div, cw)
        });
        Layout {
            scale: f.s,
            sheet: f.rect(sx, sy, SHEET_W, sh),
            head: f.rect(cx + 4.0, sy + 7.0, cw - 8.0, 26.0),
            head_line: f.line(cx, sy + HEAD_H, cw),
            body: f.rect(cx, top, cw, bottom - top),
            rows: rects,
            levels,
            power_line,
            foot_line: f.line(cx, sy + sh - FOOT_H, cw),
            foot_cy: f.y(sy + sh - FOOT_H * 0.5 + 0.5),
        }
    }
}

// ---------------------------------------------------------------------------
// The renderer
// ---------------------------------------------------------------------------

/// Keeps what drawing needs across frames: rasterized glyphs, decoded covers.
#[derive(Default)]
pub struct Renderer {
    fonts: Option<Fonts>,
    glyphs: HashMap<(Weight, u16, u32), Glyph>,
    /// Decoded covers and icons by path, mtime and size; none when they did not decode.
    art: HashMap<ArtKey, Option<Bitmap>>,
    /// The scrim, the shadowed sheet and its dividers for the last layout and colours.
    base: Option<Base>,
    decodes: u32,
}

impl Renderer {
    pub fn new() -> Renderer {
        let dir = std::env::var_os("GIZLET_FONT_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
        Renderer::with_fonts(dir.as_deref())
    }

    /// A renderer with Gizlet Sans from DIR (none: draw no text).
    pub fn with_fonts(dir: Option<&Path>) -> Renderer {
        Renderer { fonts: dir.and_then(Fonts::load), ..Renderer::default() }
    }

    /// Whether text and icons draw.
    pub fn has_fonts(&self) -> bool {
        self.fonts.is_some()
    }

    /// Renders a Switch-style top hardware OSD toast capsule (e.g. "Screenshot saved")
    /// sized to `layout.win_w × layout.win_h` so `OsdController::show_toast` can animate it
    /// cleanly on both full-screen OSD and legacy 448×128 kernels.
    pub fn screenshot_toast(
        &mut self,
        layout: &gizlet_device::osd::Layout,
        dark: bool,
        kids: bool,
        title: &str,
        subtitle: Option<&str>,
        ok: bool,
    ) -> Canvas {
        let mut canvas = Canvas::new(layout.win_w, layout.win_h);
        let pal = match (kids, dark) {
            (false, true) => &DARK,
            (false, false) => &LIGHT,
            (true, true) => &KIDS_DARK,
            (true, false) => &KIDS_LIGHT,
        };
        let s = layout.scale;
        let rect = Rect {
            x0: layout.pill_x,
            y0: layout.pill_y,
            x1: layout.pill_x + layout.pill_w,
            y1: layout.pill_y + layout.pill_h,
        };
        let r = rect.h() * 0.5;
        // Soft drop shadow + themed capsule body + 1 px rim.
        let shadow_rect = Rect {
            x0: rect.x0,
            y0: rect.y0 + 3.0 * s,
            x1: rect.x1,
            y1: rect.y1 + 3.0 * s,
        };
        fill_rrect(&mut canvas, shadow_rect, r, tint(0x0000_0000, pal.shadow.min(96)));
        fill_rrect(&mut canvas, rect, r, pal.sheet);
        ring(&mut canvas, rect, r, (1.0 * s).max(1.0), pal.rim);

        // Left circular camera icon badge.
        let badge_d = (rect.h() - 14.0 * s).max(20.0 * s);
        let badge = Rect {
            x0: rect.x0 + 8.0 * s,
            y0: rect.cy() - badge_d * 0.5,
            x1: rect.x0 + 8.0 * s + badge_d,
            y1: rect.cy() + badge_d * 0.5,
        };
        let (badge_bg, badge_fg) = if ok {
            (pal.primary_soft, pal.primary)
        } else {
            (tint(pal.power_off, 0x2e), pal.power_off)
        };
        fill_rrect(&mut canvas, badge, badge_d * 0.5, badge_bg);
        self.icon(&mut canvas, icon::CAMERA, ICON_EM * s, badge.cx(), badge.cy(), badge_fg);

        let text_x = badge.x1 + 9.0 * s;
        let max_w = (rect.x1 - 14.0 * s - text_x).max(24.0);
        if let Some(sub) = subtitle.filter(|st| !st.is_empty()) {
            self.text(
                &mut canvas,
                Font::bold(13.0 * s),
                title,
                At::left(text_x, rect.cy() - 6.5 * s, max_w),
                pal.text,
            );
            self.text(
                &mut canvas,
                Font::regular(10.5 * s),
                sub,
                At::left(text_x, rect.cy() + 7.5 * s, max_w),
                pal.dim,
            );
        } else {
            self.text(
                &mut canvas,
                Font::bold(13.5 * s),
                title,
                At::left(text_x, rect.cy(), max_w),
                pal.text,
            );
        }
        canvas
    }

    /// A nonmodal warning on the host plane. Leave everything outside the
    /// banner transparent and allow the FN menu to replace it immediately.
    pub fn memory_warning(&mut self, canvas: &mut Canvas, message: &str) {
        let f = Frame::new(canvas.w, canvas.h);
        let (lw, lh) = (canvas.w as f32 / f.s, canvas.h as f32 / f.s);
        let rect = f.rect((lw - 528.0) * 0.5, lh - 62.0, 528.0, 42.0);
        fill_rrect(canvas, rect, 12.0 * f.s, DARK.sheet);
        ring(canvas, rect, 12.0 * f.s, 1.5 * f.s, 0xffff_c164);
        let at = At::center(rect.cx(), rect.cy(), rect.w() - 24.0 * f.s);
        self.text(canvas, Font::bold(17.0 * f.s), message, at, DARK.text);
    }

    /// Draws MENU over the whole CANVAS: a scrim over the app and the sheet.
    pub fn render(&mut self, menu: &Menu, ctx: &Context, canvas: &mut Canvas) {
        if canvas.w == 0 || canvas.h == 0 || canvas.px.len() != canvas.w as usize * canvas.h as usize {
            return;
        }
        let (look, pal) = palette(ctx);
        let layout = Layout::new(&ctx.rows(), canvas.w, canvas.h);
        let (asking, busy) = (menu.asking(), menu.busy());
        self.base(&layout, look, pal, asking.is_none() && busy.is_none(), canvas);
        self.header(&layout, ctx, pal, canvas);
        if let Some(power) = busy {
            self.question(canvas, &layout, ctx, pal, power, None);
        } else if let Some((power, go)) = asking {
            self.question(canvas, &layout, ctx, pal, power, Some(go));
        } else {
            self.rows(canvas, &layout, menu, ctx, pal);
        }
        self.footer(&layout, ctx, menu, pal, canvas);
    }

    fn rows(&mut self, canvas: &mut Canvas, layout: &Layout, menu: &Menu, ctx: &Context, pal: &Palette) {
        let s = layout.scale;
        card(canvas, layout.levels, CARD_R * s, s, pal);
        // The focused row by kind, which survives a context the menu was not refreshed for; else by index.
        let focus = layout.rows.iter().position(|&(row, _)| row == menu.row()).unwrap_or(menu.focus());
        for (i, &(row, rect)) in layout.rows.iter().enumerate() {
            let focused = i == focus;
            let radius = match group(row) {
                Group::Session | Group::Download => CARD_R,
                Group::Levels => SLIDER_R,
                Group::Actions => ROW_R,
            } * s;
            if matches!(row, Row::NowPlaying | Row::Download) && !focused {
                card(canvas, rect, radius, s, pal);
            }
            if focused && !matches!(row, Row::Power | Row::AppSwap) {
                fill_rrect(canvas, rect, radius, pal.focus_fill);
                focus_ring(canvas, rect, radius, s, pal);
            }
            match row {
                Row::Continue => {
                    let (bg, fg) = if focused { (pal.primary_soft, pal.primary) } else { (pal.well_strong, pal.dim) };
                    let label = if ctx.zh { "继续" } else { "Continue" };
                    self.action(canvas, s, rect, icon::PLAY, (bg, fg), label, pal.text, focused);
                }
                Row::Screenshot => {
                    let (bg, fg) = if focused { (pal.primary_soft, pal.primary) } else { (pal.well_strong, pal.primary) };
                    let label = if ctx.zh { "截屏" } else { "Screenshot" };
                    self.action(canvas, s, rect, icon::CAMERA, (bg, fg), label, pal.text, focused);
                }
                Row::Home => {
                    let label = if ctx.zh { "回主页，继续播放" } else { "Go Home and Keep Playing" };
                    self.action(canvas, s, rect, icon::HOUSE, (pal.primary_soft, pal.primary), label, pal.accent, focused);
                }
                Row::Exit => {
                    let app = ctx.foreground.as_deref().unwrap_or_default();
                    let label = if ctx.zh { format!("退出 {app}") } else { format!("Quit {app}") };
                    self.action(canvas, s, rect, icon::X, (tint(pal.power_off, 0x29), pal.power_off), &label, pal.text, focused);
                }
                Row::ReturnHome => {
                    let (bg, fg) = if focused { (pal.primary_soft, pal.primary) } else { (pal.well_strong, pal.dim) };
                    let label = if ctx.zh { "返回主页" } else { "Return to Home" };
                    self.action(canvas, s, rect, icon::HOUSE, (bg, fg), label, pal.text, focused);
                }
                Row::AppSwap => self.app_swap(canvas, s, rect, ctx, pal, focused.then(|| menu.swap_tile())),
                Row::DpadStick => {
                    let on = ctx.dpad_as_left_stick;
                    let (bg, fg) = if on || focused { (pal.primary_soft, pal.primary) } else { (pal.well_strong, pal.dim) };
                    let state = match (ctx.zh, on) {
                        (true, true) => "开",
                        (true, false) => "关",
                        (false, true) => "On",
                        (false, false) => "Off",
                    };
                    let label = if ctx.zh {
                        format!("十字键模拟左摇杆 · {state}")
                    } else {
                        format!("D-Pad as Left Stick · {state}")
                    };
                    self.action(canvas, s, rect, icon::GAMEPAD, (bg, fg), &label, if on { pal.accent } else { pal.text }, focused);
                }
                Row::NowPlaying => {
                    if let Some(np) = &ctx.now_playing {
                        let selected = if focused { menu.button() } else { None };
                        self.now_playing(canvas, s, rect, ctx, pal, np, selected);
                    }
                }
                Row::Download => self.download(canvas, s, rect, ctx, pal, menu.confirming_switch()),
                Row::Volume => {
                    let glyph = if ctx.muted { icon::SPEAKER_X } else { icon::SPEAKER_HIGH };
                    let label = if ctx.zh { "整体音量" } else { "Volume" };
                    self.slider(canvas, s, rect, ctx, pal, (glyph, label), ctx.volume, ctx.muted, focused);
                }
                Row::Brightness => {
                    let label = if ctx.zh { "屏幕亮度" } else { "Brightness" };
                    self.slider(canvas, s, rect, ctx, pal, (icon::SUN, label), ctx.brightness, false, focused);
                }
                Row::MusicVolume => {
                    let label = if ctx.zh { "音乐音量" } else { "Music" };
                    self.slider(canvas, s, rect, ctx, pal, (icon::MUSIC_NOTE, label), Some(ctx.music_volume), false, focused);
                }
                Row::Power => self.power(canvas, s, rect, ctx, pal, focused.then(|| menu.power()).flatten()),
            }
        }
    }

    /// Copies the scrim, the sheet and its dividers in, drawing them first if the layout or colours changed.
    fn base(&mut self, layout: &Layout, look: u8, pal: &Palette, plain: bool, canvas: &mut Canvas) {
        // The question takes the place of the power row's divider.
        let power_line = layout.power_line.filter(|_| plain);
        let key = (canvas.w, canvas.h, layout.sheet, layout.head_line, layout.foot_line, power_line, look);
        if let Some(base) = self.base.as_ref().filter(|b| b.key == key) {
            canvas.px.copy_from_slice(&base.px);
            return;
        }
        let s = layout.scale;
        // Darker towards the sheet, the same along every row.
        let w = canvas.w as usize;
        let edge = layout.sheet.x0.max(1.0);
        let far = (pal.scrim_far >> 24) as f32;
        let near = (pal.scrim_near >> 24) as f32;
        let row: Vec<u32> = (0..w)
            .map(|x| {
                let t = (x as f32 / edge).clamp(0.0, 1.0);
                let a = (far + (near - far) * t * t + 0.5) as u32;
                lerp(0, pal.scrim_near | 0xff00_0000, a.min(255))
            })
            .collect();
        for line in canvas.px.chunks_exact_mut(w) {
            line.copy_from_slice(&row);
        }
        shadow(canvas, layout.sheet, SHEET_R * s, s, pal.shadow as f32 / 255.0);
        fill_rrect(canvas, layout.sheet, SHEET_R * s, pal.sheet);
        ring(canvas, layout.sheet, SHEET_R * s, s.max(1.0), pal.rim);
        for line in [Some(layout.head_line), Some(layout.foot_line), power_line].into_iter().flatten() {
            fill_rrect(canvas, line, 0.0, pal.divider);
        }
        self.base = Some(Base { key, px: canvas.px.clone() });
    }

    fn header(&mut self, layout: &Layout, ctx: &Context, pal: &Palette, canvas: &mut Canvas) {
        let s = layout.scale;
        let head = layout.head;
        let cy = head.cy();
        let mut right = head.x1;
        if let Some(b) = ctx.battery {
            let color = if b.charging {
                pal.success
            } else if b.percent <= 15 {
                pal.power_off
            } else {
                pal.dim
            };
            right -= self.text(canvas, Font::bold(12.0 * s), &format!("{}%", b.percent), At::right(right, cy, 40.0 * s), pal.dim);
            let glyph = match (b.charging, b.percent) {
                (true, _) => icon::BATTERY_CHARGING,
                (_, 90..) => icon::BATTERY_FULL,
                (_, 60..) => icon::BATTERY_HIGH,
                (_, 30..) => icon::BATTERY_MEDIUM,
                (_, 11..) => icon::BATTERY_LOW,
                _ => icon::BATTERY_WARNING,
            };
            if self.has_fonts() {
                self.icon(canvas, glyph, 17.0 * s, right - 12.0 * s, cy, color);
                right -= 24.0 * s;
            }
        }
        if !ctx.clock.is_empty() {
            right -= 6.0 * s;
            right -= self.text(canvas, Font::regular(12.5 * s), &ctx.clock, At::right(right, cy, 60.0 * s), pal.dim);
        }
        let title = match &ctx.foreground {
            Some(app) => app.as_str(),
            None if ctx.zh => "主页",
            None => "Home",
        };
        let badge = if ctx.kids {
            Some((if ctx.zh { "儿童" } else { "Kids" }, tint(pal.success, 0x2e), pal.success))
        } else if ctx.launcher {
            Some((if ctx.zh { "启动器" } else { "Launcher" }, pal.primary_soft, pal.accent))
        } else if ctx.desktop {
            Some((if ctx.zh { "桌面" } else { "Desktop" }, pal.well_strong, pal.dim))
        } else {
            None
        };
        let badge_font = Font::bold(10.0 * s);
        let badge_w = badge.map_or(0.0, |(label, _, _)| self.measure(badge_font, label) + 10.0 * s);
        let room = (right - 10.0 * s - head.x0 - if badge_w > 0.0 { badge_w + 6.0 * s } else { 0.0 }).max(0.0);
        let title_w = self.text(canvas, Font::bold(15.0 * s), title, At::left(head.x0, cy, room), pal.text);
        if let Some((label, bg, fg)) = badge.filter(|_| self.has_fonts()) {
            let x0 = (head.x0 + title_w + 6.0 * s).round();
            let bh = (16.0 * s).round();
            let r = Rect { x0, y0: (cy - bh * 0.5).round(), x1: (x0 + badge_w).round(), y1: (cy - bh * 0.5).round() + bh };
            fill_rrect(canvas, r, 5.0 * s, bg);
            self.text(canvas, badge_font, label, At::center(r.cx(), r.cy(), badge_w), fg);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn action(&mut self, canvas: &mut Canvas, s: f32, rect: Rect, glyph: char, (bg, fg): (Paint, Paint), label: &str, color: Paint, focused: bool) {
        let side = (BADGE * s).round();
        let x0 = (rect.x0 + ROW_PAD * s).round();
        let y0 = (rect.cy() - side * 0.5).round();
        let badge = Rect { x0, y0, x1: x0 + side, y1: y0 + side };
        fill_rrect(canvas, badge, BADGE_R * s, bg);
        self.icon(canvas, glyph, 12.5 * s, badge.cx(), badge.cy(), fg);
        let x = rect.x0 + LABEL_X * s;
        let font = if focused { Font::bold(14.0 * s) } else { Font::regular(14.0 * s) };
        self.text(canvas, font, label, At::left(x, rect.cy(), rect.x1 - ROW_PAD * s - x), color);
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(&mut self, canvas: &mut Canvas, s: f32, rect: Rect, ctx: &Context, pal: &Palette, (glyph, label): (char, &str), value: Option<u8>, muted: bool, focused: bool) {
        let (label_color, icon_color, value_color) = match (value.is_some(), focused) {
            (false, _) => (pal.faint, pal.faint, pal.faint),
            (true, true) => (pal.text, pal.primary, pal.text),
            (true, false) => (pal.dim, pal.dim, pal.dim),
        };
        self.icon(canvas, glyph, ICON_EM * s, rect.x0 + SLIDER_ICON_X * s, rect.cy(), icon_color);
        let label_w = if ctx.zh { LABEL_W_ZH } else { LABEL_W_EN };
        let x = rect.x0 + SLIDER_LABEL_X * s;
        self.text(canvas, Font::regular(12.0 * s), label, At::left(x, rect.cy(), label_w * s), label_color);

        let bar_x0 = (x + (label_w + 6.0) * s).round();
        let bar_x1 = (rect.x1 - (ROW_PAD + VALUE_W + 6.0) * s).round();
        let bar_h = (BAR_H * s).round().max(2.0);
        let bar_y0 = (rect.cy() - bar_h * 0.5).round();
        let bar = Rect { x0: bar_x0, y0: bar_y0, x1: bar_x1.max(bar_x0), y1: bar_y0 + bar_h };
        fill_rrect(canvas, bar, bar_h * 0.5, pal.track);
        let fill = if muted { pal.muted } else { pal.primary };
        if let Some(v) = value {
            let shown = if muted { 0 } else { v.min(100) };
            let lo = bar.x0 + bar_h * 0.5;
            let end = (bar.x0 + bar.w() * f32::from(shown) / 100.0).clamp(lo, (bar.x1 - bar_h * 0.5).max(lo));
            if shown > 0 {
                fill_rrect(canvas, Rect { x1: end + bar_h * 0.5, ..bar }, bar_h * 0.5, fill);
            }
            let k = (KNOB * s).round();
            let knob = Rect { x0: (end - k * 0.5).round(), y0: (rect.cy() - k * 0.5).round(), x1: (end - k * 0.5).round() + k, y1: (rect.cy() - k * 0.5).round() + k };
            fill_rrect(canvas, knob, k * 0.5, pal.knob);
            ring(canvas, knob, k * 0.5, (1.5 * s).max(1.0), fill);
        }
        let text = match value {
            None => "—".to_string(),
            Some(_) if muted => (if ctx.zh { "静音" } else { "Muted" }).to_string(),
            Some(v) => format!("{v}%"),
        };
        self.text(canvas, Font::bold(11.0 * s), &text, At::right(rect.x1 - ROW_PAD * s, rect.cy(), VALUE_W * s), value_color);
    }

    #[allow(clippy::too_many_arguments)]
    fn now_playing(&mut self, canvas: &mut Canvas, s: f32, rect: Rect, ctx: &Context, pal: &Palette, np: &NowPlaying, selected: Option<Button>) {
        let art_x0 = (rect.x0 + ROW_PAD * s).round();
        let art_side = (ART * s).round();
        let art_y0 = (rect.cy() - art_side * 0.5).round();
        let art = Rect { x0: art_x0, y0: art_y0, x1: art_x0 + art_side, y1: art_y0 + art_side };
        let size = art.w() as u32;
        match self.cover(&[np.art.as_deref().map(|p| (p, np.art_uid)), np.icon.as_deref().map(|p| (p, None))], size) {
            Some(key) => {
                if let Some(Some(bitmap)) = self.art.get(&key) {
                    blit_rounded(canvas, art, ART_R * s, bitmap);
                }
            }
            None => {
                fill_rrect(canvas, art, ART_R * s, pal.tile);
                self.icon(canvas, icon::MUSIC_NOTE, ART_ICON_EM * s, art.cx(), art.cy(), pal.tile_icon);
            }
        }
        if np.playing {
            let (r, c) = ((5.0 * s).round(), (art.x1 - 4.0 * s, art.y1 - 4.0 * s));
            let dot = |r: f32| Rect { x0: c.0 - r, y0: c.1 - r, x1: c.0 + r, y1: c.1 + r };
            fill_rrect(canvas, dot(r), r, pal.sheet | 0xff00_0000);
            fill_rrect(canvas, dot(r - 1.5 * s), r - 1.5 * s, pal.success);
        }

        let x = rect.x0 + NP_TEXT_X * s;
        let max = rect.x1 - ROW_PAD * s - x;
        let title = [&np.title, &np.app_name].into_iter().find(|t| !t.is_empty()).map_or(if ctx.zh { "正在播放" } else { "Now Playing" }, |t| t.as_str());
        self.text(canvas, Font::bold(13.5 * s), title, At::left(x, rect.y0 + 15.0 * s, max), pal.text);
        let place = match (np.service, np.background, ctx.zh) {
            (true, _, true) => "服务",
            (true, _, false) => "Service",
            (false, true, true) => "后台",
            (false, true, false) => "Background",
            (false, false, true) => "前台",
            (false, false, false) => "Foreground",
        };
        let paused = (!np.playing).then_some(if ctx.zh { "已暂停" } else { "Paused" });
        let subtitle = [np.subtitle.as_str(), np.app_name.as_str(), place]
            .into_iter()
            .chain(paused)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        self.text(canvas, Font::regular(11.0 * s), &subtitle, At::left(x, rect.y0 + 30.0 * s, max), pal.dim);

        let by0 = (rect.y0 + BUTTON_Y * s).round();
        let by1 = by0 + (BUTTON_H * s).round();
        let mut bx = x.round();
        let open = if ctx.zh { "打开" } else { "Open" };
        for button in ctx.buttons() {
            let on = selected == Some(button);
            let (bg, fg) = if on { (pal.primary, pal.on_primary) } else { (pal.well_strong, pal.text) };
            let glyph = match button {
                Button::Previous => icon::SKIP_BACK,
                Button::PlayPause if np.playing => icon::PAUSE,
                Button::PlayPause => icon::PLAY,
                Button::Next => icon::SKIP_FORWARD,
                Button::Stop => icon::STOP,
                Button::Open => icon::ARROW_SQUARE_OUT,
            };
            let w = if button == Button::Open {
                let label = self.measure(Font::regular(11.5 * s), open).max(if self.has_fonts() { 0.0 } else { 24.0 * s });
                (BUTTON_PAD * 2.0 + BUTTON_EM + 4.0) * s + label
            } else {
                BUTTON_W * s
            }
            .round();
            if bx + w > rect.x1 - ROW_PAD * s + 0.5 {
                break;
            }
            let b = Rect { x0: bx, y0: by0, x1: bx + w, y1: by1 };
            fill_rrect(canvas, b, BUTTON_R * s, bg);
            if button == Button::Open {
                self.icon(canvas, glyph, BUTTON_EM * s, b.x0 + (BUTTON_PAD + BUTTON_EM * 0.5) * s, b.cy(), fg);
                let tx = b.x0 + (BUTTON_PAD + BUTTON_EM + 4.0) * s;
                self.text(canvas, Font::regular(11.5 * s), open, At::left(tx, b.cy(), b.x1 - tx), fg);
            } else {
                self.icon(canvas, glyph, BUTTON_EM * s, b.cx(), b.cy(), fg);
            }
            bx += w + (BUTTON_GAP * s).round();
        }
    }

    fn download(&mut self, canvas: &mut Canvas, s: f32, rect: Rect, ctx: &Context, pal: &Palette, confirm: bool) {
        let Some(job) = &ctx.download else { return };
        let x0 = rect.x0 + DL_PAD * s;
        let x1 = rect.x1 - DL_PAD * s;
        let title_y = rect.y0 + 13.0 * s;
        let width = job.percent.map_or(0.0, |pct| {
            self.text(canvas, Font::bold(12.5 * s), &format!("{pct}%"), At::right(x1, title_y, 48.0 * s), pal.text) + 8.0 * s
        });
        self.text(canvas, Font::bold(12.5 * s), &job.title, At::left(x0, title_y, x1 - x0 - width), pal.text);
        let prompt;
        let (detail, color) = if confirm {
            let n = ctx.supervisors.iter().rev().take_while(|(_, id, _)| *id != job.app_id).count();
            prompt = match (ctx.zh, n) {
                (true, 1) => "退出当前应用并切换？未保存的进度可能丢失。".into(),
                (true, _) => format!("退出 {n} 个应用并切换？未保存的进度可能丢失。"),
                (false, 1) => "Quit and switch? Unsaved progress may be lost.".into(),
                (false, _) => format!("Quit {n} apps? Unsaved progress may be lost."),
            };
            (prompt.as_str(), pal.warning)
        } else {
            (job.detail.as_str(), pal.dim)
        };
        self.text(canvas, Font::regular(11.0 * s), detail, At::left(x0, rect.y0 + 27.0 * s, x1 - x0), color);
        let bar_h = (DL_BAR_H * s).round().max(2.0);
        let y0 = (rect.y0 + DL_BAR_Y * s).round();
        let bar = Rect { x0: x0.round(), y0, x1: x1.round(), y1: y0 + bar_h };
        fill_rrect(canvas, bar, bar_h * 0.5, pal.track);
        if let Some(pct) = job.percent.filter(|&p| p > 0) {
            let w = (bar.w() * f32::from(pct.min(100)) / 100.0).max(bar_h).min(bar.w());
            fill_rrect(canvas, Rect { x1: bar.x0 + w, ..bar }, bar_h * 0.5, pal.primary);
        }
    }

    /// Single-row segmented per-app quick swap toggles: `[交换 A/B · 开/关] [交换 X/Y · 开/关]`.
    fn app_swap(&mut self, canvas: &mut Canvas, s: f32, rect: Rect, ctx: &Context, pal: &Palette, selected: Option<SwapTile>) {
        let gap = POWER_GAP * s;
        let tile_w = (rect.w() - gap) * 0.5;
        let font = Font::bold(11.5 * s);
        let tiles = [
            (SwapTile::Ab, ctx.app_swap_ab, if ctx.zh { "交换 A/B" } else { "Swap A/B" }),
            (SwapTile::Xy, ctx.app_swap_xy, if ctx.zh { "交换 X/Y" } else { "Swap X/Y" }),
        ];
        for (i, (tile_id, on, name)) in tiles.into_iter().enumerate() {
            let x0 = (rect.x0 + i as f32 * (tile_w + gap)).round();
            let x1 = if i == 1 { rect.x1 } else { (rect.x0 + tile_w).round() };
            let tile = Rect { x0, x1, ..rect };
            let is_sel = selected == Some(tile_id);
            if is_sel {
                fill_rrect(canvas, tile, POWER_R * s, if on { tint(pal.primary, 0x38) } else { pal.focus_fill });
                focus_ring(canvas, tile, POWER_R * s, s, pal);
            } else if on {
                fill_rrect(canvas, tile, POWER_R * s, pal.primary_soft);
                ring(canvas, tile, POWER_R * s, (1.0 * s).max(1.0), tint(pal.primary, 0x60));
            } else {
                card(canvas, tile, POWER_R * s, s, pal);
            }
            let state = match (ctx.zh, on) {
                (true, true) => "开",
                (true, false) => "关",
                (false, true) => "On",
                (false, false) => "Off",
            };
            let label = format!("{name} · {state}");
            let color = if on { pal.accent } else { pal.text };
            self.text(canvas, font, &label, At::center(tile.cx(), tile.cy(), tile.w() - 8.0 * s), color);
        }
    }

    /// The power row: an action each, the one SELECTED (with the focus on the row) in its colour.
    fn power(&mut self, canvas: &mut Canvas, s: f32, rect: Rect, ctx: &Context, pal: &Palette, selected: Option<Power>) {
        let n = ctx.power.len().max(1) as f32;
        let gap = POWER_GAP * s;
        let tile_w = (rect.w() - gap * (n - 1.0)) / n;
        let font = Font::bold(12.5 * s);
        for (i, &power) in ctx.power.iter().enumerate() {
            let x0 = (rect.x0 + i as f32 * (tile_w + gap)).round();
            let x1 = if i + 1 == ctx.power.len() { rect.x1 } else { (rect.x0 + i as f32 * (tile_w + gap) + tile_w).round() };
            let tile = Rect { x0, x1, ..rect };
            let hue = power_hue(power, ctx, pal);
            if selected == Some(power) {
                fill_rrect(canvas, tile, POWER_R * s, tint(hue, 0x30));
                ring(canvas, tile, POWER_R * s, RING_W * s, hue);
            } else {
                card(canvas, tile, POWER_R * s, s, pal);
            }
            let label = power_label(power, ctx.zh);
            let label_w = self.measure(font, label).min(tile.w() - (POWER_EM + 14.0) * s);
            let icon_w = if self.has_fonts() { (POWER_EM + 5.0) * s } else { 0.0 };
            let start = tile.cx() - (icon_w + label_w) * 0.5;
            self.icon(canvas, power_glyph(power), POWER_EM * s, start + POWER_EM * 0.5 * s, tile.cy(), hue);
            self.text(canvas, font, label, At::left(start + icon_w, tile.cy(), label_w + 1.0), hue);
        }
    }

    /// The question before restarting or powering off (GO: whether the focus is on doing
    /// it), or, without GO, the note that it has started.
    fn question(&mut self, canvas: &mut Canvas, layout: &Layout, ctx: &Context, pal: &Palette, power: Power, go: Option<bool>) {
        let s = layout.scale;
        let body = layout.body;
        let hue = power_hue(power, ctx, pal);
        let zh = ctx.zh;
        let title = match (go.is_some(), power, zh) {
            (true, Power::PowerOff, true) => "关闭掌机？",
            (true, Power::PowerOff, false) => "Turn off the handheld?",
            (true, _, true) => "重启掌机？",
            (true, _, false) => "Restart the handheld?",
            (false, Power::PowerOff, true) => "正在关机…",
            (false, Power::PowerOff, false) => "Turning off…",
            (false, _, true) => "正在重启…",
            (false, _, false) => "Restarting…",
        };
        let mut notes: Vec<(Paint, String)> = Vec::new();
        if go.is_none() {
            notes.push((pal.dim, (if zh { "正在退出应用，请勿取出存储卡" } else { "Closing apps. Keep the card in." }).into()));
        } else {
            if ctx.update == Update::Installing {
                let text = if zh { "系统更新正在写入，现在断电可能损坏系统" } else { "An update is being written. Cutting power now can damage the system." };
                notes.push((pal.power_off, text.into()));
            }
            if ctx.update == Update::Pending && power == Power::Restart {
                notes.push((pal.primary, (if zh { "已下载的系统更新将在重启后安装" } else { "The downloaded update installs as it restarts." }).into()));
            }
            if let Some(app) = &ctx.foreground {
                let text = if zh { format!("会先退出「{app}」，未保存的进度可能丢失") } else { format!("{app} quits first. Unsaved progress may be lost.") };
                notes.push((pal.warning, text));
            }
            if ctx.download.as_ref().is_some_and(|d| !d.cancelling) {
                notes.push((pal.warning, (if zh { "后台下载会中断" } else { "The download in the background stops." }).into()));
            }
            if notes.is_empty() {
                let text = match (power, zh) {
                    (Power::PowerOff, true) => "掌机将关闭",
                    (Power::PowerOff, false) => "The handheld turns off.",
                    (_, true) => "掌机将重新启动",
                    (_, false) => "The handheld restarts.",
                };
                notes.push((pal.dim, text.into()));
            }
        }
        let note_font = Font::regular(11.5 * s);
        let wrapped: Vec<(Paint, Vec<String>)> =
            notes.into_iter().map(|(c, t)| (c, self.wrap(note_font, &t, body.w() - 18.0 * s, 3))).collect();
        let note_h = |lines: usize| (2.0 * NOTE_PAD_Y + NOTE_LINE * lines as f32) * s;

        let buttons_y0 = (body.y1 - ASK_BUTTON_H * s).round();
        let area_y1 = if go.is_some() { buttons_y0 - 10.0 * s } else { body.y1 };
        let content = (ASK_ICON + 12.0 + 22.0 + 12.0) * s
            + wrapped.iter().map(|(_, l)| note_h(l.len())).sum::<f32>()
            + 6.0 * s * wrapped.len().saturating_sub(1) as f32;
        let mut y = (body.y0 + ((area_y1 - body.y0 - content) * 0.5).max(0.0)).round();

        let side = (ASK_ICON * s).round();
        let x0 = (body.cx() - side * 0.5).round();
        let tile = Rect { x0, y0: y, x1: x0 + side, y1: y + side };
        fill_rrect(canvas, tile, ASK_ICON_R * s, tint(hue, 0x2e));
        ring(canvas, tile, ASK_ICON_R * s, (1.5 * s).max(1.0), hue);
        self.icon(canvas, power_glyph(power), 24.0 * s, tile.cx(), tile.cy(), hue);
        y += side + 12.0 * s;
        self.text(canvas, Font::bold(17.0 * s), title, At::center(body.cx(), y + 11.0 * s, body.w()), pal.text);
        y += 34.0 * s;
        for (color, lines) in &wrapped {
            let h = note_h(lines.len()).round();
            let r = Rect { x0: body.x0, y0: y.round(), x1: body.x1, y1: y.round() + h };
            fill_rrect(canvas, r, 9.0 * s, if *color == pal.dim { pal.well } else { tint(*color, 0x24) });
            for (i, line) in lines.iter().enumerate() {
                let cy = r.y0 + (NOTE_PAD_Y + NOTE_LINE * (i as f32 + 0.5)) * s;
                self.text(canvas, note_font, line, At::left(r.x0 + 9.0 * s, cy, r.w() - 18.0 * s), *color);
            }
            y += h + 6.0 * s;
        }

        let Some(go) = go else { return };
        let gap = (8.0 * s).round();
        let mid = body.cx().round();
        let bh = (ASK_BUTTON_H * s).round();
        let cancel = Rect { x0: body.x0, y0: buttons_y0, x1: mid - gap * 0.5, y1: buttons_y0 + bh };
        let doit = Rect { x0: mid + gap * 0.5, ..cancel };
        let doit = Rect { x1: body.x1, ..doit };
        let font = Font::bold(13.0 * s);
        let cancel_label = if zh { "取消" } else { "Cancel" };
        if go {
            fill_rrect(canvas, cancel, 10.0 * s, pal.well_strong);
            self.text(canvas, font, cancel_label, At::center(cancel.cx(), cancel.cy(), cancel.w()), pal.text);
            fill_rrect(canvas, doit, 10.0 * s, hue);
        } else {
            fill_rrect(canvas, cancel, 10.0 * s, pal.focus_fill);
            focus_ring(canvas, cancel, 10.0 * s, s, pal);
            self.text(canvas, font, cancel_label, At::center(cancel.cx(), cancel.cy(), cancel.w()), pal.text);
            fill_rrect(canvas, doit, 10.0 * s, tint(hue, 0x29));
        }
        let label = match (power, zh) {
            (Power::PowerOff, true) => "立即关机",
            (Power::PowerOff, false) => "Turn Off",
            (_, true) => "立即重启",
            (_, false) => "Restart",
        };
        self.text(canvas, font, label, At::center(doit.cx(), doit.cy(), doit.w()), if go { ink_on(hue) } else { hue });
    }

    fn footer(&mut self, layout: &Layout, ctx: &Context, menu: &Menu, pal: &Palette, canvas: &mut Canvas) {
        let s = layout.scale;
        let (a, b) = if ctx.swap_ab { ("B", "A") } else { ("A", "B") };
        let zh = ctx.zh;
        let t = |cn: &'static str, en: &'static str| if zh { cn } else { en };
        let mut hints: Vec<(&str, &str)> = if menu.busy().is_some() {
            Vec::new()
        } else if menu.asking().is_some() {
            vec![(a, t("确定", "OK")), (b, t("返回", "Back")), ("◀ ▶", t("选择", "Choose"))]
        } else {
            match (menu.row(), menu.confirming_switch()) {
                (Row::Download, true) => vec![(a, t("退出并切换", "Quit and switch")), (b, t("返回", "Back"))],
                (Row::Download, false) => {
                    let job = ctx.download.as_ref();
                    let mut hints = Vec::new();
                    if job.is_some_and(|d| d.installed) {
                        hints.push((a, t("打开应用", "Open app")));
                    }
                    if job.is_some_and(|d| !d.cancelling) {
                        hints.push(("X", t("取消下载", "Cancel")));
                    }
                    hints.push((b, t("关闭", "Close")));
                    hints
                }
                (Row::Screenshot, _) => vec![(a, t("截屏", "Capture")), (b, t("关闭", "Close")), ("FN×2", t("快截", "Quick"))],
                (Row::AppSwap, _) => vec![("◀ ▶", t("选择", "Choose")), (a, t("切换", "Toggle")), (b, t("关闭", "Close"))],
                (Row::DpadStick, _) => vec![(a, t("切换", "Toggle")), (b, t("关闭", "Close")), ("FN", t("关闭", "Close"))],
                (Row::Volume | Row::Brightness | Row::MusicVolume, _) => {
                    vec![("◀ ▶", t("调节", "Adjust")), (b, t("关闭", "Close")), ("FN", t("关闭", "Close"))]
                }
                (Row::NowPlaying | Row::Power, _) => vec![("◀ ▶", t("选择", "Choose")), (a, t("确定", "OK")), (b, t("关闭", "Close"))],
                _ => vec![(a, t("确定", "OK")), (b, t("关闭", "Close")), ("FN", t("关闭", "Close"))],
            }
        };
        let (key_font, label_font) = (Font::bold(9.5 * s), Font::regular(11.0 * s));
        let mut widths: Vec<(f32, f32)> =
            hints.iter().map(|(key, label)| (self.measure(key_font, key) + 2.0 * KEYCAP_PAD * s, self.measure(label_font, label))).collect();
        let total = |widths: &[(f32, f32)]| {
            widths.iter().map(|(k, l)| k + 4.0 * s + l).sum::<f32>() + HINT_GAP * s * widths.len().saturating_sub(1) as f32
        };
        while widths.len() > 1 && total(&widths) > layout.foot_line.w() {
            widths.pop();
            hints.pop();
        }
        let cy = layout.foot_cy;
        let mut x = (layout.sheet.cx() - total(&widths) * 0.5).round();
        for ((key, label), (kw, lw)) in hints.iter().zip(widths) {
            let kh = (KEYCAP_H * s).round();
            let kw = kw.max(kh).round();
            let cap = Rect { x0: x, y0: (cy - kh * 0.5).round(), x1: x + kw, y1: (cy - kh * 0.5).round() + kh };
            fill_rrect(canvas, cap, KEYCAP_R * s, pal.key);
            self.text(canvas, key_font, key, At::center(cap.cx(), cap.cy(), kw), pal.key_text);
            let lx = cap.x1 + 4.0 * s;
            self.text(canvas, label_font, label, At::left(lx, cy, lw + 1.0), pal.dim);
            x = (lx + lw + HINT_GAP * s).round();
        }
    }

    /// The first of PATHS that decodes, resized to SIZE, cached; none for the plain tile.
    fn cover(&mut self, paths: &[Option<(&Path, Option<u32>)>], size: u32) -> Option<ArtKey> {
        for &(path, peer_uid) in paths.iter().flatten() {
            let Some((file, modified)) = open_art_file(path, peer_uid) else { continue };
            let key = ArtKey { path: path.to_path_buf(), modified, size, uid: peer_uid };
            if !self.art.contains_key(&key) {
                if self.art.len() >= ART_CACHE_MAX {
                    self.art.clear();
                }
                self.decodes += 1;
                let bitmap = decode_file(file, size);
                self.art.insert(key.clone(), bitmap);
            }
            if matches!(self.art.get(&key), Some(Some(_))) {
                return Some(key);
            }
        }
        None
    }

    // -- text -------------------------------------------------------------

    /// The pixel height raylib rasterizes FONT at.
    fn px(&self, font: Font) -> Option<(&Face, u16)> {
        let face = self.fonts.as_ref()?.face(font.weight);
        Some((face, (font.em / face.em).round().clamp(1.0, 512.0) as u16))
    }

    /// Rasterizes the glyphs of TEXT (and an ellipsis) not cached yet, in one raylib call.
    fn prepare(&mut self, font: Font, text: &str) {
        let Some((_, px)) = self.px(font) else { return };
        let Renderer { glyphs, fonts: Some(fonts), .. } = self else { return };
        let mut missing: Vec<u32> =
            text.chars().chain([ELLIPSIS]).map(u32::from).filter(|&c| !glyphs.contains_key(&(font.weight, px, c))).collect();
        if missing.is_empty() {
            return;
        }
        missing.sort_unstable();
        missing.dedup();
        if glyphs.len() + missing.len() > GLYPH_CACHE_MAX {
            glyphs.clear();
        }
        for (c, glyph) in rasterize(fonts.face(font.weight), px, &missing) {
            glyphs.insert((font.weight, px, c), glyph);
        }
        for c in missing {
            glyphs.entry((font.weight, px, c)).or_insert_with(Glyph::blank);
        }
    }

    fn advance(&self, weight: Weight, px: u16, c: char) -> f32 {
        self.glyphs.get(&(weight, px, u32::from(c))).map_or(0.0, |g| f32::from(g.advance))
    }

    /// The width of TEXT in FONT, in pixels; 0 without fonts.
    fn measure(&mut self, font: Font, text: &str) -> f32 {
        self.prepare(font, text);
        let Some((_, px)) = self.px(font) else { return 0.0 };
        text.chars().map(|c| self.advance(font.weight, px, c)).sum()
    }

    /// TEXT broken into at most LINES lines MAX wide, at a space where a line
    /// has one (else anywhere, as for Chinese); the last line keeps the rest,
    /// for [`Self::text`] to shorten.
    fn wrap(&mut self, font: Font, text: &str, max: f32, lines: usize) -> Vec<String> {
        self.prepare(font, text);
        let Some((_, px)) = self.px(font) else { return vec![text.to_owned()] };
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if out.len() + 1 >= lines.max(1) {
                out.push(chars[i..].iter().collect::<String>().trim().to_owned());
                break;
            }
            let (mut j, mut w, mut space) = (i, 0.0, None);
            while j < chars.len() {
                let a = self.advance(font.weight, px, chars[j]);
                if w + a > max && j > i {
                    break;
                }
                if chars[j] == ' ' {
                    space = Some(j);
                }
                w += a;
                j += 1;
            }
            if j < chars.len() {
                if let Some(sp) = space.filter(|&sp| sp > i) {
                    j = sp + 1;
                }
            }
            out.push(chars[i..j].iter().collect::<String>().trim().to_owned());
            i = j;
        }
        out
    }

    /// Draws TEXT where AT says, shortened with an ellipsis to fit; returns its width.
    fn text(&mut self, canvas: &mut Canvas, font: Font, text: &str, at: At, color: Paint) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        self.prepare(font, text);
        let Some((face, px)) = self.px(font) else { return 0.0 };
        let (ascent, em) = (face.ascent, face.em);
        let mut width: f32 = text.chars().map(|c| self.advance(font.weight, px, c)).sum();
        let fitted;
        let mut chars: &str = text;
        if width > at.max {
            let ellipsis = self.advance(font.weight, px, ELLIPSIS);
            let mut w = 0.0;
            let mut end = 0;
            for (i, c) in text.char_indices() {
                let a = self.advance(font.weight, px, c);
                if w + a + ellipsis > at.max {
                    break;
                }
                w += a;
                end = i + c.len_utf8();
            }
            fitted = format!("{}{ELLIPSIS}", text[..end].trim_end());
            chars = &fitted;
            width = chars.chars().map(|c| self.advance(font.weight, px, c)).sum();
        }
        let x = match at.align {
            Align::Left => at.x,
            Align::Right => at.x - width,
            Align::Center => at.x - width * 0.5,
        }
        .round() as i32;
        let baseline = (at.cy + TEXT_MIDLINE * em * f32::from(px)).round() as i32;
        let top = baseline - (ascent * f32::from(px)) as i32;
        let mut pen = x;
        for c in chars.chars() {
            if let Some(g) = self.glyphs.get(&(font.weight, px, u32::from(c))) {
                draw_glyph(canvas, g, pen, top, color);
                pen += i32::from(g.advance);
            }
        }
        width
    }

    /// Draws Phosphor icon GLYPH, EM pixels, centred on (CX, CY).
    fn icon(&mut self, canvas: &mut Canvas, glyph: char, em: f32, cx: f32, cy: f32, color: Paint) {
        let font = Font { weight: Weight::Bold, em };
        let mut buf = [0; 4];
        self.prepare(font, glyph.encode_utf8(&mut buf));
        let Some((face, px)) = self.px(font) else { return };
        let (ascent, face_em) = (face.ascent, face.em);
        let Some(g) = self.glyphs.get(&(font.weight, px, u32::from(glyph))) else { return };
        let x = (cx - f32::from(g.advance) * 0.5).round() as i32;
        let baseline = (cy + ICON_MIDLINE * face_em * f32::from(px)).round() as i32;
        draw_glyph(canvas, g, x, baseline - (ascent * f32::from(px)) as i32, color);
    }
}

/// A card: the well with a hairline around it.
fn card(canvas: &mut Canvas, rect: Rect, r: f32, s: f32, pal: &Palette) {
    if rect.w() <= 0.0 || rect.h() <= 0.0 {
        return;
    }
    fill_rrect(canvas, rect, r, pal.well);
    ring(canvas, rect, r, s.max(1.0), pal.divider);
}

fn power_hue(power: Power, ctx: &Context, pal: &Palette) -> Paint {
    match power {
        Power::Sleep if ctx.kids => pal.primary,
        Power::Sleep => pal.sleep,
        Power::Restart => pal.restart,
        Power::PowerOff => pal.power_off,
    }
}

fn power_glyph(power: Power) -> char {
    match power {
        Power::Sleep => icon::MOON,
        Power::Restart => icon::RESTART,
        Power::PowerOff => icon::POWER,
    }
}

fn power_label(power: Power, zh: bool) -> &'static str {
    match (power, zh) {
        (Power::Sleep, true) => "休眠",
        (Power::Sleep, false) => "Sleep",
        (Power::Restart, true) => "重启",
        (Power::Restart, false) => "Restart",
        (Power::PowerOff, true) => "关机",
        (Power::PowerOff, false) => "Power Off",
    }
}

/// The last base layer drawn, and what it was drawn for.
struct Base {
    key: (u32, u32, Rect, Rect, Rect, Option<Rect>, u8),
    px: Vec<u32>,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Weight {
    Regular,
    Bold,
}

/// A weight at an em size in pixels.
#[derive(Clone, Copy, Debug)]
struct Font {
    weight: Weight,
    em: f32,
}

impl Font {
    fn regular(em: f32) -> Font {
        Font { weight: Weight::Regular, em }
    }

    fn bold(em: f32) -> Font {
        Font { weight: Weight::Bold, em }
    }
}

#[derive(Clone, Copy, Debug)]
enum Align {
    Left,
    Right,
    Center,
}

/// Where a line of text goes: from X (left), to X (right) or around X, its
/// capitals centred on CY, at most MAX wide.
#[derive(Clone, Copy, Debug)]
struct At {
    x: f32,
    cy: f32,
    max: f32,
    align: Align,
}

impl At {
    fn left(x: f32, cy: f32, max: f32) -> At {
        At { x, cy, max, align: Align::Left }
    }

    fn right(x: f32, cy: f32, max: f32) -> At {
        At { x, cy, max, align: Align::Right }
    }

    fn center(x: f32, cy: f32, max: f32) -> At {
        At { x, cy, max, align: Align::Center }
    }
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

struct Fonts {
    regular: Face,
    bold: Face,
}

impl Fonts {
    fn load(dir: &Path) -> Option<Fonts> {
        Some(Fonts { regular: Face::load(&dir.join("GizletSans-Regular.ttf"))?, bold: Face::load(&dir.join("GizletSans-Bold.ttf"))? })
    }

    fn face(&self, weight: Weight) -> &Face {
        match weight {
            Weight::Regular => &self.regular,
            Weight::Bold => &self.bold,
        }
    }
}

/// One weight of Gizlet Sans.
struct Face {
    bytes: FontBytes,
    /// The ascender and the em, as fractions of the pixel height raylib
    /// scales the face to (ascender - descender, from `hhea`).
    ascent: f32,
    em: f32,
}

impl Face {
    fn load(path: &Path) -> Option<Face> {
        let bytes = FontBytes::open(path)?;
        let data = bytes.as_slice();
        if data.len() > i32::MAX as usize || !matches!(data.get(0..4), Some(b"\0\x01\0\0" | b"true")) {
            return None;
        }
        let u16_at = |o: usize| data.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        let table = |tag: &[u8; 4]| {
            (0..usize::from(u16_at(4)?)).map(|i| 12 + i * 16).find(|&e| data.get(e..e + 4) == Some(tag)).and_then(|e| u32_at(e + 8)).map(|o| o as usize)
        };
        let hhea = table(b"hhea")?;
        let ascender = f32::from(u16_at(hhea + 4)? as i16);
        let descender = f32::from(u16_at(hhea + 6)? as i16);
        let units = f32::from(u16_at(table(b"head")? + 18)?);
        let height = ascender - descender;
        (height > 0.0 && units > 0.0).then(|| Face { ascent: ascender / height, em: units / height, bytes })
    }
}

/// A font file's bytes, memory-mapped where possible so that only the pages
/// of the glyphs drawn are read.
enum FontBytes {
    #[cfg(unix)]
    Mapped(*mut libc::c_void, usize),
    Read(Vec<u8>),
}

// The mapping is private and read-only, and unmapped only on drop.
unsafe impl Send for FontBytes {}
unsafe impl Sync for FontBytes {}

impl FontBytes {
    fn open(path: &Path) -> Option<FontBytes> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let file = std::fs::File::open(path).ok()?;
            let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
            if len == 0 {
                return None;
            }
            // SAFETY: a fresh private read-only mapping of an open file, unmapped in `drop`.
            let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
            if ptr != libc::MAP_FAILED {
                return Some(FontBytes::Mapped(ptr, len));
            }
        }
        let bytes = std::fs::read(path).ok()?;
        (!bytes.is_empty()).then_some(FontBytes::Read(bytes))
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            // SAFETY: the mapping is LEN bytes and lives as long as `self`.
            #[cfg(unix)]
            FontBytes::Mapped(ptr, len) => unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), *len) },
            FontBytes::Read(bytes) => bytes,
        }
    }
}

impl Drop for FontBytes {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let FontBytes::Mapped(ptr, len) = *self {
            // SAFETY: mapped in `open` and not used after this.
            unsafe { libc::munmap(ptr, len) };
        }
    }
}

/// A rasterized glyph: coverage, its offset from the pen at the top of the line, and its advance.
struct Glyph {
    dx: i16,
    dy: i16,
    w: u16,
    h: u16,
    advance: i16,
    coverage: Box<[u8]>,
}

impl Glyph {
    /// A codepoint the font does not have: nothing to draw, no advance.
    fn blank() -> Glyph {
        Glyph { dx: 0, dy: 0, w: 0, h: 0, advance: 0, coverage: Box::default() }
    }
}

/// Rasterizes CODEPOINTS of FACE at PX with stb_truetype through raylib; leaves out those it lacks.
fn rasterize(face: &Face, px: u16, codepoints: &[u32]) -> Vec<(u32, Glyph)> {
    let data = face.bytes.as_slice();
    let codepoints: Vec<i32> = codepoints.iter().map(|&c| c as i32).collect();
    let mut count = 0;
    // SAFETY: DATA and CODEPOINTS outlive the call; raylib returns COUNT glyphs that we free below.
    let glyphs = unsafe {
        ffi::LoadFontData(
            data.as_ptr(),
            data.len() as i32,
            i32::from(px),
            codepoints.as_ptr(),
            codepoints.len() as i32,
            ffi::FontType::FONT_DEFAULT as i32,
            &mut count,
        )
    };
    if glyphs.is_null() {
        return Vec::new();
    }
    // SAFETY: COUNT glyphs, each with a WIDTH×HEIGHT grayscale image or none.
    let out = unsafe { std::slice::from_raw_parts(glyphs, count.max(0) as usize) }
        .iter()
        .map(|g| {
            let (w, h) = (g.image.width.clamp(0, 4096) as usize, g.image.height.clamp(0, 4096) as usize);
            let space = g.value == 0x20 || g.value == 0x3000;
            let coverage: Box<[u8]> = if space || g.image.data.is_null() || w == 0 || h == 0 {
                Box::default()
            } else {
                unsafe { std::slice::from_raw_parts(g.image.data.cast::<u8>(), w * h) }.into()
            };
            let (w, h) = if coverage.is_empty() { (0, 0) } else { (w as u16, h as u16) };
            let glyph = Glyph { dx: g.offsetX as i16, dy: g.offsetY as i16, w, h, advance: g.advanceX as i16, coverage };
            (g.value as u32, glyph)
        })
        .collect();
    // SAFETY: what LoadFontData returned, freed once.
    unsafe { ffi::UnloadFontData(glyphs, count) };
    out
}

fn draw_glyph(canvas: &mut Canvas, g: &Glyph, pen: i32, top: i32, color: Paint) {
    let (cw, ch) = (canvas.w as i32, canvas.h as i32);
    let (x0, y0) = (pen + i32::from(g.dx), top + i32::from(g.dy));
    let alpha = color >> 24;
    let opaque = color | 0xff00_0000;
    for j in 0..i32::from(g.h) {
        let y = y0 + j;
        if y < 0 || y >= ch {
            continue;
        }
        let src = &g.coverage[(j as usize) * usize::from(g.w)..][..usize::from(g.w)];
        let row = &mut canvas.px[(y * cw) as usize..][..cw as usize];
        for (i, &c) in src.iter().enumerate() {
            let x = x0 + i as i32;
            if c == 0 || x < 0 || x >= cw {
                continue;
            }
            let a = (u32::from(c) * alpha + 127) / 255;
            row[x as usize] = lerp(row[x as usize], opaque, a);
        }
    }
}

// ---------------------------------------------------------------------------
// Covers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ArtKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    size: u32,
    uid: Option<u32>,
}

/// A square of premultiplied ARGB pixels.
pub(super) struct Bitmap {
    pub(super) size: u32,
    pub(super) px: Vec<u32>,
}

/// Paths that cover art may never reference, even if a peer sends them.
const FORBIDDEN_ART_ROOTS: [&str; 9] = [
    "/proc",
    "/sys",
    "/dev",
    "/etc",
    "/run/gizlet/root",
    "/data/device/settings",
    "/data/device/store",
    "/var/lib/gizlet/device/settings",
    "/var/lib/gizlet/device/store",
];

fn is_forbidden_art_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return true;
    }
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return true;
    }
    FORBIDDEN_ART_ROOTS.iter().any(|root| path.starts_with(root))
}

#[cfg(unix)]
fn peer_can_access(uid: u32, f_uid: u32, f_gid: u32, mode: u32, bit: u32) -> bool {
    if uid == 0 {
        return true;
    }
    if f_uid == uid {
        ((mode >> 6) & bit) != 0
    } else if f_gid == uid || f_gid == gizlet_base::users::HOME_GID {
        ((mode >> 3) & bit) != 0
    } else {
        (mode & bit) != 0
    }
}

/// Safely opens cover art without blocking on FIFOs/devices (`O_NONBLOCK`), without following leaf
/// symlinks (`O_NOFOLLOW`), enforcing regular-file type, byte cap, forbidden system paths, and
/// (when `peer_uid` is non-root) verifying that the peer could traverse every ancestor and read
/// the file itself.
pub(super) fn open_art_file(path: &Path, peer_uid: Option<u32>) -> Option<(std::fs::File, Option<SystemTime>)> {
    if is_forbidden_art_path(path) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        #[cfg(target_os = "linux")]
        use std::os::fd::AsRawFd;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;

        let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd` was just returned by `open`.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        let meta = file.metadata().ok()?;
        if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > ART_BYTES_MAX {
            return None;
        }
        #[cfg(target_os = "linux")]
        if gizlet_packages::files::virtual_fs(file.as_raw_fd()) {
            return None;
        }
        #[cfg(target_os = "linux")]
        let real_path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
        #[cfg(not(target_os = "linux"))]
        let real_path = std::fs::canonicalize(path).ok()?;
        if is_forbidden_art_path(&real_path) {
            return None;
        }
        if let Some(uid) = peer_uid.filter(|&u| u != 0) {
            if !peer_can_access(uid, meta.uid(), meta.gid(), meta.mode(), 0o4) {
                return None;
            }
            for ancestor in real_path.ancestors().skip(1) {
                let ameta = std::fs::metadata(ancestor).ok()?;
                if !ameta.is_dir() || !peer_can_access(uid, ameta.uid(), ameta.gid(), ameta.mode(), 0o1) {
                    return None;
                }
            }
        }
        Some((file, meta.modified().ok()))
    }
    #[cfg(not(unix))]
    {
        let _ = peer_uid;
        let file = std::fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > ART_BYTES_MAX {
            return None;
        }
        Some((file, meta.modified().ok()))
    }
}

/// Safely opens and decodes an icon file into a square premultiplied ARGB [`Bitmap`].
pub(super) fn decode_icon_file(path: &Path, size: u32) -> Option<Bitmap> {
    let (file, _) = open_art_file(path, None)?;
    decode_file(file, size)
}

/// Decodes the image from an already-validated open FILE, crops it to its centre square and resizes it to SIZE.
fn decode_file(file: std::fs::File, size: u32) -> Option<Bitmap> {
    use std::io::Read;
    if size == 0 {
        return None;
    }
    let mut data = Vec::new();
    file.take(ART_BYTES_MAX + 1).read_to_end(&mut data).ok()?;
    if data.is_empty() || (data.len() as u64) > ART_BYTES_MAX {
        return None;
    }
    // Turned down before decoding, in every format: a small file can say it is huge.
    if !gizlet_base::image_size::fits(gizlet_base::image_size::dimensions(std::io::Cursor::new(&data)), ART_PIXELS_MAX) {
        return None;
    }
    // raylib picks the decoder by extension; go by the file's signature instead.
    let kind: &[u8] = match data.get(..8)? {
        [0x89, b'P', b'N', b'G', ..] => b".png\0",
        [0xff, 0xd8, 0xff, ..] => b".jpg\0",
        [b'B', b'M', ..] => b".bmp\0",
        [b'q', b'o', b'i', b'f', ..] => b".qoi\0",
        [b'G', b'I', b'F', b'8', ..] => b".gif\0",
        _ => return None,
    };
    let side_px = size as i32;
    // SAFETY: raylib copies what it needs out of DATA; every image it returns is unloaded here.
    unsafe {
        let mut image = ffi::LoadImageFromMemory(kind.as_ptr().cast(), data.as_ptr(), i32::try_from(data.len()).ok()?);
        if !ffi::IsImageValid(image) {
            ffi::UnloadImage(image);
            return None;
        }
        let side = image.width.min(image.height);
        if image.width != image.height {
            let crop = ffi::Rectangle {
                x: ((image.width - side) / 2) as f32,
                y: ((image.height - side) / 2) as f32,
                width: side as f32,
                height: side as f32,
            };
            ffi::ImageCrop(&mut image, crop);
        }
        if image.width != side_px || image.height != side_px {
            ffi::ImageResize(&mut image, side_px, side_px);
        }
        if !ffi::IsImageValid(image) || image.width != side_px || image.height != side_px {
            ffi::UnloadImage(image);
            return None;
        }
        let colors = ffi::LoadImageColors(image);
        let bitmap = (!colors.is_null()).then(|| {
            let px = std::slice::from_raw_parts(colors, (size * size) as usize)
                .iter()
                .map(|c| {
                    let a = u32::from(c.a);
                    let pm = |v: u8| (u32::from(v) * a + 127) / 255;
                    (a << 24) | (pm(c.r) << 16) | (pm(c.g) << 8) | pm(c.b)
                })
                .collect();
            Bitmap { size, px }
        });
        ffi::UnloadImageColors(colors);
        ffi::UnloadImage(image);
        bitmap
    }
}

/// Composites BITMAP into RECT (its size), its corners rounded to R.
fn blit_rounded(canvas: &mut Canvas, rect: Rect, r: f32, bitmap: &Bitmap) {
    let n = bitmap.size as i32;
    let (x0, y0) = (rect.x0 as i32, rect.y0 as i32);
    let (cx, cy, h) = (rect.x0 + n as f32 * 0.5, rect.y0 + n as f32 * 0.5, n as f32 * 0.5);
    for j in 0..n {
        let y = y0 + j;
        if y < 0 || y >= canvas.h as i32 {
            continue;
        }
        let fy = y as f32 + 0.5;
        // Only the rows of the corners need the SDF.
        let corner_rows = (j as f32) < r + 1.0 || (j as f32) >= n as f32 - r - 1.0;
        for i in 0..n {
            let x = x0 + i;
            if x < 0 || x >= canvas.w as i32 {
                continue;
            }
            let mut src = bitmap.px[(j * n + i) as usize];
            let edge = corner_rows && ((i as f32) < r + 1.0 || (i as f32) >= n as f32 - r - 1.0);
            if edge {
                let d = sd_round_rect(x as f32 + 0.5, fy, cx, cy, h, h, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                src = scale(src, (cov * 255.0 + 0.5) as u32);
            }
            let idx = (y as u32 * canvas.w + x as u32) as usize;
            canvas.px[idx] = over(canvas.px[idx], src);
        }
    }
}

// ---------------------------------------------------------------------------
// Shapes, on premultiplied `0xAARRGGBB`
// ---------------------------------------------------------------------------

/// Each channel of P times K / 255.
#[inline]
fn scale(p: u32, k: u32) -> u32 {
    let rb = (p & 0x00ff_00ff) * k + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff;
    let ag = ((p >> 8) & 0x00ff_00ff) * k + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00ff_00ff)) & 0xff00_ff00;
    rb | ag
}

/// Premultiplied SRC over DST.
#[inline]
fn over(dst: u32, src: u32) -> u32 {
    src + scale(dst, 255 - (src >> 24))
}

/// Opaque SRC at alpha A (0–255) over DST.
#[inline]
fn lerp(dst: u32, src: u32, a: u32) -> u32 {
    if a >= 255 {
        return src;
    }
    let ia = 255 - a;
    let rb = (src & 0x00ff_00ff) * a + (dst & 0x00ff_00ff) * ia + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff;
    let ag = ((src >> 8) & 0x00ff_00ff) * a + ((dst >> 8) & 0x00ff_00ff) * ia + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00ff_00ff)) & 0xff00_ff00;
    rb | ag
}

/// Paints COLOR over the pixels of a shape inside RECT (grown by a pixel),
/// with coverage `edge(x, y)` within EDGE pixels of its left and right sides
/// and `middle(y)`, the same along the row, between them.
fn shade(canvas: &mut Canvas, rect: Rect, edge: f32, color: Paint, cov: impl Fn(f32, f32) -> f32, middle: impl Fn(f32) -> f32) {
    let (w, h) = (canvas.w as i32, canvas.h as i32);
    let alpha = (color >> 24) as f32;
    let opaque = color | 0xff00_0000;
    let xa = ((rect.x0 - 1.0).floor() as i32).clamp(0, w);
    let xb = ((rect.x1 + 1.0).ceil() as i32).clamp(0, w);
    let xl = ((rect.x0 + edge).ceil() as i32).clamp(xa, xb);
    let xr = ((rect.x1 - edge).floor() as i32).clamp(xl, xb);
    let ya = ((rect.y0 - 1.0).floor() as i32).clamp(0, h);
    let yb = ((rect.y1 + 1.0).ceil() as i32).clamp(0, h);
    for y in ya..yb {
        let fy = y as f32 + 0.5;
        let row = &mut canvas.px[(y * w) as usize..][..w as usize];
        for x in (xa..xl).chain(xr..xb) {
            let a = (cov(x as f32 + 0.5, fy) * alpha + 0.5) as u32;
            if a > 0 {
                row[x as usize] = lerp(row[x as usize], opaque, a);
            }
        }
        let a = (middle(fy) * alpha + 0.5) as u32;
        if a >= 255 {
            row[xl as usize..xr as usize].fill(opaque);
        } else if a > 0 {
            for p in &mut row[xl as usize..xr as usize] {
                *p = lerp(*p, opaque, a);
            }
        }
    }
}

/// Fills RECT with corners of radius R.
fn fill_rrect(canvas: &mut Canvas, rect: Rect, r: f32, color: Paint) {
    if rect.w() <= 0.0 || rect.h() <= 0.0 {
        return;
    }
    let (cx, cy, hx, hy) = ((rect.x0 + rect.x1) * 0.5, rect.cy(), rect.w() * 0.5, rect.h() * 0.5);
    let r = r.min(hx).min(hy).max(0.0);
    shade(
        canvas,
        rect,
        r + 1.0,
        color,
        |x, y| (0.5 - sd_round_rect(x, y, cx, cy, hx, hy, r)).clamp(0.0, 1.0),
        |y| (0.5 - ((y - cy).abs() - hy)).clamp(0.0, 1.0),
    );
}

/// Strokes a ring WIDTH wide just inside RECT, whose corners have radius R.
fn ring(canvas: &mut Canvas, rect: Rect, r: f32, width: f32, color: Paint) {
    if rect.w() <= 0.0 || rect.h() <= 0.0 {
        return;
    }
    let (cx, cy, hx, hy) = ((rect.x0 + rect.x1) * 0.5, rect.cy(), rect.w() * 0.5, rect.h() * 0.5);
    let r = r.min(hx).min(hy).max(0.0);
    let (ihx, ihy, ir) = ((hx - width).max(0.0), (hy - width).max(0.0), (r - width).max(0.0));
    shade(
        canvas,
        rect,
        r.max(width) + 1.0,
        color,
        |x, y| {
            let outer = (0.5 - sd_round_rect(x, y, cx, cy, hx, hy, r)).clamp(0.0, 1.0);
            let inner = (0.5 - sd_round_rect(x, y, cx, cy, ihx, ihy, ir)).clamp(0.0, 1.0);
            (outer - inner).max(0.0)
        },
        |y| {
            let d = (y - cy).abs();
            ((0.5 - (d - hy)).clamp(0.0, 1.0) - (0.5 - (d - ihy)).clamp(0.0, 1.0)).max(0.0)
        },
    );
}

/// Draws the focus ring inside RECT: `pal.focus` with a crisp outer `pal.focus_keyline`
/// on light palettes (`pal.focus_keyline != 0`) so yellow stays legible against white sheets.
fn focus_ring(canvas: &mut Canvas, rect: Rect, r: f32, s: f32, pal: &Palette) {
    let w = RING_W * s;
    if pal.focus_keyline != 0 {
        let key = (1.0 * s).round().max(1.0);
        ring(canvas, rect, r, key, pal.focus_keyline);
        let inset = Rect { x0: rect.x0 + key, y0: rect.y0 + key, x1: rect.x1 - key, y1: rect.y1 - key };
        ring(canvas, inset, (r - key).max(0.0), w, pal.focus);
    } else {
        ring(canvas, rect, r, w, pal.focus);
    }
}

/// The sheet's drop shadow, outside PANEL, at most ALPHA (0–1) dark: a Gaussian falloff of its distance to the shifted panel.
fn shadow(canvas: &mut Canvas, panel: Rect, r: f32, s: f32, alpha: f32) {
    let sigma = SHADOW_BLUR * 0.5 * s;
    let reach = 3.0 * sigma;
    let dy = SHADOW_Y * s;
    let (cx, cy, hx, hy) = ((panel.x0 + panel.x1) * 0.5, panel.cy() + dy, panel.w() * 0.5, panel.h() * 0.5);
    // The alpha at each half pixel of distance from -reach to reach.
    let lut: Vec<u32> = (0..=(reach * 4.0).ceil() as usize)
        .map(|i| {
            let d = i as f32 * 0.5 - reach;
            (alpha * normal_cdf(-d / sigma) * 255.0 + 0.5) as u32
        })
        .collect();
    let (w, h) = (canvas.w as i32, canvas.h as i32);
    let xa = ((panel.x0 - reach).floor() as i32).clamp(0, w);
    let xb = ((panel.x1 + reach).ceil() as i32).clamp(0, w);
    let ya = ((panel.y0 + dy - reach).floor() as i32).clamp(0, h);
    let yb = ((panel.y1 + dy + reach).ceil() as i32).clamp(0, h);
    // CSS draws no shadow under the box: skip what the panel covers whole,
    // a span on most rows, by its SDF on the rows of its corners.
    let (ix0, ix1) = ((panel.x0 + 1.0).ceil() as i32, (panel.x1 - 1.0).floor() as i32);
    let pcy = panel.cy();
    for y in ya..yb {
        let fy = y as f32 + 0.5;
        let straight = fy > panel.y0 + r + 1.0 && fy < panel.y1 - r - 1.0;
        let corners = !straight && fy > panel.y0 + 1.0 && fy < panel.y1 - 1.0;
        let row = &mut canvas.px[(y * w) as usize..][..w as usize];
        for x in xa..xb {
            let fx = x as f32 + 0.5;
            if (straight && x >= ix0 && x < ix1) || (corners && sd_round_rect(fx, fy, cx, pcy, hx, hy, r) < -1.0) {
                continue;
            }
            let d = sd_round_rect(fx, fy, cx, cy, hx, hy, r);
            if d >= reach {
                continue;
            }
            let a = lut[(((d + reach) * 2.0) as usize).min(lut.len() - 1)];
            if a > 0 {
                row[x as usize] = lerp(row[x as usize], 0xff00_0000, a);
            }
        }
    }
}

/// The standard normal distribution function (Abramowitz and Stegun 7.1.26).
fn normal_cdf(x: f32) -> f32 {
    let z = x.abs() / std::f32::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t * (0.254_829_6 + t * (-0.284_496_7 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    let erf = 1.0 - poly * (-z * z).exp();
    if x >= 0.0 { 0.5 * (1.0 + erf) } else { 0.5 * (1.0 - erf) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::menu::tests::{downloading, game_with_music, launcher_empty, live_in_front, session};
    use super::super::menu::Input;

    const SIZES: [(u32, u32); 4] = [(640, 480), (720, 720), (1280, 720), (1024, 768)];

    fn rgb(p: u32) -> (u32, u32, u32) {
        ((p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff)
    }

    fn near(p: u32, q: u32, tolerance: u32) -> bool {
        (0..4).all(|i| ((p >> (8 * i)) & 0xff).abs_diff((q >> (8 * i)) & 0xff) <= tolerance)
    }

    fn pixel(canvas: &Canvas, x: f32, y: f32) -> u32 {
        canvas.px[y as usize * canvas.w as usize + x as usize]
    }

    fn render(renderer: &mut Renderer, menu: &Menu, ctx: &Context, (w, h): (u32, u32)) -> Canvas {
        let mut canvas = Canvas::new(w, h);
        renderer.render(menu, ctx, &mut canvas);
        canvas
    }

    /// Opens the menu over CTX with the focus on ROW.
    fn at(ctx: &Context, row: Row) -> Menu {
        let mut menu = Menu::open(ctx);
        while menu.row() != row {
            menu.input(ctx, Input::Down);
        }
        menu
    }

    fn row_rect(layout: &Layout, row: Row) -> Rect {
        layout.rows.iter().find(|(r, _)| *r == row).map(|(_, rect)| *rect).unwrap()
    }

    fn dark(mut ctx: Context) -> Context {
        ctx.dark = true;
        ctx
    }

    #[test]
    fn pressure_banner_leaves_the_desktop_visible_at_both_sizes() {
        for (w, h) in [(640, 480), (1024, 768)] {
            let mut canvas = Canvas::new(w, h);
            let mut renderer = Renderer::with_fonts(None);
            renderer.memory_warning(&mut canvas, "Low memory");
            assert_eq!(pixel(&canvas, w as f32 * 0.5, h as f32 * 0.5), 0);
            assert_ne!(pixel(&canvas, w as f32 * 0.5, h as f32 * 0.91), 0);
        }
    }

    #[test]
    fn palette_matches_rayui_color_scheme() {
        for (pal, scheme) in [(&DARK, ColorScheme::dark()), (&LIGHT, ColorScheme::light())] {
            assert_eq!(pal.text, opaque(scheme.on_surface));
            assert_eq!(pal.dim, opaque(scheme.on_surface_variant));
            assert_eq!(pal.faint, opaque(scheme.faint));
            assert_eq!(pal.muted, opaque(scheme.faint));
            assert_eq!(pal.primary, opaque(scheme.primary));
            assert_eq!(pal.on_primary, opaque(scheme.on_primary));
            assert_eq!(pal.focus, opaque(scheme.focus));
            assert_eq!(pal.power_off, opaque(scheme.error));
            assert_eq!(pal.success, opaque(scheme.success));
            assert_eq!(pal.warning, opaque(scheme.warning));
            if scheme.dark {
                assert_eq!(pal.focus_keyline, 0);
            } else {
                assert_eq!(pal.focus_keyline, opaque(scheme.focus_keyline));
            }
        }
        assert_eq!(KIDS_LIGHT.dim, LIGHT.dim);
        assert_eq!(KIDS_LIGHT.faint, LIGHT.faint);
        assert_eq!(KIDS_LIGHT.focus, LIGHT.focus);
        assert_eq!(KIDS_LIGHT.focus_keyline, LIGHT.focus_keyline);
        assert_eq!(KIDS_DARK.focus, DARK.focus);
        assert_eq!(KIDS_DARK.focus_keyline, 0);
    }

    #[test]
    fn draws_the_scrim_the_sheet_and_the_focus_without_fonts() {
        for is_dark in [true, false] {
            for mut ctx in [game_with_music(), live_in_front(), launcher_empty()] {
                ctx.dark = is_dark;
                let pal = palette(&ctx).1;
                for size in SIZES {
                    let (w, h) = (size.0 as f32, size.1 as f32);
                    let mut renderer = Renderer::with_fonts(None);
                    let menu = Menu::open(&ctx);
                    let canvas = render(&mut renderer, &menu, &ctx, size);
                    let layout = Layout::new(&ctx.rows(), size.0, size.1);
                    let s = layout.scale;
                    let what = format!("dark={is_dark} {size:?} {:?}", ctx.rows());

                    assert!(canvas.px.iter().all(|&p| { let (r, g, b) = rgb(p); r.max(g).max(b) <= p >> 24 }), "{what}: premultiplied");
                    // The scrim is lightest at the left edge and darker towards the sheet.
                    let far = pixel(&canvas, 0.0, h * 0.5);
                    assert_eq!(far, lerp(0, pal.scrim_near | 0xff00_0000, pal.scrim_far >> 24), "{what}");
                    assert!(pixel(&canvas, layout.sheet.x0 * 0.8, h * 0.5) >> 24 > far >> 24, "{what}");

                    // A sheet 300 logical px wide along the right edge, centred top to bottom.
                    let sheet = layout.sheet;
                    assert!((sheet.w() - 300.0 * s).abs() <= 1.0, "{what}: {sheet:?}");
                    assert!((w - sheet.x1 - 10.0 * s).abs() <= 1.0, "{what}: {sheet:?}");
                    assert!(sheet.y0 >= 10.0 * s - 1.0 && sheet.y1 <= h - 10.0 * s + 1.0, "{what}: {sheet:?}");
                    assert!((sheet.cy() - h * 0.5).abs() <= 1.0, "{what}: {sheet:?}");
                    assert!(sheet.h() >= (SHEET_MIN_H * s).min(h - 20.0 * s) - 1.0, "{what}: {sheet:?}");
                    // Its colour, light or dark as the theme.
                    let scrim = lerp(0, pal.scrim_near | 0xff00_0000, pal.scrim_near >> 24);
                    let inside = pixel(&canvas, sheet.x0 + 4.0 * s, sheet.cy());
                    assert!(near(inside, lerp(scrim, pal.sheet | 0xff00_0000, pal.sheet >> 24), 2), "{what}: {inside:#x}");
                    assert_eq!(rgb(inside).0 > 0x80, !is_dark, "{what}");

                    // Rows stack inside the body; the focus ring is on the focused one only.
                    assert_eq!(layout.rows.len(), ctx.rows().len());
                    for pair in layout.rows.windows(2) {
                        assert!(pair[0].1.y1 <= pair[1].1.y0, "{what}");
                    }
                    let body = layout.body;
                    for &(row, rect) in &layout.rows {
                        assert!(rect.x0 >= body.x0 && rect.x1 <= body.x1 && rect.y0 >= body.y0 && rect.y1 <= body.y1, "{what} {row:?}");
                        if row == Row::Power {
                            continue;
                        }
                        let key_off = if pal.focus_keyline != 0 { (1.0 * s).round().max(1.0) } else { 0.0 };
                        let edge = pixel(&canvas, rect.x0 + key_off + 0.5, rect.cy());
                        if row == menu.row() {
                            if pal.focus_keyline != 0 {
                                assert_eq!(pixel(&canvas, rect.x0 + 0.5, rect.cy()), pal.focus_keyline, "{what} {row:?} keyline");
                            }
                            assert_eq!(edge, pal.focus, "{what} {row:?}");
                        } else {
                            assert_ne!(edge, pal.focus, "{what} {row:?}");
                        }
                    }
                    if let Some(line) = layout.power_line {
                        assert!(layout.levels.y1 < line.y0, "{what}: the levels clear the power row");
                    }
                }
            }
        }
    }

    #[test]
    fn the_focus_follows_the_menu_and_the_buttons() {
        let ctx = dark(game_with_music());
        let pal = palette(&ctx).1;
        let mut renderer = Renderer::with_fonts(None);
        let mut menu = at(&ctx, Row::NowPlaying);
        let layout = Layout::new(&ctx.rows(), 1024, 768);
        let canvas = render(&mut renderer, &menu, &ctx, (1024, 768));
        let np = row_rect(&layout, Row::NowPlaying);
        assert_eq!(pixel(&canvas, np.x0 + 0.5, np.cy()), pal.focus);
        assert_ne!(pixel(&canvas, layout.rows[0].1.x0 + 0.5, layout.rows[0].1.cy()), pal.focus);

        // The selected button is the primary: ⏯ is the second.
        let s = layout.scale;
        let buttons_cy = (np.y0 + BUTTON_Y * s).round() + (BUTTON_H * s).round() * 0.5;
        let button_x = |i: f32| (np.x0 + NP_TEXT_X * s).round() + ((BUTTON_W * s).round() + (BUTTON_GAP * s).round()) * i + 3.0 * s;
        assert_eq!(pixel(&canvas, button_x(1.0), buttons_cy), pal.primary);
        assert_ne!(pixel(&canvas, button_x(0.0), buttons_cy), pal.primary);
        menu.input(&ctx, Input::Left);
        let canvas = render(&mut renderer, &menu, &ctx, (1024, 768));
        assert_eq!(pixel(&canvas, button_x(0.0), buttons_cy), pal.primary);
        assert_ne!(pixel(&canvas, button_x(1.0), buttons_cy), pal.primary);

        // Away from the row, no button is selected.
        menu.input(&ctx, Input::Down);
        let canvas = render(&mut renderer, &menu, &ctx, (1024, 768));
        assert!((0..4).all(|i| pixel(&canvas, button_x(i as f32), buttons_cy) != pal.primary));
    }

    #[test]
    fn the_power_row_colours_the_focused_action_and_a_child_gets_sleep_alone() {
        let ctx = dark(game_with_music());
        let pal = palette(&ctx).1;
        let mut renderer = Renderer::with_fonts(None);
        for size in SIZES {
            let mut menu = Menu::open(&ctx);
            menu.input(&ctx, Input::Up);
            let layout = Layout::new(&ctx.rows(), size.0, size.1);
            let s = layout.scale;
            let strip = row_rect(&layout, Row::Power);
            let tile_x = |i: f32| (strip.x0 + i * ((strip.w() - 2.0 * POWER_GAP * s) / 3.0 + POWER_GAP * s)).round() + 0.5;
            let canvas = render(&mut renderer, &menu, &ctx, size);
            assert_eq!(pixel(&canvas, tile_x(0.0), strip.cy()), pal.sleep, "{size:?}");
            assert_ne!(pixel(&canvas, tile_x(1.0), strip.cy()), pal.restart, "{size:?}");
            menu.input(&ctx, Input::Right);
            let canvas = render(&mut renderer, &menu, &ctx, size);
            assert_ne!(pixel(&canvas, tile_x(0.0), strip.cy()), pal.sleep, "{size:?}");
            assert_eq!(pixel(&canvas, tile_x(1.0), strip.cy()), pal.restart, "{size:?}");
            menu.input(&ctx, Input::Right);
            let canvas = render(&mut renderer, &menu, &ctx, size);
            assert_eq!(pixel(&canvas, strip.x1 - 0.5, strip.cy()), pal.power_off, "{size:?}");
        }

        let mut kids = ctx.clone();
        kids.kids = true;
        kids.now_playing = None;
        kids.power = vec![Power::Sleep];
        let pal = palette(&kids).1;
        let menu = at(&kids, Row::Power);
        let layout = Layout::new(&kids.rows(), 640, 480);
        let strip = row_rect(&layout, Row::Power);
        let canvas = render(&mut renderer, &menu, &kids, (640, 480));
        assert_eq!(pixel(&canvas, strip.x0 + 0.5, strip.cy()), pal.primary);
        assert_eq!(pixel(&canvas, strip.x1 - 0.5, strip.cy()), pal.primary, "one action across the row");
    }

    #[test]
    fn restart_asks_in_the_sheet_starting_on_cancel() {
        let mut ctx = dark(game_with_music());
        ctx.download = Some(downloading());
        ctx.update = Update::Installing;
        let pal = palette(&ctx).1;
        let mut renderer = Renderer::with_fonts(None);
        for size in SIZES {
            let mut menu = at(&ctx, Row::Power);
            menu.input(&ctx, Input::Right);
            menu.input(&ctx, Input::A);
            assert_eq!(menu.asking(), Some((Power::Restart, false)));
            let layout = Layout::new(&ctx.rows(), size.0, size.1);
            let s = layout.scale;
            let body = layout.body;
            let cy = (body.y1 - ASK_BUTTON_H * s).round() + (ASK_BUTTON_H * s).round() * 0.5;
            let canvas = render(&mut renderer, &menu, &ctx, size);
            assert_eq!(pixel(&canvas, body.x0 + 0.5, cy), pal.focus, "{size:?}: Cancel has the focus");
            assert_ne!(pixel(&canvas, body.x1 - 4.0 * s, cy), pal.restart, "{size:?}");
            // The power row is gone, its divider too: the question has the body.
            let line = layout.power_line.unwrap();
            let plain = render(&mut Renderer::with_fonts(None), &at(&ctx, Row::Power), &ctx, size);
            let x = body.x0 + 2.0;
            assert_ne!(pixel(&canvas, x, line.y0), pixel(&plain, x, line.y0), "{size:?}");

            menu.input(&ctx, Input::Right);
            let canvas = render(&mut renderer, &menu, &ctx, size);
            assert_ne!(pixel(&canvas, body.x0 + 0.5, cy), pal.focus, "{size:?}");
            assert_eq!(pixel(&canvas, body.x1 - 4.0 * s, cy), pal.restart, "{size:?}: Restart filled");

            // Once started, the sheet says so and has no buttons.
            menu.set_busy(Power::Restart);
            let canvas = render(&mut renderer, &menu, &ctx, size);
            assert_ne!(pixel(&canvas, body.x0 + 0.5, cy), pal.focus, "{size:?}");
            assert_ne!(pixel(&canvas, body.x1 - 4.0 * s, cy), pal.restart, "{size:?}");
        }
    }

    #[test]
    fn downloading_fits_the_full_menu_and_fills_to_the_reported_percent() {
        let mut ctx = live_in_front();
        ctx.download = Some(downloading());
        let pal = palette(&ctx).1;
        let menu = at(&ctx, Row::Download);
        assert_eq!(
            ctx.rows(),
            [Row::Continue, Row::Home, Row::Exit, Row::NowPlaying, Row::Download, Row::Volume, Row::Brightness, Row::MusicVolume, Row::Power]
        );
        for size in SIZES {
            let layout = Layout::new(&ctx.rows(), size.0, size.1);
            let s = layout.scale;
            assert!(layout.levels.y1 < layout.power_line.unwrap().y0, "{size:?}: everything fits above the power row");
            let r = row_rect(&layout, Row::Download);
            let canvas = render(&mut Renderer::with_fonts(None), &menu, &ctx, size);
            let (x0, x1) = ((r.x0 + DL_PAD * s).round(), (r.x1 - DL_PAD * s).round());
            let y = (r.y0 + DL_BAR_Y * s).round() + (DL_BAR_H * s).round().max(2.0) * 0.5;
            let at = |t: f32| pixel(&canvas, x0 + (x1 - x0) * t, y);
            assert_eq!(at(0.58), pal.primary, "{size:?}");
            assert_ne!(at(0.66), pal.primary, "{size:?}");
        }
    }

    #[test]
    fn sliders_fill_to_their_value() {
        let mut ctx = launcher_empty();
        let pal = palette(&ctx).1;
        let menu = Menu::open(&ctx);
        let mut renderer = Renderer::with_fonts(None);
        let layout = Layout::new(&ctx.rows(), 640, 480);
        let volume = row_rect(&layout, Row::Volume);
        let s = layout.scale;
        let bar_x0 = (volume.x0 + SLIDER_LABEL_X * s + (LABEL_W_EN + 6.0) * s).round();
        let bar_x1 = (volume.x1 - (ROW_PAD + VALUE_W + 6.0) * s).round();
        let at = |canvas: &Canvas, t: f32| pixel(canvas, bar_x0 + (bar_x1 - bar_x0) * t, volume.cy());

        // No mixer: a bare track.
        let none = render(&mut renderer, &menu, &ctx, (640, 480));
        assert_eq!(at(&none, 0.1), at(&none, 0.9));
        ctx.volume = Some(50);
        let half = render(&mut renderer, &menu, &ctx, (640, 480));
        assert_eq!(at(&half, 0.25), pal.primary);
        assert_eq!(at(&half, 0.85), at(&none, 0.85));
        assert_eq!(at(&half, 0.5), pal.knob, "the knob sits at the value");
        // Muted: an empty track, the knob at the start.
        ctx.muted = true;
        let muted = render(&mut renderer, &menu, &ctx, (640, 480));
        assert_eq!(at(&muted, 0.4), at(&none, 0.4));
    }

    #[test]
    fn the_full_menu_fits_every_screen_in_both_languages() {
        let mut ctx = live_in_front();
        ctx.download = Some(downloading());
        for (can_return_home, can_dpad_stick) in [(false, false), (true, false), (true, true)] {
            ctx.can_return_home = can_return_home;
            ctx.can_dpad_stick = can_dpad_stick;
            for zh in [true, false] {
                ctx.zh = zh;
                for (w, h) in SIZES.into_iter().chain([(480, 320), (960, 544), (854, 480)]) {
                    let layout = Layout::new(&ctx.rows(), w, h);
                    assert!(layout.sheet.x0 > w as f32 * 0.25 && layout.sheet.y1 <= h as f32, "{w}x{h}: {:?}", layout.sheet);
                    for pair in layout.rows.windows(2) {
                        assert!(pair[0].1.y1 <= pair[1].1.y0, "{w}x{h} overlap: {:?} vs {:?}", pair[0], pair[1]);
                    }
                    for &(row, rect) in &layout.rows {
                        assert!(
                            rect.x0 >= layout.body.x0 && rect.x1 <= layout.body.x1
                                && rect.y0 >= layout.body.y0 && rect.y1 <= layout.body.y1,
                            "{w}x{h} {row:?} outside body"
                        );
                    }
                    assert!(layout.levels.y1 < layout.power_line.unwrap().y0, "{w}x{h} return_home={can_return_home} dpad={can_dpad_stick}");
                    let canvas = render(&mut Renderer::with_fonts(None), &at(&ctx, Row::Power), &ctx, (w, h));
                    assert_eq!(canvas.px.len(), (w * h) as usize);
                }
            }
        }
    }

    /// A fresh directory for one test's files.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-fn-menu-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes a W×H PNG of one colour.
    fn png(path: &Path, w: i32, h: i32, color: ffi::Color) {
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        unsafe {
            let image = ffi::GenImageColor(w, h, color);
            assert!(ffi::ExportImage(image, name.as_ptr()));
            ffi::UnloadImage(image);
        }
    }

    #[test]
    fn covers_fall_back_to_the_icon_then_a_tile() {
        let dir = scratch("covers");
        let red = dir.join("red.png");
        png(&red, 120, 80, ffi::Color { r: 230, g: 30, b: 40, a: 255 });
        // A PNG named like a JPEG still decodes; garbage does not.
        let green = dir.join("green.jpg");
        png(&dir.join("green.png"), 40, 90, ffi::Color { r: 20, g: 200, b: 60, a: 255 });
        std::fs::rename(dir.join("green.png"), &green).unwrap();
        let broken = dir.join("broken.png");
        std::fs::write(&broken, b"\x89PNG\r\n\x1a\n not really").unwrap();

        let mut ctx = launcher_empty();
        ctx.now_playing = Some(session("a", "play"));
        let tile = palette(&ctx).1.tile;
        let layout = Layout::new(&ctx.rows(), 1024, 768);
        let np = row_rect(&layout, Row::NowPlaying);
        let s = layout.scale;
        let side = (ART * s).round();
        let (art_x0, art_y0) = ((np.x0 + ROW_PAD * s).round(), (np.cy() - side * 0.5).round());
        let art_center = (art_x0 + side * 0.5, art_y0 + side * 0.5);
        let art_corner = (art_x0 + 0.5, art_y0 + 0.5);
        let mut renderer = Renderer::with_fonts(None);
        let menu = Menu::open(&ctx);
        let mut show = |renderer: &mut Renderer, art: Option<&Path>, icon: Option<&Path>| {
            let np = ctx.now_playing.as_mut().unwrap();
            np.art = art.map(Path::to_path_buf);
            np.icon = icon.map(Path::to_path_buf);
            let canvas = render(renderer, &menu, &ctx, (1024, 768));
            (pixel(&canvas, art_center.0, art_center.1), pixel(&canvas, art_corner.0, art_corner.1))
        };

        let (center, corner) = show(&mut renderer, Some(&red), None);
        assert!(near(center, 0xffe6_1e28, 1), "{center:#x}");
        assert!(!near(corner, 0xffe6_1e28, 8), "the corner is rounded off: {corner:#x}");
        assert_eq!(renderer.decodes, 1);
        show(&mut renderer, Some(&red), None);
        assert_eq!(renderer.decodes, 1, "decoded once");

        let (center, _) = show(&mut renderer, Some(&dir.join("missing.png")), Some(&green));
        assert!(near(center, 0xff14_c83c, 1), "{center:#x}");
        let (center, _) = show(&mut renderer, Some(&broken), None);
        assert!(near(center, tile, 1), "{center:#x}");
        let (center, _) = show(&mut renderer, None, None);
        assert!(near(center, tile, 1), "{center:#x}");
        let (center, _) = show(&mut renderer, Some(&dir), Some(&broken));
        assert!(near(center, tile, 1), "{center:#x}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn open_art_file_blocks_symlinks_fifos_forbidden_paths_and_unauthorized_uids() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch("art-hardening");
        let real = dir.join("cover.png");
        png(&real, 16, 16, ffi::Color { r: 20, g: 120, b: 220, a: 255 });
        let me = unsafe { libc::geteuid() };

        // Owner can open its own regular image file.
        assert!(open_art_file(&real, Some(me)).is_some());

        let large = dir.join("large.png");
        std::fs::File::create(&large).unwrap().set_len(ART_BYTES_MAX + 1).unwrap();
        assert!(open_art_file(&large, Some(me)).is_none());

        // Leaf symlink is rejected (O_NOFOLLOW).
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(open_art_file(&link, Some(me)).is_none(), "leaf symlink must be rejected");
        assert!(open_art_file(&link, None).is_none(), "leaf symlink rejected even without peer uid");

        // FIFO is rejected immediately without blocking (O_NONBLOCK + S_ISREG).
        let fifo = dir.join("pipe.png");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(open_art_file(&fifo, Some(me)).is_none(), "FIFO must not block or open");

        // Forbidden paths and parent traversal are rejected.
        for bad in ["/proc/self/cmdline", "/dev/zero", "/etc/hosts", "/data/device/store/account.json", "/tmp/../etc/passwd"] {
            assert!(open_art_file(Path::new(bad), Some(me)).is_none(), "must reject {bad}");
        }

        // Private 0700 subdir with 0600 file is denied to a different non-root UID.
        let priv_dir = dir.join("private");
        std::fs::create_dir(&priv_dir).unwrap();
        std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let priv_art = priv_dir.join("secret.png");
        std::fs::copy(&real, &priv_art).unwrap();
        std::fs::set_permissions(&priv_art, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(open_art_file(&priv_art, Some(me)).is_some(), "owner may read private art");
        let other_uid = if me == 20500 { 20501 } else { 20500 };
        assert!(open_art_file(&priv_art, Some(other_uid)).is_none(), "another UID must not read private art");

        // Even a 0644 file inside a 0700 dir is denied to another UID because ancestor traversal is checked.
        std::fs::set_permissions(&priv_art, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(open_art_file(&priv_art, Some(other_uid)).is_none(), "0700 ancestor must block another UID");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_bad_fonts_draw_no_text() {
        let dir = scratch("fonts");
        assert!(!Renderer::with_fonts(Some(&dir)).has_fonts());
        std::fs::write(dir.join("GizletSans-Regular.ttf"), b"not a font").unwrap();
        std::fs::write(dir.join("GizletSans-Bold.ttf"), b"").unwrap();
        let mut renderer = Renderer::with_fonts(Some(&dir));
        assert!(!renderer.has_fonts());
        let ctx = live_in_front();
        let plain = render(&mut Renderer::with_fonts(None), &Menu::open(&ctx), &ctx, (640, 480));
        assert_eq!(render(&mut renderer, &Menu::open(&ctx), &ctx, (640, 480)).px, plain.px);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn odd_canvases_do_not_panic() {
        let ctx = live_in_front();
        let menu = Menu::open(&ctx);
        let mut renderer = Renderer::with_fonts(None);
        for (w, h) in [(0, 0), (1, 1), (37, 900), (1920, 120), (480, 640)] {
            render(&mut renderer, &menu, &ctx, (w, h));
        }
        let mut short = Canvas { w: 64, h: 64, px: vec![0; 10] };
        renderer.render(&menu, &ctx, &mut short);
        assert_eq!(short.px, vec![0; 10]);
    }

    #[test]
    fn blending_stays_premultiplied() {
        for dst in [0, 0x7300_0000, 0xffff_ffff, 0x8040_2010, 0xff00_0000] {
            for a in [0, 1, 77, 128, 254, 255] {
                let out = lerp(dst, 0xff34_b6ff, a);
                let (r, g, b) = rgb(out);
                assert!(r.max(g).max(b) <= out >> 24, "{dst:#x} {a}: {out:#x}");
                let out = over(dst, scale(0xff34_b6ff, a));
                assert!(near(out, lerp(dst, 0xff34_b6ff, a), 1), "{dst:#x} {a}");
            }
        }
        assert_eq!(lerp(0x7300_0000, 0xff00_0000, 0), 0x7300_0000);
        assert!((normal_cdf(0.0) - 0.5).abs() < 1e-4 && (normal_cdf(1.0) - 0.8413).abs() < 1e-3);
    }

    /// Writes the menu over a sample game frame, and the bare overlay, as
    /// PNGs: `GIZLET_FONT_DIR=… FN_MENU_PNG_DIR=… cargo test -- --ignored menu_pngs`.
    #[test]
    #[ignore]
    fn menu_pngs() {
        let out = PathBuf::from(std::env::var_os("FN_MENU_PNG_DIR").expect("FN_MENU_PNG_DIR"));
        std::fs::create_dir_all(&out).unwrap();
        let mut renderer = Renderer::new();
        eprintln!("fonts: {}", renderer.has_fonts());

        let cover = out.join("cover.png");
        let name = std::ffi::CString::new(cover.to_str().unwrap()).unwrap();
        unsafe {
            let image = ffi::GenImageGradientLinear(
                320,
                220,
                45,
                ffi::Color { r: 0xff, g: 0x7a, b: 0x59, a: 255 },
                ffi::Color { r: 0x5b, g: 0x3c, b: 0xc4, a: 255 },
            );
            assert!(ffi::ExportImage(image, name.as_ptr()));
            ffi::UnloadImage(image);
        }
        let all = vec![Power::Sleep, Power::Restart, Power::PowerOff];
        let mut game = dark(game_with_music());
        game.now_playing.as_mut().unwrap().art = Some(cover);
        let mut game_light = game.clone();
        game_light.dark = false;
        let mut live = dark(live_in_front());
        live.zh = false;
        let mut paused = Context { zh: true, power: all.clone(), clock: "21:40".into(), ..launcher_empty() };
        let mut np = session("io.gizlet.live", "play pause next stop");
        np.playing = false;
        np.background = true;
        paused.now_playing = Some(np);
        paused.volume = Some(30);
        paused.muted = true;
        paused.brightness = Some(100);
        let mut custom = dark(game_with_music());
        custom.foreground = Some("口袋书架".into());
        custom.launcher = true;
        custom.now_playing.as_mut().unwrap().commands = gizlet_session::system_ui::proto::Commands::parse("play pause next previous");
        let mut full = live.clone();
        let mut job = downloading();
        job.detail = "Downloading · 18 / 30 · 1 queued".into();
        full.download = Some(job);
        full.supervisors.push((1, "io.gizlet.live".into(), 11));
        let mut kids = Context { kids: true, now_playing: None, power: vec![Power::Sleep], ..game_with_music() };
        kids.foreground = Some("小小涂色书".into());
        let kids_dark = dark(kids.clone());
        let mut ota = dark(game_with_music());
        ota.update = Update::Installing;
        ota.download = Some(downloading());
        let mut pending = game_light.clone();
        pending.update = Update::Pending;
        pending.foreground = None;
        pending.supervisors.clear();

        use Input::{Right, Up, A};
        for (name, ctx, inputs, busy) in [
            ("game", &game, vec![], false),
            ("game-light", &game_light, vec![], false),
            ("game-np", &game, vec![Input::Down, Input::Down], false),
            ("game-power", &game, vec![Up], false),
            ("custom-launcher", &custom, vec![Up, Right], false),
            ("live-front-en", &live, vec![Input::Down], false),
            ("downloads-full", &full, vec![Input::Down, Input::Down, Input::Down, Input::Down], false),
            ("launcher-paused", &paused, vec![Input::Down, Input::Down], false),
            ("kids", &kids, vec![Up], false),
            ("kids-dark", &kids_dark, vec![], false),
            ("ask-restart", &game_light, vec![Up, Right, A], false),
            ("ask-power-off-ota", &ota, vec![Up, Right, Right, A, Right], false),
            ("ask-restart-pending", &pending, vec![Up, Right, A], false),
            ("busy-power-off", &game, vec![], true),
        ] {
            let mut menu = Menu::open(ctx);
            for input in inputs {
                menu.input(ctx, input);
            }
            if busy {
                menu.set_busy(Power::PowerOff);
            }
            for (w, h) in SIZES {
                let mut canvas = Canvas::new(w, h);
                // The first frame of a fresh renderer rasterizes glyphs, decodes the cover and draws the base.
                let started = std::time::Instant::now();
                Renderer::new().render(&menu, ctx, &mut canvas);
                let cold = started.elapsed();
                renderer.render(&menu, ctx, &mut canvas);
                let started = std::time::Instant::now();
                const FRAMES: u32 = 20;
                for _ in 0..FRAMES {
                    renderer.render(&menu, ctx, &mut canvas);
                }
                eprintln!("{name} {w}x{h}: first frame {cold:?}, then {:?} a frame", started.elapsed() / FRAMES);
                write_png(&canvas, true, &out.join(format!("{name}-{w}x{h}.png")));
            }
        }
    }

    /// Writes CANVAS as a PNG, over a sample game frame or un-premultiplied.
    fn write_png(canvas: &Canvas, over_game: bool, path: &Path) {
        let (w, h) = (canvas.w as usize, canvas.h as usize);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for (i, &p) in canvas.px.iter().enumerate() {
            let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
            let a = p >> 24;
            let (r, g, b) = rgb(p);
            if over_game {
                // Sky, hills and a few blocks.
                let sky = (0x4a as f32 + 60.0 * y, 0x9c as f32 + 40.0 * y, 0xe8 as f32 - 30.0 * y);
                let hill = y > 0.62 + 0.08 * (x * 9.0).sin();
                let block = ((x * 12.0) as i32 + (y * 9.0) as i32) % 5 == 0 && y > 0.35 && y < 0.55;
                let (br, bg, bb) = if hill {
                    (0x3c as f32, 0xa0 as f32, 0x4a as f32)
                } else if block {
                    (0xe0 as f32, 0x9a as f32, 0x3a as f32)
                } else {
                    sky
                };
                let k = (255 - a) as f32 / 255.0;
                rgba.extend([(r as f32 + br * k) as u8, (g as f32 + bg * k) as u8, (b as f32 + bb * k) as u8, 255]);
            } else if a == 0 {
                rgba.extend([0, 0, 0, 0]);
            } else {
                let un = |v: u32| ((v * 255 + a / 2) / a).min(255) as u8;
                rgba.extend([un(r), un(g), un(b), a as u8]);
            }
        }
        let image = ffi::Image {
            data: rgba.as_mut_ptr().cast(),
            width: w as i32,
            height: h as i32,
            mipmaps: 1,
            format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32,
        };
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: RGBA is W×H×4 bytes and outlives the call, which only reads it.
        assert!(unsafe { ffi::ExportImage(image, name.as_ptr()) }, "{}", path.display());
    }

    #[test]
    fn full_row_stack_with_app_swap_fits_480p_and_320p_without_clipping() {
        let mut ctx = crate::menu::tests::game_with_music();
        ctx.can_home = true;
        ctx.can_return_home = true;
        ctx.can_screenshot = true;
        ctx.can_app_swap = true;
        ctx.app_swap_ab = true;
        ctx.can_dpad_stick = true;
        ctx.download = Some(crate::download::Download {
            id: "job-1".into(),
            app_id: "io.gizlet.demo".into(),
            title: "Demo".into(),
            detail: "50%".into(),
            percent: Some(50),
            installed: false,
            cancelling: false,
        });
        let rows = ctx.rows();
        assert!(rows.contains(&Row::AppSwap) && rows.contains(&Row::DpadStick));
        for (w, h) in [(640, 480), (480, 320)] {
            let layout = Layout::new(&rows, w, h);
            let mut prev_y1 = layout.body.y0;
            for &(row, rect) in &layout.rows {
                assert!(rect.y0 >= prev_y1 - 1.0, "{w}x{h} overlap at {row:?}");
                assert!(rect.y1 <= layout.body.y1 + 1.0, "{w}x{h} clipped {row:?}");
                assert!(rect.h() > 10.0, "{w}x{h} collapsed {row:?}");
                prev_y1 = rect.y1;
            }
        }
    }
}
