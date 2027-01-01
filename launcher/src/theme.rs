//! The Launcher's colors: rayui's dark or light scheme, as the theme setting
//! chooses, and greener variants for kids mode.

use gizlet_base::settings::Theme;
use rayui::theme::{rgb, ColorScheme};

pub fn colors(theme: Theme, kids: bool) -> ColorScheme {
    let base = match theme {
        Theme::Dark => ColorScheme::dark(),
        Theme::Light => ColorScheme::light(),
    };
    if !kids {
        return base;
    }
    if base.dark {
        ColorScheme {
            background_top: rgb(0x163d40),
            background_bottom: rgb(0x122932),
            surface: rgb(0x20484c),
            surface_variant: rgb(0x305b5d),
            outline: rgb(0x42666a),
            primary: rgb(0x68dfc3),
            primary_bright: rgb(0xaceddc),
            focus_keyline: rgb(0x122932),
            focus_halo: rgb(0x122932),
            warning: rgb(0xffbb70),
            ..base
        }
    } else {
        ColorScheme {
            background_top: rgb(0xe6f7ea),
            background_bottom: rgb(0xcbeae4),
            surface: rgb(0xf7fffa),
            surface_variant: rgb(0xe3f6ed),
            outline: rgb(0xb2d5c8),
            primary: rgb(0x087b6c),
            primary_bright: rgb(0x249380),
            warning: rgb(0xb95d16),
            ..base
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayui::ffi::Color;
    use rayui::theme::mix;

    fn relative_luminance(c: Color) -> f64 {
        let lin = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn contrast(a: Color, b: Color) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn light_and_kids_light_meet_small_screen_contrast_invariants() {
        for kids in [false, true] {
            let c = colors(Theme::Light, kids);
            let notice_bg = mix(c.surface, c.primary, 0.14);
            for bg in [c.background_bottom, c.surface, notice_bg] {
                assert!(contrast(c.on_surface, bg) >= 12.0, "kids={kids}");
                assert!(contrast(c.on_surface_variant, bg) >= 7.0, "kids={kids}");
                assert!(contrast(c.faint, bg) >= 4.4, "kids={kids}");
                assert!(contrast(c.focus_text, bg) >= 5.3, "kids={kids}");
            }
            assert!(contrast(c.on_surface_variant, c.background_bottom) >= 7.0);
            assert!(contrast(c.faint, c.background_bottom) >= 4.5);
            assert!(contrast(c.on_focus, c.focus) >= 7.0);
            assert!(contrast(c.focus_keyline, c.surface) >= 3.0);
            assert!(contrast(c.focus_keyline, c.background_bottom) >= 3.0);
            assert!(contrast(c.focus_keyline, c.primary) >= 3.0);
            assert!(contrast(c.on_primary, c.primary) >= 4.5);
        }
    }

    #[test]
    fn dark_and_kids_dark_hide_keyline_and_keep_high_focus_contrast() {
        for kids in [false, true] {
            let c = colors(Theme::Dark, kids);
            assert_eq!(c.focus_keyline, c.background_bottom, "kids={kids}");
            assert!(contrast(c.focus, c.background_bottom) >= 10.0, "kids={kids}");
            assert!(contrast(c.focus, c.surface) >= 6.5, "kids={kids}");
            assert!(contrast(c.focus_text, c.background_bottom) >= 10.0, "kids={kids}");
            assert!(contrast(c.on_focus, c.focus) >= 7.0, "kids={kids}");
        }
    }
}
