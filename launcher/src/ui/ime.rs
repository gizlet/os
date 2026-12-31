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

/// Wraps committed `text` and any active IME `reading` across up to `max_lines` visible
/// lines inside `rect`, showing the trailing lines so the caret/composition always stays visible.
#[allow(clippy::too_many_arguments)]
pub fn draft_multiline(
    p: &mut Painter,
    text: &str,
    ime: &Ime,
    rect: Rect,
    line_h: f32,
    max_lines: usize,
    size: f32,
    composing: bool,
    show_caret: bool,
) {
    let pal = p.colors();
    let max_w = (rect.w - 4.0).max(20.0);
    let mut lines: Vec<String> = vec![String::new()];
    for ch in text.chars() {
        if ch == '\n' {
            lines.push(String::new());
            continue;
        }
        let cur = lines.last_mut().unwrap();
        let mut candidate = cur.clone();
        candidate.push(ch);
        if !cur.is_empty() && p.measure(&candidate, size, Weight::Regular) > max_w {
            // Prefer breaking at the last ASCII space inside the current line so English words stay intact.
            if let Some(split_at) = cur.rfind(' ').filter(|&pos| pos + 1 < cur.len()) {
                let tail = cur[split_at + 1..].to_string();
                cur.truncate(split_at + 1);
                let mut next = tail;
                next.push(ch);
                lines.push(next);
            } else {
                lines.push(ch.to_string());
            }
        } else {
            cur.push(ch);
        }
    }

    let raw = if composing { ime.reading() } else { "" };
    let consumed = if composing { ime.choices()[ime.selected()].consumed } else { 0 };
    let pending_w = if composing { p.measure(raw, size, Weight::Bold) } else { 0.0 };
    let mut pending_on_new_line = false;
    if composing {
        let last_w = p.measure(lines.last().map(String::as_str).unwrap_or(""), size, Weight::Regular);
        let gap = if last_w > 0.0 { 5.0 } else { 0.0 };
        if last_w > 0.0 && last_w + gap + pending_w > max_w {
            pending_on_new_line = true;
            lines.push(String::new());
        }
    }

    let total = lines.len();
    let start = total.saturating_sub(max_lines.max(1));
    p.push_clip(rect);
    for (vis_idx, line) in lines[start..].iter().enumerate() {
        let is_last = start + vis_idx + 1 == total;
        let cy = rect.y + (vis_idx as f32 + 0.5) * line_h;
        if !(is_last && pending_on_new_line) && !line.is_empty() {
            p.text_mid(line, rect.x, cy, size, Weight::Regular, pal.on_surface);
        }
        if is_last {
            let committed_w = if pending_on_new_line {
                0.0
            } else {
                p.measure(line, size, Weight::Regular)
            };
            if composing {
                let gap = if committed_w > 0.0 { 5.0 } else { 0.0 };
                let scroll = (committed_w + gap + pending_w + 4.0 - rect.w).max(0.0);
                let px = rect.x + committed_w + gap - scroll;
                let underline = p.measure(&raw[..consumed], size, Weight::Bold);
                p.text_mid(raw, px, cy, size, Weight::Bold, pal.primary);
                p.rect(px, cy + size * 0.48, underline, 2.0, 1.0, pal.primary);
            } else if show_caret {
                let cur_h = (line_h - 4.0).clamp(16.0, 24.0);
                let cx = (rect.x + committed_w + 2.0).min(rect.x + rect.w - 3.0);
                p.rect(cx, cy - cur_h * 0.5, 2.5, cur_h, 1.0, pal.primary);
            }
        }
    }
    p.pop_clip();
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
