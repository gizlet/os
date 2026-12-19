//! Full-screen LCD / IPS diagnostic patterns (`Page::DisplayTest`).
//!
//! Draws edge-aligned pixel geometry directly in physical framebuffer pixels
//! (`GetScreenWidth × GetScreenHeight`) so both 640×480 and 1024×768 panels
//! render crisp 1px lines and seamless test bars without logical-zoom scaling.

use crate::app::{App, DisplayPattern};
use crate::i18n::T;
use rayui::ffi::{self, Color};
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};

/// Step size in physical pixels between interior grid lines (divides both 640×480 and 1024×768 evenly).
pub const GRID_STEP_PX: i32 = 32;

/// Native integer screen rectangle `(x, y, w, h)` with RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub color: (u8, u8, u8),
}

/// Computes 16 evenly tiled full-height grayscale bars spanning `[0, width)`.
pub fn grayscale_16_rects(width: i32, height: i32) -> Vec<PixelRect> {
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    const LEVELS: i32 = 16;
    (0..LEVELS)
        .map(|i| {
            let x0 = (i * width) / LEVELS;
            let x1 = ((i + 1) * width) / LEVELS;
            let luma = ((i * 255) / (LEVELS - 1)) as u8;
            PixelRect {
                x: x0,
                y: 0,
                w: (x1 - x0).max(0),
                h: height,
                color: (luma, luma, luma),
            }
        })
        .filter(|r| r.w > 0)
        .collect()
}

/// Computes 8 SMPTE/EBU vertical color bars spanning `[0, width)`.
pub fn color_bar_rects(width: i32, height: i32) -> Vec<PixelRect> {
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    const BARS: &[(u8, u8, u8)] = &[
        (255, 255, 255), // White
        (255, 255, 0),   // Yellow
        (0, 255, 255),   // Cyan
        (0, 255, 0),     // Green
        (255, 0, 255),   // Magenta
        (255, 0, 0),     // Red
        (0, 0, 255),     // Blue
        (0, 0, 0),       // Black
    ];
    let n = BARS.len() as i32;
    BARS.iter()
        .enumerate()
        .filter_map(|(idx, &color)| {
            let i = idx as i32;
            let x0 = (i * width) / n;
            let x1 = ((i + 1) * width) / n;
            let w = x1 - x0;
            (w > 0).then_some(PixelRect {
                x: x0,
                y: 0,
                w,
                h: height,
                color,
            })
        })
        .collect()
}

/// Computes exact 1px grid rectangles with a 1px white outer perimeter and cyan center crosshair.
pub fn pixel_grid_rects(width: i32, height: i32, step: i32) -> Vec<PixelRect> {
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    let step = step.max(2);
    let mut rects = Vec::new();

    // Subtle dark-gray interior grid lines first so crosshair and outer 1px border sit cleanly on top.
    let grid_color = (72, 72, 72);
    let mut x = step;
    while x < width - 1 {
        rects.push(PixelRect {
            x,
            y: 0,
            w: 1,
            h: height,
            color: grid_color,
        });
        x += step;
    }
    let mut y = step;
    while y < height - 1 {
        rects.push(PixelRect {
            x: 0,
            y,
            w: width,
            h: 1,
            color: grid_color,
        });
        y += step;
    }

    // Center crosshair lines at exact midpoint.
    let mid_color = (0, 200, 255);
    rects.push(PixelRect {
        x: width / 2,
        y: 0,
        w: 1,
        h: height,
        color: mid_color,
    });
    rects.push(PixelRect {
        x: 0,
        y: height / 2,
        w: width,
        h: 1,
        color: mid_color,
    });

    // Crisp 1px outer perimeter border aligned to every panel edge.
    let border = (255, 255, 255);
    rects.push(PixelRect {
        x: 0,
        y: 0,
        w: width,
        h: 1,
        color: border,
    });
    rects.push(PixelRect {
        x: 0,
        y: height - 1,
        w: width,
        h: 1,
        color: border,
    });
    rects.push(PixelRect {
        x: 0,
        y: 0,
        w: 1,
        h: height,
        color: border,
    });
    rects.push(PixelRect {
        x: width - 1,
        y: 0,
        w: 1,
        h: height,
        color: border,
    });

    rects
}

fn fill_pixel_rect(r: PixelRect) {
    let color = Color {
        r: r.color.0,
        g: r.color.1,
        b: r.color.2,
        a: 255,
    };
    unsafe { ffi::DrawRectangle(r.x, r.y, r.w, r.h, color) };
}

fn native_screen_size(p: &Painter) -> (i32, i32) {
    let (sw, sh) = unsafe { (ffi::GetScreenWidth(), ffi::GetScreenHeight()) };
    if sw > 0 && sh > 0 {
        (sw, sh)
    } else {
        (
            (p.w * p.scale).round().max(1.0) as i32,
            (p.h * p.scale).round().max(1.0) as i32,
        )
    }
}

/// Renders the active full-screen display test pattern and optional diagnostic HUD.
pub fn draw(p: &mut Painter, app: &App, frame_dt: f32) {
    let (sw, sh) = native_screen_size(p);
    let pat = app.display_test.pattern;

    match pat {
        DisplayPattern::Red => fill_pixel_rect(PixelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
            color: (255, 0, 0),
        }),
        DisplayPattern::Green => fill_pixel_rect(PixelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
            color: (0, 255, 0),
        }),
        DisplayPattern::Blue => fill_pixel_rect(PixelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
            color: (0, 0, 255),
        }),
        DisplayPattern::White => fill_pixel_rect(PixelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
            color: (255, 255, 255),
        }),
        DisplayPattern::DarkGray => fill_pixel_rect(PixelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
            color: (38, 38, 38),
        }),
        DisplayPattern::MidGray => fill_pixel_rect(PixelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
            color: (128, 128, 128),
        }),
        DisplayPattern::Black | DisplayPattern::PixelGrid => {
            fill_pixel_rect(PixelRect {
                x: 0,
                y: 0,
                w: sw,
                h: sh,
                color: (0, 0, 0),
            });
            if pat == DisplayPattern::PixelGrid {
                for r in pixel_grid_rects(sw, sh, GRID_STEP_PX) {
                    fill_pixel_rect(r);
                }
            }
        }
        DisplayPattern::Grayscale16 => {
            for r in grayscale_16_rects(sw, sh) {
                fill_pixel_rect(r);
            }
        }
        DisplayPattern::ColorBars => {
            for r in color_bar_rects(sw, sh) {
                fill_pixel_rect(r);
            }
        }
    }

    if !app.display_test.show_hud {
        return;
    }

    let fps = unsafe { ffi::GetFPS() };
    let raw_dt = unsafe { ffi::GetFrameTime() };
    let ms = if raw_dt > 0.0 { raw_dt } else { frame_dt } * 1000.0;
    let idx = pat.index() + 1;
    let total = DisplayPattern::ALL.len();
    let bright = match app.snapshot.as_ref().map(|s| &s.brightness) {
        Some(Ok(v)) => format!("{}%", (v * 100.0).round() as i32),
        _ => "--".to_string(),
    };

    let title_raw = format!(
        "{idx}/{total} · {}   ·   {sw}×{sh}   ·   {fps} FPS ({ms:.1} ms)   ·   {} {bright}",
        app.t(pat.label()),
        app.t(T::DisplayTestHudBrightness),
    );
    let hints_raw = format!(
        "{}   ·   {}   ·   {}   ·   {}",
        app.t(T::DisplayTestHintPattern),
        app.t(T::DisplayTestHintBrightness),
        app.t(T::DisplayTestHintHud),
        app.t(T::DisplayTestHintBack),
    );

    // High-contrast floating card that grows to fit long pattern titles and stays within margins.
    let max_card_w = (p.w - 40.0).max(200.0);
    let min_card_w = 560.0_f32.min(max_card_w);
    let content_w = p
        .measure(&title_raw, 20.0, Weight::Display)
        .max(p.measure(&hints_raw, 16.0, Weight::Regular));
    let card_w = (content_w + 36.0).clamp(min_card_w, max_card_w);
    let card_h = 88.0;
    let cx = (p.w - card_w) * 0.5;
    let cy = p.h - card_h - 24.0;

    p.rect(cx, cy, card_w, card_h, 14.0, alpha(rgb(0x0b0f16), 0.88));
    p.outline(
        cx,
        cy,
        card_w,
        card_h,
        14.0,
        1.5,
        alpha(rgb(0xffffff), 0.28),
    );

    let inner_w = (card_w - 36.0).max(80.0);
    let title = p.fit(&title_raw, inner_w, 20.0, Weight::Display);
    p.text_mid(
        &title,
        cx + 18.0,
        cy + 29.0,
        20.0,
        Weight::Display,
        rgb(0xf4f7fb),
    );

    let hints = p.fit(&hints_raw, inner_w, 16.0, Weight::Regular);
    p.text_mid(
        &hints,
        cx + 18.0,
        cy + 61.0,
        16.0,
        Weight::Regular,
        alpha(rgb(0xd0d8e4), 0.88),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_full_span(rects: &[PixelRect], width: i32, height: i32) {
        assert!(!rects.is_empty());
        assert_eq!(rects.first().unwrap().x, 0);
        let mut cursor = 0;
        for r in rects {
            assert_eq!(r.x, cursor);
            assert_eq!(r.y, 0);
            assert_eq!(r.h, height);
            cursor += r.w;
        }
        assert_eq!(cursor, width);
    }

    #[test]
    fn grayscale_and_color_bars_span_r36_and_max2_widths_without_gaps() {
        for &(w, h) in &[(640, 480), (1024, 768)] {
            let grays = grayscale_16_rects(w, h);
            assert_eq!(grays.len(), 16);
            assert_eq!(grays[0].color, (0, 0, 0));
            assert_eq!(grays[15].color, (255, 255, 255));
            assert_full_span(&grays, w, h);

            let bars = color_bar_rects(w, h);
            assert_eq!(bars.len(), 8);
            assert_eq!(bars[0].color, (255, 255, 255));
            assert_eq!(bars[7].color, (0, 0, 0));
            assert_full_span(&bars, w, h);
        }
    }

    #[test]
    fn pixel_grid_aligns_outer_1px_borders_on_640x480_and_1024x768() {
        for &(w, h) in &[(640, 480), (1024, 768)] {
            let rects = pixel_grid_rects(w, h, GRID_STEP_PX);
            assert!(rects.contains(&PixelRect {
                x: 0,
                y: 0,
                w,
                h: 1,
                color: (255, 255, 255),
            }));
            assert!(rects.contains(&PixelRect {
                x: 0,
                y: h - 1,
                w,
                h: 1,
                color: (255, 255, 255),
            }));
            assert!(rects.contains(&PixelRect {
                x: 0,
                y: 0,
                w: 1,
                h,
                color: (255, 255, 255),
            }));
            assert!(rects.contains(&PixelRect {
                x: w - 1,
                y: 0,
                w: 1,
                h,
                color: (255, 255, 255),
            }));
            assert!(rects.contains(&PixelRect {
                x: w / 2,
                y: 0,
                w: 1,
                h,
                color: (0, 200, 255),
            }));
            assert!(rects.contains(&PixelRect {
                x: 0,
                y: h / 2,
                w,
                h: 1,
                color: (0, 200, 255),
            }));
            // No rectangle spills outside the physical panel bounds.
            assert!(rects
                .iter()
                .all(|r| r.x >= 0 && r.y >= 0 && r.x + r.w <= w && r.y + r.h <= h));
        }
    }
}
