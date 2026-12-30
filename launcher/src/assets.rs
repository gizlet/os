//! Embedded platform cover art, blurred backdrops, and launcher BGM.
//!
//! Kept with the interface, not in one of the crates, so `gizlet-cli` stays compact.

/// A platform shown in the 3D platform picker (Store & Home).
#[derive(Clone, Copy, Debug)]
pub struct PlatformSpec {
    pub key: &'static str,
    pub name: &'static str,
    pub hue: u32,
    pub icon: &'static [u8],
    pub backdrop: &'static [u8],
}

/// Launcher background music ("光晕电子" / tech-pulse loop), embedded directly.
pub const BGM_TECH_PULSE: &[u8] = include_bytes!("../assets/bgm/tech-pulse.mp3");

/// The Launchers card groups home screens by subcategory, independent of runtime platform.
pub const LAUNCHER_CARD: &str = "launcher";

/// The Installers visual card used by the Store sidebar (`安装器`); never shown on Home.
pub const INSTALLER_CARD: &str = "installer";

/// Store-only artwork for the Installers category (`安装器`).
pub const INSTALLER_SPEC: PlatformSpec = PlatformSpec {
    key: INSTALLER_CARD,
    name: "安装器",
    hue: 0x2a88c8,
    icon: include_bytes!("../assets/icons/plat-installer.jpg"),
    backdrop: include_bytes!("../assets/backdrops/plat-installer.png"),
};

/// Canonical 14-card order for the Home (My Pocket) platform selector — no PortMaster, no Installers.
pub const HOME_PLATFORMS: [PlatformSpec; 14] = [
    PlatformSpec {
        key: "native",
        name: "Gizlet",
        hue: 0x16a2a0,
        icon: include_bytes!("../assets/icons/plat-native.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-native.png"),
    },
    PlatformSpec {
        key: "service",
        name: "服务",
        hue: 0x2fae78,
        icon: include_bytes!("../assets/icons/plat-service.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-service.png"),
    },
    PlatformSpec {
        key: LAUNCHER_CARD,
        name: "启动器",
        hue: 0xe0a020,
        icon: include_bytes!("../assets/icons/plat-launcher.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-launcher.png"),
    },
    PlatformSpec {
        key: "port",
        name: "移植",
        hue: 0x8b5294,
        icon: include_bytes!("../assets/icons/plat-port.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-port.png"),
    },
    PlatformSpec {
        key: "nes",
        name: "NES",
        hue: 0xd9484d,
        icon: include_bytes!("../assets/icons/plat-nes.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-nes.png"),
    },
    PlatformSpec {
        key: "snes",
        name: "SNES",
        hue: 0x5b5fe0,
        icon: include_bytes!("../assets/icons/plat-snes.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-snes.png"),
    },
    PlatformSpec {
        key: "gb",
        name: "GB",
        hue: 0x5f8f2b,
        icon: include_bytes!("../assets/icons/plat-gb.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-gb.png"),
    },
    PlatformSpec {
        key: "gba",
        name: "GBA",
        hue: 0x4b42c9,
        icon: include_bytes!("../assets/icons/plat-gba.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-gba.png"),
    },
    PlatformSpec {
        key: "pce",
        name: "PCE",
        hue: 0xd63b72,
        icon: include_bytes!("../assets/icons/plat-pce.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-pce.png"),
    },
    PlatformSpec {
        key: "wswan",
        name: "WSwan",
        hue: 0x1ca3d8,
        icon: include_bytes!("../assets/icons/plat-wswan.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-wswan.png"),
    },
    PlatformSpec {
        key: "psp",
        name: "PSP",
        hue: 0x2a66c9,
        icon: include_bytes!("../assets/icons/plat-psp.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-psp.png"),
    },
    PlatformSpec {
        key: "dc",
        name: "DC",
        hue: 0xe86f1c,
        icon: include_bytes!("../assets/icons/plat-dc.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-dc.png"),
    },
    PlatformSpec {
        key: "naomi",
        name: "NAOMI",
        hue: 0x4a628a,
        icon: include_bytes!("../assets/icons/plat-naomi.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-naomi.png"),
    },
    PlatformSpec {
        key: "atomiswave",
        name: "Atomiswave",
        hue: 0xe09a14,
        icon: include_bytes!("../assets/icons/plat-atomiswave.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-atomiswave.png"),
    },
];

/// Alias for [`HOME_PLATFORMS`]: the 14 cards shown in Home's platform picker.
pub const PLATFORMS: [PlatformSpec; 14] = HOME_PLATFORMS;

/// Additional retro / engine ROM platforms managed in `我的 ROM` (`Page::Roms`)
/// without embedded 3D Home card artwork (`icon` / `backdrop` remain empty and are
/// never passed to [`crate::ui::glyphs::platform_art_spec`]).
pub const ROM_PLATFORMS: [PlatformSpec; 23] = [
    PlatformSpec { key: "fbneo", name: "FBNeo", hue: 0xd9534f, icon: &[], backdrop: &[] },
    PlatformSpec { key: "neogeo", name: "Neo Geo", hue: 0xc89b2b, icon: &[], backdrop: &[] },
    PlatformSpec { key: "mame", name: "MAME", hue: 0x2b85c9, icon: &[], backdrop: &[] },
    PlatformSpec { key: "md", name: "MD", hue: 0x2f5ec4, icon: &[], backdrop: &[] },
    PlatformSpec { key: "sms", name: "SMS", hue: 0xc43c3c, icon: &[], backdrop: &[] },
    PlatformSpec { key: "gg", name: "GG", hue: 0x3b72b8, icon: &[], backdrop: &[] },
    PlatformSpec { key: "sega32x", name: "32X", hue: 0xa8385c, icon: &[], backdrop: &[] },
    PlatformSpec { key: "segacd", name: "Sega CD", hue: 0x3668a8, icon: &[], backdrop: &[] },
    PlatformSpec { key: "saturn", name: "Saturn", hue: 0x5c6f9c, icon: &[], backdrop: &[] },
    PlatformSpec { key: "psx", name: "PSX", hue: 0x4568c7, icon: &[], backdrop: &[] },
    PlatformSpec { key: "n64", name: "N64", hue: 0x2b9158, icon: &[], backdrop: &[] },
    PlatformSpec { key: "nds", name: "NDS", hue: 0x6b7c93, icon: &[], backdrop: &[] },
    PlatformSpec { key: "atari2600", name: "Atari 2600", hue: 0xc76d2b, icon: &[], backdrop: &[] },
    PlatformSpec { key: "lynx", name: "Lynx", hue: 0xc25438, icon: &[], backdrop: &[] },
    PlatformSpec { key: "ngp", name: "NGP", hue: 0x2e88a6, icon: &[], backdrop: &[] },
    PlatformSpec { key: "msx", name: "MSX", hue: 0x4c78a8, icon: &[], backdrop: &[] },
    PlatformSpec { key: "vb", name: "Virtual Boy", hue: 0xc92a35, icon: &[], backdrop: &[] },
    PlatformSpec { key: "gw", name: "G&W", hue: 0x9c7a3c, icon: &[], backdrop: &[] },
    PlatformSpec { key: "pico8", name: "PICO-8", hue: 0xd9387a, icon: &[], backdrop: &[] },
    PlatformSpec { key: "dos", name: "DOS", hue: 0x526e8c, icon: &[], backdrop: &[] },
    PlatformSpec { key: "j2me", name: "J2ME", hue: 0xd46a28, icon: &[], backdrop: &[] },
    PlatformSpec { key: "openbor", name: "OpenBOR", hue: 0x8c4ab8, icon: &[], backdrop: &[] },
    PlatformSpec { key: "easyrpg", name: "EasyRPG", hue: 0x36966b, icon: &[], backdrop: &[] },
];

/// Match Home's exclusive platform buckets for installed apps, downloads and inbox previews.
/// Installers and apps requiring user-supplied local assets are excluded from Home platform cards
/// (local-asset games live exclusively in `我的 ROM`). Self-contained download-and-play apps on any
/// platform stay on Home, mapping to their dedicated Home card or `"native"` when no Home card exists.
pub fn app_card_key(
    platform: Option<&str>,
    tags: &[String],
    requires_local_assets: bool,
) -> Option<&'static str> {
    if crate::app::installer_tagged(tags) || requires_local_assets {
        return None;
    }
    if crate::app::launcher_tagged(tags) {
        return Some(LAUNCHER_CARD);
    }
    let trimmed = platform.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("native") {
        return Some("native");
    }
    if let Some(slug) = crate::app::PlatformFilter::from_platform(Some(trimmed))
        .and_then(crate::app::PlatformFilter::api_slug)
    {
        if HOME_PLATFORMS.iter().any(|p| p.key == slug) {
            return Some(slug);
        }
    }
    Some("native")
}

pub fn platform(key: &str) -> Option<&'static PlatformSpec> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case(INSTALLER_CARD) {
        return Some(&INSTALLER_SPEC);
    }
    if let Some(spec) = HOME_PLATFORMS
        .iter()
        .chain(ROM_PLATFORMS.iter())
        .find(|p| p.key.eq_ignore_ascii_case(trimmed))
    {
        return Some(spec);
    }
    let slug = crate::app::PlatformFilter::from_platform(Some(trimmed))
        .and_then(crate::app::PlatformFilter::api_slug)?;
    HOME_PLATFORMS
        .iter()
        .chain(ROM_PLATFORMS.iter())
        .find(|p| p.key == slug)
}

impl PlatformSpec {
    pub fn display_name(&self, lang: gizlet_base::settings::Language) -> &'static str {
        if lang == gizlet_base::settings::Language::En {
            match self.key {
                "service" => return "Services",
                "port" => return "Ports",
                LAUNCHER_CARD => return "Launchers",
                INSTALLER_CARD => return "Installers",
                _ => {}
            }
        }
        self.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchers_are_on_the_launchers_card_only() {
        for tag in ["launcher", " LAUNCHERS ", "home-screen"] {
            let tags = ["utility".into(), tag.into()];
            assert_eq!(app_card_key(None, &tags, false), Some(LAUNCHER_CARD));
            assert_eq!(app_card_key(Some("native"), &tags, false), Some(LAUNCHER_CARD));
        }
        for tag in ["installer", " INSTALLERS "] {
            let tags = ["utility".into(), tag.into()];
            assert_eq!(app_card_key(None, &tags, false), None, "installers are excluded from Home cards");
            assert_eq!(app_card_key(Some("native"), &tags, false), None);
        }
        assert_eq!(app_card_key(None, &[], false), Some("native"));
        assert_eq!(app_card_key(Some("native"), &[], false), Some("native"));
        assert_eq!(app_card_key(Some("port"), &[], false), Some("port"), "self-contained ports stay on Home");
        assert_eq!(app_card_key(Some("nes"), &[], false), Some("nes"), "self-contained NES homebrew stays on Home");
        assert_eq!(app_card_key(Some("Dreamcast"), &[], false), Some("dc"), "self-contained DC games map to DC Home card");
        assert_eq!(app_card_key(Some("port"), &[], true), None, "local-asset ports live in My ROMs, not Home");
        assert_eq!(app_card_key(Some("nes"), &[], true), None, "local-asset ROMs live in My ROMs, not Home");
        assert_eq!(app_card_key(Some("portmaster"), &[], true), None, "local-asset portmaster lives in My ROMs, not Home");
        assert_eq!(platform(LAUNCHER_CARD).unwrap().display_name(gizlet_base::settings::Language::En), "Launchers");
        assert_eq!(platform(INSTALLER_CARD).unwrap().display_name(gizlet_base::settings::Language::En), "Installers");
        assert_eq!(HOME_PLATFORMS.len(), 14);
        assert_eq!(ROM_PLATFORMS.len(), 23);
        let keys: Vec<_> = HOME_PLATFORMS.iter().map(|p| p.key).collect();
        assert!(!keys.contains(&"portmaster"));
        assert!(!keys.contains(&INSTALLER_CARD));
        assert_eq!(keys.len(), keys.iter().collect::<std::collections::HashSet<_>>().len(), "keys are unique");
        let all_keys: Vec<_> = HOME_PLATFORMS.iter().chain(ROM_PLATFORMS.iter()).map(|p| p.key).collect();
        assert_eq!(
            all_keys.len(),
            all_keys.iter().collect::<std::collections::HashSet<_>>().len(),
            "HOME_PLATFORMS and ROM_PLATFORMS keys must not overlap"
        );
        for spec in &ROM_PLATFORMS {
            assert_eq!(app_card_key(Some(spec.key), &[], true), None, "local-asset {} lives in My ROMs, not Home", spec.key);
            assert_eq!(app_card_key(Some(spec.key), &[], false), Some("native"), "self-contained {} stays visible on Home", spec.key);
            let found = platform(spec.key).expect("rom platform resolves");
            assert_eq!(found.key, spec.key);
            assert_ne!(found.hue, 0);
            assert!(!found.display_name(gizlet_base::settings::Language::En).is_empty());
            assert!(!found.display_name(gizlet_base::settings::Language::ZhCn).is_empty());
        }
        assert_eq!(platform("megadrive").map(|p| p.key), Some("md"));
        assert_eq!(platform("PS1").map(|p| p.key), Some("psx"));
        assert!(platform("portmaster").is_none());
    }
}
