//! The test page Settings prints: the printer and paper it was sent with, a
//! frame 10 mm inside the edge, color and gray bars, a photo-like image and
//! fine lines, so a glance shows what the printer can do.

use super::media::Media;
use super::pdf::{Canvas, Pdf};

pub struct Details {
    pub printer: String,
    pub uri: String,
    pub media: Media,
}

const MM: f32 = 72.0 / 25.4;
const INK: (u8, u8, u8) = (34, 34, 38);
const ACCENT: (u8, u8, u8) = (200, 85, 61);

/// A smooth hue sweep over a gray ramp, as the image on the page.
fn sweep(width: u32, height: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        let light = 1.0 - y as f32 / (height - 1) as f32;
        for x in 0..width {
            let hue = x as f32 / width as f32 * 6.0;
            let f = hue.fract();
            let (r, g, b) = match hue as u32 {
                0 => (1.0, f, 0.0),
                1 => (1.0 - f, 1.0, 0.0),
                2 => (0.0, 1.0, f),
                3 => (0.0, 1.0 - f, 1.0),
                4 => (f, 0.0, 1.0),
                _ => (1.0, 0.0, 1.0 - f),
            };
            let mix = |c: f32| ((c * light + (1.0 - light) * 0.5 * (1.0 - light)) * 255.0).round().clamp(0.0, 255.0) as u8;
            rgb.extend_from_slice(&[mix(r), mix(g), mix(b)]);
        }
    }
    rgb
}

pub fn build(details: &Details) -> Vec<u8> {
    let (w, h) = details.media.size;
    let mut pdf = Pdf::new();
    let image = pdf.add_image(240, 60, &sweep(240, 60));
    let mut page = Canvas::new(w, h);
    let margin = 10.0 * MM;
    // The frame and corner marks: all four sides should print.
    page.stroke_color(INK);
    page.line_width(0.75);
    page.stroke_rect(margin, margin, w - 2.0 * margin, h - 2.0 * margin);
    for (x, y) in [(margin, margin), (w - margin, margin), (margin, h - margin), (w - margin, h - margin)] {
        page.stroke_circle(x, y, 3.0 * MM);
    }
    let left = margin + 8.0 * MM;
    let right = w - margin - 8.0 * MM;
    let width = right - left;
    let scale = (w / 595.0).min(h / 842.0).max(0.5);
    let mut y = h - margin - 18.0 * MM * scale;
    page.fill_color(ACCENT);
    page.fill_circle(left + 5.0 * scale, y + 7.0 * scale, 7.0 * scale);
    page.fill_color(INK);
    page.text(left + 18.0 * scale, y, 22.0 * scale, true, "Gizlet OS test page");
    y -= 22.0 * scale;
    page.text(left, y, 10.0 * scale, false, "If you can read this, your handheld can print to this printer.");
    y -= 26.0 * scale;
    let rows = [
        ("Printer", details.printer.as_str()),
        ("Address", details.uri.as_str()),
        ("Paper", details.media.label_en),
    ];
    for (label, value) in rows {
        page.text(left, y, 10.0 * scale, true, label);
        page.text(left + 60.0 * scale, y, 10.0 * scale, false, value);
        y -= 15.0 * scale;
    }
    // Color bars: the process inks, then the screen's primaries and black.
    y -= 12.0 * scale;
    let colors = [(0, 174, 239), (236, 0, 140), (255, 242, 0), (237, 28, 36), (0, 166, 81), (46, 49, 146), (0, 0, 0)];
    let bar = width / colors.len() as f32;
    let bar_h = 22.0 * scale;
    for (i, rgb) in colors.iter().enumerate() {
        page.fill_color(*rgb);
        page.fill_rect(left + i as f32 * bar, y - bar_h, bar, bar_h);
    }
    y -= bar_h + 10.0 * scale;
    // An eleven-step gray ramp.
    for i in 0..11 {
        let level = 255 - (i * 255 / 10) as u8;
        page.fill_color((level, level, level));
        page.fill_rect(left + i as f32 * width / 11.0, y - bar_h, width / 11.0, bar_h);
    }
    page.stroke_color(INK);
    page.line_width(0.5);
    page.stroke_rect(left, y - bar_h, width, bar_h);
    y -= bar_h + 12.0 * scale;
    let image_h = width / 4.0;
    page.image(image, left, y - image_h, width, image_h);
    y -= image_h + 14.0 * scale;
    // Hairlines getting thicker, then a dashed line.
    page.stroke_color(INK);
    for i in 0..6 {
        page.line_width(0.25 * (i + 1) as f32);
        let x = left + i as f32 * width / 6.0;
        page.line(x + 4.0, y, x + width / 6.0 - 4.0, y - 18.0 * scale);
    }
    y -= 26.0 * scale;
    page.line_width(0.75);
    page.dashed_line(left, y, right, y, 4.0, 3.0);
    y -= 18.0 * scale;
    page.fill_color(INK);
    page.text(left, y, 8.0 * scale, false, "The frame lies 10 mm inside the paper's edge. Its four corner circles should all print.");
    page.fill_color((120, 120, 128));
    page.text_center(w / 2.0, margin + 6.0 * MM, 8.0 * scale, false, "gizlet.io");
    pdf.add_page(page);
    pdf.finish("Gizlet OS test page")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::media::MEDIA;

    #[test]
    fn the_test_page_fits_every_paper() {
        for media in MEDIA {
            let data = build(&Details { printer: "Office".into(), uri: "ipp://office.local:631/ipp/print".into(), media });
            assert!(data.starts_with(b"%PDF-1.4"));
            let text = String::from_utf8_lossy(&data);
            assert!(text.contains(&format!("/MediaBox [0 0 {} {}]", fmt(media.size.0), fmt(media.size.1))), "{}", media.pwg);
        }
    }

    fn fmt(v: f32) -> String {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}
