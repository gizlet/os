//! Cross-app hardware OSD renderer and `/dev/gizlet-osd` client.
//!
//! Renders the system volume capsule purely on the CPU using analytic SDF
//! anti-aliasing into premultiplied `DRM_FORMAT_ARGB8888` (`[B, G, R, A]`
//! little-endian `u32` `0xAARRGGBB`) and commits it to the kernel-reserved
//! RK3326 `vopb` `WIN1` hardware overlay plane.
//!
//! On older kernels without `/dev/gizlet-osd` (or QEMU without VOP), opening
//! the device returns `None` and volume keys continue adjusting audio silently.

use std::time::{Duration, Instant};

/// Audio output channel reflected by the left icon on the volume capsule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputKind {
    Speaker,
    Headphone,
    Bluetooth,
}

/// Logical state displayed by the volume capsule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeOsd {
    /// Volume step `0..=20` (in 5% increments).
    pub step: u8,
    /// True when toggled muted by `KEY_MUTE` while retaining `step`.
    pub muted: bool,
    pub output: OutputKind,
}

/// Hardware geometry and scaled pill metrics for one display resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub crtc_w: u32,
    pub crtc_h: u32,
    pub win_x: i32,
    pub win_y: i32,
    pub win_w: u32,
    pub win_h: u32,
    pub scale: f32,
    pub pill_x: f32,
    pub pill_y: f32,
    pub pill_w: f32,
    pub pill_h: f32,
    pub slide_px: f32,
}

impl Layout {
    /// Computes the centered top capsule geometry aligned to 4-pixel hardware
    /// bounds within `max_w × max_h`.
    pub fn for_screen(crtc_w: u32, crtc_h: u32, max_w: u32, max_h: u32) -> Option<Self> {
        if crtc_w < 160 || crtc_h < 120 || max_w < 64 || max_h < 32 {
            return None;
        }
        let raw_scale = (crtc_w as f32 / 640.0).min(crtc_h as f32 / 480.0).clamp(0.75, 2.0);
        // Shrink proportionally if max_w/max_h is tighter than the desired canvas.
        let fit_scale = ((max_w as f32) / 256.0).min((max_h as f32) / 72.0);
        let scale = raw_scale.min(fit_scale);

        let pill_w = (240.0 * scale).round();
        let pill_h = (44.0 * scale).round();
        let slide_px = (6.0 * scale).round().max(2.0);
        let pad_x = (8.0 * scale).round();
        let pad_top_aa = (4.0 * scale).round().max(2.0);
        let pad_top = pad_top_aa + slide_px;
        let pad_bottom = (14.0 * scale).round();

        let want_w = (pill_w + pad_x * 2.0).ceil() as u32;
        let want_h = (pill_h + pad_top + pad_bottom).ceil() as u32;

        let win_w = ((want_w + 3) & !3).min(max_w & !3).min(crtc_w & !3);
        let win_h = ((want_h + 3) & !3).min(max_h & !3).min(crtc_h & !3);
        if win_w < 64 || win_h < 32 {
            return None;
        }

        // At rest (`offset_y = 0`), the pill top lands at `18 * scale` from the
        // screen top edge (18 px on 640×480, 28–29 px on 1024×768).
        let target_pill_top = (18.0 * scale).round();
        let win_y_raw = (target_pill_top - pad_top).max(0.0) as u32;
        let win_y = (win_y_raw & !3).min(crtc_h.saturating_sub(win_h) & !3);
        let win_x = (((crtc_w - win_w) / 2) & !3).min(crtc_w.saturating_sub(win_w) & !3);

        let pill_x = (win_w as f32 - pill_w) * 0.5;
        let pill_y = (target_pill_top - win_y as f32).clamp(slide_px + 2.0, (win_h as f32 - pill_h - 2.0).max(slide_px + 2.0));

        Some(Layout {
            crtc_w,
            crtc_h,
            win_x: win_x as i32,
            win_y: win_y as i32,
            win_w,
            win_h,
            scale,
            pill_x,
            pill_y,
            pill_w,
            pill_h,
            slide_px,
        })
    }

    /// Computes a centered top-bar toast geometry of logical size `want_w × want_h`
    /// (in 640×480 reference pixels, scaled cleanly and aligned to 4-pixel hardware bounds)
    /// within both `crtc_w × crtc_h` and `max_w × max_h`.
    pub fn for_toast(
        crtc_w: u32,
        crtc_h: u32,
        max_w: u32,
        max_h: u32,
        want_pill_w: f32,
        want_pill_h: f32,
    ) -> Option<Self> {
        if crtc_w < 160 || crtc_h < 120 || max_w < 64 || max_h < 32 || want_pill_w < 48.0 || want_pill_h < 24.0 {
            return None;
        }
        let raw_scale = (crtc_w as f32 / 640.0).min(crtc_h as f32 / 480.0).clamp(0.75, 2.0);
        let fit_scale = ((max_w as f32) / (want_pill_w + 16.0))
            .min((max_h as f32) / (want_pill_h + 28.0))
            .min(((crtc_w as f32 - 16.0).max(64.0)) / (want_pill_w + 16.0));
        let scale = raw_scale.min(fit_scale);

        let pill_w = (want_pill_w * scale).round();
        let pill_h = (want_pill_h * scale).round();
        let slide_px = (6.0 * scale).round().max(2.0);
        let pad_x = (8.0 * scale).round();
        let pad_top_aa = (4.0 * scale).round().max(2.0);
        let pad_top = pad_top_aa + slide_px;
        let pad_bottom = (14.0 * scale).round();

        let want_w = (pill_w + pad_x * 2.0).ceil() as u32;
        let want_h = (pill_h + pad_top + pad_bottom).ceil() as u32;

        let win_w = ((want_w + 3) & !3).min(max_w & !3).min(crtc_w & !3);
        let win_h = ((want_h + 3) & !3).min(max_h & !3).min(crtc_h & !3);
        if win_w < 64 || win_h < 32 {
            return None;
        }

        let target_pill_top = (18.0 * scale).round();
        let win_y_raw = (target_pill_top - pad_top).max(0.0) as u32;
        let win_y = (win_y_raw & !3).min(crtc_h.saturating_sub(win_h) & !3);
        let win_x = (((crtc_w - win_w) / 2) & !3).min(crtc_w.saturating_sub(win_w) & !3);

        let pill_x = ((win_w as f32 - pill_w) * 0.5).max(2.0);
        let pill_y = (target_pill_top - win_y as f32)
            .clamp(slide_px + 2.0, (win_h as f32 - pill_h - 2.0).max(slide_px + 2.0));

        Some(Layout {
            crtc_w,
            crtc_h,
            win_x: win_x as i32,
            win_y: win_y as i32,
            win_w,
            win_h,
            scale,
            pill_x,
            pill_y,
            pill_w: pill_w.min(win_w as f32 - 4.0),
            pill_h: pill_h.min(win_h as f32 - slide_px - 4.0),
            slide_px,
        })
    }
}

/// Fade-in, hold, and fade-out timing constants.
pub const FADE_IN: Duration = Duration::from_millis(90);
pub const HOLD: Duration = Duration::from_millis(1500);
pub const FADE_OUT: Duration = Duration::from_millis(260);
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    FadeIn,
    Hold,
    FadeOut,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimFrame {
    pub visible: bool,
    /// Opacity `0..=255`.
    pub alpha: u8,
    /// Vertical offset in pixels (`<= 0`, easing from `-slide_px` up to `0`).
    pub offset_y: f32,
    /// Suggested sleep duration before the next frame, or `None` when idle.
    pub next_wait: Option<Duration>,
}

/// Animation timeline for one OSD overlay.
#[derive(Clone, Debug)]
pub struct Animator {
    phase: Phase,
    phase_at: Instant,
    /// Opacity captured when interrupting a fade-out so re-appear is seamless.
    fade_in_from: f32,
}

impl Animator {
    pub fn new(now: Instant) -> Self {
        Self { phase: Phase::Idle, phase_at: now, fade_in_from: 0.0 }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Wakes the OSD or extends its hold timer on a new key event.
    pub fn trigger(&mut self, now: Instant) {
        match self.phase {
            Phase::Idle => {
                self.phase = Phase::FadeIn;
                self.phase_at = now;
                self.fade_in_from = 0.0;
            }
            Phase::FadeOut => {
                let t = (now.saturating_duration_since(self.phase_at).as_secs_f32() / FADE_OUT.as_secs_f32()).clamp(0.0, 1.0);
                let cur = 1.0 - ease_in_out_quad(t);
                self.fade_in_from = cur;
                self.phase = Phase::FadeIn;
                self.phase_at = now;
            }
            Phase::FadeIn => {
                // Let the brief fade-in complete without resetting to 0.
            }
            Phase::Hold => {
                self.phase_at = now;
            }
        }
    }

    /// Advances the state machine to `now` and returns the frame parameters.
    pub fn advance(&mut self, now: Instant, slide_px: f32) -> AnimFrame {
        match self.phase {
            Phase::Idle => AnimFrame { visible: false, alpha: 0, offset_y: -slide_px, next_wait: None },
            Phase::FadeIn => {
                let elapsed = now.saturating_duration_since(self.phase_at);
                if elapsed >= FADE_IN {
                    self.phase = Phase::Hold;
                    self.phase_at = now;
                    return AnimFrame { visible: true, alpha: 255, offset_y: 0.0, next_wait: Some(HOLD) };
                }
                let t = elapsed.as_secs_f32() / FADE_IN.as_secs_f32();
                let ease = ease_out_cubic(t);
                let a = self.fade_in_from + (1.0 - self.fade_in_from) * ease;
                let offset_y = -slide_px * (1.0 - a);
                AnimFrame {
                    visible: true,
                    alpha: (a * 255.0).round().clamp(1.0, 255.0) as u8,
                    offset_y,
                    next_wait: Some(FRAME_INTERVAL.min(FADE_IN.saturating_sub(elapsed).max(Duration::from_millis(1)))),
                }
            }
            Phase::Hold => {
                let elapsed = now.saturating_duration_since(self.phase_at);
                if elapsed >= HOLD {
                    self.phase = Phase::FadeOut;
                    self.phase_at = now;
                    return AnimFrame { visible: true, alpha: 255, offset_y: 0.0, next_wait: Some(FRAME_INTERVAL) };
                }
                AnimFrame {
                    visible: true,
                    alpha: 255,
                    offset_y: 0.0,
                    next_wait: Some(HOLD.saturating_sub(elapsed)),
                }
            }
            Phase::FadeOut => {
                let elapsed = now.saturating_duration_since(self.phase_at);
                if elapsed >= FADE_OUT {
                    self.phase = Phase::Idle;
                    return AnimFrame { visible: false, alpha: 0, offset_y: -slide_px, next_wait: None };
                }
                let t = elapsed.as_secs_f32() / FADE_OUT.as_secs_f32();
                let a = 1.0 - ease_in_out_quad(t);
                let alpha = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                if alpha == 0 {
                    self.phase = Phase::Idle;
                    return AnimFrame { visible: false, alpha: 0, offset_y: -slide_px, next_wait: None };
                }
                AnimFrame {
                    visible: true,
                    alpha,
                    offset_y: 0.0,
                    next_wait: Some(FRAME_INTERVAL.min(FADE_OUT.saturating_sub(elapsed).max(Duration::from_millis(1)))),
                }
            }
        }
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn ease_in_out_quad(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 2.0 * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(2) * 0.5 }
}

// ============================================================================
// Pure CPU Premultiplied ARGB8888 SDF Renderer
// ============================================================================

/// Premultiplied ARGB8888 canvas (`0xAARRGGBB`, little-endian `[B, G, R, A]`).
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, px: vec![0; (w as usize) * (h as usize)] }
    }

    pub fn clear(&mut self) {
        self.px.fill(0);
    }

    /// Porter-Duff source-over composite of straight `(r, g, b)` with coverage `alpha` (`0..=1`).
    #[inline]
    pub fn blend_over(&mut self, x: u32, y: u32, r: u8, g: u8, b: u8, alpha: f32) {
        if alpha <= 0.001 || x >= self.w || y >= self.h {
            return;
        }
        let a = alpha.min(1.0);
        let idx = (y as usize) * (self.w as usize) + (x as usize);
        let dst = self.px[idx];
        let da = ((dst >> 24) & 0xff) as f32 / 255.0;
        let dr = ((dst >> 16) & 0xff) as f32 / 255.0;
        let dg = ((dst >> 8) & 0xff) as f32 / 255.0;
        let db = (dst & 0xff) as f32 / 255.0;

        let inv = 1.0 - a;
        let sr = (r as f32 / 255.0) * a;
        let sg = (g as f32 / 255.0) * a;
        let sb = (b as f32 / 255.0) * a;

        let oa = (a + da * inv).clamp(0.0, 1.0);
        let or = (sr + dr * inv).clamp(0.0, oa);
        let og = (sg + dg * inv).clamp(0.0, oa);
        let ob = (sb + db * inv).clamp(0.0, oa);

        let pa = (oa * 255.0 + 0.5) as u32;
        let pr = (or * 255.0 + 0.5) as u32;
        let pg = (og * 255.0 + 0.5) as u32;
        let pb = (ob * 255.0 + 0.5) as u32;
        self.px[idx] = (pa << 24) | (pr << 16) | (pg << 8) | pb;
    }
}

/// Signed distance to an axis-aligned rounded rectangle centered at `(cx, cy)`
/// with half-extents `(hx, hy)` and corner radius `r`.
#[inline]
pub fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Signed distance from point `p` to line segment `a..b`.
#[inline]
pub fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 { ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0) } else { 0.0 };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

/// Signed distance from point `p` to a circular arc centered at `(cx, cy)` with
/// radius `r`, sweeping from angle `a0` to `a1` radians (`a0 < a1`, span <= pi).
#[inline]
fn sd_arc(px: f32, py: f32, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> f32 {
    let vx = px - cx;
    let vy = py - cy;
    let mut ang = vy.atan2(vx);
    let mid = 0.5 * (a0 + a1);
    while ang - mid > std::f32::consts::PI {
        ang -= std::f32::consts::TAU;
    }
    while ang - mid < -std::f32::consts::PI {
        ang += std::f32::consts::TAU;
    }
    if ang >= a0 && ang <= a1 {
        ((vx * vx + vy * vy).sqrt() - r).abs()
    } else {
        let (x0, y0) = (cx + r * a0.cos(), cy + r * a0.sin());
        let (x1, y1) = (cx + r * a1.cos(), cy + r * a1.sin());
        let d0 = ((px - x0).powi(2) + (py - y0).powi(2)).sqrt();
        let d1 = ((px - x1).powi(2) + (py - y1).powi(2)).sqrt();
        d0.min(d1)
    }
}

/// Signed distance to a convex polygon given in clockwise order (screen coords, Y down).
#[inline]
fn sd_convex_poly(px: f32, py: f32, pts: &[(f32, f32)]) -> f32 {
    let mut d = f32::INFINITY;
    let mut inside = true;
    let n = pts.len();
    for i in 0..n {
        let (ax, ay) = pts[i];
        let (bx, by) = pts[(i + 1) % n];
        let seg = sd_segment(px, py, ax, ay, bx, by);
        if seg < d {
            d = seg;
        }
        // In screen coords (Y down), a clockwise edge has (b - a) × (p - a) >= 0 inside.
        let cross = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
        if cross < 0.0 {
            inside = false;
        }
    }
    if inside { -d } else { d }
}

/// Renders the full-opacity volume OSD pill at rest (`offset_y = 0`) into `canvas`.
pub fn render_volume_osd(canvas: &mut Canvas, layout: &Layout, osd: VolumeOsd) {
    debug_assert_eq!(canvas.w, layout.win_w);
    debug_assert_eq!(canvas.h, layout.win_h);
    canvas.clear();

    let s = layout.scale;
    let step = osd.step.min(20);
    let pct = u32::from(step) * 5;

    let pcx = layout.pill_x + layout.pill_w * 0.5;
    let pcy = layout.pill_y + layout.pill_h * 0.5;
    let phx = layout.pill_w * 0.5;
    let phy = layout.pill_h * 0.5;
    let pr = phy;

    // 1. Soft drop shadow + dark translucent pill + 1px rim highlight.
    let shadow_dy = 3.5 * s;
    let shadow_spread = 9.0 * s;
    let rim_w = (1.0 * s).max(1.0);

    for y in 0..canvas.h {
        let fy = y as f32 + 0.5;
        for x in 0..canvas.w {
            let fx = x as f32 + 0.5;
            let d_pill = sd_round_rect(fx, fy, pcx, pcy, phx, phy, pr);

            // Drop shadow outside pill.
            if d_pill > -1.0 {
                let d_sh = sd_round_rect(fx, fy - shadow_dy, pcx, pcy, phx, phy, pr);
                if d_sh < shadow_spread {
                    let t = (1.0 - (d_sh.max(0.0) / shadow_spread)).clamp(0.0, 1.0);
                    let sh_a = t * t * 0.44;
                    canvas.blend_over(x, y, 0, 0, 0, sh_a);
                }
            }

            // Pill body (`#14171E` at 91% alpha).
            if d_pill < 1.0 {
                let cov = (0.5 - d_pill).clamp(0.0, 1.0);
                canvas.blend_over(x, y, 0x14, 0x17, 0x1e, cov * 0.91);

                // Inner 1px crisp rim (`#FFFFFF` at 15% alpha).
                let d_inner = d_pill + rim_w;
                let rim_cov = (0.5 - d_pill).clamp(0.0, 1.0) * (d_inner + 0.5).clamp(0.0, 1.0);
                if rim_cov > 0.001 {
                    canvas.blend_over(x, y, 0xff, 0xff, 0xff, rim_cov * 0.15);
                }
            }
        }
    }

    // 2. Left output device icon (`20*s × 20*s` at `pill_x + 15*s`).
    let icon_size = 20.0 * s;
    let icon_x = layout.pill_x + 15.0 * s;
    let icon_y = pcy - icon_size * 0.5;
    draw_icon(canvas, icon_x, icon_y, icon_size, osd);

    // 3. Center progress bar (`138*s × 6*s` at `pill_x + 46*s`).
    let track_x = layout.pill_x + 46.0 * s;
    let track_w = 138.0 * s;
    let track_h = (6.0 * s).max(4.0);
    let track_y = pcy - track_h * 0.5;
    let track_r = track_h * 0.5;

    let fill_frac = step as f32 / 20.0;
    let fill_w = if step > 0 { (track_w * fill_frac).max(track_h) } else { 0.0 };

    let bx0 = (track_x - 2.0).max(0.0) as u32;
    let bx1 = ((track_x + track_w + 2.0).ceil() as u32).min(canvas.w);
    let by0 = (track_y - 2.0).max(0.0) as u32;
    let by1 = ((track_y + track_h + 2.0).ceil() as u32).min(canvas.h);

    for y in by0..by1 {
        let fy = y as f32 + 0.5;
        for x in bx0..bx1 {
            let fx = x as f32 + 0.5;
            let d_track = sd_round_rect(
                fx,
                fy,
                track_x + track_w * 0.5,
                pcy,
                track_w * 0.5,
                track_h * 0.5,
                track_r,
            );
            let track_cov = (0.5 - d_track).clamp(0.0, 1.0);
            if track_cov > 0.001 {
                canvas.blend_over(x, y, 0xff, 0xff, 0xff, track_cov * 0.16);
            }

            if fill_w > 0.0 {
                let d_fill = sd_round_rect(
                    fx,
                    fy,
                    track_x + fill_w * 0.5,
                    pcy,
                    fill_w * 0.5,
                    track_h * 0.5,
                    track_r,
                );
                let fill_cov = (0.5 - d_fill).clamp(0.0, 1.0) * track_cov;
                if fill_cov > 0.001 {
                    if osd.muted {
                        canvas.blend_over(x, y, 0xff, 0xff, 0xff, fill_cov * 0.24);
                    } else {
                        let u = ((fx - track_x) / track_w).clamp(0.0, 1.0);
                        let (r, g, b) = bar_gradient(u);
                        canvas.blend_over(x, y, r, g, b, fill_cov);
                    }
                }
            }
        }
    }

    // 4. Right percentage label (`0%`..`100%`, right-aligned to `pill_x + pill_w - 12*s`).
    let label = format!("{pct}%");
    let (tr, tg, tb) = if osd.muted || step == 0 {
        (0x8c, 0x95, 0xa8)
    } else {
        (0xf3, 0xf5, 0xf8)
    };
    let glyph_h = 11.5 * s;
    let glyph_w = 7.0 * s;
    let glyph_gap = 1.6 * s;
    let right_edge = layout.pill_x + layout.pill_w - 12.0 * s;
    let count = label.len() as f32;
    let total_w = count * glyph_w + (count - 1.0).max(0.0) * glyph_gap;
    let mut gx = right_edge - total_w;
    let gy = pcy - glyph_h * 0.5;
    let stroke = (1.55 * s).max(1.25);

    for ch in label.chars() {
        draw_glyph(canvas, ch, gx, gy, glyph_w, glyph_h, stroke, tr, tg, tb);
        gx += glyph_w + glyph_gap;
    }
}

#[inline]
fn bar_gradient(u: f32) -> (u8, u8, u8) {
    // `#279FF0` -> `#34B6FF` -> `#79D6FF`
    let lerp = |a: f32, b: f32, t: f32| (a + (b - a) * t).round().clamp(0.0, 255.0) as u8;
    if u < 0.7 {
        let t = u / 0.7;
        (lerp(0x27 as f32, 0x34 as f32, t), lerp(0x9f as f32, 0xb6 as f32, t), lerp(0xf0 as f32, 0xff as f32, t))
    } else {
        let t = (u - 0.7) / 0.3;
        (lerp(0x34 as f32, 0x79 as f32, t), lerp(0xb6 as f32, 0xd6 as f32, t), 0xff)
    }
}

fn draw_icon(canvas: &mut Canvas, ix: f32, iy: f32, size: f32, osd: VolumeOsd) {
    let unit = size / 24.0;
    let x0 = (ix - 2.0).max(0.0) as u32;
    let x1 = ((ix + size + 2.0).ceil() as u32).min(canvas.w);
    let y0 = (iy - 2.0).max(0.0) as u32;
    let y1 = ((iy + size + 2.0).ceil() as u32).min(canvas.h);
    let step = osd.step.min(20);

    // Speaker icon = rounded back box union convex front cone in 24×24 coords.
    let spk_cone = [(7.6, 9.5), (13.2, 5.4), (13.2, 18.6), (7.6, 14.5)];
    let sd_speaker = |nx: f32, ny: f32| {
        let d_box = sd_round_rect(nx, ny, 5.6, 12.0, 2.7, 2.5, 1.0);
        let d_cone = sd_convex_poly(nx, ny, &spk_cone);
        d_box.min(d_cone)
    };
    let stroke_r = 1.05; // in 24×24 units -> ~2.1u stroke width

    for y in y0..y1 {
        let ny = (y as f32 + 0.5 - iy) / unit;
        for x in x0..x1 {
            let nx = (x as f32 + 0.5 - ix) / unit;
            let px_scale = unit; // converts 24×24 distance to physical pixels

            if osd.muted {
                let d_cone = sd_speaker(nx, ny) * px_scale;
                let d_x1 = (sd_segment(nx, ny, 15.5, 8.8, 21.3, 15.2) - stroke_r) * px_scale;
                let d_x2 = (sd_segment(nx, ny, 21.3, 8.8, 15.5, 15.2) - stroke_r) * px_scale;
                let d = d_cone.min(d_x1).min(d_x2);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    canvas.blend_over(x, y, 0xff, 0x5d, 0x63, cov);
                }
                continue;
            }

            match osd.output {
                OutputKind::Speaker => {
                    let dim = step == 0;
                    let (cr, cg, cb) = if dim { (0x8c, 0x95, 0xa8) } else { (0xf3, 0xf5, 0xf8) };
                    let d_cone = sd_speaker(nx, ny) * px_scale;
                    let cov_c = (0.5 - d_cone).clamp(0.0, 1.0);
                    if cov_c > 0.001 {
                        canvas.blend_over(x, y, cr, cg, cb, cov_c);
                    }
                    if dim {
                        let d_x = (sd_segment(nx, ny, 15.5, 9.0, 21.3, 15.0)
                            .min(sd_segment(nx, ny, 21.3, 9.0, 15.5, 15.0))
                            - 1.0)
                            * px_scale;
                        let cov = (0.5 - d_x).clamp(0.0, 1.0);
                        if cov > 0.001 {
                            canvas.blend_over(x, y, 0x8c, 0x95, 0xa8, cov);
                        }
                    } else {
                        let mut d_accent = f32::INFINITY;
                        if step >= 1 {
                            d_accent = d_accent.min((sd_arc(nx, ny, 12.6, 12.0, 4.0, -0.78, 0.78) - 0.95) * px_scale);
                        }
                        if step >= 8 {
                            d_accent = d_accent.min((sd_arc(nx, ny, 12.6, 12.0, 7.2, -0.82, 0.82) - 0.95) * px_scale);
                        }
                        let cov_a = (0.5 - d_accent).clamp(0.0, 1.0);
                        if cov_a > 0.001 {
                            canvas.blend_over(x, y, 0x34, 0xb6, 0xff, cov_a);
                        }
                        if step >= 15 {
                            let d3 = (sd_arc(nx, ny, 12.6, 12.0, 10.2, -0.84, 0.84) - 0.90) * px_scale;
                            let cov3 = (0.5 - d3).clamp(0.0, 1.0);
                            if cov3 > 0.001 {
                                canvas.blend_over(x, y, 0x8a, 0xd8, 0xff, cov3);
                            }
                        }
                    }
                }
                OutputKind::Headphone => {
                    let dim = step == 0;
                    let (ar, ag, ab) = if dim { (0x8c, 0x95, 0xa8) } else { (0xf3, 0xf5, 0xf8) };
                    let (cr, cg, cb) = if dim { (0x8c, 0x95, 0xa8) } else { (0x34, 0xb6, 0xff) };
                    let d_band = (sd_arc(nx, ny, 12.0, 12.2, 7.5, -std::f32::consts::PI, 0.0) - 1.05) * px_scale;
                    let cov_b = (0.5 - d_band).clamp(0.0, 1.0);
                    if cov_b > 0.001 {
                        canvas.blend_over(x, y, ar, ag, ab, cov_b);
                    }
                    let d_left = sd_round_rect(nx, ny, 5.4, 15.8, 2.0, 3.4, 1.6) * px_scale;
                    let d_right = sd_round_rect(nx, ny, 18.6, 15.8, 2.0, 3.4, 1.6) * px_scale;
                    let cov_c = (0.5 - d_left.min(d_right)).clamp(0.0, 1.0);
                    if cov_c > 0.001 {
                        canvas.blend_over(x, y, cr, cg, cb, cov_c);
                    }
                }
                OutputKind::Bluetooth => {
                    let (br, bg, bb) = if step == 0 { (0x8c, 0x95, 0xa8) } else { (0x34, 0xb6, 0xff) };
                    let segs = [
                        (11.8, 4.2, 11.8, 19.8),
                        (11.8, 4.2, 16.4, 8.4),
                        (16.4, 8.4, 7.4, 16.6),
                        (7.4, 7.4, 16.4, 15.6),
                        (16.4, 15.6, 11.8, 19.8),
                    ];
                    let mut d = f32::INFINITY;
                    for (ax, ay, bx, by) in segs {
                        d = d.min(sd_segment(nx, ny, ax, ay, bx, by));
                    }
                    let cov = (0.5 - (d - 1.05) * px_scale).clamp(0.0, 1.0);
                    if cov > 0.001 {
                        canvas.blend_over(x, y, br, bg, bb, cov);
                    }
                }
            }
        }
    }
}

/// Renders crisp geometric vector SDF digits (`0`–`9`) and `%` in `[gx..gx+gw, gy..gy+gh]`.
#[allow(clippy::too_many_arguments)]
fn draw_glyph(canvas: &mut Canvas, ch: char, gx: f32, gy: f32, gw: f32, gh: f32, stroke: f32, r: u8, g: u8, b: u8) {
    let half_s = stroke * 0.5;
    let x0 = (gx - stroke - 1.0).max(0.0) as u32;
    let x1 = ((gx + gw + stroke + 1.0).ceil() as u32).min(canvas.w);
    let y0 = (gy - stroke - 1.0).max(0.0) as u32;
    let y1 = ((gy + gh + stroke + 1.0).ceil() as u32).min(canvas.h);

    let lx = gx + half_s;
    let rx = gx + gw - half_s;
    let mx = gx + gw * 0.5;
    let ty = gy + half_s;
    let my = gy + gh * 0.5;
    let by = gy + gh - half_s;
    let bw = (rx - lx).max(1.0);
    let bh = (by - ty).max(1.0);
    let rad = (bw * 0.48).min(bh * 0.25);

    for y in y0..y1 {
        let fy = y as f32 + 0.5;
        for x in x0..x1 {
            let fx = x as f32 + 0.5;
            let dist = match ch {
                '0' => sd_round_rect(fx, fy, mx, my, bw * 0.5, bh * 0.5, rad).abs() - half_s,
                '1' => {
                    let stem = sd_segment(fx, fy, mx + bw * 0.06, ty, mx + bw * 0.06, by);
                    let serif = sd_segment(fx, fy, lx + bw * 0.14, ty + bh * 0.16, mx + bw * 0.06, ty);
                    let foot = sd_segment(fx, fy, lx + bw * 0.12, by, rx - bw * 0.06, by);
                    stem.min(serif).min(foot) - half_s
                }
                '2' => {
                    let top = sd_arc(fx, fy, mx, ty + rad, rad, -std::f32::consts::PI, 0.15);
                    let diag = sd_segment(fx, fy, mx + rad * 0.15_f32.cos(), ty + rad + rad * 0.15_f32.sin(), lx, by);
                    let bot = sd_segment(fx, fy, lx, by, rx, by);
                    top.min(diag).min(bot) - half_s
                }
                '3' => {
                    let r1 = bh * 0.25;
                    let top = sd_arc(fx, fy, mx, ty + r1, r1, -std::f32::consts::FRAC_PI_2 - 1.1, std::f32::consts::FRAC_PI_2);
                    let bot = sd_arc(fx, fy, mx, by - r1, r1, -std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2 + 1.1);
                    let mid = sd_segment(fx, fy, mx - r1 * 0.35, my, mx, my);
                    top.min(bot).min(mid) - half_s
                }
                '4' => {
                    let bar_y = ty + bh * 0.66;
                    let sx = rx - bw * 0.18;
                    let diag = sd_segment(fx, fy, sx, ty, lx, bar_y);
                    let horiz = sd_segment(fx, fy, lx, bar_y, rx, bar_y);
                    let vert = sd_segment(fx, fy, sx, ty, sx, by);
                    diag.min(horiz).min(vert) - half_s
                }
                '5' => {
                    let r2 = bh * 0.28;
                    let cy2 = by - r2;
                    let top = sd_segment(fx, fy, rx - bw * 0.05, ty, lx + bw * 0.06, ty);
                    let left = sd_segment(fx, fy, lx + bw * 0.06, ty, lx + bw * 0.06, cy2 - r2 * 0.5);
                    let bowl = sd_arc(fx, fy, mx, cy2, r2, -std::f32::consts::FRAC_PI_2 - 0.55, std::f32::consts::FRAC_PI_2 + 0.95);
                    top.min(left).min(bowl) - half_s
                }
                '6' => {
                    let r2 = (bw * 0.5).min(bh * 0.28);
                    let cy2 = by - r2;
                    let bowl = ((fx - mx).powi(2) + (fy - cy2).powi(2)).sqrt();
                    let bowl_d = (bowl - r2).abs();
                    let stem = sd_arc(fx, fy, rx + bw * 0.08, my + bh * 0.06, bw * 1.02, -std::f32::consts::PI, -std::f32::consts::FRAC_PI_2 - 0.25);
                    bowl_d.min(stem) - half_s
                }
                '7' => {
                    let top = sd_segment(fx, fy, lx, ty, rx, ty);
                    let diag = sd_segment(fx, fy, rx, ty, mx - bw * 0.14, by);
                    top.min(diag) - half_s
                }
                '8' => {
                    let r1 = (bw * 0.45).min(bh * 0.24);
                    let r2 = (bw * 0.5).min(bh * 0.27);
                    let d1 = (((fx - mx).powi(2) + (fy - (ty + r1)).powi(2)).sqrt() - r1).abs();
                    let d2 = (((fx - mx).powi(2) + (fy - (by - r2)).powi(2)).sqrt() - r2).abs();
                    d1.min(d2) - half_s
                }
                '9' => {
                    let r1 = (bw * 0.5).min(bh * 0.28);
                    let cy1 = ty + r1;
                    let bowl_d = (((fx - mx).powi(2) + (fy - cy1).powi(2)).sqrt() - r1).abs();
                    let tail = sd_arc(fx, fy, lx - bw * 0.08, my - bh * 0.06, bw * 1.02, 0.0, std::f32::consts::FRAC_PI_2 - 0.25);
                    bowl_d.min(tail) - half_s
                }
                '%' => {
                    let cr = (bw * 0.23).max(1.2);
                    let slash = sd_segment(fx, fy, rx - bw * 0.08, ty + bh * 0.08, lx + bw * 0.08, by - bh * 0.08) - half_s * 0.85;
                    let c1 = (((fx - (lx + cr)).powi(2) + (fy - (ty + cr)).powi(2)).sqrt() - cr).abs() - half_s * 0.8;
                    let c2 = (((fx - (rx - cr)).powi(2) + (fy - (by - cr)).powi(2)).sqrt() - cr).abs() - half_s * 0.8;
                    slash.min(c1).min(c2)
                }
                _ => f32::INFINITY,
            };
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.001 {
                canvas.blend_over(x, y, r, g, b, cov);
            }
        }
    }
}

/// Scales all 4 channels of a premultiplied ARGB8888 pixel (`0xAARRGGBB`) by `alpha` (`0..=255`).
#[inline]
pub(crate) fn scale_premul_pixel(px: u32, alpha: u32) -> u32 {
    if px == 0 || alpha == 0 {
        return 0;
    }
    if alpha >= 255 {
        return px;
    }
    let pa = (((px >> 24) & 0xff) * alpha + 127) / 255;
    let pr = (((px >> 16) & 0xff) * alpha + 127) / 255;
    let pg = (((px >> 8) & 0xff) * alpha + 127) / 255;
    let pb = ((px & 0xff) * alpha + 127) / 255;
    (pa << 24) | (pr << 16) | (pg << 8) | pb
}

/// Copies `base` into a strided premultiplied ARGB8888 destination slice,
/// shifting vertically by `dy` pixels and scaling all 4 channels by `alpha` (`0..=255`).
pub fn blit_scaled_shifted(base: &Canvas, dst: &mut [u8], stride_bytes: usize, alpha: u8, dy: i32) {
    let w = base.w as usize;
    let h = base.h as usize;
    let row_bytes = w * 4;
    debug_assert!(stride_bytes >= row_bytes);
    debug_assert!(dst.len() >= h * stride_bytes);

    let a = u32::from(alpha);
    for dst_y in 0..h {
        let row_off = dst_y * stride_bytes;
        let dst_row = &mut dst[row_off..row_off + row_bytes];
        let src_y = dst_y as i32 - dy;
        if src_y < 0 || src_y >= h as i32 || alpha == 0 {
            dst_row.fill(0);
            continue;
        }
        let src_row = &base.px[(src_y as usize) * w..(src_y as usize + 1) * w];
        if alpha == 255 {
            #[cfg(target_endian = "little")]
            {
                // SAFETY: `src_row` has `w` u32s (`row_bytes` bytes) and `dst_row` has `row_bytes` bytes.
                // On little-endian hosts (aarch64/x86_64), in-memory u32 layout is identical to to_le_bytes().
                unsafe {
                    std::ptr::copy_nonoverlapping(src_row.as_ptr().cast::<u8>(), dst_row.as_mut_ptr(), row_bytes);
                }
            }
            #[cfg(not(target_endian = "little"))]
            for (i, &px) in src_row.iter().enumerate() {
                dst_row[i * 4..i * 4 + 4].copy_from_slice(&px.to_le_bytes());
            }
        } else {
            for (i, &px) in src_row.iter().enumerate() {
                let scaled = scale_premul_pixel(px, a);
                dst_row[i * 4..i * 4 + 4].copy_from_slice(&scaled.to_le_bytes());
            }
        }
    }
}

// ============================================================================
// Linux `/dev/gizlet-osd` Hardware Backend
// ============================================================================

#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;
    use std::ffi::CString;
    use std::io;
    use std::os::unix::io::RawFd;

    const OSD_PATH: &str = "/dev/gizlet-osd";

    const IOC_WRITE: u32 = 1;
    const IOC_READ: u32 = 2;
    const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        (((dir as u32) << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }
    const fn ior<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_READ, ty, nr, std::mem::size_of::<T>())
    }
    const fn iow<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }

    const GIZLET_OSD_IOC_GET_INFO: libc::c_ulong = ior::<OsdInfo>(b'G', 1);
    const GIZLET_OSD_IOC_COMMIT: libc::c_ulong = iow::<OsdCommit>(b'G', 2);

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct OsdInfo {
        pub crtc_w: u32,
        pub crtc_h: u32,
        pub max_w: u32,
        pub max_h: u32,
        pub stride: u32,
        pub buf_count: u32,
        pub buf_size: u32,
        pub format: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct OsdCommit {
        pub buf_idx: u32,
        pub x: i32,
        pub y: i32,
        pub w: u32,
        pub h: u32,
        pub alpha: u8,
        pub visible: u8,
        pub reserved: u16,
    }

    /// Open handle to `/dev/gizlet-osd` with its double-buffered DMA mapping.
    pub struct HardwareOsd {
        fd: RawFd,
        map: *mut u8,
        map_len: usize,
        info: OsdInfo,
        next_buf: u32,
        mirror: crate::osd_mirror::OsdMirrorWriter,
    }

    // Owned file descriptor and mmap region used solely by the OSD animation thread.
    unsafe impl Send for HardwareOsd {}

    impl HardwareOsd {
        /// Opens `/dev/gizlet-osd`, returning `Ok(None)` when the kernel does
        /// not provide hardware OSD (`ENOENT` / `ENODEV`).
        pub fn open_if_present() -> io::Result<Option<Self>> {
            let path = CString::new(OSD_PATH).unwrap();
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if fd < 0 {
                let err = io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENODEV)) {
                    return Ok(None);
                }
                return Err(err);
            }

            let mut info = OsdInfo::default();
            if unsafe { libc::ioctl(fd, GIZLET_OSD_IOC_GET_INFO, &mut info) } < 0 {
                let err = io::Error::last_os_error();
                unsafe { libc::close(fd) };
                return Err(err);
            }
            if info.buf_count == 0 || info.buf_size == 0 || info.stride == 0 || info.max_w == 0 || info.max_h == 0 {
                unsafe { libc::close(fd) };
                return Err(io::Error::other("invalid gizlet-osd geometry"));
            }

            let map_len = (info.buf_count as usize).saturating_mul(info.buf_size as usize);
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                let err = io::Error::last_os_error();
                unsafe { libc::close(fd) };
                return Err(err);
            }

            Ok(Some(Self {
                fd,
                map: ptr.cast(),
                map_len,
                info,
                next_buf: 0,
                mirror: crate::osd_mirror::OsdMirrorWriter::new(crate::osd_mirror::default_path()),
            }))
        }

        /// Queries current active CRTC dimensions from the kernel.
        pub fn refresh_info(&mut self) -> io::Result<OsdInfo> {
            let mut info = OsdInfo::default();
            if unsafe { libc::ioctl(self.fd, GIZLET_OSD_IOC_GET_INFO, &mut info) } < 0 {
                return Err(io::Error::last_os_error());
            }
            self.info.crtc_w = info.crtc_w;
            self.info.crtc_h = info.crtc_h;
            Ok(self.info)
        }

        /// Blits `base` (premultiplied ARGB8888) scaled by `alpha` and shifted by
        /// `dy` into the back DMA buffer, then flips it onto `WIN1`.
        pub fn present(&mut self, layout: &Layout, base: &Canvas, alpha: u8, dy: i32) -> io::Result<()> {
            if alpha == 0 {
                return self.hide();
            }
            let buf_idx = self.next_buf % self.info.buf_count;
            let offset = (buf_idx as usize) * (self.info.buf_size as usize);
            let len = self.info.buf_size as usize;
            let dst = unsafe { std::slice::from_raw_parts_mut(self.map.add(offset), len) };
            blit_scaled_shifted(base, dst, self.info.stride as usize, alpha, dy);

            let req = OsdCommit {
                buf_idx,
                x: layout.win_x,
                y: layout.win_y,
                w: layout.win_w,
                h: layout.win_h,
                // Fade opacity is already baked into premultiplied ARGB8888 pixels.
                alpha: 255,
                visible: 1,
                reserved: 0,
            };
            if unsafe { libc::ioctl(self.fd, GIZLET_OSD_IOC_COMMIT, &req) } < 0 {
                return Err(io::Error::last_os_error());
            }
            self.next_buf = (buf_idx + 1) % self.info.buf_count;
            let crtc_w = if layout.crtc_w > 0 { layout.crtc_w } else { self.info.crtc_w };
            let crtc_h = if layout.crtc_h > 0 { layout.crtc_h } else { self.info.crtc_h };
            self.mirror.publish(crtc_w, crtc_h, layout.win_x, layout.win_y, base, alpha, dy);
            Ok(())
        }

        /// Turns off `WIN1` cleanly.
        pub fn hide(&mut self) -> io::Result<()> {
            let req = OsdCommit { visible: 0, ..Default::default() };
            let rc = unsafe { libc::ioctl(self.fd, GIZLET_OSD_IOC_COMMIT, &req) };
            self.mirror.hide();
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for HardwareOsd {
        fn drop(&mut self) {
            let _ = self.hide();
            unsafe {
                libc::munmap(self.map.cast(), self.map_len);
                libc::close(self.fd);
            }
        }
    }

    #[cfg(test)]
    mod abi_tests {
        use super::*;

        #[test]
        fn uapi_struct_sizes_match_kernel_contract() {
            assert_eq!(std::mem::size_of::<OsdInfo>(), 32);
            assert_eq!(std::mem::size_of::<OsdCommit>(), 24);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_r36s_and_r36max2_and_aligns_to_four_pixels() {
        let r36s = Layout::for_screen(640, 480, 448, 128).unwrap();
        assert_eq!(r36s.win_w % 4, 0);
        assert_eq!(r36s.win_h % 4, 0);
        assert_eq!(r36s.win_x % 4, 0);
        assert_eq!(r36s.win_y % 4, 0);
        assert_eq!(r36s.win_w, 256);
        assert_eq!(r36s.win_h, 68);
        assert_eq!(r36s.win_x, 192);
        assert!(r36s.win_x >= 0 && r36s.win_y >= 0);
        assert!(r36s.win_x as u32 + r36s.win_w <= 640);
        assert!(r36s.win_y as u32 + r36s.win_h <= 480);

        let max2 = Layout::for_screen(1024, 768, 448, 128).unwrap();
        assert_eq!(max2.win_w % 4, 0);
        assert_eq!(max2.win_h % 4, 0);
        assert_eq!(max2.win_x % 4, 0);
        assert_eq!(max2.win_y % 4, 0);
        assert!(max2.win_w <= 448 && max2.win_h <= 128);
        assert!(max2.win_w >= 400 && max2.win_h >= 100);
        assert!(max2.win_x as u32 + max2.win_w <= 1024);
        assert!(max2.win_y as u32 + max2.win_h <= 768);

        assert!(Layout::for_screen(0, 0, 448, 128).is_none());

        let toast_640 = Layout::for_toast(640, 480, 640, 480, 260.0, 48.0).unwrap();
        assert_eq!(toast_640.win_w % 4, 0);
        assert_eq!(toast_640.win_h % 4, 0);
        assert_eq!(toast_640.win_x % 4, 0);
        assert_eq!(toast_640.win_y % 4, 0);
        assert!(toast_640.win_x as u32 + toast_640.win_w <= 640);
        assert!(toast_640.win_y as u32 + toast_640.win_h <= 480);

        let toast_legacy = Layout::for_toast(1024, 768, 448, 128, 300.0, 52.0).unwrap();
        assert!(toast_legacy.win_w <= 448 && toast_legacy.win_h <= 128);
        assert_eq!(toast_legacy.win_w % 4, 0);
        assert_eq!(toast_legacy.win_h % 4, 0);
        assert!(Layout::for_toast(0, 0, 448, 128, 260.0, 48.0).is_none());
    }

    #[test]
    fn renders_premultiplied_argb_with_distinct_states_and_clean_edges() {
        let layout = Layout::for_screen(640, 480, 448, 128).unwrap();
        let mut c_spk = Canvas::new(layout.win_w, layout.win_h);
        let mut c_mute = Canvas::new(layout.win_w, layout.win_h);
        let mut c_bt = Canvas::new(layout.win_w, layout.win_h);
        let mut c_hp = Canvas::new(layout.win_w, layout.win_h);

        render_volume_osd(&mut c_spk, &layout, VolumeOsd { step: 13, muted: false, output: OutputKind::Speaker });
        render_volume_osd(&mut c_mute, &layout, VolumeOsd { step: 13, muted: true, output: OutputKind::Speaker });
        render_volume_osd(&mut c_bt, &layout, VolumeOsd { step: 12, muted: false, output: OutputKind::Bluetooth });
        render_volume_osd(&mut c_hp, &layout, VolumeOsd { step: 11, muted: false, output: OutputKind::Headphone });

        // Top-left corner outside the rounded pill must remain fully transparent.
        assert_eq!(c_spk.px[0], 0);
        // Every pixel must obey premultiplied alpha invariant: r,g,b <= a.
        for &px in &c_spk.px {
            let a = (px >> 24) & 0xff;
            let r = (px >> 16) & 0xff;
            let g = (px >> 8) & 0xff;
            let b = px & 0xff;
            assert!(r <= a && g <= a && b <= a, "non-premultiplied pixel {px:#010x}");
        }
        // Center of pill must be visibly populated and distinct across states.
        let center_idx = (layout.win_h as usize / 2) * (layout.win_w as usize) + (layout.win_w as usize / 2);
        assert!((c_spk.px[center_idx] >> 24) > 200);
        assert_ne!(c_spk.px, c_mute.px);
        assert_ne!(c_spk.px, c_bt.px);
        assert_ne!(c_bt.px, c_hp.px);

        // Muted icon uses red (`#FF5D63`), so at least one icon pixel has strong red > blue.
        assert!(c_mute.px.iter().any(|&px| ((px >> 16) & 0xff) > 200 && (px & 0xff) < 120));
    }

    #[test]
    fn blit_scaled_shifted_fades_and_shifts_cleanly() {
        let layout = Layout::for_screen(640, 480, 448, 128).unwrap();
        let mut base = Canvas::new(layout.win_w, layout.win_h);
        render_volume_osd(&mut base, &layout, VolumeOsd { step: 10, muted: false, output: OutputKind::Speaker });

        let stride = 448 * 4;
        let mut dst = vec![0xffu8; (layout.win_h as usize) * stride];
        blit_scaled_shifted(&base, &mut dst, stride, 0, 0);
        assert!(dst[..layout.win_w as usize * 4].iter().all(|&b| b == 0));

        blit_scaled_shifted(&base, &mut dst, stride, 128, -4);
        let center_y = (layout.win_h as usize / 2) - 4;
        let center_off = center_y * stride + (layout.win_w as usize / 2) * 4;
        let alpha = dst[center_off + 3];
        assert!(alpha > 80 && alpha < 150, "expected ~50% faded alpha, got {alpha}");
    }

    #[test]
    fn animator_runs_fade_in_hold_fade_out_and_extends_on_repeat() {
        let t0 = Instant::now();
        let mut anim = Animator::new(t0);
        assert!(!anim.advance(t0, 6.0).visible);

        anim.trigger(t0);
        assert_eq!(anim.phase(), Phase::FadeIn);
        let f_mid = anim.advance(t0 + Duration::from_millis(45), 6.0);
        assert!(f_mid.visible && f_mid.alpha > 0 && f_mid.alpha < 255 && f_mid.offset_y < 0.0);

        let f_hold = anim.advance(t0 + FADE_IN, 6.0);
        assert_eq!(anim.phase(), Phase::Hold);
        assert!(f_hold.visible && f_hold.alpha == 255 && f_hold.offset_y == 0.0);

        // Key repeat halfway through hold resets the 1500 ms timer.
        let t_rep = t0 + FADE_IN + Duration::from_millis(1000);
        anim.trigger(t_rep);
        assert_eq!(anim.phase(), Phase::Hold);
        let still_holding = anim.advance(t_rep + Duration::from_millis(1000), 6.0);
        assert_eq!(anim.phase(), Phase::Hold);
        assert_eq!(still_holding.alpha, 255);

        // After HOLD elapses, transitions into FadeOut and then Idle.
        let t_out = t_rep + HOLD;
        let _ = anim.advance(t_out, 6.0);
        assert_eq!(anim.phase(), Phase::FadeOut);
        let f_fade = anim.advance(t_out + Duration::from_millis(130), 6.0);
        assert!(f_fade.visible && f_fade.alpha > 0 && f_fade.alpha < 255);
        let f_done = anim.advance(t_out + FADE_OUT, 6.0);
        assert_eq!(anim.phase(), Phase::Idle);
        assert!(!f_done.visible && f_done.alpha == 0);
    }
}
