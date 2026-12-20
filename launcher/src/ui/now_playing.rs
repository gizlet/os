//! Redesigned `Page::NowPlaying` for 640×480 (ZOOM = 1.5), aligned directly
//! with `app/now_playing.rs` sessions (real cover/package icon, NO volume slider,
//! segmented source switcher only when `>= 2` sessions, `[● 直播]` pill for live
//! streams, full-height translucent right queue/channel sheet with bottom fade).

use super::art::{FrameDraw, Shape};
use super::chrome::TOP_H;
use super::glyphs::{
    approach_unit, draw_scrollbar, equalizer, glyph, hairline, ring, tight_ring, Glyph, BODY, CAPTION, CARD_CORNER,
    SMALL, WHITE,
};
use super::Ui;
use crate::app::now_playing::{self, Control, Row};
use crate::app::{App, Drawer, Page};
use crate::i18n::T;
use rayui::ffi::Color;
use rayui::geom::Rect;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};
use std::path::Path;

const LIVE_RED: Color = rgb(0xe5484d);
const LIST_ROW_H: f32 = 52.0;
const LIST_PAD_Y: f32 = 8.0;

pub(super) fn prewarm(p: &mut Painter, app: &App) {
    let Some(s) = app.now_playing_session() else { return };
    if !s.title.is_empty() {
        p.prewarm_text(&s.title, BODY, Weight::Bold);
    }
    if !s.artist.is_empty() {
        p.prewarm_text(&s.artist, SMALL, Weight::Regular);
    }
    for (title, sub) in now_playing::list_items(s).iter().take(12) {
        p.prewarm_text(title, CAPTION, Weight::Regular);
        p.prewarm_text(title, CAPTION, Weight::Bold);
        p.prewarm_text(sub, SMALL, Weight::Regular);
    }
}

fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

fn draw_control_glyph(p: &Painter, ctrl: Control, playing: bool, cx: f32, cy: f32, s: f32, c: Color) {
    match ctrl {
        Control::PlayPause if playing => {
            let (bw, bh, gap) = (s * 0.25, s * 0.70, s * 0.16);
            p.rect(cx - gap * 0.5 - bw, cy - bh * 0.5, bw, bh, bw * 0.35, c);
            p.rect(cx + gap * 0.5, cy - bh * 0.5, bw, bh, bw * 0.35, c);
        }
        Control::PlayPause => {
            let ox = s * 0.09;
            let r = s * 0.38;
            p.triangle((cx - r * 0.7 + ox, cy - r), (cx - r * 0.7 + ox, cy + r), (cx + r + ox, cy), c);
        }
        Control::Previous => {
            let (r, bw) = (s * 0.34, (s * 0.14).max(2.0));
            p.rect(cx - r, cy - r, bw, r * 2.0, bw * 0.3, c);
            p.triangle((cx + r, cy - r), (cx - r + bw, cy), (cx + r, cy + r), c);
        }
        Control::Next => {
            let (r, bw) = (s * 0.34, (s * 0.14).max(2.0));
            p.triangle((cx - r, cy - r), (cx - r, cy + r), (cx + r - bw, cy), c);
            p.rect(cx + r - bw, cy - r, bw, r * 2.0, bw * 0.3, c);
        }
        Control::Stop => {
            let k = s * 0.58;
            p.rect(cx - k * 0.5, cy - k * 0.5, k, k, k * 0.2, c);
        }
    }
}

fn session_accent(app: &App, id: &str) -> Color {
    if let Some([r, g, b]) = app.installed_package(id).and_then(|pkg| pkg.manifest.rgb()) {
        Color { r, g, b, a: 255 }
    } else if id.contains("live") {
        rgb(0x6c8cff)
    } else {
        rgb(0x6f7bf7)
    }
}

/// The most pixels a cover may have to be decoded, as in the FN menu.
const COVER_PIXELS_MAX: u64 = 4096 * 4096;

#[allow(clippy::too_many_arguments)]
fn draw_session_art(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    id: &str,
    cover_path: Option<&str>,
    x: f32,
    y: f32,
    s: f32,
    accent: Color,
    framed: bool,
) {
    let r = s * CARD_CORNER;
    let mut tex: Option<rayui::ffi::Texture2D> = None;
    if let Some(cp) = cover_path.filter(|c| !c.is_empty()) {
        let path = Path::new(cp);
        let exists = match &ui.np_art {
            Some((cached, ok)) if cached == cp => *ok,
            _ => {
                let ok = path.is_file()
                    && gizlet_launcher::image_size::fits(gizlet_launcher::image_size::file_dimensions(path), COVER_PIXELS_MAX);
                ui.np_art = Some((cp.to_owned(), ok));
                ok
            }
        };
        if exists {
            if let Some((t, _)) = ui.art.get(path, Shape::Icon, app.time) {
                tex = Some(t);
            }
        }
    }
    if tex.is_none() {
        if let Some((path, stamp)) = app.installed_package(id).and_then(|pkg| pkg.icon_ref()) {
            tex = ui.art.request_icon(path, stamp, true, app.time);
        }
    }
    let opaque = tex.is_none_or(|t| t.id == 0 || ui.art.is_opaque(t.id));
    if framed && opaque {
        let pal = p.colors();
        p.shadow(x, y, s, s, r, 20.0, if pal.dark { 0.55 } else { 0.30 });
    }
    if let Some(t) = tex.filter(|t| t.id != 0) {
        ui.art.draw_frame(
            p,
            t,
            FrameDraw {
                x,
                y,
                w: s,
                h: s,
                radius: r,
                scrim: false,
                tint: WHITE,
                window: None,
                parallax_x: 0.0,
                zoom: 1.0,
                border: None,
            },
        );
    } else {
        super::glyphs::rounded_gradient(
            p, x, y, s, s, r,
            rayui::theme::mix(accent, WHITE, 0.14),
            rayui::theme::mix(accent, rgb(0x101420), 0.28),
        );
        glyph(p, Glyph::Note, x + s * 0.5, y + s * 0.5, s * 0.40, alpha(WHITE, 0.92), accent);
    }
    if framed && opaque {
        let pal = p.colors();
        p.outline(x, y, s, s, r, 1.0, alpha(WHITE, if pal.dark { 0.18 } else { 0.45 }));
    }
}

const SOURCE_ICON: f32 = 18.0;
const SOURCE_INSET: f32 = 10.0;
const SOURCE_LABEL_X: f32 = SOURCE_INSET + SOURCE_ICON + 7.0;
const SOURCE_EQ: f32 = 15.0;
const SOURCE_GAP: f32 = 4.0;

/// Keep the focused source in view even when the icons alone would crowd out the queue.
fn visible_sources(count: usize, selected: usize, inner_width: f32) -> std::ops::Range<usize> {
    let min_segment = SOURCE_LABEL_X + 24.0 + SOURCE_EQ + SOURCE_INSET;
    let capacity = ((inner_width + SOURCE_GAP) / (min_segment + SOURCE_GAP)).floor() as usize;
    let shown = count.min(capacity.max(1));
    let first = selected.saturating_sub(shown / 2).min(count - shown);
    first..first + shown
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let Some(session) = app.now_playing_session() else { return };
    let sources = app.now_playing_sources();
    let is_focused = app.redesign.drawer == Drawer::None && app.page() == Page::NowPlaying;
    let pal = p.colors();
    let (w, h) = (p.w, p.h);
    let accent = session_accent(app, &session.id);
    let beat_t = app.now_playing.beat as f32 / now_playing::BEAT_HZ as f32;
    let pop = 0.0;

    // Luminous tinted backdrop veil + accent glow (matches launcher-demo).
    if let Some(cp) = (!session.art.is_empty()).then_some(session.art.as_str()) {
        if ui.np_art.as_ref().is_some_and(|(k, ok)| k == cp && *ok) {
            if let Some((tex, _)) = ui.art.get(Path::new(cp), Shape::Icon, app.time) {
                let img_a = if pal.dark { 0.34 } else { 0.26 };
                p.texture(tex, -24.0, -18.0, w + 48.0, h + 36.0, alpha(WHITE, img_a));
            }
        }
    }
    let veil_c = if pal.dark { rgb(0x0f1219) } else { rgb(0xf4f6fb) };
    let veil_a = if pal.dark { 0.72 } else { 0.80 };
    p.rect(0.0, 0.0, w, h, 0.0, alpha(veil_c, veil_a));
    p.circle_gradient(w * 0.30, h * 0.40, h * 0.62, alpha(accent, if pal.dark { 0.22 } else { 0.14 }), alpha(accent, 0.0));
    p.circle_gradient(w * 0.22, h * 0.85, h * 0.55, alpha(pal.primary, if pal.dark { 0.14 } else { 0.10 }), alpha(pal.primary, 0.0));

    let items = now_playing::list_items(session);
    let has_list = !items.is_empty();
    let has_sources = sources.len() >= 2;
    let right_w = if has_list { (w * 0.40).clamp(248.0, 290.0).round() } else { 0.0 };
    let stage_w = w - right_w;
    let stage_cx = stage_w * 0.5;
    let content_w = if has_list { (stage_w - 72.0).clamp(260.0, 340.0) } else { 340.0 };
    let lx = (stage_cx - content_w * 0.5).round();

    // 1. Segmented source switcher (ONLY when >= 2 active sessions).
    let stage_top = if has_sources {
        let track_h = 34.0;
        let track_pad = 3.0;
        let seg_h = track_h - track_pad * 2.0;
        let max_track_w = (stage_w - 28.0).max(0.0);
        let selected = if is_focused && app.now_playing.row == Row::Sources {
            app.now_playing.index
        } else {
            sources.iter().position(|s| s.id == session.id).unwrap_or(0)
        };
        let window = visible_sources(sources.len(), selected, max_track_w - 2.0 * track_pad);
        let first = window.start;
        let sources = &sources[window];
        let raw_names: Vec<String> = sources.iter().map(|s| app.package_name(&s.id)).collect();
        let fixed_per_seg: Vec<f32> = sources
            .iter()
            .map(|sess| {
                let eq_w = if sess.playing() { SOURCE_EQ } else { 0.0 };
                SOURCE_LABEL_X + eq_w + SOURCE_INSET
            })
            .collect();
        let fixed_total: f32 = track_pad * 2.0
            + fixed_per_seg.iter().sum::<f32>()
            + SOURCE_GAP * (sources.len() - 1) as f32;
        let text_budget = (max_track_w - fixed_total).max(0.0);
        let raw_text_widths: Vec<f32> = sources
            .iter()
            .zip(&raw_names)
            .map(|(sess, name)| {
                let picked = sess.id == session.id;
                p.measure(name, SMALL, if picked { Weight::Bold } else { Weight::Regular })
            })
            .collect();
        let raw_text_sum: f32 = raw_text_widths.iter().sum();
        let mut text_caps = raw_text_widths.clone();
        if raw_text_sum > text_budget {
            let mut order: Vec<usize> = (0..sources.len()).collect();
            order.sort_by(|&a, &b| raw_text_widths[a].total_cmp(&raw_text_widths[b]));
            let mut rem = text_budget;
            for (k, &idx) in order.iter().enumerate() {
                let left = (order.len() - k) as f32;
                let share = (rem / left).max(0.0);
                let alloc = raw_text_widths[idx].min(share);
                text_caps[idx] = alloc;
                rem = (rem - alloc).max(0.0);
            }
        }
        let mut names = Vec::with_capacity(sources.len());
        let mut seg_widths = Vec::with_capacity(sources.len());
        for (i, ((sess, raw), &fixed)) in sources.iter().zip(&raw_names).zip(&fixed_per_seg).enumerate() {
            let picked = sess.id == session.id;
            let wt = if picked { Weight::Bold } else { Weight::Regular };
            let name = if raw_text_widths[i] > text_caps[i] {
                p.fit(raw, text_caps[i], SMALL, wt)
            } else {
                raw.clone()
            };
            let tw = p.measure(&name, SMALL, wt);
            names.push(name);
            seg_widths.push(fixed + tw);
        }
        let track_w = track_pad * 2.0 + seg_widths.iter().sum::<f32>() + SOURCE_GAP * (sources.len() - 1) as f32;
        let track_x = stage_cx - track_w * 0.5;
        let track_y = TOP_H + 14.0;
        let track_bg = if pal.dark { alpha(WHITE, 0.08) } else { alpha(pal.on_surface, 0.065) };
        p.rect(track_x, track_y, track_w, track_h, track_h * 0.5, track_bg);

        let mut sx = track_x + track_pad;
        let sy = track_y + track_pad;
        for (ci, ((sess, name), &sw)) in sources.iter().zip(&names).zip(&seg_widths).enumerate() {
            let picked = sess.id == session.id;
            let focused = is_focused && app.now_playing.row == Row::Sources && app.now_playing.index == first + ci;
            if picked {
                let fill = if pal.dark { alpha(WHITE, 0.17) } else { WHITE };
                if !pal.dark {
                    p.shadow(sx, sy, sw, seg_h, seg_h * 0.5, 6.0, 0.16);
                }
                p.rect(sx, sy, sw, seg_h, seg_h * 0.5, fill);
            }
            let cy = sy + seg_h * 0.5;
            let acc = session_accent(app, &sess.id);
            draw_session_art(ui, p, app, &sess.id, None, sx + SOURCE_INSET, cy - SOURCE_ICON * 0.5, SOURCE_ICON, acc, false);
            let wt = if picked { Weight::Bold } else { Weight::Regular };
            let tc = if picked { pal.on_surface } else { pal.on_surface_variant };
            let tx = sx + SOURCE_LABEL_X;
            p.text_mid(name, tx, cy, SMALL, wt, tc);
            if sess.playing() {
                let tw = p.measure(name, SMALL, wt);
                equalizer(p, tx + tw + 6.0, cy + 4.5, 9.0, 9.0, 3, Some(beat_t), pal.primary);
            }
            if focused {
                ring(p, sx, sy, sw, seg_h, seg_h * 0.5, pop);
            }
            sx += sw + SOURCE_GAP;
        }
        TOP_H + 58.0
    } else {
        TOP_H + 14.0
    };

    // 2. Vertically centered left player stage.
    let seekable = now_playing::seekable(session);
    let is_live = session.live() || !seekable && session.duration.is_none_or(|d| d <= 0.0);
    let has_actions = now_playing::has_actions(session);
    let cover_s = match (has_sources, seekable) {
        (true, true) => 124.0,
        (true, false) => 144.0,
        (false, true) => 148.0,
        (false, false) => 166.0,
    };
    let (gap_title, gap_prog, gap_ctrl, gap_act) = if has_sources {
        (14.0, 16.0, 18.0, 18.0)
    } else if seekable {
        (16.0, 18.0, 20.0, 20.0)
    } else {
        (18.0, 0.0, 26.0, 24.0)
    };
    let title_h = 54.0;
    let prog_h = 28.0;
    let ctrl_h = if has_sources { 48.0 } else if seekable { 52.0 } else { 54.0 };
    let act_h = if has_sources { 32.0 } else { 34.0 };
    let ctrls = now_playing::controls(session);
    let has_ctrls = !ctrls.is_empty();
    let total_h = cover_s
        + gap_title
        + title_h
        + if seekable { gap_prog + prog_h } else { 0.0 }
        + if has_ctrls { gap_ctrl + ctrl_h } else { 0.0 }
        + if has_actions { gap_act + act_h } else { 0.0 };
    let stage_bot = h - 18.0;
    let mut y = (stage_top + ((stage_bot - stage_top - total_h) * 0.5).max(0.0)).round();

    let cover_x = (stage_cx - cover_s * 0.5).round();
    p.circle_gradient(stage_cx, y + cover_s * 0.5, cover_s * 0.92, alpha(accent, if pal.dark { 0.28 } else { 0.18 }), alpha(accent, 0.0));
    draw_session_art(ui, p, app, &session.id, (!session.art.is_empty()).then_some(session.art.as_str()), cover_x, y, cover_s, accent, true);
    y += cover_s + gap_title;

    let app_name = app.package_name(&session.id);
    let display_title = if session.title.is_empty() { app_name.as_str() } else { session.title.as_str() };
    let title_fit = p.fit(display_title, content_w + 16.0, BODY, Weight::Bold);
    p.text_center(&title_fit, stage_cx, y + 14.0, BODY, Weight::Bold, pal.on_surface);
    let sub_cy = y + 44.0;
    let sub_text = if session.artist.is_empty() {
        app_name.clone()
    } else {
        format!("{} · {app_name}", session.artist)
    };
    if is_live {
        let live_lbl = app.t(T::NowPlayingLive);
        let lw_live = p.measure(live_lbl, SMALL, Weight::Bold);
        let pill_h = 22.0;
        let dot_r = 3.0;
        let (pad_l, dot_gap, pad_r, pill_gap) = (8.0, 6.0, 9.0, 9.0);
        let pill_w = pad_l + dot_r * 2.0 + dot_gap + lw_live + pad_r;
        let sub_fit = p.fit(&sub_text, (content_w - pill_w - pill_gap).max(80.0), SMALL, Weight::Regular);
        let sw = p.measure(&sub_fit, SMALL, Weight::Regular);
        let sx = (stage_cx - (pill_w + pill_gap + sw) * 0.5).round();
        let dot_a = if session.playing() { 0.72 + 0.28 * (beat_t * 3.2).sin() } else { 0.45 };
        p.rect(sx, sub_cy - pill_h * 0.5, pill_w, pill_h, pill_h * 0.5, alpha(LIVE_RED, if pal.dark { 0.22 } else { 0.12 }));
        p.circle(sx + pad_l + dot_r, sub_cy, dot_r, alpha(LIVE_RED, dot_a));
        p.text_mid(live_lbl, sx + pad_l + dot_r * 2.0 + dot_gap, sub_cy, SMALL, Weight::Bold, LIVE_RED);
        p.text_mid(&sub_fit, sx + pill_w + pill_gap, sub_cy, SMALL, Weight::Regular, pal.on_surface_variant);
    } else {
        let sub_fit = p.fit(&sub_text, content_w + 12.0, SMALL, Weight::Regular);
        p.text_center(&sub_fit, stage_cx, sub_cy, SMALL, Weight::Regular, pal.on_surface_variant);
    }
    y += title_h;

    if seekable {
        y += gap_prog;
        let focused = is_focused && app.now_playing.row == Row::Progress;
        let cy = y + prog_h * 0.5;
        if focused {
            let bg = if pal.dark { alpha(WHITE, 0.10) } else { alpha(WHITE, 0.85) };
            p.rect(lx - 10.0, y, content_w + 20.0, prog_h, 13.0, bg);
            ring(p, lx - 10.0, y, content_w + 20.0, prog_h, 13.0, pop);
        }
        let pos = app.now_playing_position(session).unwrap_or(0.0);
        let dur = session.duration.unwrap_or(1.0).max(1.0);
        let left_t = fmt_clock(pos);
        let right_t = fmt_clock(dur);
        let tw_t = p.measure(&left_t, SMALL, Weight::Regular).max(p.measure(&right_t, SMALL, Weight::Regular));
        let tc = if focused { pal.on_surface } else { pal.on_surface_variant };
        p.text_mid(&left_t, lx, cy, SMALL, Weight::Regular, tc);
        p.text_right(&right_t, lx + content_w, cy, SMALL, Weight::Regular, tc);
        let bx = lx + tw_t + 10.0;
        let bw = (content_w - (tw_t + 10.0) * 2.0).max(40.0);
        let frac = (pos / dur).clamp(0.0, 1.0) as f32;
        let th = if focused { 6.0 } else { 4.0 };
        let track_c = if pal.dark { alpha(WHITE, 0.16) } else { alpha(pal.on_surface, 0.14) };
        let fill_c = if focused { pal.primary } else { alpha(pal.on_surface, if pal.dark { 0.82 } else { 0.62 }) };
        p.rect(bx, cy - th * 0.5, bw, th, th * 0.5, track_c);
        p.rect(bx, cy - th * 0.5, (bw * frac).max(th), th, th * 0.5, fill_c);
        if focused {
            p.shadow(bx + bw * frac - 7.0, cy - 7.0, 14.0, 14.0, 7.0, 3.0, 0.35);
            p.circle(bx + bw * frac, cy, 7.0, WHITE);
        } else {
            p.circle(bx + bw * frac, cy, 4.5, fill_c);
        }
        y += prog_h;
    }

    if has_ctrls {
        y += gap_ctrl;
        let big_d = ctrl_h;
        let small_d = 38.0;
        let c_gap = 22.0;
        let total_cw: f32 = ctrls.iter().map(|c| if *c == Control::PlayPause { big_d } else { small_d }).sum::<f32>()
            + ctrls.len().saturating_sub(1) as f32 * c_gap;
        let mut cx = stage_cx - total_cw * 0.5;
        let ctrl_cy = y + big_d * 0.5;
        let playing = session.playing();
        for (ci, &ctrl) in ctrls.iter().enumerate() {
            let hero = ctrl == Control::PlayPause;
            let focused = is_focused && app.now_playing.row == Row::Controls && app.now_playing.index == ci;
            let d = if hero { big_d } else { small_d };
            let bx = cx;
            let by = ctrl_cy - d * 0.5;
            if hero {
                p.shadow(bx, by, d, d, d * 0.5, 14.0, if pal.dark { 0.45 } else { 0.28 });
                p.circle(bx + d * 0.5, ctrl_cy, d * 0.5, pal.primary);
                draw_control_glyph(p, ctrl, playing, bx + d * 0.5, ctrl_cy, 20.0, pal.on_primary);
            } else {
                if focused {
                    let bg = if pal.dark { alpha(WHITE, 0.16) } else { WHITE };
                    if !pal.dark {
                        p.shadow(bx, by, d, d, d * 0.5, 8.0, 0.16);
                    }
                    p.circle(bx + d * 0.5, ctrl_cy, d * 0.5, bg);
                }
                let fg = if focused { pal.on_surface } else { alpha(pal.on_surface, if pal.dark { 0.86 } else { 0.78 }) };
                draw_control_glyph(p, ctrl, playing, bx + d * 0.5, ctrl_cy, 19.0, fg);
            }
            if focused {
                ring(p, bx, by, d, d, d * 0.5, pop);
            }
            cx += d + c_gap;
        }
        y += ctrl_h;
    }

    if has_actions {
        y += gap_act;
        let ag = 14.0;
        let max_row_w = (stage_w - 28.0).max(160.0);
        let close_lbl = app.t(T::NowPlayingCloseBg);
        let close_w = (p.measure(close_lbl, SMALL, Weight::Regular) + 28.0).round();
        let open_raw = T::NowPlayingOpenApp.fmt(app.lang(), &[&app_name]);
        let max_open_text = (max_row_w - ag - close_w - 32.0).max(60.0);
        let open_lbl = p.fit(&open_raw, max_open_text, SMALL, Weight::Bold);
        let open_w = (p.measure(&open_lbl, SMALL, Weight::Bold) + 32.0).round();
        let mut ax = (stage_cx - (open_w + ag + close_w) * 0.5).round();
        for (ai, (label, aw, is_open)) in [(open_lbl.as_str(), open_w, true), (close_lbl, close_w, false)].into_iter().enumerate() {
            let focused = is_focused && app.now_playing.row == Row::Actions && app.now_playing.index == ai;
            let (fill, wt, fg) = if is_open {
                (if pal.dark { alpha(WHITE, 0.14) } else { WHITE }, Weight::Bold, pal.primary)
            } else {
                (
                    if pal.dark { alpha(WHITE, 0.07) } else { alpha(pal.on_surface, 0.065) },
                    Weight::Regular,
                    if focused { LIVE_RED } else { pal.on_surface_variant },
                )
            };
            if is_open && !pal.dark {
                p.shadow(ax, y, aw, act_h, act_h * 0.5, 8.0, 0.14);
            }
            p.rect(ax, y, aw, act_h, act_h * 0.5, fill);
            p.text_center(label, ax + aw * 0.5, y + act_h * 0.5, SMALL, wt, fg);
            if focused {
                ring(p, ax, y, aw, act_h, act_h * 0.5, pop);
            }
            ax += aw + ag;
        }
    }

    // 3. Full-height translucent right queue / channel sheet.
    if has_list {
        let rx = stage_w;
        let rw = right_w;
        let ry = TOP_H;
        let rh = h - TOP_H;
        let sheet_base = if pal.dark { rgb(0x141720) } else { WHITE };
        let sheet_a = if pal.dark { 0.72 } else { 0.76 };
        p.rect(rx, ry, rw, rh, 0.0, alpha(sheet_base, sheet_a));
        p.rect(rx, ry, 1.0, rh, 0.0, hairline(p));

        let head_h = 46.0;
        let heading_raw = session.list.as_ref().map(|l| l.heading.as_str()).filter(|s| !s.is_empty()).unwrap_or(app.t(T::NowPlaying));
        let count_s = items.len().to_string();
        let (right_lbl, right_wt, right_c) = if is_focused && app.now_playing.row == Row::List {
            (app.t(T::NowPlayingBack), Weight::Bold, pal.primary)
        } else {
            (count_s.as_str(), Weight::Regular, pal.faint)
        };
        let right_w_lbl = p.measure(right_lbl, SMALL, right_wt);
        let heading = p.fit(heading_raw, (rw - 32.0 - right_w_lbl - 10.0).max(60.0), CAPTION, Weight::Bold);
        p.text_mid(&heading, rx + 16.0, ry + head_h * 0.5, CAPTION, Weight::Bold, pal.on_surface_variant);
        p.text_right(right_lbl, rx + rw - 16.0, ry + head_h * 0.5, SMALL, right_wt, right_c);
        p.rect(rx + 16.0, ry + head_h, rw - 32.0, 1.0, 0.0, hairline(p));

        let body_y = ry + head_h + 1.0;
        let body_h = (rh - head_h - 1.0).max(1.0);
        let total_h = LIST_PAD_Y * 2.0 + items.len() as f32 * LIST_ROW_H;
        let scrollable = total_h > body_h + 1.0;
        let focus_i = if app.now_playing.row == Row::List { app.now_playing.item } else { session.current.unwrap_or(0) };
        let fy = LIST_PAD_Y + focus_i as f32 * LIST_ROW_H;
        let mut target = ui.np_list_y;
        if fy - target < LIST_PAD_Y {
            target = fy - LIST_PAD_Y;
        }
        if fy + LIST_ROW_H - target > body_h - LIST_PAD_Y - 12.0 {
            target = fy + LIST_ROW_H - (body_h - LIST_PAD_Y - 12.0);
        }
        target = target.clamp(0.0, (total_h - body_h).max(0.0));
        ui.np_list_y = approach_unit(ui.np_list_y, target, 14.0, dt);

        let pad_r = if scrollable { 14.0 } else { 10.0 };
        p.push_clip(Rect::new(rx, body_y, rw, body_h));
        let playing = session.playing();
        for (i, (title, sub)) in items.iter().enumerate() {
            let iy = body_y + LIST_PAD_Y + i as f32 * LIST_ROW_H - ui.np_list_y;
            if iy + LIST_ROW_H < body_y || iy > body_y + body_h {
                continue;
            }
            let is_cur = session.current == Some(i);
            let row_focused = is_focused && app.now_playing.row == Row::List && app.now_playing.item == i;
            let (bx, by, bw, bh) = (rx + 10.0, iy + 2.0, rw - 10.0 - pad_r, LIST_ROW_H - 4.0);
            if row_focused {
                let bg = if pal.dark { alpha(WHITE, 0.14) } else { WHITE };
                if !pal.dark {
                    p.shadow(bx, by, bw, bh, 12.0, 8.0, 0.14);
                }
                p.rect(bx, by, bw, bh, 12.0, bg);
            } else if is_cur {
                p.rect(bx, by, bw, bh, 12.0, alpha(pal.primary, if pal.dark { 0.18 } else { 0.09 }));
            }
            let cy = by + bh * 0.5;
            if is_cur {
                equalizer(p, bx + 11.0, cy + 6.0, 14.0, 12.0, 3, playing.then_some(beat_t), pal.primary);
            } else {
                p.text_center(&(i + 1).to_string(), bx + 18.0, cy, SMALL, Weight::Regular, pal.faint);
            }
            let tx = bx + 38.0;
            let tw = (bx + bw - tx - 10.0).max(60.0);
            let wt = if is_cur { Weight::Bold } else { Weight::Regular };
            let tc = if is_cur { pal.primary } else { pal.on_surface };
            if sub.is_empty() {
                let tf = p.fit(title, tw, CAPTION, wt);
                p.text_mid(&tf, tx, cy, CAPTION, wt, tc);
            } else {
                let tf = p.fit(title, tw, CAPTION, wt);
                let sf = p.fit(sub, tw, SMALL, Weight::Regular);
                p.text_mid(&tf, tx, by + bh * 0.30, CAPTION, wt, tc);
                p.text_mid(&sf, tx, by + bh * 0.72, SMALL, Weight::Regular, pal.on_surface_variant);
            }
            if row_focused {
                tight_ring(p, bx, by, bw, bh, 12.0, pop);
            }
        }
        if scrollable && ui.np_list_y < (total_h - body_h - 4.0) {
            let fade_h = 28.0;
            p.gradient_v(rx + 1.0, body_y + body_h - fade_h, rw - 1.0, fade_h, alpha(sheet_base, 0.0), alpha(sheet_base, 0.92));
        }
        p.pop_clip();
        if scrollable {
            draw_scrollbar(p, rx + rw - 6.0, body_y + 10.0, (body_h - 20.0).max(1.0), ui.np_list_y, total_h - 20.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_switcher_keeps_every_selection_visible_beside_the_queue() {
        let width = 384.0 - 28.0 - 6.0;
        for count in [2, 4, 5, 12] {
            for selected in 0..count {
                let visible = visible_sources(count, selected, width);
                assert!(visible.contains(&selected));
                assert!(visible.end <= count);
                let n = visible.len() as f32;
                let min_width = n * (SOURCE_LABEL_X + 24.0 + SOURCE_EQ + SOURCE_INSET) + (n - 1.0) * SOURCE_GAP;
                assert!(min_width <= width);
            }
        }
        assert_eq!(visible_sources(2, 1, width), 0..2);
        assert_eq!(visible_sources(12, 11, width), 8..12);
    }
}
