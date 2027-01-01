//! Store community UI: interactive facts strip, comments teaser card,
//! dedicated threaded `Page::StoreComments` view, and bottom/modal sheets
//! (1–5 star rating picker, sign-in prompt, and comment delete confirmation).

use super::art::{FrameDraw, Shape};
use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::glyphs::{draw_scrollbar, hairline, tight_ring, tone, WHITE};
use super::{approach, ease_out, Ui};
use crate::app::{App, CommunitySheet};
use crate::i18n::T;
use crate::storefront::{CommentRow, DetailFocus, Load, COLLAPSED_REPLIES_VISIBLE};
use gizlet_packages::store::{Comment, Summary};
use rayui::ffi::Color;
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::f32::consts::PI;

const HEART_COLOR: Color = rgb(0xf43f5e);
const STAR_COLOR: Color = rgb(0xf59e0b);
const FLAME: Color = rgb(0xf2541b);
const FLAME_CORE: Color = rgb(0xffc23d);
const DEV_BADGE_BG: Color = rgb(0x3b82f6);
const ME_BADGE_BG: Color = rgb(0x14b8a6);

/// Formats a compact human count (`1.2K`, `3.4M`, `42`).
fn compact(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{}K", n / 1_000)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Formats an ISO-8601 comment timestamp as a short relative label (`刚刚`, `5m ago`, `2 天前`),
/// falling back to `YYYY-MM-DD` after 30 days.
pub fn relative_time(app: &App, iso: &str) -> String {
    let lang = app.lang();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Some(ts) = gizlet_account::unix_time(iso) else {
        return iso.get(..10).unwrap_or(iso).to_string();
    };
    // If the handheld's clock is unsynced (e.g. 1970 before NTP) or far behind the server,
    // fall back to the ISO date instead of falsely labelling old comments "just now".
    if now.saturating_add(60) < ts {
        return iso.get(..10).unwrap_or(iso).to_string();
    }
    let diff = now.saturating_sub(ts);
    if diff < 60 {
        T::StoreTimeJustNow.get(lang).to_string()
    } else if diff < 3600 {
        T::StoreTimeMinutesAgo.fmt(lang, &[&(diff / 60).to_string()])
    } else if diff < 86_400 {
        T::StoreTimeHoursAgo.fmt(lang, &[&(diff / 3600).to_string()])
    } else if diff < 2 * 86_400 {
        T::StoreTimeYesterday.get(lang).to_string()
    } else if diff < 30 * 86_400 {
        T::StoreTimeDaysAgo.fmt(lang, &[&(diff / 86_400).to_string()])
    } else {
        iso.get(..10).unwrap_or(iso).to_string()
    }
}

/// Crisp vector heart icon, either filled or stroked outline.
pub fn heart(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, filled: bool) {
    if filled {
        let r = s * 0.255;
        let lobe_y = cy - s * 0.11;
        p.circle(cx - r * 0.90, lobe_y, r, c);
        p.circle(cx + r * 0.90, lobe_y, r, c);
        p.triangle(
            (cx - r * 1.78, lobe_y + r * 0.22),
            (cx + r * 1.78, lobe_y + r * 0.22),
            (cx, cy + s * 0.44),
            c,
        );
        // Tiny center cap bridges the valley between the two lobes and the triangle base.
        p.triangle(
            (cx - r * 0.95, lobe_y),
            (cx + r * 0.95, lobe_y),
            (cx, lobe_y + r * 0.65),
            c,
        );
    } else {
        let pts = [
            (0.0_f32, 0.42_f32),
            (-0.36, 0.10),
            (-0.46, -0.14),
            (-0.36, -0.36),
            (-0.14, -0.36),
            (0.0, -0.18),
            (0.14, -0.36),
            (0.36, -0.36),
            (0.46, -0.14),
            (0.36, 0.10),
        ];
        let stroke = (s * 0.11).clamp(1.6, 3.0);
        for i in 0..pts.len() {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[(i + 1) % pts.len()];
            p.line(cx + x0 * s, cy + y0 * s, cx + x1 * s, cy + y1 * s, stroke, c);
        }
    }
}

/// Crisp 5-point star icon, filled or stroked outline.
pub fn star(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, filled: bool) {
    let r_out = s * 0.50;
    let r_in = s * 0.21;
    let mut verts = [(0.0_f32, 0.0_f32); 10];
    for (i, slot) in verts.iter_mut().enumerate() {
        let angle = -PI * 0.5 + i as f32 * (PI / 5.0);
        let r = if i % 2 == 0 { r_out } else { r_in };
        *slot = (cx + angle.cos() * r, cy + angle.sin() * r);
    }
    if filled {
        for i in 0..10 {
            p.triangle((cx, cy), verts[i], verts[(i + 1) % 10], c);
        }
    } else {
        let stroke = (s * 0.085).clamp(1.6, 3.2);
        for i in 0..10 {
            let (x0, y0) = verts[i];
            let (x1, y1) = verts[(i + 1) % 10];
            p.line(x0, y0, x1, y1, stroke, c);
        }
    }
}

/// Minimal speech bubble icon for comments.
pub fn bubble(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let w = s * 0.92;
    let h = s * 0.72;
    let x = cx - w * 0.5;
    let y = cy - h * 0.55;
    let stroke = (s * 0.10).clamp(1.6, 2.4);
    p.outline(x, y, w, h, s * 0.22, stroke, c);
    p.line(x + w * 0.24, y + h, x + w * 0.14, y + h + s * 0.20, stroke, c);
    p.line(x + w * 0.14, y + h + s * 0.20, x + w * 0.44, y + h, stroke, c);
}

fn flame_icon(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, core: Color) {
    let (r, base) = (s * 0.3, cy + s * 0.17);
    p.circle(cx, base, r, c);
    p.triangle((cx - r * 0.98, base - r * 0.2), (cx + r * 0.2, cy - s * 0.5), (cx + r * 0.98, base - r * 0.2), c);
    let (cr, cb) = (r * 0.5, base + r * 0.25);
    p.circle(cx, cb, cr, core);
    p.triangle((cx - cr * 0.95, cb - cr * 0.25), (cx + cr * 0.1, cb - cr * 2.3), (cx + cr * 0.95, cb - cr * 0.25), core);
}

/// Interactive 5-column facts strip on `Page::StoreDetail`:
/// left 3 cells are focusable community actions (`Like`, `Rate`, `Comments`),
/// right 2 cells are read-only facts (`Fame`, `Size`).
#[allow(clippy::too_many_arguments)]
pub fn facts_strip(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    g: &Summary,
    size_text: Option<&str>,
    fy: f32,
    fact_h: f32,
    compact_detail: bool,
    a: f32,
    dt: f32,
) {
    let Some(view) = &app.store.detail else { return };
    ui.community_span = (fy + ui.detail_y, fy + fact_h + ui.detail_y);
    if fy + fact_h < 0.0 || fy > p.h {
        return;
    }

    let pal = p.colors();
    let full = p.w - MARGIN * 2.0;
    let col_w = full / 5.0;
    let enabled = view.community_enabled();
    let fg = alpha(pal.on_surface, a);
    let dim = alpha(pal.on_surface_variant, a);
    let interactive_a = if enabled { a } else { a * 0.38 };
    let interactive_fg = alpha(pal.on_surface, interactive_a);
    let interactive_dim = alpha(pal.on_surface_variant, interactive_a);
    let val_sz = if compact_detail { 21.0 } else { 24.0 };
    let lbl_sz = if compact_detail { 16.0 } else { 17.0 };

    // Outer strip container + subtle recessed tint behind the 3 interactive cells.
    p.rect(MARGIN, fy, full, fact_h, 16.0, alpha(pal.surface, 0.72 * a));
    if enabled {
        let group_w = col_w * 3.0 - 6.0;
        let tint_a = if pal.dark { 0.08 } else { 0.05 };
        p.rect(MARGIN + 3.0, fy + 3.0, group_w, fact_h - 6.0, 13.0, alpha(pal.primary, tint_a * a));
        p.outline(MARGIN + 3.0, fy + 3.0, group_w, fact_h - 6.0, 13.0, 1.0, alpha(pal.primary, 0.16 * a));
    }

    // Active focus ring on cell 0..=2 (uses dedicated `community_pop`, only updated when focused).
    let focused_col = match view.focus {
        DetailFocus::Community(c) if enabled && view.viewer.is_none() && view.qr.is_none() => Some(c.min(2)),
        _ => None,
    };
    if let Some(col) = focused_col {
        let pop = ui.community_pop.update((44, col), dt);
        let cx0 = MARGIN + col_w * col as f32 + 5.0;
        p.rect(cx0, fy + 5.0, col_w - 10.0, fact_h - 10.0, 11.0, alpha(pal.primary, 0.14 * a));
        tight_ring(p, cx0, fy + 5.0, col_w - 10.0, fact_h - 10.0, 11.0, pop);
    }

    let label_y = fy + if compact_detail { 22.0 } else { 24.0 };
    let value_y = fy + fact_h - if compact_detail { 23.0 } else { 25.0 };

    // Cell 0: Like / Unlike
    {
        let cx = MARGIN + col_w * 0.5;
        let liked = app.store.is_liked(&view.repo);
        let lbl = app.t(if liked { T::StoreLiked } else { T::StoreLike });
        let lbl_c = if liked && enabled {
            alpha(tone(p, HEART_COLOR), a)
        } else if focused_col == Some(0) {
            alpha(pal.focus_text, a)
        } else {
            interactive_dim
        };
        let lbl_fit = p.fit(lbl, (col_w - 14.0).max(28.0), lbl_sz, if liked { Weight::Bold } else { Weight::Regular });
        p.text_center(&lbl_fit, cx, label_y, lbl_sz, if liked { Weight::Bold } else { Weight::Regular }, lbl_c);

        if view.like_pending || app.store.likes_loading() {
            icons::spinner(p, cx, value_y, 9.0, 2.3, alpha(HEART_COLOR, interactive_a));
        } else {
            let val = compact(g.likes);
            let val_fit = super::fit_line(p, &val, (col_w - 34.0).max(28.0), val_sz, Weight::Display);
            let vw = p.measure(&val_fit, val_sz, Weight::Display);
            let pop_t = ((app.time - app.like_pop_at) as f32 / 0.42).clamp(0.0, 1.0);
            let scale = if liked && pop_t < 1.0 && app.time >= app.like_pop_at {
                1.0 + 0.30 * (pop_t * PI).sin() * (1.0 - pop_t)
            } else {
                1.0
            };
            let icon_s = (if compact_detail { 18.0 } else { 20.0 }) * scale;
            let total = icon_s + 6.0 + vw;
            let x0 = cx - total * 0.5;
            let hc = if liked { alpha(HEART_COLOR, interactive_a) } else { interactive_dim };
            heart(p, x0 + icon_s * 0.5, value_y, icon_s, hc, liked);
            p.text_mid(&val_fit, x0 + icon_s + 6.0, value_y, val_sz, Weight::Display, interactive_fg);
        }
    }

    // Cell 1: Rate (average + mine badge)
    {
        let cx = MARGIN + col_w * 1.5;
        let rating = (g.rating.count > 0).then_some(&g.rating);
        let lbl = if let Some(s) = view.my_rating {
            T::StoreRatedMine.fmt(app.lang(), &[&s.to_string()])
        } else if let Some(r) = rating {
            T::StoreRateCount.fmt(app.lang(), &[&compact(u64::from(r.count))])
        } else {
            app.t(T::StoreRate).to_string()
        };
        let has_mine = view.my_rating.is_some();
        let lbl_c = if has_mine && enabled {
            alpha(tone(p, STAR_COLOR), a)
        } else if focused_col == Some(1) {
            alpha(pal.focus_text, a)
        } else {
            interactive_dim
        };
        let lbl_fit = p.fit(&lbl, (col_w - 14.0).max(28.0), lbl_sz, if has_mine { Weight::Bold } else { Weight::Regular });
        p.text_center(&lbl_fit, cx, label_y, lbl_sz, if has_mine { Weight::Bold } else { Weight::Regular }, lbl_c);

        if view.rating_pending {
            icons::spinner(p, cx, value_y, 9.0, 2.3, alpha(STAR_COLOR, interactive_a));
        } else {
            let val = match rating.and_then(|r| r.average) {
                Some(avg) => format!("{avg:.1}"),
                None => "—".to_string(),
            };
            let val_fit = super::fit_line(p, &val, (col_w - 34.0).max(28.0), val_sz, Weight::Display);
            let vw = p.measure(&val_fit, val_sz, Weight::Display);
            let icon_s = if compact_detail { 19.0 } else { 21.0 };
            let total = icon_s + 6.0 + vw;
            let x0 = cx - total * 0.5;
            let filled = has_mine || rating.is_some();
            let sc = if filled { alpha(STAR_COLOR, interactive_a) } else { interactive_dim };
            star(p, x0 + icon_s * 0.5, value_y, icon_s, sc, filled);
            p.text_mid(&val_fit, x0 + icon_s + 6.0, value_y, val_sz, Weight::Display, interactive_fg);
        }
    }

    // Cell 2: Comments
    {
        let cx = MARGIN + col_w * 2.5;
        let lbl_c = if focused_col == Some(2) { alpha(pal.focus_text, a) } else { interactive_dim };
        let lbl_fit = p.fit(app.t(T::StoreComments), (col_w - 14.0).max(28.0), lbl_sz, Weight::Regular);
        p.text_center(&lbl_fit, cx, label_y, lbl_sz, Weight::Regular, lbl_c);

        let val = compact(g.comments);
        let val_fit = super::fit_line(p, &val, (col_w - 34.0).max(28.0), val_sz, Weight::Display);
        let vw = p.measure(&val_fit, val_sz, Weight::Display);
        let icon_s = if compact_detail { 17.0 } else { 19.0 };
        let total = icon_s + 6.0 + vw;
        let x0 = cx - total * 0.5;
        bubble(p, x0 + icon_s * 0.5, value_y, icon_s, interactive_dim);
        p.text_mid(&val_fit, x0 + icon_s + 6.0, value_y, val_sz, Weight::Display, interactive_fg);
    }

    // Cell 3: Fame (read-only)
    {
        let cx = MARGIN + col_w * 3.5;
        let lbl_fit = p.fit(app.t(T::StoreFame), (col_w - 14.0).max(28.0), lbl_sz, Weight::Regular);
        p.text_center(&lbl_fit, cx, label_y, lbl_sz, Weight::Regular, dim);
        let val = compact(g.fame.max(g.downloads));
        let val_fit = super::fit_line(p, &val, (col_w - 36.0).max(32.0), val_sz, Weight::Display);
        let vw = p.measure(&val_fit, val_sz, Weight::Display);
        flame_icon(p, cx - vw * 0.5 - 5.0, value_y - 1.0, 22.0, alpha(FLAME, a), alpha(FLAME_CORE, a));
        p.text_center(&val_fit, cx + 10.0, value_y, val_sz, Weight::Display, fg);
    }

    // Cell 4: Size (read-only)
    {
        let cx = MARGIN + col_w * 4.5;
        let lbl_fit = p.fit(app.t(T::StoreSize), (col_w - 14.0).max(28.0), lbl_sz, Weight::Regular);
        p.text_center(&lbl_fit, cx, label_y, lbl_sz, Weight::Regular, dim);
        let val = size_text.unwrap_or("—");
        let val_fit = super::fit_line(p, val, (col_w - 16.0).max(32.0), val_sz, Weight::Display);
        p.text_center(&val_fit, cx, value_y, val_sz, Weight::Display, fg);
    }

    // Vertical separators (skipping the inner border at col 3 where the recessed group ends).
    for i in [1usize, 2, 4] {
        p.rect(MARGIN + col_w * i as f32, fy + 16.0, 1.2, fact_h - 32.0, 0.0, alpha(pal.outline, 0.75 * a));
    }
}

/// Two-comment teaser section rendered between About and Developer on `Page::StoreDetail`.
/// Returns the Y coordinate where the section ends (or `y` unchanged when hidden).
#[allow(clippy::too_many_arguments)]
pub fn comments_teaser(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    g: &Summary,
    y: f32,
    a: f32,
    dt: f32,
) -> f32 {
    let Some(view) = &app.store.detail else { return y };
    if !view.community_enabled() {
        ui.teaser_span = (0.0, 0.0);
        return y;
    }

    let pal = p.colors();
    let full = p.w - MARGIN * 2.0;
    let fg = alpha(pal.on_surface, a);
    let dim = alpha(pal.on_surface_variant, a);
    let focused = view.focus == DetailFocus::CommentsTeaser && view.viewer.is_none() && view.qr.is_none();

    let heading_y = y;
    let card_y = y + 32.0;
    let preview_items: Vec<&Comment> = match &view.comments_preview {
        Load::Ready(page) => page.comments.iter().take(2).collect(),
        _ => Vec::new(),
    };
    let row_h = 62.0;
    let card_h = match &view.comments_preview {
        Load::Ready(_) if !preview_items.is_empty() => 16.0 + preview_items.len() as f32 * row_h,
        _ => 64.0,
    };
    let section_end = card_y + card_h;
    ui.teaser_span = (heading_y - 16.0 + ui.detail_y, section_end + ui.detail_y);

    if section_end < 0.0 || heading_y - 20.0 > p.h {
        return section_end;
    }

    let head_title = if g.comments > 0 {
        format!("{} ({})", app.t(T::StoreComments), compact(g.comments))
    } else {
        app.t(T::StoreComments).to_string()
    };
    let head_c = if focused { alpha(pal.focus_text, a) } else { fg };
    p.text_mid(&head_title, MARGIN, heading_y, 26.0, Weight::Display, head_c);
    p.text_right(
        app.t(T::StoreSeeAllComments),
        MARGIN + full,
        heading_y,
        19.0,
        Weight::Bold,
        if focused { alpha(pal.focus_text, a) } else { alpha(pal.primary, a) },
    );

    p.rect(MARGIN, card_y, full, card_h, 16.0, alpha(pal.surface, 0.78 * a));
    if focused {
        let pop = ui.community_pop.update((45, 0), dt);
        p.rect(MARGIN, card_y, full, card_h, 16.0, alpha(pal.primary, 0.08 * a));
        tight_ring(p, MARGIN, card_y, full, card_h, 16.0, pop);
    }

    match &view.comments_preview {
        Load::Loading => {
            let cy = card_y + card_h * 0.5;
            icons::spinner(p, MARGIN + 26.0, cy, 9.0, 2.2, alpha(pal.primary, a));
            p.text_mid(app.t(T::StoreLoadingMore), MARGIN + 44.0, cy, 19.0, Weight::Regular, dim);
        }
        Load::Failed(_) => {
            let cy = card_y + card_h * 0.5;
            let txt = p.fit(app.t(T::StorePageFailed), full - 36.0, 19.0, Weight::Regular);
            p.text_mid(&txt, MARGIN + 18.0, cy, 19.0, Weight::Regular, dim);
        }
        Load::Ready(_) if preview_items.is_empty() => {
            let cy = card_y + card_h * 0.5;
            let txt = p.fit(app.t(T::StoreNoComments), full - 36.0, 19.0, Weight::Regular);
            p.text_mid(&txt, MARGIN + 18.0, cy, 19.0, Weight::Regular, dim);
        }
        Load::Ready(_) => {
            for (i, comment) in preview_items.iter().enumerate() {
                let ry = card_y + 8.0 + i as f32 * row_h;
                if i > 0 {
                    p.rect(MARGIN + 16.0, ry, full - 32.0, 1.0, 0.0, hairline(p));
                }
                let rx = MARGIN + 18.0;
                let right = MARGIN + full - 18.0;
                let top_cy = ry + 20.0;
                let time_str = relative_time(app, &comment.created_at);
                let time_w = p.measure(&time_str, 16.0, Weight::Regular);
                p.text_right(&time_str, right, top_cy, 16.0, Weight::Regular, dim);

                let reply_tag = if comment.replies.iter().any(|r| r.author.developer) {
                    Some((app.t(T::StoreDevReplied).to_string(), DEV_BADGE_BG))
                } else if !comment.replies.is_empty() {
                    Some((T::StoreRepliesCount.fmt(app.lang(), &[&comment.replies.len().to_string()]), pal.surface_variant))
                } else {
                    None
                };

                let mut lx = rx;
                let author_max = (right - time_w - 18.0 - lx).max(60.0);
                let author_fit = p.fit(comment.author.display_name(), author_max, 18.0, Weight::Bold);
                lx += p.text_mid(&author_fit, lx, top_cy, 18.0, Weight::Bold, fg) + 8.0;
                if comment.author.developer && lx + 52.0 < right - time_w {
                    lx += draw_mini_badge(p, app.t(T::StoreDeveloperBadge), lx, top_cy, DEV_BADGE_BG, a) + 6.0;
                }
                if let Some((tag, bg)) = reply_tag {
                    let tw = p.measure(&tag, 14.0, Weight::Bold) + 14.0;
                    if lx + tw < right - time_w - 6.0 {
                        let is_dev = bg == DEV_BADGE_BG;
                        let fill = if is_dev { alpha(DEV_BADGE_BG, 0.18 * a) } else { alpha(pal.on_surface, 0.08 * a) };
                        let text_c = if is_dev { alpha(tone(p, DEV_BADGE_BG), a) } else { dim };
                        p.rect(lx, top_cy - 10.0, tw, 20.0, 10.0, fill);
                        p.text_center(&tag, lx + tw * 0.5, top_cy, 14.0, Weight::Bold, text_c);
                    }
                }

                let body_raw = if comment.deleted {
                    app.t(T::StoreCommentGone)
                } else {
                    comment.body.as_deref().unwrap_or("")
                };
                let body_line = super::fit_line(p, body_raw, full - 36.0, 18.0, Weight::Regular);
                p.text_mid(
                    &body_line,
                    rx,
                    ry + 44.0,
                    18.0,
                    Weight::Regular,
                    if comment.deleted { dim } else { alpha(pal.on_surface, 0.90 * a) },
                );
            }
        }
    }

    section_end
}

fn draw_mini_badge(p: &mut Painter, label: &str, x: f32, cy: f32, color: Color, a: f32) -> f32 {
    let w = p.measure(label, 14.0, Weight::Bold) + 14.0;
    p.rect(x, cy - 10.0, w, 20.0, 10.0, alpha(color, 0.20 * a));
    p.text_center(label, x + w * 0.5, cy, 14.0, Weight::Bold, alpha(tone(p, color), a));
    w
}

struct MeasuredReply {
    row_idx: usize,
    id: u64,
    own: bool,
    lines: Vec<String>,
    height: f32,
}

struct MeasuredThread {
    thread_idx: usize,
    main_row_idx: Option<usize>,
    main_own: bool,
    main_lines: Vec<String>,
    main_h: f32,
    replies: Vec<MeasuredReply>,
    expand_row: Option<(usize, usize)>, // (row_idx, hidden_count)
    well_h: f32,
    total_h: f32,
}

/// Dedicated threaded comments page (`Page::StoreComments`).
pub fn comments(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let Some(view) = &app.store.comments else { return };
    let pal = p.colors();
    let compact_ui = p.h < 540.0;
    let signed_in = app.store.account.is_some();
    let rows = view.rows(signed_in);
    let focus_idx = view.focus.min(rows.len().saturating_sub(1));
    let focused_row = rows.get(focus_idx).copied();

    // Compact context subheader directly beneath the top bar.
    let sub_y = TOP_H + 6.0;
    let sub_h = if compact_ui { 42.0 } else { 48.0 };
    let full = p.w - MARGIN * 2.0;
    let icon_s = if compact_ui { 32.0 } else { 36.0 };
    let mut tx = MARGIN;
    if let Some(path) = app.store.art_path(view.icon_url.as_deref()) {
        if let Some((tex, fade)) = ui.art.get(path, Shape::Frame, app.time) {
            ui.art.draw_frame(
                p,
                tex,
                FrameDraw {
                    x: tx,
                    y: sub_y + (sub_h - icon_s) * 0.5,
                    w: icon_s,
                    h: icon_s,
                    radius: icon_s * 0.22,
                    scrim: false,
                    tint: alpha(WHITE, ease_out(fade)),
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: None,
                },
            );
            tx += icon_s + 12.0;
        }
    }
    let count_display = view.total_count.max(
        view.comments
            .ready()
            .map_or(0, |t| t.iter().map(|c| 1 + c.replies.len() as u64).sum()),
    );
    let sub_text = T::StoreCommentsCount.fmt(app.lang(), &[&view.title, &count_display.to_string()]);
    let sub_fit = p.fit(&sub_text, (MARGIN + full - tx).max(80.0), if compact_ui { 20.0 } else { 22.0 }, Weight::Bold);
    p.text_mid(&sub_fit, tx, sub_y + sub_h * 0.5, if compact_ui { 20.0 } else { 22.0 }, Weight::Bold, pal.on_surface);
    p.rect(MARGIN, sub_y + sub_h, full, 1.0, 0.0, hairline(p));

    // Layout measurements for Compose bar + Thread Cards.
    let list_top = sub_y + sub_h + 8.0;
    let list_bottom = p.h - BOTTOM_H - 6.0;
    let viewport_h = (list_bottom - list_top).max(80.0);
    let card_pad = 16.0;
    let well_indent = 22.0;
    let body_sz = if compact_ui { 18.0 } else { 20.0 };
    let body_step = if compact_ui { 24.0 } else { 27.0 };
    let header_h = if compact_ui { 26.0 } else { 28.0 };
    let compose_h = if compact_ui { 48.0 } else { 54.0 };
    let expand_h = 34.0;
    let card_gap = 12.0;
    let body_w = (full - card_pad * 2.0).max(120.0);
    let reply_body_w = (full - card_pad * 2.0 - well_indent - 14.0).max(100.0);

    let mut measured: Vec<MeasuredThread> = Vec::new();
    let mut focus_span: (f32, f32) = (0.0, compose_h);
    let mut cursor_y = compose_h + card_gap;

    if let Some(threads) = view.comments.ready() {
        let mut r_idx = 1usize; // 0 is CommentRow::Compose
        for (ti, thread) in threads.iter().enumerate() {
            let main_row_idx = if thread.deleted {
                None
            } else {
                let idx = r_idx;
                r_idx += 1;
                Some(idx)
            };
            let main_own = main_row_idx.is_some() && signed_in && view.my_ids.contains(&thread.id);
            let main_lines = if thread.deleted {
                vec![app.t(T::StoreCommentGone).to_string()]
            } else {
                wrap_full(p, thread.body.as_deref().unwrap_or(""), body_w, body_sz)
            };
            let main_h = if thread.deleted {
                38.0
            } else {
                12.0 + header_h + (main_lines.len().max(1) as f32) * body_step + 10.0
            };

            if main_row_idx == Some(focus_idx) {
                focus_span = (cursor_y, cursor_y + main_h);
            }

            let expanded =
                view.expanded_threads.contains(&thread.id) || thread.replies.len() <= COLLAPSED_REPLIES_VISIBLE;
            let visible = if expanded { thread.replies.len() } else { COLLAPSED_REPLIES_VISIBLE };
            let mut m_replies = Vec::with_capacity(visible);
            let mut ry_off = main_h;
            let mut well_h = 0.0;
            if !thread.replies.is_empty() {
                well_h += 6.0;
                ry_off += 6.0;
                for reply in thread.replies.iter().take(visible) {
                    let row_idx = r_idx;
                    r_idx += 1;
                    let lines = wrap_full(p, reply.body.as_deref().unwrap_or(""), reply_body_w, body_sz - 1.0);
                    let rh = 8.0 + header_h + (lines.len().max(1) as f32) * (body_step - 2.0) + 8.0;
                    if row_idx == focus_idx {
                        focus_span = (cursor_y + ry_off, cursor_y + ry_off + rh);
                    }
                    m_replies.push(MeasuredReply {
                        row_idx,
                        id: reply.id,
                        own: signed_in && view.my_ids.contains(&reply.id),
                        lines,
                        height: rh,
                    });
                    ry_off += rh;
                    well_h += rh;
                }
            }
            let expand_row = if !expanded && thread.replies.len() > COLLAPSED_REPLIES_VISIBLE {
                let row_idx = r_idx;
                r_idx += 1;
                let hidden = thread.replies.len() - COLLAPSED_REPLIES_VISIBLE;
                if row_idx == focus_idx {
                    focus_span = (cursor_y + ry_off, cursor_y + ry_off + expand_h);
                }
                well_h += expand_h;
                Some((row_idx, hidden))
            } else {
                None
            };
            if well_h > 0.0 {
                well_h += 8.0;
            }
            let total_h = main_h + well_h + if well_h > 0.0 { 4.0 } else { 0.0 };
            measured.push(MeasuredThread {
                thread_idx: ti,
                main_row_idx,
                main_own,
                main_lines,
                main_h,
                replies: m_replies,
                expand_row,
                well_h,
                total_h,
            });
            cursor_y += total_h + card_gap;
        }
    }

    let footer_h = 54.0;
    let total_content_h = cursor_y + footer_h;
    let max_scroll = (total_content_h - viewport_h).max(0.0);
    let focus_h = focus_span.1 - focus_span.0;
    let overflow = focus_h - (viewport_h - 24.0);
    let desired_scroll = if overflow > 0.0 {
        let step_px = (viewport_h * 0.55).max(80.0);
        let steps = (overflow / step_px).ceil() as usize;
        view.body_steps.set(steps);
        let step = view.body_step.min(steps) as f32;
        ((focus_span.0 - 10.0) + step * step_px)
            .min(focus_span.1 - viewport_h + 14.0)
            .clamp(0.0, max_scroll)
    } else {
        view.body_steps.set(0);
        if focus_span.0 < ui.comments_scroll + 10.0 {
            (focus_span.0 - 10.0).max(0.0)
        } else if focus_span.1 > ui.comments_scroll + viewport_h - 14.0 {
            (focus_span.1 - viewport_h + 14.0).min(max_scroll)
        } else {
            ui.comments_scroll.min(max_scroll)
        }
    };
    ui.comments_scroll = approach(ui.comments_scroll, desired_scroll, 14.0, dt);

    let pop = ui.comments_pop.update((46, focus_idx), dt);

    p.push_clip(Rect::new(0.0, list_top, p.w, viewport_h));
    let mut y = list_top - ui.comments_scroll;

    // 1. Compose row
    if y + compose_h >= list_top && y <= list_bottom {
        let focused = focus_idx == 0;
        let bg = if focused { alpha(pal.primary, 0.16) } else { alpha(pal.surface, 0.80) };
        p.rect(MARGIN, y, full, compose_h, 14.0, bg);
        if focused {
            tight_ring(p, MARGIN, y, full, compose_h, 14.0, pop);
        } else {
            p.outline(MARGIN, y, full, compose_h, 14.0, 1.0, hairline(p));
        }
        let cy = y + compose_h * 0.5;
        let prompt = app.t(if signed_in { T::StoreWriteComment } else { T::StoreSignInToComment });
        let ic = if focused { pal.primary } else { pal.on_surface_variant };
        bubble(p, MARGIN + 24.0, cy, 19.0, ic);
        let fit = p.fit(prompt, full - 96.0, body_sz, if focused { Weight::Bold } else { Weight::Regular });
        p.text_mid(&fit, MARGIN + 44.0, cy, body_sz, if focused { Weight::Bold } else { Weight::Regular }, if focused { pal.on_surface } else { pal.on_surface_variant });
        icons::button_glyph(p, chrome::glyph(app, "Y"), MARGIN + full - 24.0, cy, 11.0, pal.on_surface_variant, pal.surface);
    }
    y += compose_h + card_gap;

    // 2. Thread Cards
    if let Some(threads) = view.comments.ready() {
        for mt in &measured {
            let thread = &threads[mt.thread_idx];
            if y + mt.total_h >= list_top && y <= list_bottom {
                p.rect(MARGIN, y, full, mt.total_h, 14.0, alpha(pal.surface, 0.84));
                p.outline(MARGIN, y, full, mt.total_h, 14.0, 1.0, hairline(p));

                // Top-level comment
                if thread.deleted {
                    p.text_mid(
                        app.t(T::StoreCommentGone),
                        MARGIN + card_pad,
                        y + mt.main_h * 0.5,
                        body_sz - 1.0,
                        Weight::Regular,
                        pal.on_surface_variant,
                    );
                } else {
                    let main_focused = mt.main_row_idx == Some(focus_idx);
                    if main_focused {
                        p.rect(MARGIN + 3.0, y + 3.0, full - 6.0, mt.main_h - 6.0, 11.0, alpha(pal.primary, 0.12));
                        tight_ring(p, MARGIN + 3.0, y + 3.0, full - 6.0, mt.main_h - 6.0, 11.0, pop);
                    }
                    draw_comment_block(
                        p,
                        app,
                        thread,
                        mt.main_own,
                        &mt.main_lines,
                        MARGIN + card_pad,
                        y + 10.0,
                        body_w,
                        header_h,
                        body_sz,
                        body_step,
                    );
                }

                // Recessed Reply Well (22 lu indent + 2 lu vertical guide rail + 1 lu dividers)
                if mt.well_h > 0.0 {
                    let well_x = MARGIN + card_pad + well_indent;
                    let well_y = y + mt.main_h + 2.0;
                    let well_w = full - card_pad * 2.0 - well_indent;
                    let well_inner_h = mt.well_h - 8.0;
                    p.rect(well_x, well_y, well_w, well_inner_h, 10.0, alpha(pal.surface_variant, 0.52));
                    // 2 px vertical guide rail on the left of the reply well.
                    p.rect(well_x - 10.0, well_y + 4.0, 2.0, (well_inner_h - 8.0).max(8.0), 1.0, alpha(pal.primary, 0.45));

                    let mut ry = well_y + 4.0;
                    for (ri, mr) in mt.replies.iter().enumerate() {
                        if ri > 0 {
                            p.rect(well_x + 10.0, ry, well_w - 20.0, 1.0, 0.0, hairline(p));
                        }
                        if mr.row_idx == focus_idx {
                            p.rect(well_x + 2.0, ry + 2.0, well_w - 4.0, mr.height - 4.0, 8.0, alpha(pal.primary, 0.14));
                            tight_ring(p, well_x + 2.0, ry + 2.0, well_w - 4.0, mr.height - 4.0, 8.0, pop);
                        }
                        let reply = &thread.replies[ri];
                        let _ = mr.id;
                        draw_comment_block(
                            p,
                            app,
                            reply,
                            mr.own,
                            &mr.lines,
                            well_x + 10.0,
                            ry + 6.0,
                            reply_body_w,
                            header_h,
                            body_sz - 1.0,
                            body_step - 2.0,
                        );
                        ry += mr.height;
                    }
                    if let Some((exp_idx, hidden)) = mt.expand_row {
                        p.rect(well_x + 10.0, ry, well_w - 20.0, 1.0, 0.0, hairline(p));
                        let exp_focused = exp_idx == focus_idx;
                        if exp_focused {
                            p.rect(well_x + 2.0, ry + 2.0, well_w - 4.0, expand_h - 4.0, 8.0, alpha(pal.primary, 0.16));
                            tight_ring(p, well_x + 2.0, ry + 2.0, well_w - 4.0, expand_h - 4.0, 8.0, pop);
                        }
                        let lbl = format!("▸ {}", T::StoreExpandReplies.fmt(app.lang(), &[&hidden.to_string()]));
                        p.text_mid(
                            &lbl,
                            well_x + 12.0,
                            ry + expand_h * 0.5,
                            17.0,
                            Weight::Bold,
                            if exp_focused { pal.focus_text } else { pal.primary },
                        );
                    }
                }
            }
            y += mt.total_h + card_gap;
        }
    }

    // 3. Footer (loading / empty / error / loading more / end)
    let foot_cy = y + footer_h * 0.5;
    if foot_cy + 24.0 >= list_top && foot_cy - 24.0 <= list_bottom {
        match &view.comments {
            Load::Loading => {
                let lbl = app.t(T::StoreLoadingMore);
                let tw = p.measure(lbl, 19.0, Weight::Regular);
                let x0 = p.w * 0.5 - (24.0 + tw) * 0.5;
                icons::spinner(p, x0 + 9.0, foot_cy, 9.0, 2.3, pal.primary);
                p.text_mid(lbl, x0 + 24.0, foot_cy, 19.0, Weight::Regular, pal.on_surface_variant);
            }
            Load::Failed(err) => {
                let msg = p.fit(&app.store_error_text(err), full - 24.0, 19.0, Weight::Regular);
                p.text_center(&msg, p.w * 0.5, foot_cy, 19.0, Weight::Regular, pal.error);
            }
            Load::Ready(list) if list.is_empty() => {
                p.text_center(app.t(T::StoreNoComments), p.w * 0.5, foot_cy, 20.0, Weight::Regular, pal.on_surface_variant);
            }
            Load::Ready(_) if view.loading_more => {
                let lbl = app.t(T::StoreLoadingMore);
                let tw = p.measure(lbl, 18.0, Weight::Regular);
                let x0 = p.w * 0.5 - (22.0 + tw) * 0.5;
                icons::spinner(p, x0 + 8.0, foot_cy, 8.0, 2.2, pal.primary);
                p.text_mid(lbl, x0 + 22.0, foot_cy, 18.0, Weight::Regular, pal.on_surface_variant);
            }
            Load::Ready(_) if view.next_cursor.is_none() => {
                p.text_center(app.t(T::StoreNoMoreComments), p.w * 0.5, foot_cy, 17.0, Weight::Regular, pal.on_surface_variant);
            }
            Load::Ready(_) => {}
        }
    }
    p.pop_clip();

    draw_scrollbar(p, p.w - 8.0, list_top + 4.0, viewport_h - 8.0, ui.comments_scroll, total_content_h);

    // Bottom hints
    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, pal.background_bottom);
    let mut hints = vec![("B", app.t(T::Back)), ("Y", app.t(T::StoreWriteComment))];
    if matches!(focused_row, Some(CommentRow::Comment { own: true, .. })) {
        hints.push(("X", app.t(T::Delete)));
    }
    match focused_row {
        Some(CommentRow::Compose) => hints.push(("A", app.t(T::StoreWriteComment))),
        Some(CommentRow::Comment { .. }) => hints.push(("A", app.t(T::StoreReply))),
        Some(CommentRow::ExpandReplies { .. }) => hints.push(("A", app.t(T::Ok))),
        None => {}
    }
    chrome::hints(p, app, &hints);
}

#[allow(clippy::too_many_arguments)]
fn draw_comment_block(
    p: &mut Painter,
    app: &App,
    c: &Comment,
    own: bool,
    lines: &[String],
    x: f32,
    y: f32,
    width: f32,
    header_h: f32,
    body_sz: f32,
    body_step: f32,
) {
    let pal = p.colors();
    let head_cy = y + header_h * 0.5;
    let right = x + width;
    let time_str = relative_time(app, &c.created_at);
    let time_w = p.measure(&time_str, 15.0, Weight::Regular);
    p.text_right(&time_str, right, head_cy, 15.0, Weight::Regular, pal.on_surface_variant);

    let mut lx = x;
    let name_room = (right - time_w - 16.0 - lx).max(60.0);
    let name_fit = p.fit(c.author.display_name(), name_room, body_sz, Weight::Bold);
    lx += p.text_mid(&name_fit, lx, head_cy, body_sz, Weight::Bold, pal.on_surface) + 8.0;
    if c.author.developer && lx + 48.0 < right - time_w {
        lx += draw_mini_badge(p, app.t(T::StoreDeveloperBadge), lx, head_cy, DEV_BADGE_BG, 1.0) + 6.0;
    }
    if own && lx + 32.0 < right - time_w {
        draw_mini_badge(p, app.t(T::StoreMeBadge), lx, head_cy, ME_BADGE_BG, 1.0);
    }

    let mut ly = y + header_h + body_step * 0.5;
    for line in lines {
        if ly + body_step >= 0.0 && ly - body_step <= p.h {
            p.text_mid(line, x, ly, body_sz, Weight::Regular, alpha(pal.on_surface, 0.92));
        }
        ly += body_step;
    }
}

fn wrap_full(p: &mut Painter, text: &str, max_w: f32, size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        if para.is_empty() {
            lines.push(String::new());
        } else {
            let wrapped = p.wrap(para, max_w, size, Weight::Regular);
            if wrapped.is_empty() {
                lines.push(String::new());
            } else {
                lines.extend(wrapped);
            }
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn wrap_clamped(p: &mut Painter, text: &str, max_w: f32, size: f32, max_lines: usize) -> Vec<String> {
    let mut lines = p.wrap(text, max_w, size, Weight::Regular);
    if lines.len() > max_lines {
        let rest = lines[max_lines - 1..].join(" ");
        lines.truncate(max_lines - 1);
        lines.push(p.fit(&rest, max_w, size, Weight::Regular));
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Modal community sheets drawn over `Page::StoreDetail` / `Page::StoreComments`.
pub fn sheet(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let Some(sheet) = &app.community_sheet else { return };
    let pal = p.colors();
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, 0.72));

    match sheet {
        CommunitySheet::Rate { stars } => draw_rate_sheet(ui, p, app, *stars, dt),
        CommunitySheet::SignInPrompt { focus } => draw_sign_in_sheet(ui, p, app, *focus, dt),
        CommunitySheet::DeleteComment { excerpt, focus, .. } => draw_delete_sheet(ui, p, app, excerpt, *focus, dt),
    }
}

fn draw_rate_sheet(ui: &mut Ui, p: &mut Painter, app: &App, stars: u8, dt: f32) {
    let pal = p.colors();
    let compact_ui = p.h < 540.0;
    let detail = app.store.detail.as_ref();
    let name = detail
        .and_then(|d| d.summary())
        .map(|s| s.name_for(app.lang_code()))
        .unwrap_or("");
    let saving = detail.is_some_and(|d| d.rating_pending);
    let my_rating = detail.and_then(|d| d.my_rating);
    let summary = detail.and_then(|d| d.summary());

    let w = 540.0_f32.min(p.w - 40.0);
    let h = if compact_ui { 244.0 } else { 270.0 };
    let x = (p.w - w) * 0.5;
    let y = p.h - BOTTOM_H - h - 12.0;
    let cx = x + w * 0.5;

    p.shadow_under_opaque(x, y, w, h, 22.0, 22.0, 1.0, true);
    p.rect(x, y, w, h, 22.0, pal.surface);

    let title = T::StoreRateTitle.fmt(app.lang(), &[name]);
    let title_fit = p.fit(&title, w - 48.0, 24.0, Weight::Display);
    p.text_center(&title_fit, cx, y + 38.0, 24.0, Weight::Display, pal.on_surface);

    let sub = if let Some(r) = summary.map(|s| &s.rating).filter(|r| r.count > 0) {
        let avg = r.average.map_or_else(|| "—".to_string(), |v| format!("{v:.1}"));
        T::StoreRateSummary.fmt(app.lang(), &[&avg, &compact(u64::from(r.count))])
    } else if let Some(mine) = my_rating {
        T::StoreRateMine.fmt(app.lang(), &[&mine.to_string()])
    } else {
        app.t(T::StoreRateNotYet).to_string()
    };
    let sub_fit = p.fit(&sub, w - 48.0, 18.0, Weight::Regular);
    p.text_center(&sub_fit, cx, y + 70.0, 18.0, Weight::Regular, pal.on_surface_variant);

    let box_s = if compact_ui { 56.0 } else { 62.0 };
    let gap = 12.0;
    let total_w = box_s * 5.0 + gap * 4.0;
    let start_x = cx - total_w * 0.5;
    let star_y = y + if compact_ui { 100.0 } else { 112.0 };
    let pop = ui.sheet_pop.update((47, stars as usize), dt);

    for i in 1..=5u8 {
        let bx = start_x + (i - 1) as f32 * (box_s + gap);
        let lit = i <= stars;
        let focused = i == stars && !saving;
        let bg = if focused {
            alpha(STAR_COLOR, 0.22)
        } else if lit {
            alpha(STAR_COLOR, 0.10)
        } else {
            pal.surface_variant
        };
        p.rect(bx, star_y, box_s, box_s, 14.0, bg);
        if focused {
            tight_ring(p, bx, star_y, box_s, box_s, 14.0, pop);
        }
        let icon_s = if focused { box_s * 0.60 } else { box_s * 0.54 };
        let color = if lit { STAR_COLOR } else { pal.on_surface_variant };
        star(p, bx + box_s * 0.5, star_y + box_s * 0.5, icon_s, color, lit);
    }

    let word_y = star_y + box_s + if compact_ui { 34.0 } else { 40.0 };
    if saving {
        let lbl = app.t(T::StoreLoadingMore);
        let tw = p.measure(lbl, 19.0, Weight::Bold);
        let x0 = cx - (24.0 + tw) * 0.5;
        icons::spinner(p, x0 + 9.0, word_y, 9.0, 2.3, pal.primary);
        p.text_mid(lbl, x0 + 24.0, word_y, 19.0, Weight::Bold, pal.on_surface_variant);
    } else {
        let word_tok = match stars {
            1 => T::StoreStars1,
            2 => T::StoreStars2,
            3 => T::StoreStars3,
            4 => T::StoreStars4,
            _ => T::StoreStars5,
        };
        let label = format!("{stars}★ · {}", app.t(word_tok));
        p.text_center(&label, cx, word_y, 21.0, Weight::Bold, tone(p, STAR_COLOR));
    }

    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, alpha(pal.scrim, 0.72));
    let mut hints = vec![("←→", app.t(T::Select))];
    if my_rating.is_some() {
        hints.push(("X", app.t(T::StoreRateClear)));
    }
    hints.push(("B", app.t(T::Cancel)));
    hints.push(("A", app.t(T::Ok)));
    chrome::hints(p, app, &hints);
}

fn draw_sign_in_sheet(ui: &mut Ui, p: &mut Painter, app: &App, focus: usize, dt: f32) {
    let pal = p.colors();
    let w = 480.0_f32.min(p.w - 48.0);
    let body_lines = wrap_clamped(p, app.t(T::StoreSignInToInteractBody), w - 56.0, 19.0, 4);
    let h = 152.0 + body_lines.len() as f32 * 26.0;
    let x = (p.w - w) * 0.5;
    let y = ((p.h - BOTTOM_H) - h) * 0.5;

    p.shadow_under_opaque(x, y, w, h, 22.0, 22.0, 1.0, true);
    p.rect(x, y, w, h, 22.0, pal.surface);

    let title = p.fit(app.t(T::StoreSignInToInteract), w - 56.0, 24.0, Weight::Display);
    p.text_mid(&title, x + 28.0, y + 40.0, 24.0, Weight::Display, pal.on_surface);

    let mut by = y + 78.0;
    for line in &body_lines {
        p.text_mid(line, x + 28.0, by, 19.0, Weight::Regular, pal.on_surface_variant);
        by += 26.0;
    }

    let pop = ui.sheet_pop.update((48, focus), dt);
    draw_two_buttons(
        p,
        x + 28.0,
        y + h - 72.0,
        w - 56.0,
        48.0,
        (app.t(T::StoreGoSignIn), pal.primary, pal.on_primary),
        (app.t(T::Cancel), pal.surface_variant, pal.on_surface),
        focus,
        pop,
    );

    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, alpha(pal.scrim, 0.72));
    chrome::hints(p, app, &[("B", app.t(T::Cancel)), ("A", app.t(T::Ok))]);
}

fn draw_delete_sheet(ui: &mut Ui, p: &mut Painter, app: &App, excerpt: &str, focus: usize, dt: f32) {
    let pal = p.colors();
    let w = 500.0_f32.min(p.w - 48.0);
    let quote_lines = wrap_clamped(p, excerpt, w - 80.0, 18.0, 2);
    let quote_h = 20.0 + quote_lines.len() as f32 * 24.0;
    let h = 180.0 + quote_h;
    let x = (p.w - w) * 0.5;
    let y = ((p.h - BOTTOM_H) - h) * 0.5;

    p.shadow_under_opaque(x, y, w, h, 22.0, 22.0, 1.0, true);
    p.rect(x, y, w, h, 22.0, pal.surface);

    p.text_mid(app.t(T::StoreDeleteCommentTitle), x + 28.0, y + 40.0, 24.0, Weight::Display, pal.on_surface);
    p.text_mid(app.t(T::StoreDeleteCommentNote), x + 28.0, y + 72.0, 18.0, Weight::Regular, pal.on_surface_variant);

    let qx = x + 28.0;
    let qy = y + 92.0;
    let qw = w - 56.0;
    p.rect(qx, qy, qw, quote_h, 12.0, alpha(pal.surface_variant, 0.75));
    p.rect(qx + 8.0, qy + 10.0, 2.5, quote_h - 20.0, 1.0, pal.error);
    for (i, line) in quote_lines.iter().enumerate() {
        p.text_mid(line, qx + 20.0, qy + 22.0 + i as f32 * 24.0, 18.0, Weight::Regular, pal.on_surface);
    }

    let pop = ui.sheet_pop.update((49, focus), dt);
    draw_two_buttons(
        p,
        x + 28.0,
        y + h - 72.0,
        w - 56.0,
        48.0,
        (app.t(T::Delete), pal.error, WHITE),
        (app.t(T::Cancel), pal.surface_variant, pal.on_surface),
        focus,
        pop,
    );

    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - BOTTOM_H, p.w, BOTTOM_H, 0.0, alpha(pal.scrim, 0.72));
    chrome::hints(p, app, &[("B", app.t(T::Cancel)), ("A", app.t(T::Ok))]);
}

#[allow(clippy::too_many_arguments)]
fn draw_two_buttons(
    p: &mut Painter,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    left: (&str, Color, Color),
    right: (&str, Color, Color),
    focus: usize,
    pop: f32,
) {
    let gap = 14.0;
    let bw = (w - gap) * 0.5;
    for (i, (label, bg, fg)) in [left, right].into_iter().enumerate() {
        let bx = x + i as f32 * (bw + gap);
        let focused = i == focus;
        let fill = if focused { bg } else { mix(bg, p.colors().surface_variant, 0.55) };
        let text_c = if focused { fg } else { p.colors().on_surface };
        p.rect(bx, y, bw, h, 14.0, fill);
        if focused {
            tight_ring(p, bx, y, bw, h, 14.0, pop);
        }
        let fit = p.fit(label, bw - 20.0, 20.0, Weight::Bold);
        p.text_center(&fit, bx + bw * 0.5, y + h * 0.5, 20.0, Weight::Bold, text_c);
    }
}
