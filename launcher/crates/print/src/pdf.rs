//! A small PDF writer: vector shapes, text in the standard Helvetica faces
//! and RGB images, enough for test pages.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::fmt::Write as _;
use std::io::Write as _;

/// An image added to the document, to draw on any page.
#[derive(Clone, Copy, Debug)]
pub struct Image(usize);

#[derive(Default)]
pub struct Pdf {
    /// Object bodies; object N is at index N - 1. 1 is the catalog, 2 the page tree, 3 and 4 the fonts.
    objects: Vec<Vec<u8>>,
    pages: Vec<usize>,
    images: Vec<usize>,
}

/// One page's drawing, in points from the bottom left.
pub struct Canvas {
    pub width: f32,
    pub height: f32,
    ops: String,
}

impl Canvas {
    pub fn new(width: f32, height: f32) -> Canvas {
        Canvas { width, height, ops: String::new() }
    }

    pub fn fill_color(&mut self, rgb: (u8, u8, u8)) {
        let _ = writeln!(self.ops, "{} {} {} rg", c(rgb.0), c(rgb.1), c(rgb.2));
    }

    pub fn stroke_color(&mut self, rgb: (u8, u8, u8)) {
        let _ = writeln!(self.ops, "{} {} {} RG", c(rgb.0), c(rgb.1), c(rgb.2));
    }

    pub fn line_width(&mut self, width: f32) {
        let _ = writeln!(self.ops, "{} w", n(width));
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let _ = writeln!(self.ops, "{} {} {} {} re f", n(x), n(y), n(w), n(h));
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let _ = writeln!(self.ops, "{} {} {} {} re S", n(x), n(y), n(w), n(h));
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        let _ = writeln!(self.ops, "{} {} m {} {} l S", n(x1), n(y1), n(x2), n(y2));
    }

    /// A dashed line, `on` points drawn and `off` left out.
    pub fn dashed_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, on: f32, off: f32) {
        let _ = writeln!(self.ops, "q [{} {}] 0 d {} {} m {} {} l S Q", n(on), n(off), n(x1), n(y1), n(x2), n(y2));
    }

    fn circle_path(&mut self, cx: f32, cy: f32, r: f32) {
        let k = r * 0.552_284_8;
        let _ = writeln!(self.ops, "{} {} m", n(cx + r), n(cy));
        for (x1, y1, x2, y2, x3, y3) in [
            (cx + r, cy + k, cx + k, cy + r, cx, cy + r),
            (cx - k, cy + r, cx - r, cy + k, cx - r, cy),
            (cx - r, cy - k, cx - k, cy - r, cx, cy - r),
            (cx + k, cy - r, cx + r, cy - k, cx + r, cy),
        ] {
            let _ = writeln!(self.ops, "{} {} {} {} {} {} c", n(x1), n(y1), n(x2), n(y2), n(x3), n(y3));
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.circle_path(cx, cy, r);
        self.ops.push_str("f\n");
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.circle_path(cx, cy, r);
        self.ops.push_str("S\n");
    }

    /// Text with its baseline starting at `(x, y)`. Characters outside Latin-1 print as `?`.
    pub fn text(&mut self, x: f32, y: f32, size: f32, bold: bool, text: &str) {
        let font = if bold { "F2" } else { "F1" };
        let _ = writeln!(self.ops, "BT /{font} {} Tf {} {} Td ({}) Tj ET", n(size), n(x), n(y), escape(text));
    }

    /// Text centered on `cx`.
    pub fn text_center(&mut self, cx: f32, y: f32, size: f32, bold: bool, text: &str) {
        self.text(cx - text_width(text, size, bold) / 2.0, y, size, bold, text);
    }

    pub fn image(&mut self, image: Image, x: f32, y: f32, w: f32, h: f32) {
        let _ = writeln!(self.ops, "q {} 0 0 {} {} {} cm /Im{} Do Q", n(w), n(h), n(x), n(y), image.0);
    }
}

fn c(v: u8) -> String {
    n(v as f32 / 255.0)
}

fn n(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            ' '..='~' => out.push(ch),
            '\u{a0}'..='\u{ff}' => {
                let _ = write!(out, "\\{:03o}", ch as u32);
            }
            _ => out.push('?'),
        }
    }
    out
}

/// Helvetica's advance widths, in thousandths of the size, for ASCII 32 to 126.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556,
    278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667,
    611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833,
    556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// The width of `text` in points. Bold is about 6% wider than regular.
pub fn text_width(text: &str, size: f32, bold: bool) -> f32 {
    let units: u32 = text.chars().map(|ch| if (' '..='~').contains(&ch) { HELVETICA[ch as usize - 32] as u32 } else { 556 }).sum();
    units as f32 * size / 1000.0 * if bold { 1.06 } else { 1.0 }
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).expect("writing to memory");
    encoder.finish().expect("writing to memory")
}

impl Pdf {
    pub fn new() -> Pdf {
        let mut pdf = Pdf { objects: vec![Vec::new(); 4], pages: Vec::new(), images: Vec::new() };
        pdf.objects[2] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec();
        pdf.objects[3] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".to_vec();
        pdf
    }

    fn add_object(&mut self, body: Vec<u8>) -> usize {
        self.objects.push(body);
        self.objects.len()
    }

    fn stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
        let mut body = format!("<< {dictionary} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        body
    }

    /// Adds an image of `width` by `height` pixels, three bytes a pixel, top row first.
    pub fn add_image(&mut self, width: u32, height: u32, rgb: &[u8]) -> Image {
        assert_eq!(rgb.len(), (width * height * 3) as usize, "RGB image size");
        let dictionary = format!("/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode");
        let object = self.add_object(Pdf::stream(&dictionary, &deflate(rgb)));
        self.images.push(object);
        Image(self.images.len() - 1)
    }

    pub fn add_page(&mut self, canvas: Canvas) {
        let content = self.add_object(Pdf::stream("/Filter /FlateDecode", &deflate(canvas.ops.as_bytes())));
        let images: String = self.images.iter().enumerate().map(|(i, object)| format!("/Im{i} {object} 0 R ")).collect();
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents {content} 0 R /Resources << /Font << /F1 3 0 R /F2 4 0 R >> /XObject << {images}>> >> >>",
            n(canvas.width),
            n(canvas.height)
        );
        let page = self.add_object(page.into_bytes());
        self.pages.push(page);
    }

    pub fn finish(mut self, title: &str) -> Vec<u8> {
        self.objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
        let kids: String = self.pages.iter().map(|p| format!("{p} 0 R ")).collect();
        self.objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", self.pages.len()).into_bytes();
        let info = self.add_object(format!("<< /Title ({}) /Producer (Gizlet OS) >>", escape(title)).into_bytes());
        let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", self.objects.len() + 1).as_bytes());
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info {info} 0 R >>\nstartxref\n{xref}\n%%EOF\n", self.objects.len() + 1).as_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_has_a_valid_cross_reference_table() {
        let mut pdf = Pdf::new();
        let image = pdf.add_image(2, 1, &[255, 0, 0, 0, 0, 255]);
        let mut canvas = Canvas::new(595.28, 841.89);
        canvas.text(72.0, 770.0, 12.0, false, "Price (1) \\ caf\u{e9} \u{4e2d}");
        canvas.fill_circle(100.0, 100.0, 20.0);
        canvas.image(image, 72.0, 72.0, 100.0, 50.0);
        pdf.add_page(canvas);
        let data = pdf.finish("Test");
        assert!(data.starts_with(b"%PDF-1.4"));
        assert!(data.ends_with(b"%%EOF\n"));
        let find = |needle: &[u8]| data.windows(needle.len()).rposition(|w| w == needle).unwrap();
        let tail = String::from_utf8(data[find(b"startxref\n")..].to_vec()).unwrap();
        let startxref: usize = tail.lines().nth(1).unwrap().parse().unwrap();
        let table = String::from_utf8(data[startxref..].to_vec()).unwrap();
        // Catalog, pages, two fonts, the image, the content, the page and the info.
        assert!(table.starts_with("xref\n0 9\n"));
        for (index, line) in table.lines().skip(3).take(8).enumerate() {
            let offset: usize = line[..10].parse().unwrap();
            assert!(data[offset..].starts_with(format!("{} 0 obj", index + 1).as_bytes()), "object {}", index + 1);
        }
        assert_eq!(escape("Price (1) \\ caf\u{e9} \u{4e2d}"), "Price \\(1\\) \\\\ caf\\351 ?");
        assert_eq!(n(0.5), "0.5");
        assert_eq!(n(12.0), "12");
        assert!((text_width("Gizlet", 10.0, false) - 25.56).abs() < 0.01);
    }
}
