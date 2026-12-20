//! Embedded platform cover art, blurred backdrops, and launcher BGM.
//!
//! Kept in the `gizlet-launcher` binary (not the shared `gizlet_launcher`
//! library) so `gizlet-cli` stays compact.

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

/// Canonical 15-card order shared by the Store and Home 3D selectors.
pub const PLATFORMS: [PlatformSpec; 15] = [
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
        key: "portmaster",
        name: "PortMaster",
        hue: 0x8a62e8,
        icon: include_bytes!("../assets/icons/plat-portmaster.jpg"),
        backdrop: include_bytes!("../assets/backdrops/plat-portmaster.png"),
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

/// Match the Store's exclusive buckets for installed apps, downloads and inbox previews.
pub fn app_card_key(platform: Option<&str>, tags: &[String]) -> Option<&'static str> {
    if crate::app::launcher_tagged(tags) {
        return Some(LAUNCHER_CARD);
    }
    match platform.map(str::trim) {
        None | Some("" | "native") => Some("native"),
        other => crate::app::PlatformFilter::from_platform(other)?.api_slug(),
    }
}

pub fn platform(key: &str) -> Option<&'static PlatformSpec> {
    PLATFORMS.iter().find(|p| p.key == key)
}

impl PlatformSpec {
    pub fn display_name(&self, lang: crate::settings::Language) -> &'static str {
        if lang == crate::settings::Language::En {
            match self.key {
                "service" => return "Services",
                "port" => return "Ports",
                LAUNCHER_CARD => return "Launchers",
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
            assert_eq!(app_card_key(None, &tags), Some(LAUNCHER_CARD));
            assert_eq!(app_card_key(Some("port"), &tags), Some(LAUNCHER_CARD));
        }
        assert_eq!(app_card_key(None, &[]), Some("native"));
        assert_eq!(app_card_key(Some("native"), &[]), Some("native"));
        assert_eq!(app_card_key(Some("nes"), &[]), Some("nes"));
        assert_eq!(app_card_key(Some("Dreamcast"), &[]), Some("dc"));
        assert_eq!(app_card_key(Some("launcher"), &[]), None);
        assert_eq!(platform(LAUNCHER_CARD).unwrap().display_name(crate::settings::Language::En), "Launchers");
        let keys: Vec<_> = PLATFORMS.iter().map(|p| p.key).collect();
        assert_eq!(keys.len(), keys.iter().collect::<std::collections::HashSet<_>>().len(), "keys are unique");
    }
}
