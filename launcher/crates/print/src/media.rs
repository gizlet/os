//! Paper sizes: the PWG names IPP uses, the names in CUPS's PPDs, and their size.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Media {
    /// The PWG self-describing name, as in IPP's `media`.
    pub pwg: &'static str,
    /// The PPD's PageSize name.
    pub ppd: &'static str,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    /// Width and height in points.
    pub size: (f32, f32),
}

/// The sizes Settings offers, the default first.
pub const MEDIA: [Media; 6] = [
    Media { pwg: "iso_a4_210x297mm", ppd: "A4", label_en: "A4", label_zh: "A4", size: (595.28, 841.89) },
    Media { pwg: "na_letter_8.5x11in", ppd: "Letter", label_en: "Letter", label_zh: "Letter（美式信纸）", size: (612.0, 792.0) },
    Media { pwg: "iso_a5_148x210mm", ppd: "A5", label_en: "A5", label_zh: "A5", size: (419.53, 595.28) },
    Media { pwg: "jis_b5_182x257mm", ppd: "B5", label_en: "B5 (JIS)", label_zh: "B5（JIS）", size: (515.91, 728.5) },
    Media { pwg: "na_legal_8.5x14in", ppd: "Legal", label_en: "Legal", label_zh: "Legal（美式法律纸）", size: (612.0, 1008.0) },
    Media { pwg: "na_index-4x6_4x6in", ppd: "4x6", label_en: "4×6 in photo", label_zh: "4×6 英寸照片", size: (288.0, 432.0) },
];

pub const DEFAULT: &str = "iso_a4_210x297mm";

/// The size called `name`: a PWG name, a PPD name or a known alias, in any case.
pub fn find(name: &str) -> Option<&'static Media> {
    let name = name.trim();
    MEDIA.iter().find(|m| m.pwg.eq_ignore_ascii_case(name) || m.ppd.eq_ignore_ascii_case(name))
}

/// The size a PWG self-describing name gives, such as `iso_a4_210x297mm` or
/// `na_letter_8.5x11in`, in points.
pub fn pwg_size(name: &str) -> Option<(f32, f32)> {
    let dimensions = name.rsplit('_').next()?;
    let (dimensions, points_per_unit) = if let Some(d) = dimensions.strip_suffix("mm") {
        (d, 72.0 / 25.4)
    } else if let Some(d) = dimensions.strip_suffix("in") {
        (d, 72.0)
    } else {
        return None;
    };
    let (w, h) = dimensions.split_once('x')?;
    let (w, h): (f32, f32) = (w.parse().ok()?, h.parse().ok()?);
    (w > 0.0 && h > 0.0 && w < 2000.0 && h < 2000.0).then_some((w * points_per_unit, h * points_per_unit))
}

/// The label for `name` in Settings: the known label, or the name itself.
pub fn label(name: &str, zh: bool) -> String {
    match find(name) {
        Some(m) if zh => m.label_zh.into(),
        Some(m) => m.label_en.into(),
        None => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_give_sizes() {
        let a4 = pwg_size("iso_a4_210x297mm").unwrap();
        assert!((a4.0 - 595.28).abs() < 0.01 && (a4.1 - 841.89).abs() < 0.01);
        assert_eq!(pwg_size("na_letter_8.5x11in"), Some((612.0, 792.0)));
        assert_eq!(pwg_size("na_index-4x6_4x6in"), Some((288.0, 432.0)));
        assert_eq!(pwg_size("auto"), None);
        assert_eq!(find("a4").unwrap().pwg, "iso_a4_210x297mm");
        assert_eq!(find("na_letter_8.5x11in").unwrap().ppd, "Letter");
        for media in MEDIA {
            let size = pwg_size(media.pwg).unwrap();
            assert!((size.0 - media.size.0).abs() < 0.6 && (size.1 - media.size.1).abs() < 0.6, "{}", media.pwg);
        }
    }
}
