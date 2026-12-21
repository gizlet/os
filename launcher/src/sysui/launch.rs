//! App-launch loading overlay and playable bouncing `g_` proton mini-game.
//!
//! Drawn purely on the CPU into a full-screen premultiplied ARGB8888 [`Canvas`]
//! for `/dev/gizlet-osd` (`WIN1` on RK3326, DE33 UI channel on H700). While the
//! foreground launcher exits and the new app initializes DRM/EGL/assets in the
//! background, this module eliminates the black console gap with:
//!
//! 1. **Zero-text 3A Liquid Border**: the launching app's icon centered on a
//!    softly dithered deep-cosmos backdrop tinted by the icon's extracted accent
//!    colors, traced by two smooth opposing light ribbons gliding along the
//!    icon's rounded perimeter.
//! 2. **Playable Bouncy `g_` Mark**: a pre-baked luminous Gizlet `g_` brand mark
//!    (matching `services/splash/render.h` — warm sun-gold `g` with specular
//!    filament core and glowing white `_` cursor) that cheerfully bounces along
//!    a bottom star-rail with elastic squash-and-stretch, touchdown light
//!    ripples, a continuous golden plasma ribbon trail, dark-glass glowing-rim
//!    monolith obstacles, and collectible 4-point star photons. The opening
//!    obstacle is pre-positioned on-screen so even fast-loading games offer an
//!    immediate jump. Pressing `A` or `Up` leaps over obstacles and collects
//!    photons; collisions dissolve softly and respawn after 0.34 s with no
//!    interrupting modal.
//! 3. **Dual Dirty-Rect CPU Budget**: once the entrance settles, the static
//!    cosmic backdrop and hero icon interior are baked once; each loading frame
//!    restores and updates only the narrow icon border band and the bottom
//!    star-rail strip.
//! 4. **Feathered Luminous Wave Reveal**: once the app submits its first real
//!    frame to the primary DRM CRTC (or resumes from background), a feathered
//!    radial alpha cutout sweeps outward to reveal the live app underneath with
//!    zero black frame.

#![cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]

use super::draw::{self, Bitmap};
use gizlet_launcher::osd::{sd_round_rect, Canvas};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::path::Path;
use std::time::{Duration, Instant};

/// Entrance glide duration before switching to steady-state dual dirty rects.
pub const ENTER_DUR: Duration = Duration::from_millis(260);
/// Minimum entrance time before a super-fast app transitions to reveal so the
/// icon finishes landing smoothly instead of snapping mid-flight.
pub const MIN_BEFORE_REVEAL: Duration = Duration::from_millis(200);
/// Feathered radial luminous wave reveal duration.
pub const REVEAL_DUR: Duration = Duration::from_millis(280);
/// Frame pacing target (~60 Hz).
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// How long to wait for a launcher-to-`gizlet run` spawn before giving up.
pub const SPAWN_TIMEOUT: Duration = Duration::from_secs(6);
/// If an app sets one non-baseline DRM `fb_id` and never page-flips again (a
/// static single-frame tool), reveal after this settle window.
pub const SINGLE_FB_SETTLE: Duration = Duration::from_millis(650);
/// Upper safety ceiling while waiting for a first DRM frame (e.g. headless or
/// broken app), after which the overlay clears itself cleanly.
pub const MAX_WAIT_FIRST_FRAME: Duration = Duration::from_secs(12);

// ============================================================================
// Color & Premultiplied ARGB8888 Helpers
// ============================================================================

/// Adaptive 3-color palette extracted from the launching app's icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub accent: [u8; 3],
    pub accent2: [u8; 3],
    pub bg_tint: [u8; 3],
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            accent: [52, 182, 255],   // Gizlet sky cyan
            accent2: [255, 210, 58],  // Gizlet sun yellow
            bg_tint: [10, 14, 25],    // Midnight cosmos
        }
    }
}

/// Extracts a vibrant primary accent, harmonious secondary accent, and deep
/// cosmic backdrop tint from a premultiplied ARGB square icon [`Bitmap`].
pub(super) fn extract_palette(bitmap: &Bitmap) -> Palette {
    let mut bins = [(0.0f32, 0.0f32, 0.0f32, 0.0f32); 12]; // (weight, r, g, b)
    let step = (bitmap.size / 32).max(1) as usize;
    let side = bitmap.size as usize;

    for y in (0..side).step_by(step) {
        let row = &bitmap.px[y * side..(y + 1) * side];
        for x in (0..side).step_by(step) {
            let px = row[x];
            let a = (px >> 24) & 0xff;
            if a < 128 {
                continue;
            }
            let r = (((px >> 16) & 0xff) * 255 / a).min(255) as f32 / 255.0;
            let g = (((px >> 8) & 0xff) * 255 / a).min(255) as f32 / 255.0;
            let b = ((px & 0xff) * 255 / a).min(255) as f32 / 255.0;
            let (h, s, v) = rgb_to_hsv(r, g, b);
            if s < 0.22 || v < 0.18 || (s < 0.30 && v > 0.90) {
                continue;
            }
            let w = s * s * (0.4 + 0.6 * v);
            let idx = ((h / 30.0).floor() as usize) % 12;
            bins[idx].0 += w;
            bins[idx].1 += r * w;
            bins[idx].2 += g * w;
            bins[idx].3 += b * w;
        }
    }

    let Some((best_idx, best)) = bins
        .iter()
        .enumerate()
        .max_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
        .filter(|(_, b)| b.0 > 0.5)
    else {
        return Palette::default();
    };

    let (r1, g1, b1) = boost_luminous(best.1 / best.0, best.2 / best.0, best.3 / best.0);
    let accent = [to_u8(r1), to_u8(g1), to_u8(b1)];

    // Look for a distinct secondary hue bin at least 2 bins (60 deg) away.
    let second = bins
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            let dist = (*i as isize - best_idx as isize).abs();
            let cyclic = dist.min(12 - dist);
            cyclic >= 2 && b.0 > best.0 * 0.18
        })
        .max_by(|a, b| a.1 .0.total_cmp(&b.1 .0));

    let accent2 = if let Some((_, sec)) = second {
        let (r2, g2, b2) = boost_luminous(sec.1 / sec.0, sec.2 / sec.0, sec.3 / sec.0);
        [to_u8(r2), to_u8(g2), to_u8(b2)]
    } else {
        // Synthesize a clean companion hue (+42 deg shifted) for monochrome icons.
        let (h, s, v) = rgb_to_hsv(r1, g1, b1);
        let (r2, g2, b2) = hsv_to_rgb((h + 42.0) % 360.0, s.clamp(0.65, 0.90), v.max(0.92));
        [to_u8(r2), to_u8(g2), to_u8(b2)]
    };

    let bg_tint = [
        (6.0 + r1 * 18.0).round().clamp(0.0, 42.0) as u8,
        (8.0 + g1 * 14.0).round().clamp(0.0, 38.0) as u8,
        (16.0 + b1 * 20.0).round().clamp(0.0, 48.0) as u8,
    ];

    Palette { accent, accent2, bg_tint }
}

fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let s = if max > 1e-5 { d / max } else { 0.0 };
    let h = if d < 1e-5 {
        0.0
    } else if (max - r).abs() < 1e-5 {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if (max - g).abs() < 1e-5 {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0).floor() as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m)
}

fn boost_luminous(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (h, s, v) = rgb_to_hsv(r, g, b);
    hsv_to_rgb(h, s.clamp(0.62, 0.92), v.clamp(0.84, 1.0))
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline]
fn pack_opaque(r: u8, g: u8, b: u8) -> u32 {
    0xff00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

#[inline]
fn pack_pm(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let a32 = u32::from(a);
    let pr = (u32::from(r) * a32 + 127) / 255;
    let pg = (u32::from(g) * a32 + 127) / 255;
    let pb = (u32::from(b) * a32 + 127) / 255;
    (a32 << 24) | (pr << 16) | (pg << 8) | pb
}

/// Source-over composite of premultiplied `src` over premultiplied `dst`.
#[inline]
fn composite_pm(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xff;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return src;
    }
    let inv = 255 - sa;
    let da = (dst >> 24) & 0xff;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let sr = (src >> 16) & 0xff;
    let sg = (src >> 8) & 0xff;
    let sb = src & 0xff;
    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(oa);
    let og = (sg + (dg * inv + 127) / 255).min(oa);
    let ob = (sb + (db * inv + 127) / 255).min(oa);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// Fast straight-color source-over onto a premultiplied canvas pixel.
#[inline]
fn blend_rgb(dst: u32, rgb: [u8; 3], alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    if a == 0 {
        return dst;
    }
    if a >= 255 {
        return pack_opaque(rgb[0], rgb[1], rgb[2]);
    }
    let inv = 255 - a;
    let da = (dst >> 24) & 0xff;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let sr = (u32::from(rgb[0]) * a + 127) / 255;
    let sg = (u32::from(rgb[1]) * a + 127) / 255;
    let sb = (u32::from(rgb[2]) * a + 127) / 255;
    let oa = (a + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(oa);
    let og = (sg + (dg * inv + 127) / 255).min(oa);
    let ob = (sb + (db * inv + 127) / 255).min(oa);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// Screen-additive luminous glow onto an opaque or premultiplied pixel,
/// preserving `r, g, b <= a`.
#[inline]
fn screen_add(dst: u32, rgb: [u8; 3], alpha: f32) -> u32 {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.002 {
        return dst;
    }
    let da = ((dst >> 24) & 0xff) as f32;
    let dr = ((dst >> 16) & 0xff) as f32;
    let dg = ((dst >> 8) & 0xff) as f32;
    let db = (dst & 0xff) as f32;
    let oa = (da + (255.0 - da) * a).clamp(0.0, 255.0);
    let add = |d: f32, c: u8| -> u32 {
        let sc = f32::from(c) * a;
        (d + sc - (d * sc) / 255.0).clamp(0.0, oa).round() as u32
    };
    let pa = oa.round() as u32;
    (pa << 24) | (add(dr, rgb[0]) << 16) | (add(dg, rgb[1]) << 8) | add(db, rgb[2])
}

#[inline]
fn scale_pm_alpha(px: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    if a == 0 || px == 0 {
        return 0;
    }
    if a >= 255 {
        return px;
    }
    let pa = (((px >> 24) & 0xff) * a + 127) / 255;
    let pr = ((((px >> 16) & 0xff) * a + 127) / 255).min(pa);
    let pg = ((((px >> 8) & 0xff) * a + 127) / 255).min(pa);
    let pb = (((px & 0xff) * a + 127) / 255).min(pa);
    (pa << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[inline]
fn ease_out_quint(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u * u
}

#[inline]
fn bayer4(x: u32, y: u32) -> f32 {
    const TABLE: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    f32::from(TABLE[(y & 3) as usize][(x & 3) as usize]) / 16.0 - 0.5 + 1.0 / 32.0
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 1e-6 { ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let dx = wx - vx * t;
    let dy = wy - vy * t;
    (dx * dx + dy * dy).sqrt()
}

/// Signed distance to an open circular arc centered at `(cx, cy)` with radius `r`,
/// starting at `a0` and sweeping `sweep` radians (positive = clockwise in screen Y-down).
#[inline]
fn sd_arc(px: f32, py: f32, cx: f32, cy: f32, r: f32, a0: f32, sweep: f32) -> f32 {
    let dx = px - cx;
    let dy = py - cy;
    let rho = (dx * dx + dy * dy).sqrt();
    let span = sweep.abs();
    if span >= TAU - 1e-4 {
        return (rho - r).abs();
    }
    let theta = dy.atan2(dx);
    let mut delta = if sweep >= 0.0 { theta - a0 } else { a0 - theta };
    delta = delta.rem_euclid(TAU);
    if delta <= span {
        (rho - r).abs()
    } else {
        let a1 = a0 + sweep;
        let d0 = ((px - (cx + r * a0.cos())).powi(2) + (py - (cy + r * a0.sin())).powi(2)).sqrt();
        let d1 = ((px - (cx + r * a1.cos())).powi(2) + (py - (cy + r * a1.sin())).powi(2)).sqrt();
        d0.min(d1)
    }
}

/// Signed distance to the centerline of Gizlet's lowercase `g` mark in
/// `services/splash/render.h` viewBox coordinates (`viewBox 19 9 28 26`, stroke
/// width `3.85`, half-width `1.925`).
#[inline]
fn sd_mark_g_centerline(u: f32, v: f32) -> f32 {
    // Circular bowl centered at (27.0, 18.0), radius 5.6.
    let ring = ((u - 27.0).hypot(v - 18.0) - 5.6).abs();
    // Right stem tangent to the bowl at u = 32.6 (round cap reaches v ≈ 11.1).
    let stem = sd_segment(u, v, 32.6, 13.0, 32.6, 25.0);
    // Descender quarter-arc centered at (26.3, 25.0), radius 6.3, sweeping 0..PI/2.
    let hook_arc = sd_arc(u, v, 26.3, 25.0, 6.3, 0.0, FRAC_PI_2);
    // Horizontal tail along v = 31.3 from u = 26.3 to u = 22.2.
    let tail = sd_segment(u, v, 26.3, 31.3, 22.2, 31.3);
    ring.min(stem).min(hook_arc).min(tail)
}

/// Signed distance to Gizlet's `_` cursor bar in `services/splash/render.h`
/// viewBox coordinates (`(37.0, 29.5)`, size `9.0 × 4.0`).
#[inline]
fn sd_mark_cursor(u: f32, v: f32) -> f32 {
    sd_round_rect(u, v, 41.5, 31.5, 4.5, 2.0, 1.6)
}

// ============================================================================
// Pre-baked Sprites (Authentic `g_` Mark, 4-Point Star Photon, Fallback Icon)
// ============================================================================

/// Pre-baked rectangular premultiplied ARGB8888 sprite.
struct Sprite {
    w: u32,
    h: u32,
    px: Vec<u32>,
}

/// Bakes the luminous Gizlet `g_` brand mark (boot-splash `render.h` geometry:
/// warm sun-gold `g` with luminous core filament + glowing white `_` cursor).
fn bake_proton_g_mark(size: u32) -> Sprite {
    let size = size.max(24);
    let mut px = vec![0u32; (size * size) as usize];
    let c = size as f32 * 0.5;
    let inv = 112.0 / size as f32; // design space is 112×112
    const VIEWBOX_SCALE: f32 = 2.20;
    const HALF_STROKE: f32 = 1.925;
    let px_vb = inv / VIEWBOX_SCALE;

    for y in 0..size {
        let fy = (y as f32 + 0.5 - c) * inv;
        let v = 22.0 + fy / VIEWBOX_SCALE;
        let row = &mut px[(y * size) as usize..((y + 1) * size) as usize];
        for x in 0..size {
            let fx = (x as f32 + 0.5 - c) * inv;
            let u = 32.5 + fx / VIEWBOX_SCALE;

            let d_g = sd_mark_g_centerline(u, v);
            let s_g = (d_g - HALF_STROKE).max(0.0);
            let d_cur = sd_mark_cursor(u, v);
            let s_cur = d_cur.max(0.0);

            if s_g > 8.0 && s_cur > 6.5 {
                continue;
            }
            let mut out = 0u32;

            // 1. Silhouette-hugging luminous plasma bloom (no circular disc backdrop).
            if s_g < 8.0 {
                let outer = (1.0 - s_g / 8.0).powi(2);
                out = screen_add(out, [255, 162, 28], outer * 0.42);
                if s_g < 3.4 {
                    let tight = (1.0 - s_g / 3.4).powi(2);
                    out = screen_add(out, [255, 214, 72], tight * 0.48);
                }
            }
            if s_cur < 6.5 {
                let outer = (1.0 - s_cur / 6.5).powi(2);
                out = screen_add(out, [196, 232, 255], outer * 0.34);
                if s_cur < 2.8 {
                    let tight = (1.0 - s_cur / 2.8).powi(2);
                    out = screen_add(out, [255, 255, 255], tight * 0.50);
                }
            }

            // 2. Crisp sun-gold `g` stroke with subtle 3D shading and luminous white-gold core.
            let g_cov = (0.5 - (d_g - HALF_STROKE) / px_vb).clamp(0.0, 1.0);
            if g_cov > 0.002 {
                let shade = (((u - 19.5) + (v - 10.5)) / 36.0).clamp(0.0, 1.0);
                let body_rgb = [
                    255,
                    (226.0 - shade * 42.0).round() as u8,
                    (92.0 - shade * 58.0).round() as u8,
                ];
                out = blend_rgb(out, body_rgb, g_cov);

                let core_cov = (0.5 - (d_g - 0.68) / px_vb).clamp(0.0, 1.0) * g_cov;
                if core_cov > 0.002 {
                    let core_a = (0.86 - shade * 0.24) * core_cov;
                    out = blend_rgb(out, [255, 252, 234], core_a);
                }
            }

            // 3. Crisp glowing white `_` cursor bar aligned with `g` baseline.
            let cur_cov = (0.5 - d_cur / px_vb).clamp(0.0, 1.0);
            if cur_cov > 0.002 {
                let top_hi = ((33.5 - v) / 4.0).clamp(0.0, 1.0);
                let cur_rgb = [
                    (236.0 + top_hi * 19.0).round() as u8,
                    (246.0 + top_hi * 9.0).round() as u8,
                    255,
                ];
                out = blend_rgb(out, cur_rgb, cur_cov);
            }

            row[x as usize] = out;
        }
    }
    Sprite { w: size, h: size, px }
}

/// Bakes a radiant 4-point star collectible photon sprite tinted by `accent2`.
fn bake_photon_star(size: u32, accent2: [u8; 3]) -> Sprite {
    let size = size.max(16);
    let mut px = vec![0u32; (size * size) as usize];
    let c = size as f32 * 0.5;
    let inv = 34.0 / size as f32;

    for y in 0..size {
        let fy = (y as f32 + 0.5 - c) * inv;
        let row = &mut px[(y * size) as usize..((y + 1) * size) as usize];
        for x in 0..size {
            let fx = (x as f32 + 0.5 - c) * inv;
            let dist = (fx * fx + fy * fy).sqrt();
            if dist > 16.5 {
                continue;
            }
            let mut out = 0u32;
            // Warm-cyan radial halo
            let t = (dist / 16.0).clamp(0.0, 1.0);
            let halo = (1.0 - t).powf(2.2);
            out = blend_rgb(out, accent2, halo * 0.45);
            out = screen_add(out, [255, 252, 224], (1.0 - (dist / 9.0).clamp(0.0, 1.0)).powi(2) * 0.72);

            // Crisp 4-point star astroid/diamond
            let ax = fx.abs();
            let ay = fy.abs();
            let star_val = (ax.powf(0.62) + ay.powf(0.62)) - 9.8f32.powf(0.62);
            let star_cov = (0.5 - star_val / (0.65 * inv)).clamp(0.0, 1.0);
            if star_cov > 0.002 {
                out = blend_rgb(out, [255, 255, 255], star_cov);
            }
            row[x as usize] = out;
        }
    }
    Sprite { w: size, h: size, px }
}

/// Fallback icon when an app has no icon file: sleek dark glass tile with glowing `g_`.
fn bake_fallback_icon(size: u32, palette: Palette) -> Bitmap {
    let mut px = vec![0u32; (size * size) as usize];
    let half = size as f32 * 0.5;
    let vb_scale = size as f32 / 46.0;
    let px_vb = 1.0 / vb_scale;
    const HALF_STROKE: f32 = 1.925;
    for y in 0..size {
        let fy = y as f32 + 0.5;
        let v_norm = fy / size as f32;
        let v = 22.0 + (fy - half) / vb_scale;
        let row = &mut px[(y * size) as usize..((y + 1) * size) as usize];
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let u = 32.5 + (fx - half) / vb_scale;
            let bg = pack_opaque(
                (22.0 + f32::from(palette.accent[0]) * 0.09 * (1.0 - v_norm)) as u8,
                (28.0 + f32::from(palette.accent[1]) * 0.09 * (1.0 - v_norm)) as u8,
                (44.0 + f32::from(palette.accent[2]) * 0.11 * (1.0 - v_norm)) as u8,
            );
            let d_g = sd_mark_g_centerline(u, v);
            let s_g = (d_g - HALF_STROKE).max(0.0);
            let d_cur = sd_mark_cursor(u, v);
            let glow = (1.0 - (s_g / 6.0).clamp(0.0, 1.0)).powi(2) * 0.45;
            let mut out = screen_add(bg, palette.accent, glow);
            let g_cov = (0.5 - (d_g - HALF_STROKE) / px_vb).clamp(0.0, 1.0);
            out = blend_rgb(out, [255, 210, 58], g_cov);
            let cur_cov = (0.5 - d_cur / px_vb).clamp(0.0, 1.0);
            out = blend_rgb(out, [255, 255, 255], cur_cov);
            row[x as usize] = out;
        }
    }
    Bitmap { size, px }
}

// ============================================================================
// 3A Liquid Border Geometry & Renderer
// ============================================================================

/// Uniform arc-length point along a rounded rectangle's perimeter (`frac` in `[0, 1)`).
fn rounded_rect_point(x: f32, y: f32, w: f32, h: f32, r: f32, frac: f32) -> (f32, f32) {
    let rr = r.min(w * 0.5).min(h * 0.5);
    let sw = (w - 2.0 * rr).max(0.0);
    let sh = (h - 2.0 * rr).max(0.0);
    let arc = FRAC_PI_2 * rr;
    let total = 2.0 * sw + 2.0 * sh + 4.0 * arc;
    let mut d = frac.rem_euclid(1.0) * total;

    if d < sw {
        return (x + rr + d, y);
    }
    d -= sw;
    if d < arc {
        let a = -FRAC_PI_2 + (d / arc) * FRAC_PI_2;
        return (x + w - rr + a.cos() * rr, y + rr + a.sin() * rr);
    }
    d -= arc;
    if d < sh {
        return (x + w, y + rr + d);
    }
    d -= sh;
    if d < arc {
        let a = (d / arc) * FRAC_PI_2;
        return (x + w - rr + a.cos() * rr, y + h - rr + a.sin() * rr);
    }
    d -= arc;
    if d < sw {
        return (x + w - rr - d, y + h);
    }
    d -= sw;
    if d < arc {
        let a = FRAC_PI_2 + (d / arc) * FRAC_PI_2;
        return (x + rr + a.cos() * rr, y + h - rr + a.sin() * rr);
    }
    d -= arc;
    if d < sh {
        return (x, y + h - rr - d);
    }
    d -= sh;
    let a = PI + (d / arc) * FRAC_PI_2;
    (x + rr + a.cos() * rr, y + rr + a.sin() * rr)
}

/// Draws a glowing anti-aliased capsule segment using additive screen lighting
/// (fast tight bounding box).
#[allow(clippy::too_many_arguments)]
fn draw_glow_segment(
    canvas: &mut Canvas,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    core_r: f32,
    bloom_r: f32,
    rgb: [u8; 3],
    core_alpha: f32,
    bloom_alpha: f32,
) {
    let pad = bloom_r.max(core_r) + 1.5;
    let x0 = (ax.min(bx) - pad).floor().max(0.0) as u32;
    let y0 = (ay.min(by) - pad).floor().max(0.0) as u32;
    let x1 = ((ax.max(bx) + pad).ceil() as u32).min(canvas.w);
    let y1 = ((ay.max(by) + pad).ceil() as u32).min(canvas.h);
    let w = canvas.w as usize;

    for y in y0..y1 {
        let fy = y as f32 + 0.5;
        let row = &mut canvas.px[(y as usize) * w..(y as usize + 1) * w];
        for x in x0..x1 {
            let fx = x as f32 + 0.5;
            let d = sd_segment(fx, fy, ax, ay, bx, by);
            if d >= bloom_r + 1.0 {
                continue;
            }
            let mut px = row[x as usize];
            if bloom_alpha > 0.002 && d < bloom_r {
                let f = 1.0 - d / bloom_r;
                px = screen_add(px, rgb, f * f * bloom_alpha);
            }
            if core_alpha > 0.002 && d < core_r + 1.0 {
                let cov = (0.5 - (d - core_r)).clamp(0.0, 1.0);
                if cov > 0.002 {
                    px = screen_add(px, [255, 255, 255], cov * core_alpha);
                }
            }
            row[x as usize] = px;
        }
    }
}

/// Draws a soft radial bloom at `(cx, cy)`.
fn draw_radial_bloom(canvas: &mut Canvas, cx: f32, cy: f32, radius: f32, rgb: [u8; 3], alpha: f32, white_core: f32) {
    if alpha <= 0.002 || radius < 1.0 {
        return;
    }
    let x0 = (cx - radius).floor().max(0.0) as u32;
    let y0 = (cy - radius).floor().max(0.0) as u32;
    let x1 = ((cx + radius).ceil() as u32).min(canvas.w);
    let y1 = ((cy + radius).ceil() as u32).min(canvas.h);
    let r2 = radius * radius;
    let inv_r = 1.0 / radius;
    let w = canvas.w as usize;

    for y in y0..y1 {
        let dy = (y as f32 + 0.5) - cy;
        let dy2 = dy * dy;
        let row = &mut canvas.px[(y as usize) * w..(y as usize + 1) * w];
        for x in x0..x1 {
            let dx = (x as f32 + 0.5) - cx;
            let d2 = dx * dx + dy2;
            if d2 >= r2 {
                continue;
            }
            let f = 1.0 - d2.sqrt() * inv_r;
            let mut px = screen_add(row[x as usize], rgb, f * f * alpha);
            if white_core > 0.002 && f > 0.45 {
                let wf = (f - 0.45) / 0.55;
                px = screen_add(px, [255, 255, 255], wf * wf * white_core);
            }
            row[x as usize] = px;
        }
    }
}

/// Renders one flowing 3A Liquid Border ribbon along `(bx, by, bw, bw, br)`.
#[allow(clippy::too_many_arguments)]
fn draw_liquid_ribbon(
    canvas: &mut Canvas,
    bx: f32,
    by: f32,
    bw: f32,
    br: f32,
    head_frac: f32,
    span_frac: f32,
    rgb: [u8; 3],
    intensity: f32,
    s: f32,
) {
    if intensity <= 0.005 {
        return;
    }
    const STEPS: usize = 24;
    let mut prev = rounded_rect_point(bx, by, bw, bw, br, head_frac - span_frac);
    for i in 1..=STEPS {
        let f = i as f32 / STEPS as f32;
        let cur = rounded_rect_point(bx, by, bw, bw, br, head_frac - span_frac * (1.0 - f));
        let profile = f.powf(1.55) * (1.0 - 0.22 * f.powi(8));
        draw_glow_segment(
            canvas,
            prev.0,
            prev.1,
            cur.0,
            cur.1,
            (0.95 * s) * (0.45 + 0.55 * f),
            (5.4 * s) * (0.45 + 0.55 * f),
            rgb,
            profile * 0.85 * intensity,
            profile * 0.46 * intensity,
        );
        prev = cur;
    }
    draw_radial_bloom(canvas, prev.0, prev.1, 13.0 * s, rgb, 0.48 * intensity, 0.70 * intensity);
}

// ============================================================================
// Playable Bouncy Proton Cosmos Mini-Game (Pure Logic, Deterministic PRNG)
// ============================================================================

#[derive(Clone, Copy, Debug)]
struct Star {
    x: f32,
    y: f32,
    layer: u8,
}

#[derive(Clone, Copy, Debug)]
struct RailRipple {
    x: f32,
    r: f32,
    a: f32,
    gold: bool,
}

#[derive(Clone, Copy, Debug)]
struct BurstRing {
    x: f32,
    y: f32,
    r: f32,
    speed: f32,
    a: f32,
    color: [u8; 3],
}

#[derive(Clone, Copy, Debug)]
struct Monolith {
    x: f32,
    w: f32,
    h: f32,
    twin: bool,
    passed: bool,
}

#[derive(Clone, Copy, Debug)]
struct StarPhoton {
    x: f32,
    y: f32,
    phase: f32,
    taken: bool,
}

/// Ultra-lightweight 2D bouncing proton mini-game simulated in 640-wide logical space.
pub struct ProtonGame {
    player_x: f32,
    pub y: f32,
    pub vy: f32,
    pub squash: f32,
    is_high_jump: bool,
    jump_buffer: f32,
    speed: f32,
    pub score: u32,
    pub dead_timer: f32,
    invuln_timer: f32,
    ribbon: Vec<(f32, f32)>,
    ripples: Vec<RailRipple>,
    bursts: Vec<BurstRing>,
    obstacles: Vec<Monolith>,
    photons: Vec<StarPhoton>,
    spawn_cooldown: f32,
    stars: [Star; 16],
    rail_offset: f32,
    warp_boost: f32,
    rng: u32,
}

impl ProtonGame {
    const BASE_SPEED: f32 = 272.0;
    const MAX_SPEED: f32 = 400.0;
    const SPAWN_X: f32 = 648.0;
    /// Starting X of the pre-seeded opening monolith so fast-loading games (~1–2 s)
    /// already have an obstacle approaching immediately (`(395 - 118) / 272 ≈ 1.02 s`).
    const FIRST_OBSTACLE_X: f32 = 395.0;

    pub fn new(seed: u32) -> Self {
        let mut stars = [Star { x: 0.0, y: 0.0, layer: 0 }; 16];
        for (i, st) in stars.iter_mut().enumerate() {
            st.x = ((i * 43 + 17) % 640) as f32;
            st.y = (8 + (i * 31) % 74) as f32;
            st.layer = (i % 3) as u8;
        }
        let mut rng = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) | 1;
        let first_phase = Self::lcg_next(&mut rng) * TAU;
        let mut obstacles = Vec::with_capacity(4);
        obstacles.push(Monolith { x: Self::FIRST_OBSTACLE_X, w: 14.0, h: 30.0, twin: false, passed: false });
        let mut photons = Vec::with_capacity(4);
        photons.push(StarPhoton { x: Self::FIRST_OBSTACLE_X + 7.0, y: 66.0, phase: first_phase, taken: false });
        Self {
            player_x: 118.0,
            y: 0.0,
            vy: 185.0,
            squash: 0.0,
            is_high_jump: false,
            jump_buffer: 0.0,
            speed: Self::BASE_SPEED,
            score: 0,
            dead_timer: 0.0,
            invuln_timer: 0.0,
            ribbon: Vec::with_capacity(14),
            ripples: Vec::with_capacity(8),
            bursts: Vec::with_capacity(6),
            obstacles,
            photons,
            spawn_cooldown: 0.14,
            stars,
            rail_offset: 0.0,
            warp_boost: 0.0,
            rng,
        }
    }

    fn next_f32(&mut self) -> f32 {
        Self::lcg_next(&mut self.rng)
    }

    fn lcg_next(rng: &mut u32) -> f32 {
        *rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((*rng >> 8) as f32) / ((1u32 << 24) as f32)
    }

    /// Player pressed `A` / `Up` / `Space`: triggers a high quantum leap (or buffers it
    /// for 140 ms if pressed slightly before landing).
    pub fn jump(&mut self) {
        if self.dead_timer > 0.0 {
            return;
        }
        if !self.is_high_jump && self.y < 26.0 {
            self.vy = 520.0;
            self.is_high_jump = true;
            self.squash = -0.26;
            self.jump_buffer = 0.0;
            self.ripples.push(RailRipple { x: self.player_x, r: 4.0, a: 0.95, gold: true });
        } else {
            self.jump_buffer = 0.14;
        }
    }

    pub fn update(&mut self, dt: f32, is_revealing: bool) {
        let d = dt.clamp(0.0, 0.05);
        if is_revealing {
            self.warp_boost = (self.warp_boost + d * 4.5).min(1.0);
        }
        let spd = if self.dead_timer > 0.0 { 45.0 } else { self.speed + self.warp_boost * 540.0 };
        self.rail_offset = (self.rail_offset + spd * d) % 36.0;

        for st in &mut self.stars {
            st.x -= (0.14 + f32::from(st.layer) * 0.18) * spd * d;
            if st.x < -4.0 {
                st.x = 644.0;
                st.y = 8.0 + Self::lcg_next(&mut self.rng) * 72.0;
            }
        }

        for rp in &mut self.ripples {
            rp.x -= spd * d * 0.5;
            rp.r += 110.0 * d;
            rp.a -= 2.4 * d;
        }
        self.ripples.retain(|rp| rp.a > 0.0);

        for b in &mut self.bursts {
            b.r += b.speed * d;
            b.a -= 2.6 * d;
        }
        self.bursts.retain(|b| b.a > 0.0);

        // Carefree instant auto-respawn on collision.
        if self.dead_timer > 0.0 {
            self.dead_timer -= d;
            if self.dead_timer <= 0.0 {
                self.dead_timer = 0.0;
                self.y = 0.0;
                self.vy = 200.0;
                self.is_high_jump = false;
                self.squash = 0.18;
                self.score = 0;
                self.speed = Self::BASE_SPEED;
                self.obstacles.clear();
                self.photons.clear();
                self.ribbon.clear();
                self.spawn_cooldown = 0.12;
                self.invuln_timer = 0.50;
            }
            return;
        }

        if self.invuln_timer > 0.0 {
            self.invuln_timer = (self.invuln_timer - d).max(0.0);
        }
        if self.jump_buffer > 0.0 {
            self.jump_buffer = (self.jump_buffer - d).max(0.0);
        }

        self.squash += (0.0 - self.squash) * (d * 14.0).min(1.0);

        let gravity = if self.is_high_jump { 1560.0 } else { 1280.0 };
        self.y += self.vy * d;
        self.vy -= gravity * d;

        if self.y <= 0.0 {
            self.y = 0.0;
            if self.jump_buffer > 0.0 {
                self.vy = 520.0;
                self.is_high_jump = true;
                self.squash = -0.26;
                self.jump_buffer = 0.0;
                self.ripples.push(RailRipple { x: self.player_x, r: 4.0, a: 0.95, gold: true });
            } else {
                let was_high = self.is_high_jump;
                self.is_high_jump = false;
                self.vy = 185.0; // lively elastic idle bounce
                self.squash = if was_high { 0.28 } else { 0.16 };
                self.ripples.push(RailRipple {
                    x: self.player_x,
                    r: 2.0,
                    a: if was_high { 0.78 } else { 0.42 },
                    gold: false,
                });
            }
        }

        self.speed = (Self::BASE_SPEED + self.score as f32 * 4.5).min(Self::MAX_SPEED);

        for pt in &mut self.ribbon {
            pt.0 -= spd * d * 0.72;
        }
        self.ribbon.insert(0, (self.player_x + self.warp_boost * 280.0, self.y));
        if self.ribbon.len() > 14 {
            self.ribbon.truncate(14);
        }

        if !is_revealing {
            self.spawn_cooldown -= d;
            if self.spawn_cooldown <= 0.0 {
                let roll = self.next_f32();
                if roll < 0.60 {
                    self.obstacles.push(Monolith { x: Self::SPAWN_X, w: 14.0, h: 30.0, twin: false, passed: false });
                    if self.next_f32() < 0.70 {
                        let phase = self.next_f32() * TAU;
                        self.photons.push(StarPhoton { x: Self::SPAWN_X + 7.0, y: 66.0, phase, taken: false });
                    }
                } else {
                    self.obstacles.push(Monolith { x: Self::SPAWN_X, w: 28.0, h: 26.0, twin: true, passed: false });
                    if self.next_f32() < 0.60 {
                        let phase = self.next_f32() * TAU;
                        self.photons.push(StarPhoton { x: Self::SPAWN_X + 14.0, y: 64.0, phase, taken: false });
                    }
                }
                let jitter = self.next_f32() * 0.35;
                self.spawn_cooldown = 0.85 + jitter - (self.score as f32 * 0.005).min(0.10);
            }
        }

        let px = self.player_x;
        let py = self.y;

        for ph in &mut self.photons {
            ph.x -= spd * d;
            if !ph.taken {
                let dx = px - ph.x;
                let dy = (py + 15.0) - ph.y;
                if dx * dx + dy * dy < 23.0 * 23.0 {
                    ph.taken = true;
                    self.score = self.score.saturating_add(2);
                    self.bursts.push(BurstRing { x: ph.x, y: ph.y, r: 4.0, speed: 95.0, a: 1.0, color: [255, 240, 160] });
                }
            }
        }
        self.photons.retain(|ph| !ph.taken && ph.x > -30.0);

        let mut hit = false;
        for o in &mut self.obstacles {
            o.x -= spd * d;
            if !o.passed && o.x + o.w < px - 12.0 {
                o.passed = true;
                self.score = self.score.saturating_add(1);
            }
            if !is_revealing && self.invuln_timer <= 0.0 {
                let hit_x = (px + 8.0) > (o.x + 2.0) && (px - 8.0) < (o.x + o.w - 2.0);
                let hit_y = py < (o.h - 4.0);
                if hit_x && hit_y {
                    hit = true;
                }
            }
        }
        self.obstacles.retain(|o| o.x > -45.0);

        if hit {
            self.dead_timer = 0.34;
            self.bursts.push(BurstRing { x: px, y: py + 14.0, r: 6.0, speed: 120.0, a: 1.0, color: [255, 210, 58] });
            self.bursts.push(BurstRing { x: px, y: py + 14.0, r: 2.0, speed: 75.0, a: 0.85, color: [255, 255, 255] });
        }
    }
}

// ============================================================================
// Full-Screen Dual Dirty-Rect Renderer
// ============================================================================

/// Pixel-space rectangle `[x0..x1, y0..y1)`.
#[derive(Clone, Copy, Debug)]
struct RectPx {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl RectPx {
    fn copy_from(self, src: &Canvas, dst: &mut Canvas) {
        let w = src.w as usize;
        let x0 = self.x0.min(src.w) as usize;
        let x1 = self.x1.min(src.w) as usize;
        let y0 = self.y0.min(src.h) as usize;
        let y1 = self.y1.min(src.h) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            let off = y * w;
            dst.px[off + x0..off + x1].copy_from_slice(&src.px[off + x0..off + x1]);
        }
    }
}

/// Phase of the visual timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualPhase {
    Entering,
    Loading,
    Revealing,
    Done,
}

/// Owns the pre-baked backdrop, sprites, hero icon, and bouncing proton state for one launch.
pub struct LaunchRenderer {
    w: u32,
    h: u32,
    scale: f32,
    palette: Palette,
    icon: Bitmap,
    icon_size: f32,
    target_cx: f32,
    target_cy: f32,
    origin: Option<(f32, f32, f32)>,
    proton_sprite: Sprite,
    photon_sprite: Sprite,
    /// Static cosmic nebula + distant stars (no icon).
    cosmos_bg: Canvas,
    /// Static cosmic nebula + centered hero icon (baked once for steady-state dirty rects).
    static_frame: Canvas,
    /// Dirty Rect #1: icon border band + interior sheen box.
    icon_dirty: RectPx,
    /// Dirty Rect #2: bottom playable star-rail strip.
    strip_dirty: RectPx,
    /// Tracks which double-buffered canvas pointers already hold `static_frame`.
    seeded_ptrs: [usize; 2],
    pub game: ProtonGame,
}

impl LaunchRenderer {
    /// Builds a renderer for a `w × h` hardware overlay, loading `icon_path` if present.
    pub fn new(w: u32, h: u32, icon_path: Option<&Path>, origin: Option<(i32, i32, u32)>, seed: u32) -> Self {
        let scale = (w as f32 / 640.0).min(h as f32 / 480.0).clamp(0.5, 2.5);
        let icon_px = (106.0 * scale).round().clamp(48.0, 256.0) as u32;
        let decoded = icon_path.and_then(|p| draw::decode_icon_file(p, icon_px));
        let palette = decoded.as_ref().map(extract_palette).unwrap_or_default();
        let icon = decoded.unwrap_or_else(|| bake_fallback_icon(icon_px, palette));

        let target_cx = w as f32 * 0.5;
        let target_cy = h as f32 * 0.39;
        let icon_size = icon_px as f32;
        let origin_f = origin.map(|(cx, cy, sz)| (cx as f32, cy as f32, (sz as f32).clamp(32.0, icon_size * 1.6)));

        let proton_px = (58.0 * scale).round().clamp(28.0, 116.0) as u32;
        let photon_px = (32.0 * scale).round().clamp(16.0, 64.0) as u32;
        let proton_sprite = bake_proton_g_mark(proton_px);
        let photon_sprite = bake_photon_star(photon_px, palette.accent2);

        let cosmos_bg = bake_cosmos_backdrop(w, h, scale, target_cx, target_cy, palette);
        let mut static_frame = Canvas { w, h, px: cosmos_bg.px.clone() };
        paint_hero_icon(&mut static_frame, &icon, palette, target_cx, target_cy, icon_size, -2.0, 1.0, 1.0);

        let pad = (18.0 * scale).ceil();
        let icon_dirty = RectPx {
            x0: (target_cx - icon_size * 0.5 - pad).floor().max(0.0) as u32,
            y0: (target_cy - icon_size * 0.5 - pad).floor().max(0.0) as u32,
            x1: ((target_cx + icon_size * 0.5 + pad).ceil() as u32).min(w),
            y1: ((target_cy + icon_size * 0.5 + pad).ceil() as u32).min(h),
        };
        let strip_h = (112.0 * scale).round();
        let strip_y = (h as f32 - strip_h - 12.0 * scale).max(0.0);
        let rail_y = strip_y + strip_h - 22.0 * scale;
        // Enclose peak high-jump proton sprite + halo above rail and floor glow below rail.
        let strip_dirty = RectPx {
            x0: 0,
            y0: (rail_y - 138.0 * scale).floor().max(0.0) as u32,
            x1: w,
            y1: ((rail_y + 24.0 * scale).ceil() as u32).min(h),
        };

        Self {
            w,
            h,
            scale,
            palette,
            icon,
            icon_size,
            target_cx,
            target_cy,
            origin: origin_f,
            proton_sprite,
            photon_sprite,
            cosmos_bg,
            static_frame,
            icon_dirty,
            strip_dirty,
            seeded_ptrs: [0, 0],
            game: ProtonGame::new(seed),
        }
    }

    /// Renders one frame into `dst` (which must be `self.w × self.h`).
    pub fn render(&mut self, dst: &mut Canvas, phase: VisualPhase, phase_t: f32, total_sec: f32) {
        debug_assert_eq!((dst.w, dst.h), (self.w, self.h));
        let ptr = dst.px.as_ptr() as usize;

        match phase {
            VisualPhase::Entering => {
                // Invalidate steady-state seed cache while entering paints full frames.
                self.seeded_ptrs = [0, 0];
                let e_bg = ease_out_cubic((phase_t / 0.80).clamp(0.0, 1.0));
                let e_pos = ease_out_quint(phase_t);
                let fx_a = ease_out_cubic(((phase_t - 0.12) / 0.88).clamp(0.0, 1.0));

                // Keep every pixel fully opaque from frame 0 so the Launcher can close behind
                // WIN1 with zero black flash: fade brightness from deep obsidian into nebula.
                let lift = 0.22 + 0.78 * e_bg;
                for (out, &bg) in dst.px.iter_mut().zip(&self.cosmos_bg.px) {
                    let r = (((bg >> 16) & 0xff) as f32 * lift) as u32;
                    let g = (((bg >> 8) & 0xff) as f32 * lift) as u32;
                    let b = ((bg & 0xff) as f32 * lift) as u32;
                    *out = 0xff00_0000 | (r << 16) | (g << 8) | b;
                }

                let (icx, icy, isz) = match self.origin {
                    Some((ox, oy, osz)) => {
                        let cx = ox + (self.target_cx - ox) * e_pos;
                        let cy = oy + (self.target_cy - oy) * e_pos - (e_pos * PI).sin() * 12.0 * self.scale;
                        let sz = osz + (self.icon_size - osz) * e_pos;
                        (cx, cy, sz)
                    }
                    None => {
                        let cy = self.target_cy + (1.0 - e_pos) * 16.0 * self.scale;
                        let sz = self.icon_size * (0.88 + 0.12 * e_pos);
                        (self.target_cx, cy, sz)
                    }
                };
                paint_hero_icon(dst, &self.icon, self.palette, icx, icy, isz, -2.0, fx_a, e_bg);
                if fx_a > 0.01 {
                    self.paint_border(dst, icx, icy, isz, total_sec, 0.0, fx_a);
                    self.paint_cosmos_strip(dst, total_sec, fx_a);
                }
            }
            VisualPhase::Loading => {
                // Dual dirty-rect fast path: seed each double buffer once from `static_frame`,
                // then restore only the narrow icon box + bottom cosmic strip per frame!
                if self.seeded_ptrs[0] == ptr || self.seeded_ptrs[1] == ptr {
                    self.icon_dirty.copy_from(&self.static_frame, dst);
                    self.strip_dirty.copy_from(&self.static_frame, dst);
                } else {
                    dst.px.copy_from_slice(&self.static_frame.px);
                    if self.seeded_ptrs[0] == 0 {
                        self.seeded_ptrs[0] = ptr;
                    } else {
                        self.seeded_ptrs[1] = ptr;
                    }
                }
                // Occasional gentle glass sheen across the already-baked hero icon (once every 2.6 s).
                let sheen_cycle = ((total_sec + 0.3) % 2.6) / 0.85;
                if sheen_cycle <= 1.0 {
                    let sheen_pos = -0.5 + sheen_cycle * 2.0;
                    paint_icon_sheen(dst, self.target_cx, self.target_cy, self.icon_size, sheen_pos);
                }
                self.paint_border(dst, self.target_cx, self.target_cy, self.icon_size, total_sec, 0.0, 1.0);
                self.paint_cosmos_strip(dst, total_sec, 1.0);
            }
            VisualPhase::Revealing => {
                self.seeded_ptrs = [0, 0];
                dst.px.copy_from_slice(&self.cosmos_bg.px);
                let (icon_scale, icon_alpha) = if phase_t < 0.18 {
                    (1.0 - 0.035 * ease_out_cubic(phase_t / 0.18), 1.0)
                } else {
                    let r = ease_out_cubic((phase_t - 0.18) / 0.82);
                    (0.965 + 0.16 * r, (1.0 - r * 1.35).clamp(0.0, 1.0))
                };
                let isz = self.icon_size * icon_scale;
                if icon_alpha > 0.01 {
                    paint_hero_icon(dst, &self.icon, self.palette, self.target_cx, self.target_cy, isz, -2.0, icon_alpha, icon_alpha);
                    let charge = (phase_t / 0.20).clamp(0.0, 1.0);
                    self.paint_border(dst, self.target_cx, self.target_cy, isz, total_sec, charge, icon_alpha);
                }
                self.paint_cosmos_strip(dst, total_sec, (1.0 - phase_t * 0.6).clamp(0.0, 1.0));
                if phase_t > 0.16 {
                    let r = ease_out_cubic((phase_t - 0.16) / 0.84);
                    apply_wave_reveal(dst, self.target_cx, self.h as f32 * 0.48, r, self.scale);
                }
            }
            VisualPhase::Done => {
                dst.clear();
            }
        }
    }

    fn paint_border(&self, dst: &mut Canvas, cx: f32, cy: f32, size: f32, total_sec: f32, charge: f32, alpha: f32) {
        let pad = 1.5 * self.scale;
        let bw = size + pad * 2.0;
        let bx = cx - bw * 0.5;
        let by = cy - bw * 0.5;
        let br = bw * 0.235;
        let head = (total_sec * 0.40).rem_euclid(1.0);
        let main_span = 0.25 + 0.30 * charge;
        let sub_span = 0.16 + 0.29 * charge;
        draw_liquid_ribbon(dst, bx, by, bw, br, head, main_span, self.palette.accent, alpha, self.scale);
        draw_liquid_ribbon(dst, bx, by, bw, br, (head + 0.5).rem_euclid(1.0), sub_span, self.palette.accent2, alpha * 0.78, self.scale);
    }

    fn paint_cosmos_strip(&self, dst: &mut Canvas, total_sec: f32, alpha: f32) {
        if alpha <= 0.005 {
            return;
        }
        let s = self.scale;
        let sx = self.w as f32 / 640.0;
        let strip_h = 112.0 * s;
        let strip_y = self.h as f32 - strip_h - 12.0 * s;
        let rail_y = strip_y + strip_h - 22.0 * s;
        let g = &self.game;
        let w = dst.w as usize;

        // 1. Lightweight integer-pixel parallax stars
        for st in &g.stars {
            let px = (st.x * sx).round() as i32;
            let py = (strip_y + st.y * s).round() as i32;
            let sz = if st.layer == 2 { (2.0 * s).round().max(1.0) as i32 } else { (1.4 * s).round().max(1.0) as i32 };
            let a = (0.20 + f32::from(st.layer) * 0.22) * alpha;
            let rgb = if st.layer == 2 { self.palette.accent2 } else { [226, 232, 240] };
            fill_solid_rect(dst, px, py, sz, sz, rgb, a);
        }

        // 2. Silky cosmic star-rail + scrolling distance ticks
        let rail_x0 = (22.0 * s).round() as u32;
        let rail_x1 = self.w.saturating_sub(rail_x0);
        let rail_y0 = rail_y.round().max(0.0) as u32;
        let rail_th = (1.6 * s).round().max(1.0) as u32;
        let span = (rail_x1.saturating_sub(rail_x0)).max(1) as f32;
        for ry in rail_y0..(rail_y0 + rail_th).min(dst.h) {
            let row = &mut dst.px[(ry as usize) * w..(ry as usize + 1) * w];
            for x in rail_x0..rail_x1 {
                let u = (x - rail_x0) as f32 / span;
                let edge = (u / 0.12).min((1.0 - u) / 0.12).clamp(0.0, 1.0);
                let mid = 1.0 - (u - 0.5).abs() * 2.0;
                let rgb = [
                    (f32::from(self.palette.accent[0]) * (1.0 - mid) + f32::from(self.palette.accent2[0]) * mid) as u8,
                    (f32::from(self.palette.accent[1]) * (1.0 - mid) + f32::from(self.palette.accent2[1]) * mid) as u8,
                    (f32::from(self.palette.accent[2]) * (1.0 - mid) + f32::from(self.palette.accent2[2]) * mid) as u8,
                ];
                row[x as usize] = screen_add(row[x as usize], rgb, edge * (0.48 + 0.22 * mid) * alpha);
            }
        }

        let mut tx = -g.rail_offset;
        while tx < 640.0 {
            let x = tx * sx;
            if x > 28.0 * s && x < self.w as f32 - 28.0 * s {
                fill_solid_rect(
                    dst,
                    x.round() as i32,
                    (rail_y + 4.0 * s).round() as i32,
                    (3.5 * s).round().max(2.0) as i32,
                    (1.2 * s).round().max(1.0) as i32,
                    self.palette.accent,
                    0.24 * alpha,
                );
            }
            tx += 36.0;
        }

        // 3. Touchdown light ripples along the rail
        for rp in &g.ripples {
            let rx = rp.x * sx;
            let rw = rp.r * s;
            let rgb = if rp.gold { [255, 224, 110] } else { self.palette.accent2 };
            let x0 = (rx - rw).floor().max(0.0) as u32;
            let x1 = ((rx + rw).ceil() as u32).min(dst.w);
            let y0 = (rail_y - 2.0 * s).floor().max(0.0) as u32;
            let y1 = ((rail_y + 2.5 * s).ceil() as u32).min(dst.h);
            for y in y0..y1 {
                let row = &mut dst.px[(y as usize) * w..(y as usize + 1) * w];
                for x in x0..x1 {
                    let f = 1.0 - ((x as f32 + 0.5 - rx).abs() / rw.max(1.0)).clamp(0.0, 1.0);
                    row[x as usize] = screen_add(row[x as usize], rgb, f * f * rp.a * 0.90 * alpha);
                }
            }
        }

        // 4. Sleek dark-glass glowing-rim monolith obstacles
        for o in &g.obstacles {
            draw_monolith(dst, o.x * sx, rail_y, o.w * s, o.h * s, o.twin, self.palette, alpha, s);
        }

        // 5. Collectible radiant 4-point star photons
        for ph in &g.photons {
            let float_y = (total_sec * 4.5 + ph.phase).sin() * 3.0 * s;
            let pulse = 0.88 + 0.12 * (total_sec * 7.0 + ph.phase).sin();
            blit_sprite_scaled(
                dst,
                &self.photon_sprite,
                ph.x * sx,
                rail_y - ph.y * s + float_y,
                pulse,
                pulse,
                alpha,
            );
        }

        // 6. Continuous silky tapered golden plasma ribbon trail
        if g.dead_timer <= 0.0 && g.ribbon.len() > 2 {
            let denom = (g.ribbon.len() - 1) as f32;
            for i in 0..g.ribbon.len() - 1 {
                let p0 = g.ribbon[i];
                let p1 = g.ribbon[i + 1];
                let frac = 1.0 - i as f32 / denom;
                draw_glow_segment(
                    dst,
                    p0.0 * sx - 5.0 * s,
                    rail_y - p0.1 * s - 14.0 * s,
                    p1.0 * sx - 5.0 * s,
                    rail_y - p1.1 * s - 14.0 * s,
                    (1.7 * frac + 0.4) * s,
                    (6.0 * frac + 1.0) * s,
                    [255, 200, 58],
                    frac * frac * 0.72 * alpha,
                    frac * frac * 0.36 * alpha,
                );
            }
        }

        // 7. Bouncing Authentic Gizlet `g_` Mark Sprite with elastic squash-and-stretch
        if g.dead_timer <= 0.0 {
            let blink_hide = g.invuln_timer > 0.0 && ((total_sec * 22.0) as u32).is_multiple_of(2);
            if !blink_hide {
                let px = (g.player_x + g.warp_boost * 280.0) * sx;
                let sx_scale = 1.0 + g.squash;
                let sy_scale = 1.0 - g.squash * 0.85;
                let center_y = rail_y - g.y * s - 13.5 * s * sy_scale;

                // Soft floor reflection glow beneath `g_`
                let shadow_s = (1.0 - g.y / 95.0).clamp(0.2, 1.0);
                draw_radial_bloom(dst, px, rail_y, 16.0 * s * shadow_s, [255, 214, 72], 0.40 * shadow_s * alpha, 0.0);

                blit_sprite_scaled(dst, &self.proton_sprite, px, center_y, sx_scale, sy_scale, alpha);
            }
        }

        // 8. Expanding light rings (photon catch / collision dissolve)
        for b in &g.bursts {
            draw_ring_stroke(dst, b.x * sx, rail_y - b.y * s, b.r * s, 2.0 * s, b.color, b.a * 0.9 * alpha);
        }

        // 9. Zero-text by default: show only a whisper-clean numeric score once score > 0
        if g.score > 0 {
            draw_score_digits(dst, g.score.min(999), self.w as f32 - 26.0 * s, rail_y + 13.0 * s, s, alpha * 0.82);
        }
    }
}

// ============================================================================
// Drawing Primitives
// ============================================================================

fn bake_cosmos_backdrop(w: u32, h: u32, s: f32, cx: f32, cy: f32, palette: Palette) -> Canvas {
    let mut c = Canvas::new(w, h);
    let max_d = (w.max(h) as f32) * 0.76;
    let min_d = (w.min(h) as f32) * 0.25;
    let r1 = 310.0 * s;
    let r2 = 240.0 * s;
    let c2x = cx - 80.0 * s;
    let c2y = cy - 30.0 * s;

    let top_r = (f32::from(palette.bg_tint[0]) * 0.78 + 6.0).min(255.0);
    let top_g = (f32::from(palette.bg_tint[1]) * 0.78 + 8.0).min(255.0);
    let top_b = (f32::from(palette.bg_tint[2]) * 0.78 + 16.0).min(255.0);

    for y in 0..h {
        let fy = y as f32 + 0.5;
        let ny = fy / h as f32;
        let br = top_r + (5.0 - top_r) * ny;
        let bg = top_g + (7.0 - top_g) * ny;
        let bb = top_b + (12.0 - top_b) * ny;
        let row = &mut c.px[(y as usize) * (w as usize)..((y + 1) as usize) * (w as usize)];
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let d1 = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let a1 = if d1 < r1 {
                let t = d1 / r1;
                if t < 0.5 { 0.30 - (t / 0.5) * 0.21 } else { (1.0 - (t - 0.5) / 0.5) * 0.09 }
            } else {
                0.0
            };
            let d2 = ((fx - c2x).powi(2) + (fy - c2y).powi(2)).sqrt();
            let a2 = if d2 < r2 {
                let t = d2 / r2;
                if t < 0.55 { 0.18 - (t / 0.55) * 0.13 } else { (1.0 - (t - 0.55) / 0.45) * 0.05 }
            } else {
                0.0
            };

            let vig = if d1 > min_d {
                1.0 - ((d1 - min_d) / (max_d - min_d).max(1.0)).clamp(0.0, 1.0) * 0.65
            } else {
                1.0
            };

            let mix_ch = |base: f32, c1: u8, c2: u8| -> f32 {
                let x1 = f32::from(c1) * a1;
                let mut v = base + x1 - (base * x1) / 255.0;
                let x2 = f32::from(c2) * a2;
                v = v + x2 - (v * x2) / 255.0;
                v * vig
            };

            let dither = bayer4(x, y);
            let r = (mix_ch(br, palette.accent[0], palette.accent2[0]) + dither).clamp(0.0, 255.0) as u8;
            let g = (mix_ch(bg, palette.accent[1], palette.accent2[1]) + dither).clamp(0.0, 255.0) as u8;
            let b = (mix_ch(bb, palette.accent[2], palette.accent2[2]) + dither).clamp(0.0, 255.0) as u8;
            row[x as usize] = pack_opaque(r, g, b);
        }
    }

    // 14 subtle static micro-stars in the upper cosmos.
    let sx = w as f32 / 640.0;
    let sz = (1.4 * s).round().max(1.0) as i32;
    for i in 0..14u32 {
        let px = (((i * 83 + 29) % 600) as f32 * sx + 20.0 * s).round() as i32;
        let py = (((i * 53 + 17) % 250) as f32 * s + 18.0 * s).round() as i32;
        fill_solid_rect(&mut c, px, py, sz, sz, [226, 232, 240], 0.22);
    }
    c
}

#[allow(clippy::too_many_arguments)]
fn paint_hero_icon(
    canvas: &mut Canvas,
    icon: &Bitmap,
    palette: Palette,
    cx: f32,
    cy: f32,
    size: f32,
    sheen_pos: f32,
    glow_intensity: f32,
    alpha: f32,
) {
    if alpha <= 0.005 || size < 4.0 {
        return;
    }
    let half = size * 0.5;
    let r = size * 0.235;
    let x0_f = cx - half;
    let y0_f = cy - half;

    // Soft colored ambient glow behind icon
    if glow_intensity > 0.01 {
        draw_radial_bloom(canvas, cx, cy + size * 0.05, size * 0.82, palette.accent, 0.24 * glow_intensity * alpha, 0.0);
    }

    let x0 = x0_f.floor().max(0.0) as u32;
    let y0 = y0_f.floor().max(0.0) as u32;
    let x1 = ((x0_f + size).ceil() as u32).min(canvas.w);
    let y1 = ((y0_f + size).ceil() as u32).min(canvas.h);
    let cw = canvas.w as usize;
    let src_n = icon.size as f32;
    let sheen_active = sheen_pos > -0.6 && sheen_pos < 1.6;
    let sheen_x = x0_f + sheen_pos * size;
    let sheen_half = size * 0.30;

    for y in y0..y1 {
        let fy = y as f32 + 0.5;
        let v = ((fy - y0_f) / size).clamp(0.0, 0.9999);
        let sy = (v * src_n) as usize;
        let src_row = &icon.px[sy * icon.size as usize..(sy + 1) * icon.size as usize];
        let row = &mut canvas.px[(y as usize) * cw..(y as usize + 1) * cw];
        for x in x0..x1 {
            let fx = x as f32 + 0.5;
            let sd = sd_round_rect(fx, fy, cx, cy, half, half, r);
            if sd > 1.0 {
                continue;
            }
            let cov = (0.5 - sd).clamp(0.0, 1.0) * alpha;
            if cov <= 0.002 {
                continue;
            }
            let u = ((fx - x0_f) / size).clamp(0.0, 0.9999);
            let sx_idx = (u * src_n) as usize;
            let mut sample = scale_pm_alpha(src_row[sx_idx], cov);

            // Optional diagonal glass sheen
            if sheen_active {
                let diag = (fx - sheen_x) + (fy - cy) * 0.35;
                if diag.abs() < sheen_half {
                    let sf = 1.0 - diag.abs() / sheen_half;
                    sample = screen_add(sample, [255, 255, 255], sf * sf * 0.34 * cov);
                }
            }

            let mut out = composite_pm(row[x as usize], sample);
            // Crisp inner specular rim along the rounded edge
            if sd > -1.6 && sd < 0.6 {
                let rim_cov = (1.0 - (sd + 0.5).abs() / 1.1).clamp(0.0, 1.0) * alpha;
                let rim_a = if v < 0.5 { 0.36 * (1.0 - v * 1.5).max(0.08) } else { 0.20 * (v - 0.5) * 2.0 };
                let rim_rgb = if v < 0.5 { [255, 255, 255] } else { palette.accent };
                out = screen_add(out, rim_rgb, rim_cov * rim_a);
            }
            row[x as usize] = out;
        }
    }
}

/// Applies only the additive diagonal glass sheen inside the rounded icon mask
/// without re-sampling the icon or re-compositing anti-aliased edge pixels.
fn paint_icon_sheen(canvas: &mut Canvas, cx: f32, cy: f32, size: f32, sheen_pos: f32) {
    if sheen_pos <= -0.6 || sheen_pos >= 1.6 || size < 4.0 {
        return;
    }
    let half = size * 0.5;
    let r = size * 0.235;
    let x0_f = cx - half;
    let y0_f = cy - half;
    let sheen_x = x0_f + sheen_pos * size;
    let sheen_half = size * 0.30;
    let x0 = x0_f.floor().max(0.0) as u32;
    let y0 = y0_f.floor().max(0.0) as u32;
    let x1 = ((x0_f + size).ceil() as u32).min(canvas.w);
    let y1 = ((y0_f + size).ceil() as u32).min(canvas.h);
    let cw = canvas.w as usize;

    for y in y0..y1 {
        let fy = y as f32 + 0.5;
        let row = &mut canvas.px[(y as usize) * cw..(y as usize + 1) * cw];
        for x in x0..x1 {
            let fx = x as f32 + 0.5;
            let diag = (fx - sheen_x) + (fy - cy) * 0.35;
            if diag.abs() >= sheen_half {
                continue;
            }
            let sd = sd_round_rect(fx, fy, cx, cy, half, half, r);
            if sd > 0.5 {
                continue;
            }
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            let sf = 1.0 - diag.abs() / sheen_half;
            row[x as usize] = screen_add(row[x as usize], [255, 255, 255], sf * sf * 0.30 * cov);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_monolith(canvas: &mut Canvas, x: f32, rail_y: f32, w: f32, h: f32, twin: bool, palette: Palette, alpha: f32, s: f32) {
    let mut one = |bx: f32, bw: f32, bh: f32| {
        let by = rail_y - bh;
        let cx = bx + bw * 0.5;
        let cy = by + bh * 0.5;
        let hx = bw * 0.5;
        let hy = bh * 0.5;
        let rad = (3.5 * s).min(hx).min(hy);

        draw_radial_bloom(canvas, cx, rail_y, bw * 1.15, palette.accent, 0.30 * alpha, 0.0);

        let x0 = (bx - 1.0).floor().max(0.0) as u32;
        let y0 = (by - 1.0).floor().max(0.0) as u32;
        let x1 = ((bx + bw + 1.0).ceil() as u32).min(canvas.w);
        let y1 = (rail_y.ceil() as u32).min(canvas.h);
        let cw = canvas.w as usize;

        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            let t = ((fy - by) / bh.max(1.0)).clamp(0.0, 1.0);
            let row = &mut canvas.px[(y as usize) * cw..(y as usize + 1) * cw];
            for x in x0..x1 {
                let fx = x as f32 + 0.5;
                let sd = sd_round_rect(fx, fy, cx, cy, hx, hy, rad);
                if sd > 1.2 {
                    continue;
                }
                let fill_cov = (0.5 - sd).clamp(0.0, 1.0) * alpha;
                let mut px = row[x as usize];
                if fill_cov > 0.002 {
                    // Dark translucent obsidian glass core
                    let core_rgb = [
                        (12.0 + f32::from(palette.accent[0]) * 0.16 * (1.0 - t)) as u8,
                        (16.0 + f32::from(palette.accent[1]) * 0.16 * (1.0 - t)) as u8,
                        (26.0 + f32::from(palette.accent[2]) * 0.16 * (1.0 - t)) as u8,
                    ];
                    px = blend_rgb(px, core_rgb, fill_cov * 0.92);
                    // Subtle vertical specular slit
                    if (fx - cx).abs() < 0.85 * s && fy > by + 3.5 * s && fy < rail_y - 4.0 * s {
                        px = screen_add(px, palette.accent2, 0.42 * alpha);
                    }
                }
                // Luminous razor glass rim matching 3A Liquid Border
                let rim_d = sd.abs();
                if rim_d < 1.3 * s {
                    let rim_cov = (1.0 - rim_d / (1.3 * s)).clamp(0.0, 1.0) * alpha;
                    let rim_rgb = if t < 0.25 { [255, 255, 255] } else { palette.accent };
                    px = screen_add(px, rim_rgb, rim_cov * (0.95 - 0.65 * t));
                }
                row[x as usize] = px;
            }
        }
    };

    if !twin {
        one(x, w, h);
    } else {
        one(x, w * 0.46, h);
        one(x + w * 0.54, w * 0.46, h * 0.72);
    }
}

fn fill_solid_rect(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, rgb: [u8; 3], alpha: f32) {
    if alpha <= 0.002 || w <= 0 || h <= 0 {
        return;
    }
    let x0 = x.max(0) as u32;
    let y0 = y.max(0) as u32;
    let x1 = (x + w).clamp(0, canvas.w as i32) as u32;
    let y1 = (y + h).clamp(0, canvas.h as i32) as u32;
    let cw = canvas.w as usize;
    for ry in y0..y1 {
        let row = &mut canvas.px[(ry as usize) * cw..(ry as usize + 1) * cw];
        for rx in x0..x1 {
            row[rx as usize] = blend_rgb(row[rx as usize], rgb, alpha);
        }
    }
}

fn blit_sprite_scaled(canvas: &mut Canvas, sprite: &Sprite, cx: f32, cy: f32, sx_scale: f32, sy_scale: f32, alpha: f32) {
    if alpha <= 0.005 || sx_scale <= 0.05 || sy_scale <= 0.05 {
        return;
    }
    let dw = sprite.w as f32 * sx_scale;
    let dh = sprite.h as f32 * sy_scale;
    let x0_f = cx - dw * 0.5;
    let y0_f = cy - dh * 0.5;
    let x0 = x0_f.floor().max(0.0) as u32;
    let y0 = y0_f.floor().max(0.0) as u32;
    let x1 = ((x0_f + dw).ceil() as u32).min(canvas.w);
    let y1 = ((y0_f + dh).ceil() as u32).min(canvas.h);
    let cw = canvas.w as usize;
    let sw = sprite.w as usize;
    let inv_sx = sprite.w as f32 / dw;
    let inv_sy = sprite.h as f32 / dh;

    for y in y0..y1 {
        let sy = (((y as f32 + 0.5) - y0_f) * inv_sy) as usize;
        if sy >= sprite.h as usize {
            continue;
        }
        let srow = &sprite.px[sy * sw..(sy + 1) * sw];
        let drow = &mut canvas.px[(y as usize) * cw..(y as usize + 1) * cw];
        for x in x0..x1 {
            let sx = (((x as f32 + 0.5) - x0_f) * inv_sx) as usize;
            if sx >= sw {
                continue;
            }
            let sample = srow[sx];
            if sample == 0 {
                continue;
            }
            let src = if alpha >= 0.995 { sample } else { scale_pm_alpha(sample, alpha) };
            drow[x as usize] = composite_pm(drow[x as usize], src);
        }
    }
}

fn draw_ring_stroke(canvas: &mut Canvas, cx: f32, cy: f32, r: f32, width: f32, rgb: [u8; 3], alpha: f32) {
    if alpha <= 0.005 || r < 0.5 {
        return;
    }
    let hw = width * 0.5 + 1.0;
    let outer = r + hw;
    let inner = (r - hw).max(0.0);
    let outer2 = outer * outer;
    let inner2 = inner * inner;
    let x0 = (cx - outer).floor().max(0.0) as u32;
    let y0 = (cy - outer).floor().max(0.0) as u32;
    let x1 = ((cx + outer).ceil() as u32).min(canvas.w);
    let y1 = ((cy + outer).ceil() as u32).min(canvas.h);
    let cw = canvas.w as usize;

    for y in y0..y1 {
        let dy = y as f32 + 0.5 - cy;
        let dy2 = dy * dy;
        let row = &mut canvas.px[(y as usize) * cw..(y as usize + 1) * cw];
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - cx;
            let d2 = dx * dx + dy2;
            if d2 > outer2 || d2 < inner2 {
                continue;
            }
            let d = (d2.sqrt() - r).abs();
            let cov = (0.5 - (d - width * 0.5)).clamp(0.0, 1.0);
            if cov > 0.002 {
                row[x as usize] = screen_add(row[x as usize], rgb, cov * alpha);
            }
        }
    }
}

/// Crisp 3×5 bitmap digits for whisper-clean numeric score display (zero font dependency).
fn draw_score_digits(canvas: &mut Canvas, score: u32, right_x: f32, cy: f32, s: f32, alpha: f32) {
    const FONT: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111], // 0
        [0b010, 0b110, 0b010, 0b010, 0b111], // 1
        [0b111, 0b001, 0b111, 0b100, 0b111], // 2
        [0b111, 0b001, 0b111, 0b001, 0b111], // 3
        [0b101, 0b101, 0b111, 0b001, 0b001], // 4
        [0b111, 0b100, 0b111, 0b001, 0b111], // 5
        [0b111, 0b100, 0b111, 0b101, 0b111], // 6
        [0b111, 0b001, 0b010, 0b010, 0b010], // 7
        [0b111, 0b101, 0b111, 0b101, 0b111], // 8
        [0b111, 0b101, 0b111, 0b001, 0b111], // 9
    ];
    let text = format!("{score:02}");
    let cell = (2.0 * s).round().max(1.0) as i32;
    let glyph_w = 3 * cell;
    let gap = cell;
    let total_w = text.len() as i32 * glyph_w + (text.len() as i32 - 1) * gap;
    let mut x = (right_x.round() as i32) - total_w;
    let y0 = (cy.round() as i32) - (5 * cell) / 2;
    for b in text.bytes() {
        let d = (b - b'0') as usize;
        for (row_i, &bits) in FONT[d].iter().enumerate() {
            for col_i in 0..3 {
                if (bits & (1 << (2 - col_i))) != 0 {
                    fill_solid_rect(canvas, x + col_i * cell, y0 + row_i as i32 * cell, cell, cell, [255, 214, 82], alpha);
                }
            }
        }
        x += glyph_w + gap;
    }
}

/// Applies the feathered radial luminous wave hardware Alpha cutout directly onto `canvas`.
/// Uses squared-distance fast rejects so > 85% of pixels never invoke `sqrt`.
fn apply_wave_reveal(canvas: &mut Canvas, cx: f32, cy: f32, progress: f32, s: f32) {
    let max_r = (canvas.w as f32).hypot(canvas.h as f32) * 0.68;
    let hole_r = progress * max_r;
    let feather = 52.0 * s;
    let band = 24.0 * s;
    let clear_r = (hole_r - feather).max(0.0);
    let clear_r2 = clear_r * clear_r;
    let outer_r = hole_r + band;
    let outer_r2 = outer_r * outer_r;
    let wave_a = (progress * PI).sin() * 0.72;
    let w = canvas.w as usize;

    for y in 0..canvas.h {
        let dy = y as f32 + 0.5 - cy;
        let dy2 = dy * dy;
        let row = &mut canvas.px[(y as usize) * w..(y as usize + 1) * w];
        for x in 0..canvas.w {
            let dx = x as f32 + 0.5 - cx;
            let d2 = dx * dx + dy2;
            if d2 <= clear_r2 {
                row[x as usize] = 0;
                continue;
            }
            if d2 >= outer_r2 {
                continue;
            }
            let dist = d2.sqrt();
            let mut px = row[x as usize];
            if dist < hole_r + 8.0 * s {
                let keep = ((dist - clear_r) / (hole_r + 8.0 * s - clear_r).max(1.0)).clamp(0.0, 1.0);
                px = scale_pm_alpha(px, keep * keep);
            }
            let ring_d = (dist - hole_r).abs();
            if ring_d < band && wave_a > 0.005 {
                let rf = 1.0 - ring_d / band;
                let rf2 = rf * rf;
                px = screen_add(px, [255, 210, 58], rf2 * wave_a * 0.65);
                if rf > 0.55 {
                    let wf = (rf - 0.55) / 0.45;
                    px = screen_add(px, [255, 255, 255], wf * wf * wave_a * 0.55);
                }
            }
            row[x as usize] = px;
        }
    }
}

// ============================================================================
// Pure Testable First-Frame Readiness State Machine
// ============================================================================

/// Outcome of advancing [`ReadyDetector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyAction {
    /// Keep rendering the loading animation.
    KeepLoading,
    /// Transition to the luminous wave reveal (or continue revealing).
    StartReveal,
    /// Abort immediately without waiting (app exited/failed or timed out before spawn).
    Abort,
}

/// Tracks launcher exit, app spawn, and DRM CRTC `fb_id` flips to decide the exact
/// moment the new app's first rendered frame is scanning out on `WIN0`.
#[derive(Clone, Debug)]
pub struct ReadyDetector {
    pub app_id: String,
    started_at: Instant,
    state: ReadyState,
}

#[derive(Clone, Debug)]
enum ReadyState {
    /// Waiting for `gizlet run` to register the new app (`ControlLine::Run`/`Launcher`).
    WaitingSpawn {
        launcher_fb: Option<u32>,
        /// First non-launcher framebuffer observed after the Launcher exited (kernel fbcon).
        /// Established before spawn and never overwritten by early app frames.
        idle_fb: Option<u32>,
        launcher_left: bool,
        /// A fast app may present its first frame after `fork/exec` and before `Run` arrives.
        early_app_fb: Option<(u32, Instant)>,
        early_flipped: bool,
    },
    /// App process has started; waiting for its CRTC `fb_id` to flip to a rendered frame.
    WaitingFirstFrame {
        pid: u32,
        baseline_fb: Option<u32>,
        launcher_fb: Option<u32>,
        first_app_fb: Option<(u32, Instant)>,
        early_flipped: bool,
        spawned_at: Instant,
    },
    /// App is ready; reveal wave has been triggered.
    Ready,
}

impl ReadyDetector {
    /// Starts tracking a launch of `app_id`.
    /// `has_launcher_watcher` is true when the built-in Launcher is still connected
    /// and about to exit; `current_fb` is the CRTC's current `fb_id`.
    pub fn new(app_id: String, has_launcher_watcher: bool, current_fb: Option<u32>, now: Instant) -> Self {
        let fb = current_fb.filter(|&id| id != 0);
        let state = if has_launcher_watcher {
            ReadyState::WaitingSpawn {
                launcher_fb: fb,
                idle_fb: None,
                launcher_left: false,
                early_app_fb: None,
                early_flipped: false,
            }
        } else {
            // Custom launcher / `gizlet start` after exit: current_fb is already fbcon.
            ReadyState::WaitingSpawn {
                launcher_fb: None,
                idle_fb: fb,
                launcher_left: true,
                early_app_fb: None,
                early_flipped: false,
            }
        };
        Self { app_id, started_at: now, state }
    }

    /// Called when the built-in Launcher drops its `Watch` connection (or when
    /// `gizlet run` adopts the overlay before spawning the child) after DRM closes.
    pub fn on_launcher_exited(&mut self, current_fb: Option<u32>) {
        if let ReadyState::WaitingSpawn { launcher_fb, idle_fb, launcher_left, .. } = &mut self.state {
            *launcher_left = true;
            if idle_fb.is_none() {
                if let Some(fb) = current_fb.filter(|&id| id != 0) {
                    if *launcher_fb != Some(fb) {
                        *idle_fb = Some(fb);
                    }
                }
            }
        }
    }

    /// True if still waiting for the app process to register (e.g. Launcher came back without running).
    pub fn waiting_for_spawn(&self) -> bool {
        matches!(self.state, ReadyState::WaitingSpawn { .. })
    }

    /// True if tracking the given supervised app `(id, pid)`.
    pub fn matches_app(&self, id: &str, pid: Option<u32>) -> bool {
        if self.app_id != id {
            return false;
        }
        match self.state {
            ReadyState::WaitingFirstFrame { pid: p, .. } => pid.is_none_or(|x| x == p),
            _ => true,
        }
    }

    /// Called when `gizlet run` registers `id`/`pid` via `ControlLine::Run` or `Launcher`.
    pub fn on_app_spawned(&mut self, id: &str, pid: u32, current_fb: Option<u32>, now: Instant) {
        if id != self.app_id {
            return;
        }
        if let ReadyState::WaitingSpawn { launcher_fb, idle_fb, launcher_left, mut early_app_fb, mut early_flipped } =
            self.state
        {
            let cur = current_fb.filter(|&id| id != 0);
            let baseline_fb = idle_fb.or_else(|| if launcher_left { cur.filter(|&fb| launcher_fb != Some(fb)) } else { None });
            if let Some(fb) = cur {
                if baseline_fb != Some(fb) && launcher_fb != Some(fb) {
                    match early_app_fb {
                        None => early_app_fb = Some((fb, now)),
                        Some((first_id, _)) if fb != first_id => early_flipped = true,
                        _ => {}
                    }
                }
            }
            self.state = ReadyState::WaitingFirstFrame {
                pid,
                baseline_fb,
                launcher_fb,
                first_app_fb: early_app_fb,
                early_flipped,
                spawned_at: now,
            };
        }
    }

    /// Called when a background app resumes to foreground (`foreground ok`).
    pub fn on_app_resumed(&mut self, id: &str) -> ReadyAction {
        if id == self.app_id {
            self.state = ReadyState::Ready;
            ReadyAction::StartReveal
        } else {
            ReadyAction::KeepLoading
        }
    }

    /// Polls current CRTC `fb_id` and timeouts.
    pub fn poll(&mut self, current_fb: Option<u32>, now: Instant) -> ReadyAction {
        match &mut self.state {
            ReadyState::Ready => ReadyAction::StartReveal,
            ReadyState::WaitingSpawn { launcher_fb, idle_fb, launcher_left, early_app_fb, early_flipped } => {
                // Establish the console framebuffer baseline once after the Launcher leaves;
                // never overwrite it with a later framebuffer presented by a fast app before `Run`.
                if let Some(fb) = current_fb.filter(|&id| id != 0) {
                    if *launcher_fb != Some(fb) {
                        *launcher_left = true;
                        match *idle_fb {
                            None => *idle_fb = Some(fb),
                            Some(base) if fb != base => match *early_app_fb {
                                None => *early_app_fb = Some((fb, now)),
                                Some((first_id, _)) if fb != first_id => *early_flipped = true,
                                _ => {}
                            },
                            _ => {}
                        }
                    }
                }
                if now.saturating_duration_since(self.started_at) >= SPAWN_TIMEOUT {
                    return ReadyAction::Abort;
                }
                ReadyAction::KeepLoading
            }
            ReadyState::WaitingFirstFrame { baseline_fb, launcher_fb, first_app_fb, early_flipped, spawned_at, .. } => {
                if now.saturating_duration_since(*spawned_at) >= MAX_WAIT_FIRST_FRAME {
                    self.state = ReadyState::Ready;
                    return ReadyAction::StartReveal;
                }
                if *early_flipped && now.saturating_duration_since(self.started_at) >= MIN_BEFORE_REVEAL {
                    self.state = ReadyState::Ready;
                    return ReadyAction::StartReveal;
                }
                if let Some(fb) = current_fb.filter(|&id| id != 0) {
                    // If baseline wasn't observed before spawn, wait until Launcher drops its fb.
                    if baseline_fb.is_none() && *launcher_fb == Some(fb) {
                        return ReadyAction::KeepLoading;
                    }
                    if *baseline_fb != Some(fb) && *launcher_fb != Some(fb) {
                        match *first_app_fb {
                            None => {
                                *first_app_fb = Some((fb, now));
                            }
                            Some((first_id, first_at)) => {
                                // A second distinct non-baseline fb_id means the app is actively
                                // page-flipping real frames; reveal as soon as minimum entrance lands!
                                let flipped = fb != first_id;
                                let settled = now.saturating_duration_since(first_at) >= SINGLE_FB_SETTLE;
                                if (flipped || settled) && now.saturating_duration_since(self.started_at) >= MIN_BEFORE_REVEAL {
                                    self.state = ReadyState::Ready;
                                    return ReadyAction::StartReveal;
                                }
                            }
                        }
                    }
                }
                ReadyAction::KeepLoading
            }
        }
    }
}

// ============================================================================
// Linux Non-Master DRM CRTC Observer (Never Holds DRM_MASTER!)
// ============================================================================

#[cfg(target_os = "linux")]
pub mod drm {
    use std::ffi::CString;
    use std::os::unix::io::RawFd;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct DrmModeCardRes {
        fb_id_ptr: u64,
        crtc_id_ptr: u64,
        connector_id_ptr: u64,
        encoder_id_ptr: u64,
        count_fbs: u32,
        count_crtcs: u32,
        count_connectors: u32,
        count_encoders: u32,
        min_width: u32,
        max_width: u32,
        min_height: u32,
        max_height: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct DrmModeModeInfo {
        clock: u32,
        hdisplay: u16,
        hsync_start: u16,
        hsync_end: u16,
        htotal: u16,
        hskew: u16,
        vdisplay: u16,
        vsync_start: u16,
        vsync_end: u16,
        vtotal: u16,
        vscan: u16,
        vrefresh: u32,
        flags: u32,
        type_: u32,
        name: [u8; 32],
    }

    impl Default for DrmModeModeInfo {
        fn default() -> Self {
            Self {
                clock: 0,
                hdisplay: 0,
                hsync_start: 0,
                hsync_end: 0,
                htotal: 0,
                hskew: 0,
                vdisplay: 0,
                vsync_start: 0,
                vsync_end: 0,
                vtotal: 0,
                vscan: 0,
                vrefresh: 0,
                flags: 0,
                type_: 0,
                name: [0; 32],
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct DrmModeCrtc {
        set_connectors_ptr: u64,
        count_connectors: u32,
        crtc_id: u32,
        fb_id: u32,
        x: u32,
        y: u32,
        gamma_size: u32,
        mode_valid: u32,
        mode: DrmModeModeInfo,
    }

    const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        (((dir) << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }
    const DRM_IOCTL_DROP_MASTER: libc::c_ulong = ioc(0, b'd', 0x1f, 0);
    const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = ioc(3, b'd', 0xA0, std::mem::size_of::<DrmModeCardRes>());
    const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = ioc(3, b'd', 0xA1, std::mem::size_of::<DrmModeCrtc>());

    /// Non-master observer for reading the active DRM CRTC's current `fb_id`.
    /// Immediately invokes `DRM_IOCTL_DROP_MASTER` on open so it can never
    /// steal `DRM_MASTER` from the Launcher or any app.
    pub struct DrmProbe {
        fd: RawFd,
        crtc_id: u32,
    }

    impl DrmProbe {
        pub fn open() -> Option<Self> {
            for path in ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/card2"] {
                let cpath = CString::new(path).ok()?;
                let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
                if fd < 0 {
                    continue;
                }
                // Drop master immediately if we happened to open while no client held it.
                unsafe {
                    libc::ioctl(fd, DRM_IOCTL_DROP_MASTER, 0);
                }
                if let Some(crtc_id) = find_active_crtc(fd) {
                    return Some(Self { fd, crtc_id });
                }
                unsafe {
                    libc::close(fd);
                }
            }
            None
        }

        /// Reads the active CRTC's current primary framebuffer ID without touching DRM master.
        pub fn active_fb_id(&mut self) -> Option<u32> {
            let mut crtc = DrmModeCrtc { crtc_id: self.crtc_id, ..Default::default() };
            let rc = unsafe { libc::ioctl(self.fd, DRM_IOCTL_MODE_GETCRTC, &mut crtc) };
            if rc == 0 && crtc.mode_valid != 0 {
                return Some(crtc.fb_id);
            }
            // Re-scan CRTCs once in case the active CRTC changed.
            if let Some(next_id) = find_active_crtc(self.fd) {
                self.crtc_id = next_id;
                let mut retry = DrmModeCrtc { crtc_id: next_id, ..Default::default() };
                if unsafe { libc::ioctl(self.fd, DRM_IOCTL_MODE_GETCRTC, &mut retry) } == 0 && retry.mode_valid != 0 {
                    return Some(retry.fb_id);
                }
            }
            None
        }
    }

    impl Drop for DrmProbe {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.fd);
            }
        }
    }

    fn find_active_crtc(fd: RawFd) -> Option<u32> {
        let mut res = DrmModeCardRes::default();
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res) } != 0
            || res.count_crtcs == 0
            || res.count_crtcs > 16
        {
            return None;
        }
        let count = res.count_crtcs;
        let mut crtcs = [0u32; 16];
        let mut fetch = DrmModeCardRes {
            count_crtcs: count,
            crtc_id_ptr: crtcs.as_mut_ptr() as u64,
            ..Default::default()
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut fetch) } != 0 {
            return None;
        }
        let n = (fetch.count_crtcs.min(count) as usize).min(crtcs.len());
        let mut fallback = None;
        for &crtc_id in &crtcs[..n] {
            let mut crtc = DrmModeCrtc { crtc_id, ..Default::default() };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &mut crtc) } == 0 && crtc.mode_valid != 0 {
                if crtc.fb_id != 0 {
                    return Some(crtc_id);
                }
                fallback.get_or_insert(crtc_id);
            }
        }
        fallback
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_premultiplied(canvas: &Canvas) {
        for (idx, &px) in canvas.px.iter().enumerate() {
            let a = (px >> 24) & 0xff;
            let r = (px >> 16) & 0xff;
            let g = (px >> 8) & 0xff;
            let b = px & 0xff;
            assert!(
                r <= a && g <= a && b <= a,
                "pixel {idx} violates premultiplied invariant: {px:#010x}"
            );
        }
    }

    #[test]
    fn extracts_dominant_palette_and_falls_back_for_grayscale() {
        // Warm orange icon -> accent should be strongly reddish-orange.
        let orange = Bitmap { size: 32, px: vec![pack_opaque(240, 110, 30); 32 * 32] };
        let pal = extract_palette(&orange);
        assert!(pal.accent[0] > 200 && pal.accent[0] > pal.accent[2], "pal={pal:?}");

        // Pure gray icon -> Gizlet default palette.
        let gray = Bitmap { size: 32, px: vec![pack_opaque(120, 120, 120); 32 * 32] };
        assert_eq!(extract_palette(&gray), Palette::default());
    }

    #[test]
    fn baked_sprites_and_rendered_phases_obey_premultiplied_alpha() {
        let mut renderer = LaunchRenderer::new(320, 240, None, Some((100, 120, 64)), 42);
        let mut canvas = Canvas::new(320, 240);

        // Entering frame 0 must be fully opaque (so Launcher can close behind it with zero flash).
        renderer.render(&mut canvas, VisualPhase::Entering, 0.0, 0.0);
        assert_premultiplied(&canvas);
        assert!(canvas.px.iter().all(|&px| (px >> 24) == 255), "frame 0 must be fully opaque");

        // Loading phase (two frames to exercise both initial seed and dual dirty-rect fast path).
        renderer.game.jump();
        for step in 0..4 {
            renderer.game.update(0.016, false);
            renderer.render(&mut canvas, VisualPhase::Loading, 0.5, 0.4 + step as f32 * 0.016);
            assert_premultiplied(&canvas);
        }

        // Revealing phase must punch a transparent hole at the center while remaining valid ARGB.
        renderer.render(&mut canvas, VisualPhase::Revealing, 0.65, 1.2);
        assert_premultiplied(&canvas);
        let center_idx = (240 / 2) * 320 + (320 / 2);
        assert_eq!(canvas.px[center_idx], 0, "wave reveal must clear center to transparent");

        renderer.render(&mut canvas, VisualPhase::Done, 1.0, 1.5);
        assert!(canvas.px.iter().all(|&px| px == 0));
    }

    #[test]
    fn proton_game_bounces_jumps_collects_photons_and_respawns_after_hit() {
        let mut game = ProtonGame::new(7);
        // Idle bounce rises off the rail automatically.
        game.update(0.04, false);
        assert!(game.y > 0.0);

        // Trigger high jump and confirm it climbs well above idle bounce height.
        game.y = 0.0;
        game.vy = 180.0;
        game.is_high_jump = false;
        game.jump();
        let mut peak = 0.0f32;
        for _ in 0..30 {
            game.update(0.016, false);
            peak = peak.max(game.y);
        }
        assert!(peak > 70.0, "expected high leap peak > 70, got {peak}");

        // Collecting a floating photon awards +2 score.
        game.y = 50.0;
        game.photons.push(StarPhoton { x: game.player_x + 4.0, y: 65.0, phase: 0.0, taken: false });
        let before = game.score;
        game.update(0.016, false);
        assert_eq!(game.score, before + 2);

        // Hitting a monolith triggers brief death timer and auto-respawns cleanly with score 0.
        game.y = 0.0;
        game.vy = 0.0;
        game.invuln_timer = 0.0;
        game.obstacles.push(Monolith { x: game.player_x - 2.0, w: 14.0, h: 30.0, twin: false, passed: false });
        game.update(0.016, false);
        assert!(game.dead_timer > 0.0, "expected collision to start respawn timer");
        for _ in 0..25 {
            game.update(0.02, false);
        }
        assert_eq!(game.dead_timer, 0.0, "expected carefree auto-respawn");
        assert_eq!(game.score, 0, "score resets on respawn");
    }

    #[test]
    fn opening_obstacle_arrives_quickly_for_fast_loading_games() {
        let mut game = ProtonGame::new(19);
        assert_eq!(game.obstacles.len(), 1, "first obstacle should already be approaching on screen");
        assert!(game.obstacles[0].x < 500.0, "first obstacle should start visible on screen");

        // Advance until the first obstacle reaches the player (should happen around ~1.0 s).
        let mut elapsed = 0.0f32;
        while elapsed < 1.3 && game.dead_timer == 0.0 {
            game.update(0.016, false);
            elapsed += 0.016;
        }
        assert!(
            game.dead_timer > 0.0 && elapsed <= 1.25,
            "first obstacle should reach player within 1.25 s (hit at {elapsed:.2}s)"
        );
        // A second obstacle should already have spawned onto the track behind the first.
        assert!(
            game.obstacles.iter().any(|o| o.x > game.player_x + 120.0),
            "second obstacle should already be approaching behind the opening obstacle"
        );
    }

    #[test]
    fn proton_sprite_is_authentic_g_underscore_without_circular_orb() {
        let sprite = bake_proton_g_mark(64);
        assert_eq!((sprite.w, sprite.h), (64, 64));

        let sample_vb = |u: f32, v: f32| -> (u8, u8, u8, u8) {
            let fx = (u - 32.5) * 2.20;
            let fy = (v - 22.0) * 2.20;
            let x = ((fx / (112.0 / 64.0) + 32.0 - 0.5).round() as u32).min(63);
            let y = ((fy / (112.0 / 64.0) + 32.0 - 0.5).round() as u32).min(63);
            let px = sprite.px[(y * 64 + x) as usize];
            (((px >> 24) & 0xff) as u8, ((px >> 16) & 0xff) as u8, ((px >> 8) & 0xff) as u8, (px & 0xff) as u8)
        };

        // Top of `g` bowl stroke (27.0, 12.4) is opaque warm gold/white.
        let (ga, gr, gg, gb) = sample_vb(27.0, 12.4);
        assert!(ga > 220 && gr > 220 && gg > 180 && gr > gb, "expected golden g stroke, got rgba=({gr},{gg},{gb},{ga})");

        // Center of `g` bowl hole (27.0, 18.0) stays open (not filled by an opaque orb body).
        let (ha, _, _, _) = sample_vb(27.0, 18.0);
        assert!(ha < 140, "center of g bowl should stay translucent/open, got alpha={ha}");

        // `_` cursor bar at (41.5, 31.5) is bright opaque white.
        let (ca, cr, cg, cb) = sample_vb(41.5, 31.5);
        assert!(ca > 230 && cr > 230 && cg > 230 && cb > 230, "expected white _ cursor, got rgba=({cr},{cg},{cb},{ca})");

        // Upper-right region above `_` at (43.0, 16.0) has no circular orb rim/fill.
        let (ea, _, _, _) = sample_vb(43.0, 16.0);
        assert!(ea < 20, "upper-right above cursor should be clear, got alpha={ea}");
    }

    #[test]
    fn ready_detector_tracks_launcher_exit_and_first_app_flip() {
        let t0 = Instant::now();
        let mut det = ReadyDetector::new("io.gizlet.overeaten".into(), true, Some(42), t0);
        // While Launcher still shows fb 42, stay loading.
        assert_eq!(det.poll(Some(42), t0 + Duration::from_millis(20)), ReadyAction::KeepLoading);
        // Launcher restores fbcon (fb 35) and disconnects Watch.
        det.on_launcher_exited(Some(35));
        assert_eq!(det.poll(Some(35), t0 + Duration::from_millis(50)), ReadyAction::KeepLoading);
        // App spawns; fbcon still scanning out.
        det.on_app_spawned("io.gizlet.overeaten", 1234, Some(35), t0 + Duration::from_millis(120));
        assert_eq!(det.poll(Some(35), t0 + Duration::from_millis(300)), ReadyAction::KeepLoading);
        // App submits first buffer (fb 51) — wait for either 2nd flip or settle.
        assert_eq!(det.poll(Some(51), t0 + Duration::from_millis(500)), ReadyAction::KeepLoading);
        // App flips second frame (fb 52) — reveal immediately!
        assert_eq!(det.poll(Some(52), t0 + Duration::from_millis(520)), ReadyAction::StartReveal);
    }

    #[test]
    fn ready_detector_handles_static_single_frame_resume_and_timeouts() {
        let t0 = Instant::now();
        // Custom launcher (no watcher): current fb 35 is already baseline.
        let mut det = ReadyDetector::new("io.gizlet.tool".into(), false, Some(35), t0);
        det.on_app_spawned("io.gizlet.tool", 99, Some(35), t0 + Duration::from_millis(10));
        // Static 1-frame app draws fb 60 once and never flips again.
        assert_eq!(det.poll(Some(60), t0 + Duration::from_millis(250)), ReadyAction::KeepLoading);
        assert_eq!(det.poll(Some(60), t0 + Duration::from_millis(950)), ReadyAction::StartReveal);

        // Background resume triggers reveal immediately.
        let mut det_resume = ReadyDetector::new("io.gizlet.live".into(), true, Some(42), t0);
        assert_eq!(det_resume.on_app_resumed("io.gizlet.live"), ReadyAction::StartReveal);

        // Failed spawn aborts after SPAWN_TIMEOUT.
        let mut det_fail = ReadyDetector::new("io.gizlet.broken".into(), true, Some(42), t0);
        assert_eq!(det_fail.poll(Some(35), t0 + SPAWN_TIMEOUT), ReadyAction::Abort);

        // Headless app with no DRM flip reveals after MAX_WAIT_FIRST_FRAME.
        let mut det_headless = ReadyDetector::new("io.gizlet.headless".into(), false, Some(35), t0);
        det_headless.on_app_spawned("io.gizlet.headless", 77, Some(35), t0 + Duration::from_millis(10));
        assert_eq!(
            det_headless.poll(Some(35), t0 + Duration::from_millis(10) + MAX_WAIT_FIRST_FRAME),
            ReadyAction::StartReveal
        );
    }

    #[test]
    fn ready_detector_preserves_console_baseline_when_app_renders_before_registration() {
        let t0 = Instant::now();
        // 1. Static single-frame app presents fb 60 after Launcher restores fbcon (35),
        //    BEFORE `gizlet run` registers `Run`. Must NOT overwrite baseline 35 with 60!
        let mut det = ReadyDetector::new("io.gizlet.static".into(), true, Some(42), t0);
        det.on_launcher_exited(Some(35));
        assert_eq!(det.poll(Some(35), t0 + Duration::from_millis(40)), ReadyAction::KeepLoading);
        // Fast static app renders fb 60 before `Run` arrives:
        assert_eq!(det.poll(Some(60), t0 + Duration::from_millis(100)), ReadyAction::KeepLoading);
        det.on_app_spawned("io.gizlet.static", 321, Some(60), t0 + Duration::from_millis(120));
        // Still on fb 60 before settle completes:
        assert_eq!(det.poll(Some(60), t0 + Duration::from_millis(400)), ReadyAction::KeepLoading);
        // Once SINGLE_FB_SETTLE elapses from the early frame at t0+100 ms, reveals cleanly (not 12s timeout!).
        assert_eq!(
            det.poll(Some(60), t0 + Duration::from_millis(100) + SINGLE_FB_SETTLE),
            ReadyAction::StartReveal
        );

        // 2. Fast double-buffered app flips 60 -> 61 BEFORE `Run` arrives:
        let mut det_fast = ReadyDetector::new("io.gizlet.fast".into(), false, Some(35), t0);
        assert_eq!(det_fast.poll(Some(60), t0 + Duration::from_millis(80)), ReadyAction::KeepLoading);
        assert_eq!(det_fast.poll(Some(61), t0 + Duration::from_millis(100)), ReadyAction::KeepLoading);
        det_fast.on_app_spawned("io.gizlet.fast", 654, Some(61), t0 + Duration::from_millis(110));
        // Reveals as soon as MIN_BEFORE_REVEAL elapses without waiting for another flip or settle!
        assert_eq!(det_fast.poll(Some(61), t0 + MIN_BEFORE_REVEAL), ReadyAction::StartReveal);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn drm_uapi_struct_sizes_match_linux_kernel_abi() {
        assert_eq!(std::mem::size_of::<drm::DrmModeCardRes>(), 64);
        assert_eq!(std::mem::size_of::<drm::DrmModeModeInfo>(), 68);
        assert_eq!(std::mem::size_of::<drm::DrmModeCrtc>(), 104);
    }
}
