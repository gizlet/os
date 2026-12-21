//! Draws the FN system menu into a premultiplied ARGB canvas the size of the
//! screen, on the CPU: the overlay plane has no GPU.
//!
//! Everything is laid out in the 640×480 logical pixels of the issue's
//! prototype, scaled by min(w / 640, h / 480) and centred. The scrim, the
//! panel with its shadow and its two dividers change only with the screen and
//! the number of rows, so they are drawn once and copied under every frame;
//! the rows, text and icons go on top, filling rounded rectangles a row span
//! at a time and evaluating the SDF only near their edges.
//!
//! Text and Phosphor icons come from the Runtime's Gizlet Sans
//! (`$GIZLET_FONT_DIR`), memory-mapped once and rasterized by raylib's
//! `LoadFontData` into a glyph cache. Without the fonts the menu draws
//! everything but its text and icons. Covers are decoded with raylib, cropped
//! to a square, resized to the art size and cached by path and mtime.

// Only the Gizlet OS service draws the menu; desktop builds compile it for its tests.
#![cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]

use super::menu::{Button, Context, Menu, NowPlaying, Row};
use gizlet_launcher::osd::{sd_round_rect, Canvas};
use rayui::ffi;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// ---------------------------------------------------------------------------
// Look: the `.m-*` CSS of the issue's prototype, in logical pixels.
// ---------------------------------------------------------------------------

const LOGICAL_W: f32 = 640.0;
const LOGICAL_H: f32 = 480.0;
const PANEL_W: f32 = 372.0;
const PANEL_R: f32 = 18.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 8.0;
/// The header: 6 above a 26-high line, 8 below, then a 1 px line and a 4 px gap.
const HEAD_H: f32 = 40.0;
const HEAD_GAP: f32 = 4.0;
const HEAD_PAD_X: f32 = 8.0;
const ROW_H: f32 = 34.0;
const ROW_R: f32 = 10.0;
/// Inside a row: 10 padding, an 18-wide icon column, a 10 gap, then the label.
const ROW_PAD: f32 = 10.0;
const ICON_COL: f32 = 18.0;
const LABEL_X: f32 = ROW_PAD + ICON_COL + 10.0;
const ICON_EM: f32 = 16.0;
const LABEL_W_ZH: f32 = 72.0;
const LABEL_W_EN: f32 = 96.0;
const VALUE_W: f32 = 28.0;
const BAR_H: f32 = 6.0;
/// Two text lines over a full-width progress track.
const DOWNLOAD_H: f32 = 62.0;
const DOWNLOAD_FILL: Paint = 0xff2a_a4f8;
/// The now-playing row: 2 margin above and below an 84-high box.
const NP_H: f32 = 84.0;
const NP_MARGIN: f32 = 2.0;
const NP_R: f32 = 12.0;
const NP_PAD_Y: f32 = 8.0;
const ART: f32 = 62.0;
const ART_R: f32 = 12.0;
const ART_ICON_EM: f32 = 26.0;
const NP_TEXT_X: f32 = ROW_PAD + ART + 12.0;
const TITLE_LINE: f32 = 19.5;
const SUBTITLE_LINE: f32 = 17.25;
const BUTTONS_GAP_Y: f32 = 5.0;
const BUTTON_H: f32 = 26.0;
const BUTTON_W: f32 = 34.0;
const BUTTON_R: f32 = 8.0;
const BUTTON_PAD: f32 = 8.0;
const BUTTON_GAP: f32 = 6.0;
/// The footer: a 4 gap, a 1 px line, 8 padding, a 20-high line of hints, 2 padding.
const FOOT_H: f32 = 35.0;
const KEYCAP_H: f32 = 14.0;
const KEYCAP_PAD: f32 = 5.0;
const KEYCAP_R: f32 = 4.0;
const HINT_GAP: f32 = 14.0;
const RING_W: f32 = 2.0;
/// `box-shadow: 0 20px 50px rgba(0,0,0,.5)`.
const SHADOW_Y: f32 = 20.0;
const SHADOW_BLUR: f32 = 50.0;
const SHADOW_ALPHA: f32 = 0.5;

/// A colour with straight alpha, `0xAARRGGBB`.
type Paint = u32;
/// 45 % black, premultiplied.
const SCRIM: u32 = 0x7300_0000;
const PANEL: Paint = 0xf218_1a1f;
const RIM: Paint = 0x14ff_ffff;
const DIVIDER: Paint = 0x14ff_ffff;
const FOCUS_FILL: Paint = 0x17ff_ffff;
/// The Launcher's primary.
const FOCUS_RING: Paint = 0xff34_b6ff;
const TEXT: Paint = 0xfff2_eee7;
const TEXT_DIM: Paint = 0xff9a_a0ac;
const ICON: Paint = 0xffc4_c9d4;
const ACCENT: Paint = 0xff8f_d6ff;
const DISABLED: Paint = 0xff6b_717c;
const TRACK: Paint = 0x24ff_ffff;
const FILL: Paint = 0xfff3_f0ea;
const FILL_MUTED: Paint = 0xff8c_95a8;
const VALUE: Paint = 0xffc4_c9d4;
const BUTTON: Paint = 0x14ff_ffff;
const BUTTON_TEXT: Paint = 0xffe9_e6e0;
const SELECTED: Paint = 0xff34_b6ff;
const SELECTED_TEXT: Paint = 0xff06_121c;
const KEYCAP: Paint = 0x1fff_ffff;
const KEYCAP_TEXT: Paint = 0xffe9_e6e0;
const TILE: Paint = 0xff31_4560;
const TILE_ICON: Paint = 0xffff_ffff;

/// Phosphor icons in Gizlet Sans.
mod icon {
    pub const PLAY: char = '\u{e3d0}';
    pub const PAUSE: char = '\u{e39e}';
    pub const SKIP_BACK: char = '\u{e5a4}';
    pub const SKIP_FORWARD: char = '\u{e5a6}';
    pub const STOP: char = '\u{e46c}';
    pub const HOUSE: char = '\u{e2c2}';
    pub const X: char = '\u{e4f6}';
    pub const SPEAKER_HIGH: char = '\u{e44a}';
    pub const SPEAKER_X: char = '\u{e45c}';
    pub const SUN: char = '\u{e472}';
    pub const MUSIC_NOTE: char = '\u{e33c}';
    pub const ARROW_SQUARE_OUT: char = '\u{e5de}';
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

    fn cy(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }
}

/// Logical pixels to screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    s: f32,
    ox: f32,
    oy: f32,
}

impl Frame {
    fn new(w: u32, h: u32) -> Frame {
        let s = (w as f32 / LOGICAL_W).min(h as f32 / LOGICAL_H);
        Frame { s, ox: (w as f32 - LOGICAL_W * s) * 0.5, oy: (h as f32 - LOGICAL_H * s) * 0.5 }
    }

    /// A logical rectangle, with its edges on whole pixels.
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            x0: (self.ox + x * self.s).round(),
            y0: (self.oy + y * self.s).round(),
            x1: (self.ox + (x + w) * self.s).round(),
            y1: (self.oy + (y + h) * self.s).round(),
        }
    }

    /// A 1 logical px line, at least one pixel thick.
    fn line(&self, x: f32, y: f32, w: f32) -> Rect {
        let mut r = self.rect(x, y, w, 1.0);
        r.y1 = r.y0 + self.s.round().max(1.0);
        r
    }

    fn y(&self, y: f32) -> f32 {
        self.oy + y * self.s
    }
}

/// Where the menu's parts go on a screen, in pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Screen pixels per logical pixel.
    pub scale: f32,
    pub panel: Rect,
    /// The header's text box: the title starts at its left, the clock ends at its right.
    pub head: Rect,
    pub head_line: Rect,
    /// Each row's box: what the focus fills and rings.
    pub rows: Vec<(Row, Rect)>,
    pub foot_line: Rect,
    /// The vertical centre of the footer's hints.
    pub foot_cy: f32,
}

impl Layout {
    /// Lays out ROWS on a W×H screen.
    pub fn new(rows: &[Row], w: u32, h: u32) -> Layout {
        let f = Frame::new(w, h);
        let rows_h: f32 = rows.iter().map(|&r| row_height(r)).sum();
        let panel_h = PAD_Y + HEAD_H + 1.0 + HEAD_GAP + rows_h + FOOT_H + PAD_Y;
        let (px, py) = ((LOGICAL_W - PANEL_W) * 0.5, (LOGICAL_H - panel_h) * 0.5);
        let (cx, cw) = (px + PAD_X, PANEL_W - 2.0 * PAD_X);

        let mut y = py + PAD_Y + HEAD_H + 1.0 + HEAD_GAP;
        let rects = rows
            .iter()
            .map(|&row| {
                let rect = match row {
                    Row::NowPlaying => f.rect(cx, y + NP_MARGIN, cw, NP_H),
                    _ => f.rect(cx, y, cw, row_height(row)),
                };
                y += row_height(row);
                (row, rect)
            })
            .collect();
        Layout {
            scale: f.s,
            panel: f.rect(px, py, PANEL_W, panel_h),
            head: f.rect(cx + HEAD_PAD_X, py + (PAD_Y + HEAD_H - 26.0) * 0.5, cw - 2.0 * HEAD_PAD_X, 26.0),
            head_line: f.line(cx, py + PAD_Y + HEAD_H, cw),
            rows: rects,
            foot_line: f.line(cx, y + 4.0, cw),
            foot_cy: f.y(y + 4.0 + 1.0 + 8.0 + 10.0),
        }
    }
}

fn row_height(row: Row) -> f32 {
    match row {
        Row::NowPlaying => NP_H + 2.0 * NP_MARGIN,
        Row::Download => DOWNLOAD_H,
        _ => ROW_H,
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
    /// The scrim, the shadowed panel and its dividers for the last layout.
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

    /// A nonmodal warning on the host plane. Leave everything outside the
    /// banner transparent and allow the FN menu to replace it immediately.
    pub fn memory_warning(&mut self, canvas: &mut Canvas, message: &str) {
        let frame = Frame::new(canvas.w, canvas.h);
        let rect = frame.rect(56.0, 418.0, 528.0, 42.0);
        fill_rrect(canvas, rect, 12.0 * frame.s, PANEL);
        ring(canvas, rect, 12.0 * frame.s, 1.5 * frame.s, 0xffff_c164);
        let at = At::center(canvas.w as f32 * 0.5, rect.cy(), rect.w() - 24.0 * frame.s);
        self.text(canvas, Font::bold(17.0 * frame.s), message, at, TEXT);
    }

    /// Draws MENU over the whole CANVAS: a dark scrim over the app and the panel.
    pub fn render(&mut self, menu: &Menu, ctx: &Context, canvas: &mut Canvas) {
        if canvas.w == 0 || canvas.h == 0 || canvas.px.len() != canvas.w as usize * canvas.h as usize {
            return;
        }
        let layout = Layout::new(&ctx.rows(), canvas.w, canvas.h);
        self.base(&layout, canvas);
        self.header(&layout, ctx, canvas);
        // The focused row by kind, which survives a context the menu was not refreshed for; else by index.
        let focus = layout.rows.iter().position(|&(row, _)| row == menu.row()).unwrap_or(menu.focus());
        for (i, &(row, rect)) in layout.rows.iter().enumerate() {
            let focused = i == focus;
            if focused {
                let r = if row == Row::NowPlaying { NP_R } else { ROW_R } * layout.scale;
                fill_rrect(canvas, rect, r, FOCUS_FILL);
                ring(canvas, rect, r, RING_W * layout.scale, FOCUS_RING);
            }
            match row {
                Row::Continue => self.plain_row(canvas, &layout, rect, icon::PLAY, if ctx.zh { "继续" } else { "Continue" }, TEXT),
                Row::Home => {
                    let label = if ctx.zh { "回主页，继续播放" } else { "Go Home and Keep Playing" };
                    self.plain_row(canvas, &layout, rect, icon::HOUSE, label, ACCENT)
                }
                Row::Exit => {
                    let app = ctx.foreground.as_deref().unwrap_or_default();
                    let label = if ctx.zh { format!("退出 {app}") } else { format!("Quit {app}") };
                    self.plain_row(canvas, &layout, rect, icon::X, &label, TEXT)
                }
                Row::NowPlaying => {
                    if let Some(np) = &ctx.now_playing {
                        let selected = if focused { menu.button() } else { None };
                        self.now_playing(canvas, &layout, rect, ctx, np, selected);
                    }
                }
                Row::MusicVolume => {
                    let label = if ctx.zh { "音乐音量" } else { "Music Volume" };
                    self.slider(canvas, &layout, rect, ctx, icon::MUSIC_NOTE, label, Some(ctx.music_volume), false);
                }
                Row::Download => self.download(canvas, &layout, rect, ctx, menu.confirming_switch()),
                Row::Volume => {
                    let glyph = if ctx.muted { icon::SPEAKER_X } else { icon::SPEAKER_HIGH };
                    let label = if ctx.zh { "整体音量" } else { "Volume" };
                    self.slider(canvas, &layout, rect, ctx, glyph, label, ctx.volume, ctx.muted);
                }
                Row::Brightness => {
                    let label = if ctx.zh { "亮度" } else { "Brightness" };
                    self.slider(canvas, &layout, rect, ctx, icon::SUN, label, ctx.brightness, false);
                }
            }
        }
        self.footer(&layout, ctx, menu, canvas);
    }

    /// Copies the scrim, the panel and its dividers in, drawing them first if the layout changed.
    fn base(&mut self, layout: &Layout, canvas: &mut Canvas) {
        let key = (canvas.w, canvas.h, layout.panel, layout.head_line, layout.foot_line);
        if let Some(base) = self.base.as_ref().filter(|b| b.key == key) {
            canvas.px.copy_from_slice(&base.px);
            return;
        }
        let s = layout.scale;
        canvas.px.fill(SCRIM);
        shadow(canvas, layout.panel, PANEL_R * s, s);
        fill_rrect(canvas, layout.panel, PANEL_R * s, PANEL);
        ring(canvas, layout.panel, PANEL_R * s, s.max(1.0), RIM);
        fill_rrect(canvas, layout.head_line, 0.0, DIVIDER);
        fill_rrect(canvas, layout.foot_line, 0.0, DIVIDER);
        self.base = Some(Base { key, px: canvas.px.clone() });
    }

    fn header(&mut self, layout: &Layout, ctx: &Context, canvas: &mut Canvas) {
        let s = layout.scale;
        let head = layout.head;
        let title = match &ctx.foreground {
            Some(app) => app.as_str(),
            None if ctx.zh => "主页",
            None => "Home",
        };
        let battery = ctx.battery.map(|b| match (ctx.zh, b.charging) {
            (true, true) => format!("充电中 {}%", b.percent),
            (true, false) => format!("电量 {}%", b.percent),
            (false, true) => format!("Charging {}%", b.percent),
            (false, false) => format!("Battery {}%", b.percent),
        });
        let status = [Some(ctx.clock.clone()).filter(|c| !c.is_empty()), battery].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let status_w = self.text(canvas, Font::regular(12.0 * s), &status, At::right(head.x1, head.cy(), head.w()), TEXT_DIM);
        let gap = if status_w > 0.0 { 12.0 * s } else { 0.0 };
        self.text(canvas, Font::bold(15.0 * s), title, At::left(head.x0, head.cy(), head.w() - status_w - gap), TEXT);
    }

    #[allow(clippy::too_many_arguments)]
    fn plain_row(&mut self, canvas: &mut Canvas, layout: &Layout, rect: Rect, glyph: char, label: &str, color: Paint) {
        let s = layout.scale;
        let icon_color = if color == TEXT { ICON } else { color };
        self.icon(canvas, glyph, ICON_EM * s, rect.x0 + (ROW_PAD + ICON_COL * 0.5) * s, rect.cy(), icon_color);
        let x = rect.x0 + LABEL_X * s;
        self.text(canvas, Font::regular(15.0 * s), label, At::left(x, rect.cy(), rect.x1 - ROW_PAD * s - x), color);
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(&mut self, canvas: &mut Canvas, layout: &Layout, rect: Rect, ctx: &Context, glyph: char, label: &str, value: Option<u8>, muted: bool) {
        let s = layout.scale;
        let (label_color, icon_color) = if value.is_some() { (TEXT, ICON) } else { (DISABLED, DISABLED) };
        self.icon(canvas, glyph, ICON_EM * s, rect.x0 + (ROW_PAD + ICON_COL * 0.5) * s, rect.cy(), icon_color);
        let label_w = if ctx.zh { LABEL_W_ZH } else { LABEL_W_EN };
        let x = rect.x0 + LABEL_X * s;
        self.text(canvas, Font::regular(14.0 * s), label, At::left(x, rect.cy(), label_w * s), label_color);

        let bar_x0 = (x + (label_w + 10.0) * s).round();
        let bar_x1 = (rect.x1 - (ROW_PAD + VALUE_W + 10.0) * s).round();
        let bar_h = (BAR_H * s).round().max(2.0);
        let bar_y0 = (rect.cy() - bar_h * 0.5).round();
        let bar = Rect { x0: bar_x0, y0: bar_y0, x1: bar_x1.max(bar_x0), y1: bar_y0 + bar_h };
        fill_rrect(canvas, bar, bar_h * 0.5, TRACK);
        if let Some(v) = value.filter(|&v| v > 0) {
            let w = (bar.w() * f32::from(v.min(100)) / 100.0).max(bar_h).min(bar.w());
            fill_rrect(canvas, Rect { x1: bar.x0 + w, ..bar }, bar_h * 0.5, if muted { FILL_MUTED } else { FILL });
        }
        let text = value.map_or_else(|| "—".to_string(), |v| v.to_string());
        let color = if value.is_some() { VALUE } else { DISABLED };
        self.text(canvas, Font::bold(12.0 * s), &text, At::right(rect.x1 - ROW_PAD * s, rect.cy(), VALUE_W * s), color);
    }

    #[allow(clippy::too_many_arguments)]
    fn now_playing(&mut self, canvas: &mut Canvas, layout: &Layout, rect: Rect, ctx: &Context, np: &NowPlaying, selected: Option<Button>) {
        let s = layout.scale;
        let art_x0 = (rect.x0 + ROW_PAD * s).round();
        let art_side = (ART * s).round();
        let art_y0 = (rect.cy() - art_side * 0.5).round();
        let art = Rect {
            x0: art_x0,
            y0: art_y0,
            x1: art_x0 + art_side,
            y1: art_y0 + art_side,
        };
        let size = art.w() as u32;
        match self.cover(&[np.art.as_deref().map(|p| (p, np.art_uid)), np.icon.as_deref().map(|p| (p, None))], size) {
            Some(key) => {
                if let Some(Some(bitmap)) = self.art.get(&key) {
                    blit_rounded(canvas, art, ART_R * s, bitmap);
                }
            }
            None => {
                fill_rrect(canvas, art, ART_R * s, TILE);
                self.icon(canvas, icon::MUSIC_NOTE, ART_ICON_EM * s, (art.x0 + art.x1) * 0.5, art.cy(), TILE_ICON);
            }
        }

        let x = rect.x0 + NP_TEXT_X * s;
        let max = rect.x1 - ROW_PAD * s - x;
        let top = rect.y0 + NP_PAD_Y * s;
        let title = [&np.title, &np.app_name].into_iter().find(|t| !t.is_empty()).map_or(if ctx.zh { "正在播放" } else { "Now Playing" }, |t| t.as_str());
        self.text(canvas, Font::bold(15.0 * s), title, At::left(x, top + TITLE_LINE * 0.5 * s, max), TEXT);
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
        self.text(canvas, Font::regular(11.5 * s), &subtitle, At::left(x, top + (TITLE_LINE + SUBTITLE_LINE * 0.5) * s, max), TEXT_DIM);

        let by0 = (top + (TITLE_LINE + SUBTITLE_LINE + BUTTONS_GAP_Y) * s).round();
        let by1 = by0 + (BUTTON_H * s).round();
        let mut bx = x.round();
        for button in ctx.buttons() {
            let on = selected == Some(button);
            let (bg, fg) = if on { (SELECTED, SELECTED_TEXT) } else { (BUTTON, BUTTON_TEXT) };
            let open = if ctx.zh { "打开" } else { "Open" };
            let glyph = match button {
                Button::Previous => icon::SKIP_BACK,
                Button::PlayPause if np.playing => icon::PAUSE,
                Button::PlayPause => icon::PLAY,
                Button::Next => icon::SKIP_FORWARD,
                Button::Stop => icon::STOP,
                Button::Open => icon::ARROW_SQUARE_OUT,
            };
            let w = if button == Button::Open {
                let label = self.measure(Font::regular(12.0 * s), open).max(if self.has_fonts() { 0.0 } else { 24.0 * s });
                (BUTTON_PAD * 2.0 + ICON_EM + 4.0) * s + label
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
                let ix = b.x0 + (BUTTON_PAD + ICON_EM * 0.5) * s;
                self.icon(canvas, glyph, ICON_EM * s, ix, b.cy(), fg);
                let tx = b.x0 + (BUTTON_PAD + ICON_EM + 4.0) * s;
                self.text(canvas, Font::regular(12.0 * s), open, At::left(tx, b.cy(), b.x1 - tx), fg);
            } else {
                self.icon(canvas, glyph, ICON_EM * s, (b.x0 + b.x1) * 0.5, b.cy(), fg);
            }
            bx += w + (BUTTON_GAP * s).round();
        }
    }

    fn download(&mut self, canvas: &mut Canvas, layout: &Layout, rect: Rect, ctx: &Context, confirm: bool) {
        let Some(job) = &ctx.download else { return };
        let s = layout.scale;
        let x0 = rect.x0 + ROW_PAD * s;
        let x1 = rect.x1 - ROW_PAD * s;
        let title_y = rect.y0 + 16.0 * s;
        let width = job.percent.map_or(0.0, |pct| {
            self.text(canvas, Font::bold(14.0 * s), &format!("{pct}%"), At::right(x1, title_y, 48.0 * s), TEXT) + 8.0 * s
        });
        self.text(canvas, Font::bold(14.0 * s), &job.title, At::left(x0, title_y, x1 - x0 - width), TEXT);
        let prompt;
        let (detail, color) = if confirm {
            let n = ctx.supervisors.iter().rev().take_while(|(_, id, _)| *id != job.app_id).count();
            prompt = match (ctx.zh, n) {
                (true, 1) => "退出当前应用并切换？未保存的进度可能丢失。".into(),
                (true, _) => format!("退出 {n} 个应用并切换？未保存的进度可能丢失。"),
                (false, 1) => "Quit and switch? Unsaved progress may be lost.".into(),
                (false, _) => format!("Quit {n} apps? Unsaved progress may be lost."),
            };
            (prompt.as_str(), ACCENT)
        } else {
            (job.detail.as_str(), TEXT_DIM)
        };
        self.text(canvas, Font::regular(12.0 * s), detail, At::left(x0, rect.y0 + 34.0 * s, x1 - x0), color);
        let bar = Rect { x0, y0: rect.y1 - (ROW_PAD + BAR_H) * s, x1, y1: rect.y1 - ROW_PAD * s };
        fill_rrect(canvas, bar, BAR_H * s * 0.5, TRACK);
        if let Some(pct) = job.percent.filter(|&p| p > 0) {
            let bar_h = bar.h();
            let w = (bar.w() * f32::from(pct.min(100)) / 100.0).max(bar_h).min(bar.w());
            fill_rrect(canvas, Rect { x1: x0 + w, ..bar }, bar_h * 0.5, DOWNLOAD_FILL);
        }
    }

    fn footer(&mut self, layout: &Layout, ctx: &Context, menu: &Menu, canvas: &mut Canvas) {
        let s = layout.scale;
        let hints: &[(&str, &str)] = match (menu.row(), menu.confirming_switch(), ctx.zh) {
            (Row::Download, true, true) => &[("A", "退出并切换"), ("B", "返回")],
            (Row::Download, true, false) => &[("A", "Quit and switch"), ("B", "Back")],
            (Row::Download, false, true) => &[("A", "打开应用"), ("X", "取消下载"), ("B", "关闭")],
            (Row::Download, false, false) => &[("A", "Open app"), ("X", "Cancel download"), ("B", "Close")],
            (_, _, true) => &[("A", "确定"), ("B", "关闭"), ("FN", "关闭"), ("◀ ▶", "调节")],
            (_, _, false) => &[("A", "OK"), ("B", "Close"), ("FN", "Close"), ("◀ ▶", "Adjust")],
        };
        let hints: Vec<_> = hints.iter().copied().filter(|(key, _)| {
            menu.row() != Row::Download || ctx.download.as_ref().is_some_and(|d| match *key {
                "A" => d.installed,
                "X" => !d.cancelling,
                _ => true,
            })
        }).collect();
        let (key_font, label_font) = (Font::bold(10.0 * s), Font::regular(11.5 * s));
        let widths: Vec<(f32, f32)> =
            hints.iter().map(|(key, label)| (self.measure(key_font, key) + 2.0 * KEYCAP_PAD * s, self.measure(label_font, label))).collect();
        let total: f32 = widths.iter().map(|(k, l)| k + 4.0 * s + l).sum::<f32>() + HINT_GAP * s * (hints.len() - 1) as f32;
        let cy = layout.foot_cy;
        let mut x = ((layout.panel.x0 + layout.panel.x1 - total) * 0.5).round();
        for ((key, label), (kw, lw)) in hints.iter().zip(widths) {
            let kh = (KEYCAP_H * s).round();
            let cap = Rect { x0: x, y0: (cy - kh * 0.5).round(), x1: x + kw.round(), y1: (cy - kh * 0.5).round() + kh };
            fill_rrect(canvas, cap, KEYCAP_R * s, KEYCAP);
            self.text(canvas, key_font, key, At::center((cap.x0 + cap.x1) * 0.5, cap.cy(), kw), KEYCAP_TEXT);
            let lx = cap.x1 + 4.0 * s;
            self.text(canvas, label_font, label, At::left(lx, cy, lw + 1.0), TEXT_DIM);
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

/// The last base layer drawn, and what it was drawn for.
struct Base {
    key: (u32, u32, Rect, Rect, Rect),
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
    } else if f_gid == uid || f_gid == gizlet_launcher::accounts::HOME_GID {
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
        if gizlet_launcher::remote::fs::virtual_fs(file.as_raw_fd()) {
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
    if !gizlet_launcher::image_size::fits(gizlet_launcher::image_size::dimensions(std::io::Cursor::new(&data)), ART_PIXELS_MAX) {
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

/// The panel's drop shadow, outside PANEL: a Gaussian falloff of its distance to the shifted panel.
fn shadow(canvas: &mut Canvas, panel: Rect, r: f32, s: f32) {
    let sigma = SHADOW_BLUR * 0.5 * s;
    let reach = 3.0 * sigma;
    let dy = SHADOW_Y * s;
    let (cx, cy, hx, hy) = ((panel.x0 + panel.x1) * 0.5, panel.cy() + dy, panel.w() * 0.5, panel.h() * 0.5);
    // The alpha at each half pixel of distance from -reach to reach.
    let lut: Vec<u32> = (0..=(reach * 4.0).ceil() as usize)
        .map(|i| {
            let d = i as f32 * 0.5 - reach;
            (SHADOW_ALPHA * normal_cdf(-d / sigma) * 255.0 + 0.5) as u32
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
    use super::super::menu::tests::{downloading, game_with_music, launcher_empty, live_in_front, session};
    use super::super::menu::Input;
    use super::*;

    const SIZES: [(u32, u32); 2] = [(640, 480), (1024, 768)];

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
    fn draws_the_scrim_the_panel_and_the_focus_without_fonts() {
        let panel_inside = lerp(SCRIM, PANEL | 0xff00_0000, PANEL >> 24);
        for ctx in [game_with_music(), live_in_front(), launcher_empty()] {
            for size in SIZES {
                let mut renderer = Renderer::with_fonts(None);
                let menu = Menu::open(&ctx);
                let canvas = render(&mut renderer, &menu, &ctx, size);
                let layout = Layout::new(&ctx.rows(), size.0, size.1);
                let s = layout.scale;
                let what = format!("{size:?} {:?}", ctx.rows());

                // Premultiplied, the scrim everywhere away from the panel.
                assert!(canvas.px.iter().all(|&p| { let (r, g, b) = rgb(p); r.max(g).max(b) <= p >> 24 }), "{what}");
                for (x, y) in [(0, 0), (size.0 - 1, 0), (0, size.1 - 1), (size.0 - 1, size.1 - 1), (2, size.1 / 2)] {
                    assert_eq!(pixel(&canvas, x as f32, y as f32), SCRIM, "{what} at {x},{y}");
                }

                // A centred panel 372 logical px wide, as tall as its rows.
                let p = layout.panel;
                assert!((p.w() - 372.0 * s).abs() <= 1.0, "{what}: {p:?}");
                assert!(((p.x0 + p.x1) * 0.5 - size.0 as f32 * 0.5).abs() <= 1.0, "{what}: {p:?}");
                assert!(((p.y0 + p.y1) * 0.5 - size.1 as f32 * 0.5).abs() <= 1.0, "{what}: {p:?}");
                let rows_h: f32 = ctx.rows().iter().map(|&r| row_height(r)).sum();
                assert!((p.h() - (rows_h + 2.0 * PAD_Y + HEAD_H + 1.0 + HEAD_GAP + FOOT_H) * s).abs() <= 1.0, "{what}");
                assert!(p.y0 >= 0.0 && p.y1 <= size.1 as f32, "{what}");
                assert!(near(pixel(&canvas, p.x0 + 5.0 * s, p.cy()), panel_inside, 2), "{what}");
                assert!(near(pixel(&canvas, p.x1 - 5.0 * s, p.y0 + 30.0 * s), panel_inside, 2), "{what}");
                // The shadow darkens the scrim just outside the panel, more below it.
                let left = pixel(&canvas, p.x0 - 2.0, p.cy());
                let below = pixel(&canvas, (p.x0 + p.x1) * 0.5, p.y1 + 4.0);
                assert!(rgb(left) == (0, 0, 0) && left >> 24 > SCRIM >> 24 && left >> 24 < 0xd0, "{what}: {left:#x}");
                assert!(below >> 24 > left >> 24, "{what}: {below:#x}");
                // The rim, a little lighter than the panel.
                let rim = pixel(&canvas, p.x0 + 0.5, p.cy());
                assert!(rgb(rim).0 > rgb(panel_inside).0, "{what}: {rim:#x}");

                // Rows stack inside the panel; the focus ring is on the focused one only.
                assert_eq!(layout.rows.len(), ctx.rows().len());
                for pair in layout.rows.windows(2) {
                    assert!(pair[0].1.y1 <= pair[1].1.y0, "{what}");
                }
                for &(row, rect) in &layout.rows {
                    assert!(rect.x0 > p.x0 && rect.x1 < p.x1 && rect.y0 > layout.head_line.y1 && rect.y1 < layout.foot_line.y0, "{what}");
                    let edge = pixel(&canvas, rect.x0 + 0.5, rect.cy());
                    let inside = pixel(&canvas, rect.x0 + 4.0 * s, rect.y0 + 3.0 * s);
                    if row == menu.row() {
                        assert_eq!(edge, FOCUS_RING, "{what} {row:?}");
                        assert!(rgb(inside).0 > rgb(panel_inside).0, "{what} {row:?}: the focus fill");
                    } else {
                        assert!(near(edge, panel_inside, 2), "{what} {row:?}: {edge:#x}");
                        assert!(near(inside, panel_inside, 2), "{what} {row:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_focus_follows_the_menu_and_the_buttons() {
        let ctx = game_with_music();
        let mut renderer = Renderer::with_fonts(None);
        let mut menu = Menu::open(&ctx);
        menu.input(&ctx, Input::Down);
        menu.input(&ctx, Input::Down);
        assert_eq!(menu.row(), Row::NowPlaying);
        let layout = Layout::new(&ctx.rows(), 1024, 768);
        let canvas = render(&mut renderer, &menu, &ctx, (1024, 768));
        let np = layout.rows[2].1;
        assert_eq!(pixel(&canvas, np.x0 + 0.5, np.cy()), FOCUS_RING);
        assert_ne!(pixel(&canvas, layout.rows[0].1.x0 + 0.5, layout.rows[0].1.cy()), FOCUS_RING);

        // The selected button is the primary: ⏯ is the second.
        let s = layout.scale;
        let buttons_cy = np.y0 + (NP_PAD_Y + TITLE_LINE + SUBTITLE_LINE + BUTTONS_GAP_Y + BUTTON_H * 0.5) * s;
        let button_x = |i: f32| np.x0 + NP_TEXT_X * s + (BUTTON_W + BUTTON_GAP) * s * i + 3.0 * s;
        assert_eq!(pixel(&canvas, button_x(1.0), buttons_cy), SELECTED);
        assert_ne!(pixel(&canvas, button_x(0.0), buttons_cy), SELECTED);
        menu.input(&ctx, Input::Left);
        let canvas = render(&mut renderer, &menu, &ctx, (1024, 768));
        assert_eq!(pixel(&canvas, button_x(0.0), buttons_cy), SELECTED);
        assert_ne!(pixel(&canvas, button_x(1.0), buttons_cy), SELECTED);

        // Away from the row, no button is selected.
        menu.input(&ctx, Input::Down);
        let canvas = render(&mut renderer, &menu, &ctx, (1024, 768));
        assert!((0..4).all(|i| pixel(&canvas, button_x(i as f32), buttons_cy) != SELECTED));
    }

    #[test]
    fn downloading_fits_the_full_menu_and_fills_to_the_reported_percent() {
        let mut ctx = live_in_front();
        ctx.download = Some(downloading());
        let mut menu = Menu::open(&ctx);
        for _ in 0..5 {
            menu.input(&ctx, Input::Down);
        }
        assert_eq!(menu.row(), Row::Download);
        for (w, h) in SIZES {
            let layout = Layout::new(&ctx.rows(), w, h);
            assert!(layout.panel.y0 >= 0.0 && layout.panel.y1 <= h as f32);
            assert!(layout.rows.windows(2).all(|rows| rows[0].1.y1 <= rows[1].1.y0));
            let r = layout.rows[menu.focus()].1;
            let canvas = render(&mut Renderer::with_fonts(None), &menu, &ctx, (w, h));
            let pad = ROW_PAD * layout.scale;
            let y = r.y1 - pad - BAR_H * layout.scale * 0.5;
            let at = |t| pixel(&canvas, r.x0 + pad + (r.w() - 2.0 * pad) * t, y);
            assert_eq!(at(0.60), DOWNLOAD_FILL);
            assert_ne!(at(0.64), DOWNLOAD_FILL);
        }
    }

    #[test]
    fn layout_centers_head_and_one_percent_download_bar_stays_in_track() {
        let mut ctx = live_in_front();
        let mut job = downloading();
        job.percent = Some(1);
        ctx.download = Some(job);
        let mut menu = Menu::open(&ctx);
        for _ in 0..5 {
            menu.input(&ctx, Input::Down);
        }
        assert_eq!(menu.row(), Row::Download);
        for (w, h) in SIZES {
            let layout = Layout::new(&ctx.rows(), w, h);
            let s = layout.scale;
            // Head rect is vertically centered between panel top and head_line.
            let top_gap = layout.head.y0 - layout.panel.y0;
            let bot_gap = layout.head_line.y0 - layout.head.y1;
            assert!((top_gap - bot_gap).abs() <= 1.0, "{w}x{h}: top={top_gap}, bot={bot_gap}");

            // At 1% progress the rounded fill pill is clamped to >= bar_h so it never protrudes above/below the track.
            let r = layout.rows[menu.focus()].1;
            let canvas = render(&mut Renderer::with_fonts(None), &menu, &ctx, (w, h));
            let pad = ROW_PAD * s;
            let bar_y1 = r.y1 - pad;
            let bar_y0 = bar_y1 - BAR_H * s;
            let bar_cy = (bar_y0 + bar_y1) * 0.5;
            assert_eq!(pixel(&canvas, r.x0 + pad + BAR_H * s * 0.5, bar_cy), DOWNLOAD_FILL);
            assert_ne!(pixel(&canvas, r.x0 + pad + BAR_H * s * 0.5, bar_y0 - 2.0), DOWNLOAD_FILL);
            assert_ne!(pixel(&canvas, r.x0 + pad + BAR_H * s * 0.5, bar_y1 + 2.0), DOWNLOAD_FILL);
        }
    }

    #[test]
    fn sliders_fill_to_their_value() {
        let mut ctx = launcher_empty();
        let menu = Menu::open(&ctx);
        let mut renderer = Renderer::with_fonts(None);
        let layout = Layout::new(&ctx.rows(), 640, 480);
        let (_, volume) = layout.rows[0];
        let s = layout.scale;
        let bar_x0 = volume.x0 + (LABEL_X + LABEL_W_EN + 10.0) * s;
        let bar_x1 = volume.x1 - (ROW_PAD + VALUE_W + 10.0) * s;
        let at = |canvas: &Canvas, t: f32| pixel(canvas, bar_x0 + (bar_x1 - bar_x0) * t, volume.cy());

        // No mixer: a bare track.
        let none = render(&mut renderer, &menu, &ctx, (640, 480));
        assert!(near(at(&none, 0.1), at(&none, 0.9), 0));
        ctx.volume = Some(50);
        let half = render(&mut renderer, &menu, &ctx, (640, 480));
        assert!(rgb(at(&half, 0.25)).0 > 0xc0, "{:#x}", at(&half, 0.25));
        assert!(near(at(&half, 0.75), at(&none, 0.75), 0));
        ctx.muted = true;
        let muted = render(&mut renderer, &menu, &ctx, (640, 480));
        assert!(rgb(at(&muted, 0.25)).0 < rgb(at(&half, 0.25)).0);
        assert!(rgb(at(&muted, 0.25)).0 > rgb(at(&none, 0.25)).0);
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
        let layout = Layout::new(&ctx.rows(), 1024, 768);
        let np = layout.rows[0].1;
        let s = layout.scale;
        let art_center = (np.x0 + (ROW_PAD + ART * 0.5) * s, np.y0 + (NP_PAD_Y + ART * 0.5) * s);
        let art_corner = (np.x0 + ROW_PAD * s + 0.5, np.y0 + NP_PAD_Y * s + 0.5);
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
        assert!(rgb(corner).0 < 0x80, "the corner is rounded off: {corner:#x}");
        assert_eq!(renderer.decodes, 1);
        show(&mut renderer, Some(&red), None);
        assert_eq!(renderer.decodes, 1, "decoded once");

        let (center, _) = show(&mut renderer, Some(&dir.join("missing.png")), Some(&green));
        assert!(near(center, 0xff14_c83c, 1), "{center:#x}");
        let (center, _) = show(&mut renderer, Some(&broken), None);
        assert!(near(center, TILE, 1), "{center:#x}");
        let (center, _) = show(&mut renderer, None, None);
        assert!(near(center, TILE, 1), "{center:#x}");
        let (center, _) = show(&mut renderer, Some(&dir), Some(&broken));
        assert!(near(center, TILE, 1), "{center:#x}");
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
        for dst in [0, SCRIM, 0xffff_ffff, 0x8040_2010, 0xff00_0000] {
            for a in [0, 1, 77, 128, 254, 255] {
                let out = lerp(dst, 0xff34_b6ff, a);
                let (r, g, b) = rgb(out);
                assert!(r.max(g).max(b) <= out >> 24, "{dst:#x} {a}: {out:#x}");
                let out = over(dst, scale(0xff34_b6ff, a));
                assert!(near(out, lerp(dst, 0xff34_b6ff, a), 1), "{dst:#x} {a}");
            }
        }
        assert_eq!(lerp(SCRIM, 0xff00_0000, 0), SCRIM);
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
        let mut game = game_with_music();
        game.now_playing.as_mut().unwrap().art = Some(cover);
        let mut live = live_in_front();
        live.zh = false;
        let mut paused = launcher_empty();
        paused.zh = true;
        let mut np = session("io.gizlet.live", "play pause next stop");
        np.playing = false;
        np.background = true;
        paused.now_playing = Some(np);
        paused.volume = Some(30);
        paused.muted = true;
        paused.brightness = Some(100);

        let mut full = live.clone();
        let mut job = downloading();
        job.detail = "Downloading · 18 / 30 · 1 queued".into();
        full.download = Some(job);
        full.supervisors.push((1, "io.gizlet.live".into(), 11));
        let home = Context { zh: true, download: Some(downloading()), volume: Some(65), brightness: Some(80), ..launcher_empty() };
        for (name, ctx, downs) in [
            ("downloads", &home, 0),
            ("downloads-full", &full, 5),
            ("downloads-switch", &full, 5),
            ("game-music", &game, 0),
            ("game-music-np", &game, 2),
            ("live-front-en", &live, 1),
            ("launcher-empty", &launcher_empty(), 0),
            ("launcher-paused", &paused, 0),
        ] {
            let mut menu = Menu::open(ctx);
            for _ in 0..downs {
                menu.input(ctx, Input::Down);
            }
            if name == "downloads-switch" {
                menu.input(ctx, Input::A);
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
                write_png(&canvas, false, &out.join(format!("{name}-{w}x{h}-overlay.png")));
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
}
