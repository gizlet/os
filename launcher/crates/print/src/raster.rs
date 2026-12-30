//! Raster streams for printers that do not read PDF: PWG Raster (PWG
//! 5102.4), which IPP Everywhere printers read, and Apple Raster (URF),
//! which AirPrint printers read. Both compress each line the same way.

use std::io::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pwg,
    Urf,
}

/// 8 bits a color: sGray or sRGB, the color spaces both formats require.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    Gray,
    Rgb,
}

impl ColorSpace {
    pub fn bytes(self) -> usize {
        match self {
            ColorSpace::Gray => 1,
            ColorSpace::Rgb => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub width: u32,
    pub height: u32,
    pub dpi: (u32, u32),
    pub color: ColorSpace,
    /// The media size in points.
    pub size_pt: (u32, u32),
    /// The PWG media name, such as `iso_a4_210x297mm`, when known.
    pub media_name: String,
    pub media_type: String,
    pub duplex: bool,
    pub tumble: bool,
    /// 3 draft, 4 normal, 5 high, 0 the printer's default.
    pub quality: u32,
    /// -1 where the image is mirrored across or along the feed, as a back side may need.
    pub cross_feed: i32,
    pub feed: i32,
    /// Pages in the whole stream.
    pub total_pages: u32,
}

impl Page {
    pub fn bytes_per_line(&self) -> usize {
        self.width as usize * self.color.bytes()
    }
}

pub struct Writer<W: Write> {
    out: W,
    format: Format,
    /// Bytes a pixel, rows left on the page, and the line held for repeats.
    pixel: usize,
    line_bytes: usize,
    rows_left: u32,
    held: Vec<u8>,
    repeats: usize,
    packed: Vec<u8>,
}

impl<W: Write> Writer<W> {
    /// Starts a stream of `pages` pages.
    pub fn new(mut out: W, format: Format, pages: u32) -> io::Result<Writer<W>> {
        match format {
            Format::Pwg => out.write_all(b"RaS2")?,
            Format::Urf => {
                out.write_all(b"UNIRAST\0")?;
                out.write_all(&pages.to_be_bytes())?;
            }
        }
        Ok(Writer { out, format, pixel: 1, line_bytes: 0, rows_left: 0, held: Vec::new(), repeats: 0, packed: Vec::new() })
    }

    pub fn start_page(&mut self, page: &Page) -> io::Result<()> {
        if self.rows_left != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the previous page is incomplete"));
        }
        match self.format {
            Format::Pwg => self.out.write_all(&pwg_header(page))?,
            Format::Urf => self.out.write_all(&urf_header(page))?,
        }
        self.pixel = page.color.bytes();
        self.line_bytes = page.bytes_per_line();
        self.rows_left = page.height;
        self.held.clear();
        self.repeats = 0;
        Ok(())
    }

    /// Adds the next line of the page, `width` pixels of the page's color space.
    pub fn write_row(&mut self, row: &[u8]) -> io::Result<()> {
        if row.len() != self.line_bytes || self.rows_left == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unexpected raster line"));
        }
        self.rows_left -= 1;
        if self.repeats > 0 && self.repeats < 256 && self.held == row {
            self.repeats += 1;
        } else {
            self.flush_line()?;
            self.held.clear();
            self.held.extend_from_slice(row);
            self.repeats = 1;
        }
        if self.rows_left == 0 {
            self.flush_line()?;
        }
        Ok(())
    }

    fn flush_line(&mut self) -> io::Result<()> {
        if self.repeats == 0 {
            return Ok(());
        }
        self.packed.clear();
        self.packed.push((self.repeats - 1) as u8);
        pack_line(&self.held, self.pixel, &mut self.packed);
        self.repeats = 0;
        self.out.write_all(&self.packed)
    }

    pub fn finish(mut self) -> io::Result<W> {
        if self.rows_left != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the last page is incomplete"));
        }
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Packs one line: runs of up to 128 equal pixels as a count and the pixel,
/// and up to 128 differing pixels as a negative count and the pixels.
fn pack_line(line: &[u8], pixel: usize, out: &mut Vec<u8>) {
    let count = line.len() / pixel;
    let px = |i: usize| &line[i * pixel..(i + 1) * pixel];
    let mut i = 0;
    while i < count {
        let mut j = i + 1;
        while j < count && j - i < 128 && px(j) == px(i) {
            j += 1;
        }
        if j - i >= 2 {
            out.push((j - i - 1) as u8);
            out.extend_from_slice(px(i));
            i = j;
            continue;
        }
        let mut k = i + 1;
        while k < count && k - i < 128 && !(k + 1 < count && px(k) == px(k + 1)) {
            k += 1;
        }
        if k - i == 1 {
            out.push(0);
        } else {
            out.push((257 - (k - i)) as u8);
        }
        out.extend_from_slice(&line[i * pixel..k * pixel]);
        i = k;
    }
}

fn put_u32(header: &mut [u8], at: usize, value: u32) {
    header[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn put_str(header: &mut [u8], at: usize, value: &str) {
    let bytes = &value.as_bytes()[..value.len().min(63)];
    header[at..at + bytes.len()].copy_from_slice(bytes);
}

/// The 1796-byte page header, laid out as CUPS's cups_page_header2_t.
fn pwg_header(page: &Page) -> [u8; 1796] {
    let mut h = [0u8; 1796];
    put_str(&mut h, 0, "PwgRaster");
    put_str(&mut h, 128, &page.media_type);
    put_u32(&mut h, 272, page.duplex as u32);
    put_u32(&mut h, 276, page.dpi.0);
    put_u32(&mut h, 280, page.dpi.1);
    put_u32(&mut h, 340, 1);
    put_u32(&mut h, 352, page.size_pt.0);
    put_u32(&mut h, 356, page.size_pt.1);
    put_u32(&mut h, 368, (page.duplex && page.tumble) as u32);
    put_u32(&mut h, 372, page.width);
    put_u32(&mut h, 376, page.height);
    put_u32(&mut h, 384, 8);
    put_u32(&mut h, 388, 8 * page.color.bytes() as u32);
    put_u32(&mut h, 392, page.bytes_per_line() as u32);
    put_u32(&mut h, 400, match page.color {
        ColorSpace::Gray => 18,
        ColorSpace::Rgb => 19,
    });
    put_u32(&mut h, 420, page.color.bytes() as u32);
    // cupsInteger: TotalPageCount, CrossFeedTransform, FeedTransform, the
    // image box, AlternatePrimary and PrintQuality.
    let integers = 452;
    put_u32(&mut h, integers, page.total_pages);
    put_u32(&mut h, integers + 4, page.cross_feed as u32);
    put_u32(&mut h, integers + 8, page.feed as u32);
    put_u32(&mut h, integers + 20, page.width);
    put_u32(&mut h, integers + 24, page.height);
    put_u32(&mut h, integers + 28, 0x00FF_FFFF);
    put_u32(&mut h, integers + 32, page.quality);
    put_str(&mut h, 1732, &page.media_name);
    h
}

fn urf_header(page: &Page) -> [u8; 32] {
    let mut h = [0u8; 32];
    h[0] = 8 * page.color.bytes() as u8;
    h[1] = match page.color {
        ColorSpace::Gray => 0,
        ColorSpace::Rgb => 1,
    };
    h[2] = match (page.duplex, page.tumble) {
        (false, _) => 1,
        (true, true) => 2,
        (true, false) => 3,
    };
    h[3] = if (3..=5).contains(&page.quality) { page.quality as u8 } else { 4 };
    put_u32(&mut h, 12, page.width);
    put_u32(&mut h, 16, page.height);
    put_u32(&mut h, 20, page.dpi.0);
    h
}

/// Reads a stream back into its pages' headers and pixels, to check a writer.
#[cfg(test)]
pub fn decode(data: &[u8]) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let urf = data.starts_with(b"UNIRAST\0");
    let mut at = if urf { 12 } else { 4 };
    let mut pages = Vec::new();
    let u32_at = |data: &[u8], at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
    while at < data.len() {
        let header_len = if urf { 32 } else { 1796 };
        let header = data[at..at + header_len].to_vec();
        at += header_len;
        let (width, height, pixel) = if urf {
            (u32_at(&header, 12) as usize, u32_at(&header, 16) as usize, header[0] as usize / 8)
        } else {
            (u32_at(&header, 372) as usize, u32_at(&header, 376) as usize, u32_at(&header, 388) as usize / 8)
        };
        let mut rows = Vec::new();
        while rows.len() < height {
            let repeat = data[at] as usize + 1;
            at += 1;
            let mut line = Vec::new();
            while line.len() < width * pixel {
                let n = data[at];
                at += 1;
                if n < 128 {
                    for _ in 0..=n {
                        line.extend_from_slice(&data[at..at + pixel]);
                    }
                    at += pixel;
                } else {
                    let count = 257 - n as usize;
                    line.extend_from_slice(&data[at..at + count * pixel]);
                    at += count * pixel;
                }
            }
            assert_eq!(line.len(), width * pixel, "a run crosses the line's end");
            for _ in 0..repeat {
                rows.push(line.clone());
            }
        }
        assert_eq!(rows.len(), height, "repeated lines cross the page's end");
        pages.push((header, rows));
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: u32, height: u32, color: ColorSpace) -> Page {
        Page {
            width,
            height,
            dpi: (300, 300),
            color,
            size_pt: (595, 842),
            media_name: "iso_a4_210x297mm".into(),
            media_type: String::new(),
            duplex: false,
            tumble: false,
            quality: 0,
            cross_feed: 1,
            feed: 1,
            total_pages: 2,
        }
    }

    /// Lines of every kind: blank, repeated, random and mixed runs.
    fn rows(width: usize, height: usize, pixel: usize) -> Vec<Vec<u8>> {
        let mut seed = 7u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        (0..height)
            .map(|y| match y % 7 {
                0 | 1 => vec![255; width * pixel],
                2 => (0..width * pixel).map(|_| random()).collect(),
                3 => (0..width * pixel).map(|x| ((x / pixel / 3) % 2 * 200) as u8).collect(),
                _ => (0..width * pixel).map(|x| if (x / pixel) % 130 < 129 { (y as u8).wrapping_mul(9) } else { random() }).collect(),
            })
            .collect()
    }

    #[test]
    fn both_formats_decode_to_the_pixels_written() {
        for format in [Format::Pwg, Format::Urf] {
            for color in [ColorSpace::Gray, ColorSpace::Rgb] {
                let (width, height) = (301, 600);
                let first = rows(width, height, color.bytes());
                let mut second = first.clone();
                second.reverse();
                let mut writer = Writer::new(Vec::new(), format, 2).unwrap();
                for page_rows in [&first, &second] {
                    writer.start_page(&page(width as u32, height as u32, color)).unwrap();
                    for row in page_rows.iter() {
                        writer.write_row(row).unwrap();
                    }
                }
                let data = writer.finish().unwrap();
                assert!(data.len() < 2 * width * height * color.bytes() / 2, "{format:?} {color:?} did not compress");
                let pages = decode(&data);
                assert_eq!(pages.len(), 2);
                assert_eq!(pages[0].1, first);
                assert_eq!(pages[1].1, second);
            }
        }
    }

    #[test]
    fn headers_carry_what_printers_read() {
        let mut a4 = page(2480, 3508, ColorSpace::Rgb);
        a4.duplex = true;
        a4.feed = -1;
        let pwg = pwg_header(&a4);
        assert_eq!(&pwg[..10], b"PwgRaster\0");
        let at = |h: &[u8], i: usize| u32::from_be_bytes(h[i..i + 4].try_into().unwrap());
        assert_eq!((at(&pwg, 276), at(&pwg, 372), at(&pwg, 376), at(&pwg, 392), at(&pwg, 400)), (300, 2480, 3508, 7440, 19));
        assert_eq!((at(&pwg, 452), at(&pwg, 456), at(&pwg, 460)), (2, 1, u32::MAX));
        assert_eq!(&pwg[1732..1748], b"iso_a4_210x297mm");
        let urf = urf_header(&a4);
        assert_eq!(&urf[..4], &[24, 1, 3, 4]);
        assert_eq!((at(&urf, 12), at(&urf, 16), at(&urf, 20)), (2480, 3508, 300));
    }

    #[test]
    fn an_incomplete_page_is_refused() {
        let mut writer = Writer::new(Vec::new(), Format::Urf, 1).unwrap();
        writer.start_page(&page(4, 2, ColorSpace::Gray)).unwrap();
        writer.write_row(&[0; 4]).unwrap();
        assert!(writer.write_row(&[0; 3]).is_err());
        assert!(writer.finish().is_err());
    }
}
