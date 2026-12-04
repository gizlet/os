//! QR codes for links the handheld cannot open itself, which a phone's camera can: a gizlet's
//! page on the web, where people like it and comment on it, and its developer's accounts. Drawn
//! with the painter as runs of dark modules on a white square, so they need no texture.

use rayui::paint::Painter;
use rayui::theme::rgb;
use qrcodegen::{QrCode, QrCodeEcc};

/// The light margin around the modules, in modules, that readers need to find the code.
const QUIET: i32 = 3;

pub struct Qr {
    /// What it encodes.
    pub text: String,
    size: i32,
    /// Dark modules as runs along each row: row, first column, length.
    runs: Vec<(i32, i32, i32)>,
}

impl Qr {
    /// The code for `text`; None when it is too long for any QR code.
    pub fn new(text: &str) -> Option<Qr> {
        let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
        let size = code.size();
        let mut runs = Vec::new();
        for y in 0..size {
            let mut x = 0;
            while x < size {
                if !code.get_module(x, y) {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < size && code.get_module(x, y) {
                    x += 1;
                }
                runs.push((y, start, x - start));
            }
        }
        Some(Qr { text: text.to_string(), size, runs })
    }

    /// The code as a white square `side` wide at (x, y), its quiet zone included.
    pub fn draw(&self, p: &Painter, x: f32, y: f32, side: f32) {
        let module = side / (self.size + QUIET * 2) as f32;
        p.rect(x, y, side, side, module * 1.5, rgb(0xffffff));
        let ink = rgb(0x101114);
        let (left, top) = (x + QUIET as f32 * module, y + QUIET as f32 * module);
        for &(row, col, len) in &self.runs {
            // A hair larger than the modules, so runs that touch leave no seam between them.
            p.rect(left + col as f32 * module, top + row as f32 * module, len as f32 * module + 0.4, module + 0.4, 0.0, ink);
        }
    }
}

/// The QR code for `text`, made again only when the text changes.
pub fn cached<'a>(cache: &'a mut Option<Qr>, text: &str) -> Option<&'a Qr> {
    if cache.as_ref().is_none_or(|q| q.text != text) {
        *cache = Qr::new(text);
    }
    cache.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_becomes_runs_of_dark_modules() {
        let url = "https://gizlet.io/github.com/fixture-org/rocket-snail";
        let q = Qr::new(url).unwrap();
        assert!(q.size >= 21 && (q.size - 17) % 4 == 0, "a QR version's size, not {}", q.size);
        assert!(q.runs.iter().all(|&(row, col, len)| row < q.size && col + len <= q.size && len > 0));
        // The finder pattern at the top left: a run of seven dark modules.
        assert!(q.runs.contains(&(0, 0, 7)));
        let mut cache = None;
        assert!(std::ptr::eq(cached(&mut cache, url).unwrap(), cached(&mut cache, url).unwrap()));
        assert_eq!(cached(&mut cache, "https://x.com/o").unwrap().text, "https://x.com/o");
    }
}
