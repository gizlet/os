//! Common draft and candidate strip for the dialog and the live search drawer.

use super::glyphs::{CAPTION, SMALL};
use crate::app::App;
use crate::i18n::T;
use crate::ime::{Ime, Mode, PAGE_SIZE};
use rayui::geom::Rect;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::alpha;

pub fn hint(ime: &Ime) -> Option<T> {
    match ime.mode() {
        Mode::Latin => None,
        Mode::Pinyin => Some(T::KbPinyin),
        Mode::Romaji => Some(T::KbRomaji),
    }
}

pub fn prewarm(p: &mut Painter, ime: &Ime, compact: bool) {
    p.prewarm_text("Select ABC 拼音 かな", SMALL, Weight::Bold);
    let size = if compact { SMALL } else { CAPTION };
    // A single syllable can have hundreds of readings. Only bake one page.
    for choice in ime.page() {
        p.prewarm_text(&choice.text, size, Weight::Bold);
    }
}

/// Draw committed text and the editable spelling in different colours. Only
/// the underlined letters will be consumed by the highlighted candidate.
pub fn draft(p: &mut Painter, text: &str, ime: &Ime, x: f32, cy: f32, width: f32, size: f32) {
    let pal = p.colors();
    let raw = ime.reading();
    let consumed = ime.choices()[ime.selected()].consumed;
    let committed = p.measure(text, size, Weight::Regular);
    let pending = p.measure(raw, size, Weight::Bold);
    let underline = p.measure(&raw[..consumed], size, Weight::Bold);
    let gap = if text.is_empty() { 0.0 } else { 5.0 };
    let scroll = (committed + gap + pending + 4.0 - width).max(0.0);
    if scroll > 0.0 {
        p.push_clip(Rect::new(x, cy - size * 0.7, width, size * 1.4));
    }
    p.text_mid(text, x - scroll, cy, size, Weight::Regular, pal.on_surface);
    let start = x - scroll + committed + gap;
    p.text_mid(raw, start, cy, size, Weight::Bold, pal.primary);
    p.rect(start, cy + size * 0.48, underline, 2.0, 1.0, pal.primary);
    if scroll > 0.0 {
        p.pop_clip();
    }
}

/// A five-word page for L2/R2. When a long kana spelling needs the room,
/// slide earlier neighbours out so the selected word always stays visible.
pub fn candidates(p: &mut Painter, app: &App, ime: &Ime, x: f32, cy: f32, width: f32, compact: bool) {
    let pal = p.colors();
    let size = if compact { SMALL } else { CAPTION };
    let height = if compact { 26.0 } else { 31.0 };
    let selected = ime.selected();
    let index = if ime.too_long() {
        app.t(T::KbTooLong).to_owned()
    } else {
        format!("{}/{}", selected + 1, ime.choices().len())
    };
    let count_w = p.measure(&index, SMALL, Weight::Regular);
    let right = x + width - count_w - 10.0;
    let choices = ime.page();
    let mut widths = [0.0; PAGE_SIZE];
    for (i, choice) in choices.iter().enumerate() {
        widths[i] = (p.measure(&choice.text, size, Weight::Bold) + 18.0).max(height);
    }
    let mut first = selected % PAGE_SIZE;
    let mut room = right - x - widths[first];
    while first > 0 && widths[first - 1] + 4.0 <= room {
        first -= 1;
        room -= widths[first] + 4.0;
    }
    let mut left = x;
    for (i, choice) in choices.iter().enumerate().skip(first) {
        let active = i == selected % PAGE_SIZE;
        if !active && left + widths[i] > right + 0.01 {
            break;
        }
        let w = widths[i].min(right - left);
        let (bg, fg) =
            if active { (pal.primary, pal.on_primary) } else { (alpha(pal.on_surface, 0.07), pal.on_surface) };
        p.rect(left, cy - height * 0.5, w, height, 7.0, bg);
        let fitted;
        let label = if widths[i] > w {
            fitted = p.fit(&choice.text, w - 10.0, size, Weight::Bold);
            fitted.as_str()
        } else {
            &choice.text
        };
        p.text_center(label, left + w * 0.5, cy, size, Weight::Bold, fg);
        left += w + 4.0;
    }
    let color = if ime.too_long() { pal.error } else { pal.on_surface_variant };
    p.text_right(&index, x + width, cy, SMALL, Weight::Regular, color);
}
