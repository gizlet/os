//! QR codes for links the handheld cannot open itself, which a phone's camera can: a gizlet's
//! page on the web, where people like it and comment on it, and its developer's accounts.
//!
//! Each QR code is baked once into a tiny nearest-filtered (`TEXTURE_FILTER_POINT`) RGBA8
//! texture and drawn as a single 4-vertex quad inside a rounded white card (replacing
//! 1,200–2,200 per-run vertices with 4 vertices while keeping pixel-sharp module edges).

use qrcodegen::{QrCode, QrCodeEcc};
use rayui::ffi::{self, Color, Texture2D};
use rayui::paint::Painter;
use rayui::theme::rgb;
use std::cell::Cell;

/// The light margin around the modules, in modules, that readers need to find the code.
const QUIET: i32 = 3;

pub struct Qr {
    /// What it encodes.
    pub text: String,
    size: i32,
    /// Dark modules as runs along each row: row, first column, length.
    runs: Vec<(i32, i32, i32)>,
    /// Lazily uploaded point-filtered GPU texture covering the modules (excluding quiet zone).
    texture: Cell<Option<Texture2D>>,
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
        Some(Qr { text: text.to_string(), size, runs, texture: Cell::new(None) })
    }

    fn upload_texture(&self) -> Texture2D {
        if let Some(tex) = self.texture.get() {
            return tex;
        }
        let empty = Texture2D { id: 0, width: 0, height: 0, mipmaps: 0, format: 0 };
        if self.size <= 0 || !unsafe { ffi::IsWindowReady() } {
            return empty;
        }
        let dim = self.size as usize;
        let white = rgb(0xffffff);
        let ink = rgb(0x101114);
        let mut pixels = vec![white; dim * dim];
        for &(row, col, len) in &self.runs {
            let y = row as usize;
            let x0 = col as usize;
            let x1 = (col + len) as usize;
            for x in x0..x1 {
                pixels[y * dim + x] = ink;
            }
        }
        let image = ffi::Image {
            data: pixels.as_mut_ptr().cast(),
            width: self.size,
            height: self.size,
            mipmaps: 1,
            format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32,
        };
        let tex = unsafe {
            let tex = ffi::LoadTextureFromImage(image);
            if tex.id != 0 {
                ffi::SetTextureFilter(tex, ffi::TextureFilter::TEXTURE_FILTER_POINT as i32);
                ffi::SetTextureWrap(tex, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
            }
            tex
        };
        self.texture.set(Some(tex));
        tex
    }

    /// The code as a white square `side` wide at (x, y), its quiet zone included.
    pub fn draw(&self, p: &Painter, x: f32, y: f32, side: f32) {
        let total_modules = (self.size + QUIET * 2) as f32;
        let module = side / total_modules;
        p.rect(x, y, side, side, module * 1.5, rgb(0xffffff));
        let inset = QUIET as f32 * module;
        let inner = self.size as f32 * module;
        let tex = self.upload_texture();
        if tex.id != 0 {
            p.texture(tex, x + inset, y + inset, inner, inner, Color { r: 255, g: 255, b: 255, a: 255 });
            return;
        }
        let ink = rgb(0x101114);
        let (left, top) = (x + inset, y + inset);
        for &(row, col, len) in &self.runs {
            p.rect(left + col as f32 * module, top + row as f32 * module, len as f32 * module + 0.4, module + 0.4, 0.0, ink);
        }
    }
}

impl Drop for Qr {
    fn drop(&mut self) {
        if let Some(tex) = self.texture.get() {
            if tex.id != 0 && unsafe { ffi::IsWindowReady() } {
                unsafe { ffi::UnloadTexture(tex) };
            }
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
