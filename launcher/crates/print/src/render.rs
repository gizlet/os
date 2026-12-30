//! Prepares a PDF for a printer. A printer that reads PDF gets it unchanged.
//! Otherwise PDFium draws each page at the printer's resolution, a band of
//! rows at a time so a page needs a few megabytes, and the bands go out as
//! PWG Raster (IPP Everywhere) or Apple Raster (AirPrint).

use super::device::Device;
use super::media;
use super::pdfium::{Bitmap, Document};
use super::raster::{ColorSpace, Format, Page, Writer};
use super::spool::JobOptions;
use std::io::{self, Write};

/// Rows rendered at once.
const BAND_ROWS: u32 = 256;
/// The resolution aimed for: sharp text without making a slow handheld render 600 dpi.
const TARGET_DPI: u32 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Pdf,
    Raster(Format),
}

impl Output {
    /// The best the printer reads: PDF, then PWG raster, then Apple raster.
    pub fn for_device(device: &Device) -> Option<Output> {
        if device.reads_pdf() {
            Some(Output::Pdf)
        } else if device.everywhere {
            Some(Output::Raster(Format::Pwg))
        } else if device.airprint {
            Some(Output::Raster(Format::Urf))
        } else {
            None
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Output::Pdf => "application/pdf",
            Output::Raster(Format::Pwg) => "image/pwg-raster",
            Output::Raster(Format::Urf) => "image/urf",
        }
    }
}

/// How the back of a sheet is turned before it is printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    Normal,
    Flipped,
    Rotated,
    ManualTumble,
}

/// How each raster page goes out.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub size_pt: (f32, f32),
    pub media_name: String,
    pub dpi: (u32, u32),
    pub color: ColorSpace,
    pub duplex: bool,
    pub tumble: bool,
    pub quality: u32,
    pub back: Back,
    pub copies: u32,
}

/// The resolutions in an AirPrint `RS` value: `RS300`, `RS300-600`.
fn urf_resolutions(urf: &[String]) -> Vec<u32> {
    urf.iter().filter_map(|v| v.strip_prefix("RS")).flat_map(|list| list.split('-').filter_map(|n| n.parse().ok())).collect()
}

/// The lowest resolution at or above the target, else the highest below it.
fn closest(resolutions: impl Iterator<Item = (u32, u32)>) -> Option<(u32, u32)> {
    resolutions.min_by_key(|&(x, _)| if x >= TARGET_DPI { (0, x) } else { (1, u32::MAX - x) })
}

impl Settings {
    pub fn new(device: &Device, format: Format, options: &JobOptions) -> Settings {
        let name = options.media.as_deref().unwrap_or(media::DEFAULT);
        let known = media::find(name);
        let size = known.map(|m| m.size).or_else(|| media::pwg_size(name));
        let (size_pt, media_name) = match size {
            Some(size) => (size, known.map_or(name.to_string(), |m| m.pwg.to_string())),
            None => (media::MEDIA[0].size, media::DEFAULT.to_string()),
        };
        let (dpi, color_ok, gray_ok, back) = match format {
            Format::Pwg => {
                let dpi = closest(device.pwg_resolutions.iter().copied()).unwrap_or((TARGET_DPI, TARGET_DPI));
                let types = &device.pwg_types;
                let back = match device.pwg_back.as_str() {
                    "flipped" => Back::Flipped,
                    "rotated" => Back::Rotated,
                    "manual-tumble" => Back::ManualTumble,
                    _ => Back::Normal,
                };
                (dpi, types.is_empty() || types.iter().any(|t| t == "srgb_8"), types.iter().any(|t| t == "sgray_8"), back)
            }
            Format::Urf => {
                let dpi = closest(urf_resolutions(&device.urf).into_iter().map(|r| (r, r))).unwrap_or((TARGET_DPI, TARGET_DPI));
                let has = |v: &str| device.urf.iter().any(|u| u == v);
                let back = if has("DM2") {
                    Back::Flipped
                } else if has("DM3") {
                    Back::Rotated
                } else if has("DM4") {
                    Back::ManualTumble
                } else {
                    Back::Normal
                };
                (dpi, device.urf.is_empty() || has("SRGB24"), has("W8"), back)
            }
        };
        let monochrome = matches!(options.color.as_deref(), Some("monochrome"));
        let color = if (monochrome && gray_ok) || !color_ok { ColorSpace::Gray } else { ColorSpace::Rgb };
        let sides = options.sides.as_deref().unwrap_or("one-sided");
        let duplex = device.duplex && sides.starts_with("two-sided");
        let quality = match options.quality.as_deref() {
            Some("draft") => 3,
            Some("normal") => 4,
            Some("high") => 5,
            _ => 0,
        };
        Settings { size_pt, media_name, dpi, color, duplex, tumble: duplex && sides == "two-sided-short-edge", quality, back, copies: options.copies.clamp(1, 99) }
    }

    /// The transforms for a back side: across the feed and along it.
    fn back_transforms(&self) -> (bool, bool) {
        match self.back {
            Back::ManualTumble if self.tumble => (true, true),
            Back::Rotated if !self.tumble => (true, true),
            Back::Flipped if self.tumble => (true, false),
            Back::Flipped => (false, true),
            _ => (false, false),
        }
    }

    fn media_px(&self) -> (u32, u32) {
        ((self.size_pt.0 * self.dpi.0 as f32 / 72.0).round() as u32, (self.size_pt.1 * self.dpi.1 as f32 / 72.0).round() as u32)
    }
}

/// Where a PDF page of `page_pt` lands on the media: its pixel rectangle and
/// whether it turns a quarter, shrunk to fit and centered, never enlarged.
pub fn placement(page_pt: (f32, f32), media_px: (u32, u32), dpi: (u32, u32)) -> (i32, i32, i32, i32, bool) {
    let landscape_page = page_pt.0 > page_pt.1;
    let landscape_media = media_px.0 > media_px.1;
    let rotate = landscape_page != landscape_media && (page_pt.0 - page_pt.1).abs() > 1.0;
    let (pw, ph) = if rotate { (page_pt.1, page_pt.0) } else { page_pt };
    let (natural_w, natural_h) = (pw * dpi.0 as f32 / 72.0, ph * dpi.1 as f32 / 72.0);
    let mut scale = (media_px.0 as f32 / natural_w).min(media_px.1 as f32 / natural_h).min(1.0);
    // A page a hair larger than the media, from rounding, prints at full size.
    if scale > 0.99 {
        scale = 1.0;
    }
    let (w, h) = ((natural_w * scale).round() as i32, (natural_h * scale).round() as i32);
    let x = (media_px.0 as i32 - w) / 2;
    let y = (media_px.1 as i32 - h) / 2;
    (x, y, w, h, rotate)
}

/// Renders every page `settings.copies` times, collated, as `format`.
/// `progress` hears each page as it is done, and stops the work by returning false.
pub fn render<W: Write>(document: &Document, settings: &Settings, format: Format, out: W, mut progress: impl FnMut(usize, usize) -> bool) -> io::Result<W> {
    let pages = document.pages();
    if pages == 0 {
        return Err(io::Error::other("the document has no pages"));
    }
    // Each copy of a two-sided document starts on a new sheet.
    let per_copy = if settings.duplex && settings.copies > 1 { pages + pages % 2 } else { pages };
    let total = per_copy * settings.copies as usize;
    let media_px = settings.media_px();
    let mut writer = Writer::new(out, format, total as u32)?;
    let mut band = Bitmap::new(media_px.0, BAND_ROWS.min(media_px.1)).map_err(io::Error::other)?;
    let mut line = vec![0u8; media_px.0 as usize * settings.color.bytes()];
    let mut side = 0usize;
    for _ in 0..settings.copies {
        for index in 0..per_copy {
            let back = settings.duplex && side % 2 == 1;
            side += 1;
            let (cross, feed) = if back { settings.back_transforms() } else { (false, false) };
            writer.start_page(&Page {
                width: media_px.0,
                height: media_px.1,
                dpi: settings.dpi,
                color: settings.color,
                size_pt: (settings.size_pt.0.round() as u32, settings.size_pt.1.round() as u32),
                media_name: settings.media_name.clone(),
                media_type: String::new(),
                duplex: settings.duplex,
                tumble: settings.tumble,
                quality: settings.quality,
                cross_feed: if cross { -1 } else { 1 },
                feed: if feed { -1 } else { 1 },
                total_pages: total as u32,
            })?;
            let page = if index < pages { Some(document.page(index).map_err(io::Error::other)?) } else { None };
            let place = page.as_ref().map(|p| placement(p.size(), media_px, settings.dpi));
            let mut tops: Vec<u32> = (0..media_px.1).step_by(BAND_ROWS as usize).collect();
            if feed {
                tops.reverse();
            }
            for top in tops {
                let rows = BAND_ROWS.min(media_px.1 - top);
                if let (Some(page), Some((x, y, w, h, rotate))) = (&page, place) {
                    page.render(&mut band, x, y - top as i32, w, h, rotate as i32);
                }
                for i in 0..rows {
                    let row = if feed { rows - 1 - i } else { i };
                    if page.is_some() {
                        convert(band.row(row), &mut line, settings.color, cross);
                    } else {
                        line.fill(255);
                    }
                    writer.write_row(&line)?;
                }
            }
            if !progress(side, total) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "canceled"));
            }
        }
    }
    writer.finish()
}

/// One BGRx row into sRGB or sGray, mirrored with `mirror`.
fn convert(bgrx: &[u8], line: &mut [u8], color: ColorSpace, mirror: bool) {
    let width = bgrx.len() / 4;
    for x in 0..width {
        let source = if mirror { width - 1 - x } else { x };
        let px = &bgrx[source * 4..source * 4 + 3];
        match color {
            ColorSpace::Rgb => line[x * 3..x * 3 + 3].copy_from_slice(&[px[2], px[1], px[0]]),
            ColorSpace::Gray => line[x] = ((px[2] as u32 * 299 + px[1] as u32 * 587 + px[0] as u32 * 114 + 500) / 1000) as u8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn airprint() -> Device {
        Device {
            formats: vec!["image/urf".into(), "image/jpeg".into()],
            airprint: true,
            urf: ["V1.4", "CP1", "W8", "SRGB24", "RS300-600", "DM3"].map(String::from).to_vec(),
            duplex: true,
            ..Device::default()
        }
    }

    fn everywhere() -> Device {
        Device {
            formats: vec!["image/pwg-raster".into(), "image/jpeg".into()],
            everywhere: true,
            pwg_resolutions: vec![(600, 600), (150, 150)],
            pwg_types: vec!["sgray_8".into()],
            pwg_back: "flipped".into(),
            duplex: true,
            ..Device::default()
        }
    }

    #[test]
    fn printers_get_the_best_format_they_read() {
        let mut pdf = airprint();
        pdf.formats.push("application/pdf".into());
        assert_eq!(Output::for_device(&pdf), Some(Output::Pdf));
        assert_eq!(Output::for_device(&airprint()), Some(Output::Raster(Format::Urf)));
        assert_eq!(Output::for_device(&everywhere()), Some(Output::Raster(Format::Pwg)));
        assert_eq!(Output::for_device(&Device::default()), None);
    }

    #[test]
    fn settings_follow_the_printer_and_the_job() {
        let options = JobOptions { copies: 2, media: Some("na_letter_8.5x11in".into()), sides: Some("two-sided-long-edge".into()), ..JobOptions::default() };
        let urf = Settings::new(&airprint(), Format::Urf, &options);
        assert_eq!((urf.size_pt, urf.dpi, urf.color, urf.duplex, urf.tumble, urf.back, urf.copies), ((612.0, 792.0), (300, 300), ColorSpace::Rgb, true, false, Back::Rotated, 2));
        assert_eq!(urf.back_transforms(), (true, true));
        let mono = JobOptions { color: Some("monochrome".into()), quality: Some("high".into()), ..JobOptions::default() };
        let urf = Settings::new(&airprint(), Format::Urf, &mono);
        assert_eq!((urf.color, urf.quality, urf.media_name.as_str(), urf.duplex), (ColorSpace::Gray, 5, "iso_a4_210x297mm", false));
        // A gray-only printer prints gray, and never below 300 dpi when it can.
        let pwg = Settings::new(&everywhere(), Format::Pwg, &JobOptions { sides: Some("two-sided-short-edge".into()), ..JobOptions::default() });
        assert_eq!((pwg.color, pwg.dpi, pwg.tumble, pwg.back_transforms()), (ColorSpace::Gray, (600, 600), true, (true, false)));
    }

    #[test]
    fn pages_fit_the_media_without_growing() {
        let a4_300 = (2480, 3508);
        assert_eq!(placement((595.28, 841.89), a4_300, (300, 300)), (0, 0, 2480, 3508, false));
        assert_eq!(placement((841.89, 595.28), a4_300, (300, 300)), (0, 0, 2480, 3508, true));
        let (_, y, w, _, rotate) = placement((612.0, 792.0), a4_300, (300, 300));
        assert_eq!((w, rotate), (2480, false));
        assert!(y > 0);
        assert_eq!(placement((288.0, 432.0), a4_300, (300, 300)), (640, 854, 1200, 1800, false));
    }

    #[test]
    fn rows_convert_to_rgb_and_gray() {
        let bgrx = [10, 20, 30, 0, 255, 255, 255, 0];
        let mut rgb = [0u8; 6];
        convert(&bgrx, &mut rgb, ColorSpace::Rgb, false);
        assert_eq!(rgb, [30, 20, 10, 255, 255, 255]);
        convert(&bgrx, &mut rgb, ColorSpace::Rgb, true);
        assert_eq!(rgb, [255, 255, 255, 30, 20, 10]);
        let mut gray = [0u8; 2];
        convert(&bgrx, &mut gray, ColorSpace::Gray, false);
        assert_eq!(gray, [22, 255]);
    }
}
