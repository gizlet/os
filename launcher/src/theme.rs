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
