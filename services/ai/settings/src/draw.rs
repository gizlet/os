//! Drawing in the launcher's units: a 960×720 page scaled to fit the screen,
//! the R36S's 640×480 or a desktop window, with its palette and fonts.
//!
//! Latin text uses Inter and other scripts Droid Sans Fallback, which has no
//! Latin letters, so a string is drawn in runs of either face on one
//! baseline. raylib rasterizes only the characters it is given, so the
//! fallback's atlases hold the characters seen so far and are rebuilt when a
//! new one appears.

use crate::rl::{self, Color, Font, Raylib, Rectangle, Vector2};
use std::collections::{BTreeSet, HashMap};
use std::ffi::CString;

pub const W: f32 = 960.0;
pub const H: f32 = 720.0;
/// Fraction of the font size from the top of a line to the middle of its glyphs.
const MIDLINE: f32 = 0.56;

pub const fn rgb(hex: u32) -> Color {
    Color { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8, a: 255 }
}

pub fn alpha(c: Color, a: f32) -> Color {
    Color { a: (c.a as f32 * a.clamp(0.0, 1.0)) as u8, ..c }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: m(a.a, b.a) }
}

/// The launcher's dark palette.
pub mod pal {
    use super::rgb;
    use crate::rl::Color;
    pub const BG_TOP: Color = rgb(0x1d2027);
    pub const BG_BOTTOM: Color = rgb(0x121418);
    pub const SURFACE: Color = rgb(0x262a32);
    pub const SURFACE_HI: Color = rgb(0x323743);
    pub const LINE: Color = rgb(0x3a3f4b);
    pub const TEXT: Color = rgb(0xf3f5f8);
    pub const DIM: Color = rgb(0xa4abb8);
    pub const ACCENT: Color = rgb(0x34b6ff);
    pub const ACCENT_HI: Color = rgb(0x9ee3ff);
    pub const ON_ACCENT: Color = rgb(0x06121c);
    pub const DANGER: Color = rgb(0xff5d63);
    pub const WARM: Color = rgb(0xff9a3d);
    pub const WHITE: Color = rgb(0xffffff);
    pub const BLACK: Color = rgb(0x000000);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Regular,
    Bold,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Face {
    Regular,
    Bold,
    Fallback,
}

const EXTRA: &str = "•…·–—‘’“”←→↑↓×✓";

fn is_latin(c: char) -> bool {
    (' '..='~').contains(&c) || ('\u{a0}'..='\u{ff}').contains(&c) || EXTRA.contains(c)
}

fn latin_codepoints() -> Vec<i32> {
    (32..=126).chain(0xa0..=0xff).chain(EXTRA.chars().map(|c| c as i32)).collect()
}

pub struct Fonts {
    regular: Vec<u8>,
    bold: Vec<u8>,
    fallback: Vec<u8>,
    loaded: HashMap<(Face, i32), Font>,
    /// Characters the fallback face has been asked for.
    others: BTreeSet<char>,
    /// A new one since the fallback's atlases were made.
    stale: bool,
}

impl Fonts {
    /// Reads the font files in `dir`.
    pub fn read(dir: &std::path::Path) -> Result<Fonts, String> {
        let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("{}: {e}", dir.join(name).display()));
        Ok(Fonts {
            regular: read("Inter-Regular.ttf")?,
            bold: read("Inter-SemiBold.ttf")?,
            fallback: read("DroidSansFallbackFull.ttf")?,
            loaded: HashMap::new(),
            others: BTreeSet::new(),
            stale: false,
        })
    }

    /// Drops the fallback's atlases if a character is missing; call between frames.
    pub fn refresh(&mut self, rl: &Raylib) {
        if !self.stale {
            return;
        }
        self.stale = false;
        self.loaded.retain(|(face, _), font| {
            if *face == Face::Fallback {
                unsafe { (rl.UnloadFont)(*font) };
                false
            } else {
                true
            }
        });
    }

    /// `text` in runs of one face each, noting characters the fallback lacks.
    fn runs(&mut self, text: &str, weight: Weight) -> Vec<(Face, String)> {
        let latin = if weight == Weight::Bold { Face::Bold } else { Face::Regular };
        let mut runs: Vec<(Face, String)> = Vec::new();
        for c in text.chars() {
            let face = if is_latin(c) {
                latin
            } else {
                self.stale |= self.others.insert(c);
                Face::Fallback
            };
            match runs.last_mut() {
                Some((f, run)) if *f == face => run.push(c),
                _ => runs.push((face, c.to_string())),
            }
        }
        runs
    }

    /// Where a face's baseline sits in raylib's line, as a fraction of the size.
    fn baseline(&self, face: Face) -> f32 {
        match face {
            Face::Regular => baseline(&self.regular),
            Face::Bold => baseline(&self.bold),
            Face::Fallback => baseline(&self.fallback),
        }
    }

    fn font(&mut self, rl: &Raylib, face: Face, px: i32) -> Font {
        if let Some(font) = self.loaded.get(&(face, px)) {
            return *font;
        }
        let mut codepoints = latin_codepoints();
        let data = match face {
            Face::Regular => &self.regular,
            Face::Bold => &self.bold,
            Face::Fallback => {
                codepoints = self.others.iter().map(|c| *c as i32).collect();
                &self.fallback
            }
        };
        let font = unsafe {
            (rl.LoadFontFromMemory)(c".ttf".as_ptr(), data.as_ptr(), data.len() as i32, px, codepoints.as_ptr(), codepoints.len() as i32)
        };
        unsafe { (rl.SetTextureFilter)(font.texture, rl::TEXTURE_FILTER_BILINEAR) };
        self.loaded.insert((face, px), font);
        font
    }
}

/// The baseline as a fraction of the pixel height raylib scales a face to,
/// from its `hhea` table: ascender / (ascender - descender).
fn baseline(font: &[u8]) -> f32 {
    let u16_at = |o: usize| font.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let u32_at = |o: usize| font.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    for i in 0..u16_at(4).unwrap_or(0) as usize {
        let entry = 12 + i * 16;
        if font.get(entry..entry + 4) == Some(b"hhea") {
            let Some(offset) = u32_at(entry + 8) else { break };
            let ascender = u16_at(offset as usize + 4).unwrap_or(0) as i16 as f32;
            let descender = u16_at(offset as usize + 6).unwrap_or(0) as i16 as f32;
            if ascender - descender > 0.0 {
                return ascender / (ascender - descender);
            }
        }
    }
    0.8
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

pub struct Painter<'a> {
    pub rl: &'a Raylib,
    pub fonts: &'a mut Fonts,
    pub scale: f32,
    ox: f32,
    oy: f32,
    pub time: f64,
}

impl<'a> Painter<'a> {
    pub fn new(rl: &'a Raylib, fonts: &'a mut Fonts, time: f64) -> Painter<'a> {
        let (sw, sh) = unsafe { ((rl.GetScreenWidth)() as f32, (rl.GetScreenHeight)() as f32) };
        let scale = (sw / W).min(sh / H);
        Painter { rl, fonts, scale, ox: ((sw - W * scale) / 2.0).round(), oy: ((sh - H * scale) / 2.0).round(), time }
    }

    fn rec(&self, x: f32, y: f32, w: f32, h: f32) -> Rectangle {
        Rectangle { x: self.ox + x * self.scale, y: self.oy + y * self.scale, width: w * self.scale, height: h * self.scale }
    }

    fn v(&self, x: f32, y: f32) -> Vector2 {
        Vector2 { x: self.ox + x * self.scale, y: self.oy + y * self.scale }
    }

    /// Rounds a length in units to whole screen pixels, in units.
    pub fn snap(&self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }

    pub fn pixels(&self, v: f32) -> f32 {
        v * self.scale
    }

    pub fn background(&self) {
        unsafe {
            (self.rl.ClearBackground)(pal::BG_BOTTOM);
            let (sw, sh) = ((self.rl.GetScreenWidth)(), (self.rl.GetScreenHeight)());
            (self.rl.DrawRectangleGradientV)(0, 0, sw, sh, pal::BG_TOP, pal::BG_BOTTOM);
        }
    }

    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, c: Color) {
        if w <= 0.0 || h <= 0.0 || c.a == 0 {
            return;
        }
        let r = self.rec(x, y, w, h);
        unsafe {
            if radius <= 0.0 {
                (self.rl.DrawRectangleRec)(r, c);
            } else {
                let roundness = (2.0 * radius / w.min(h)).min(1.0);
                let segments = ((radius * self.scale / 2.0).ceil() as i32).clamp(4, 24);
                (self.rl.DrawRectangleRounded)(r, roundness, segments, c);
            }
        }
    }

    /// An outline of `thick` units drawn inside the rectangle.
    pub fn outline(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, thick: f32, c: Color, inside: Color) {
        self.rect(x, y, w, h, radius, c);
        self.rect(x + thick, y + thick, w - 2.0 * thick, h - 2.0 * thick, (radius - thick).max(0.0), inside);
    }

    pub fn circle(&self, cx: f32, cy: f32, r: f32, c: Color) {
        unsafe { (self.rl.DrawCircleV)(self.v(cx, cy), r * self.scale, c) };
    }

    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, thick: f32, c: Color) {
        unsafe { (self.rl.DrawLineEx)(self.v(x1, y1), self.v(x2, y2), thick * self.scale, c) };
    }

    /// A turning arc.
    pub fn spinner(&self, cx: f32, cy: f32, r: f32, thick: f32, c: Color) {
        let start = (self.time * 360.0 % 360.0) as f32;
        unsafe { (self.rl.DrawRing)(self.v(cx, cy), (r - thick) * self.scale, r * self.scale, start, start + 270.0, 24, c) };
    }

    pub fn clip(&self, x: f32, y: f32, w: f32, h: f32) {
        let r = self.rec(x, y, w, h);
        unsafe { (self.rl.BeginScissorMode)(r.x as i32, r.y as i32, r.width.ceil() as i32, r.height.ceil() as i32) };
    }

    pub fn unclip(&self) {
        unsafe { (self.rl.EndScissorMode)() };
    }

    fn px(&self, size: f32) -> i32 {
        ((size * self.scale).round() as i32).max(6)
    }

    pub fn measure(&mut self, text: &str, size: f32, weight: Weight) -> f32 {
        self.draw_runs(text, 0.0, 0.0, size, weight, None)
    }

    /// Draws `text` with its line's top at `y`; returns its width.
    pub fn text(&mut self, text: &str, x: f32, y: f32, size: f32, weight: Weight, c: Color) -> f32 {
        self.draw_runs(text, x, y, size, weight, Some(c))
    }

    /// Measures `text`, and draws it in `color` if there is one.
    fn draw_runs(&mut self, text: &str, x: f32, y: f32, size: f32, weight: Weight, color: Option<Color>) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let px = self.px(size);
        let latin = if weight == Weight::Bold { Face::Bold } else { Face::Regular };
        let base = self.fonts.baseline(latin);
        let mut width = 0.0;
        for (face, run) in self.fonts.runs(text, weight) {
            let font = self.fonts.font(self.rl, face, px);
            let s = cstring(&run);
            let w = unsafe { (self.rl.MeasureTextEx)(font, s.as_ptr(), px as f32, 0.0) }.x;
            if let Some(c) = color {
                // Every run sits on the Latin face's baseline.
                let shift = (base - self.fonts.baseline(face)) * px as f32;
                let pos = Vector2 { x: (self.ox + x * self.scale + width).round(), y: (self.oy + y * self.scale + shift).round() };
                unsafe { (self.rl.DrawTextEx)(font, s.as_ptr(), pos, px as f32, 0.0, c) };
            }
            width += w;
        }
        width / self.scale
    }

    /// Draws `text` centred vertically on `cy`.
    pub fn text_mid(&mut self, text: &str, x: f32, cy: f32, size: f32, weight: Weight, c: Color) -> f32 {
        self.text(text, x, cy - size * MIDLINE, size, weight, c)
    }

    pub fn text_right(&mut self, text: &str, right: f32, cy: f32, size: f32, weight: Weight, c: Color) {
        let w = self.measure(text, size, weight);
        self.text_mid(text, right - w, cy, size, weight, c);
    }

    pub fn text_center(&mut self, text: &str, cx: f32, cy: f32, size: f32, weight: Weight, c: Color) {
        let w = self.measure(text, size, weight);
        self.text_mid(text, cx - w / 2.0, cy, size, weight, c);
    }

    /// `text`, cut with an ellipsis to fit `max_w`.
    pub fn fit(&mut self, text: &str, max_w: f32, size: f32, weight: Weight) -> String {
        if self.measure(text, size, weight) <= max_w {
            return text.to_string();
        }
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let s: String = chars.iter().collect::<String>() + "…";
            if self.measure(&s, size, weight) <= max_w {
                return s;
            }
        }
        "…".into()
    }

    /// `text` in lines no wider than `max_w`, broken between words, between
    /// any two characters of a script without spaces, and inside a word too
    /// long for a line.
    pub fn wrap(&mut self, text: &str, max_w: f32, size: f32, weight: Weight) -> Vec<String> {
        let mut lines = Vec::new();
        for para in text.split('\n') {
            let mut tokens: Vec<String> = Vec::new();
            let mut word = String::new();
            for c in para.chars() {
                if c.is_ascii_alphanumeric() || "'-./<>_@:,;!?()\"%&+=#".contains(c) || ('\u{a0}'..='\u{ff}').contains(&c) {
                    word.push(c);
                } else {
                    if !word.is_empty() {
                        tokens.push(std::mem::take(&mut word));
                    }
                    tokens.push(c.to_string());
                }
            }
            if !word.is_empty() {
                tokens.push(word);
            }
            let mut line = String::new();
            for tok in tokens {
                let candidate = format!("{line}{tok}");
                if self.measure(candidate.trim_end(), size, weight) <= max_w {
                    line = candidate;
                    continue;
                }
                if !line.trim().is_empty() {
                    lines.push(line.trim_end().to_string());
                }
                line = String::new();
                for c in tok.trim_start().chars() {
                    line.push(c);
                    if line.chars().count() > 1 && self.measure(&line, size, weight) > max_w {
                        line.pop();
                        lines.push(std::mem::take(&mut line));
                        line.push(c);
                    }
                }
            }
            lines.push(line.trim_end().to_string());
        }
        lines
    }
}
