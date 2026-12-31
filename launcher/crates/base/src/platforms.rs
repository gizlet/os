//! Database-backed runtime platform registry (`GET /api/v1/platforms`), persisted atomically
//! to `<prefix>/device/store/platforms.json` with a compiled-in 36-platform fallback.
//!
//! Drives platform display names (localized), colors, sort ordering, alias resolution,
//! and My ROMs `.zip` folder plausibility hints without hardcoding platform tables across
//! launcher modules.

use crate::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

const PLATFORMS_SCHEMA: u32 = 1;
const PLATFORMS_FILE: &str = "platforms.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    pub color: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub folder_hints: Vec<String>,
    #[serde(default = "default_sort_order")]
    pub sort_order: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub system: bool,
    /// When true, emulator cores for this platform identify the arcade ROMset
    /// driver by archive filename stem (e.g. `sfiii3.zip`, `kof97.7z`), so
    /// generic placeholder mounts (`rom/game.zip`) must preserve the bound
    /// source's original stem in addition to its extension.
    ///
    /// Stored as `Option<bool>` so older `GET /api/v1/platforms` responses that
    /// omit this field fall back to the compiled-in default instead of resetting
    /// known arcade platforms to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserves_rom_stem: Option<bool>,
}

fn default_sort_order() -> i32 {
    100
}

fn default_true() -> bool {
    true
}

impl PlatformEntry {
    /// Localized display name for `lang` (e.g. `"zh-CN"`, `"en"`, `"ja"`), falling back to `name`.
    pub fn display_name(&self, lang: &str) -> &str {
        if let Some(exact) = self.names.get(lang).filter(|s| !s.trim().is_empty()) {
            return exact.as_str();
        }
        let primary = lang.split(['-', '_']).next().unwrap_or(lang);
        if let Some((_, val)) = self
            .names
            .iter()
            .find(|(k, v)| !v.trim().is_empty() && k.split(['-', '_']).next() == Some(primary))
        {
            return val.as_str();
        }
        &self.name
    }

    /// Parses `#RRGGBB` into `0xRRGGBB`.
    pub fn color_hex(&self) -> Option<u32> {
        let hex = self.color.trim().strip_prefix('#')?;
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlatformsCache {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub platforms: Vec<PlatformEntry>,
}

fn default_schema() -> u32 {
    PLATFORMS_SCHEMA
}

/// Runtime registry of configured platforms, ordered by `(sort_order, id)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformRegistry {
    entries: Vec<PlatformEntry>,
    etag: Option<String>,
}

impl Default for PlatformRegistry {
    fn default() -> Self {
        Self::default_builtin()
    }
}

impl PlatformRegistry {
    pub fn from_entries(mut entries: Vec<PlatformEntry>, etag: Option<String>) -> Self {
        entries.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.id.cmp(&b.id)));
        Self { entries, etag }
    }

    pub fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    pub fn entries(&self) -> &[PlatformEntry] {
        &self.entries
    }

    pub fn enabled_entries(&self) -> impl Iterator<Item = &PlatformEntry> {
        self.entries.iter().filter(|e| e.enabled)
    }

    /// Resolves a canonical platform ID or any configured alias (case-insensitive).
    pub fn resolve(&self, raw: &str) -> Option<&PlatformEntry> {
        let needle = raw.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(found) = self.entries.iter().find(|e| e.id.eq_ignore_ascii_case(needle)) {
            return Some(found);
        }
        let lower = needle.to_lowercase();
        self.entries
            .iter()
            .find(|e| e.aliases.iter().any(|a| a.to_lowercase() == lower))
    }

    pub fn canonical_id(&self, raw: &str) -> Option<&str> {
        self.resolve(raw).map(|e| e.id.as_str())
    }

    pub fn display_name(&self, key: &str, lang: &str) -> Option<&str> {
        self.resolve(key).map(|e| e.display_name(lang))
    }

    pub fn color_hex(&self, key: &str) -> Option<u32> {
        self.resolve(key).and_then(PlatformEntry::color_hex)
    }

    /// Whether emulator cores for `key` identify arcade ROMset drivers from the
    /// archive filename stem (e.g. `sfiii3.zip`, `kof97.7z`).
    ///
    /// Honors explicit server metadata when present and falls back to the
    /// compiled-in default for known platforms when an older `/api/v1/platforms`
    /// payload omits `preserves_rom_stem` or lists only a subset of platforms.
    pub fn preserves_rom_stem(&self, key: &str) -> bool {
        if let Some(entry) = self.resolve(key) {
            if let Some(explicit) = entry.preserves_rom_stem {
                return explicit;
            }
            return Self::builtin_preserves_rom_stem(&entry.id);
        }
        Self::default_builtin()
            .resolve(key)
            .and_then(|e| e.preserves_rom_stem)
            .unwrap_or(false)
    }

    fn builtin_preserves_rom_stem(canonical_id: &str) -> bool {
        matches!(
            canonical_id,
            "fbneo" | "neogeo" | "mame" | "naomi" | "atomiswave"
        )
    }

    /// Canonical sort rank (`usize`) for My ROMs and search platform groupings.
    /// Known platforms sort in DB `(sort_order, id)` order; unknown platforms (e.g. `"other"`) sort last.
    pub fn sort_order(&self, key: &str) -> usize {
        let Some(entry) = self.resolve(key) else {
            return usize::MAX;
        };
        self.entries
            .iter()
            .position(|e| e.id == entry.id)
            .unwrap_or(usize::MAX)
    }

    /// Whether a generic `.zip` archive path plausibly belongs to `platform` based on its
    /// configured `folder_hints`. Returns `true` when `platform` is `None`, unknown, or has no hints.
    pub fn folder_plausible(&self, platform: Option<&str>, rel_path: &str) -> bool {
        let Some(plat) = platform.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        let Some(entry) = self.resolve(plat) else {
            return true;
        };
        if entry.folder_hints.is_empty() {
            return true;
        }
        let pl = format!(
            "/{}",
            rel_path
                .trim_start_matches('/')
                .replace('\\', "/")
                .to_ascii_lowercase()
        );
        entry
            .folder_hints
            .iter()
            .any(|hint| pl.contains(&hint.to_ascii_lowercase()))
    }

    /// Loads `<prefix>/device/store/platforms.json`, falling back to `default_builtin()`.
    pub fn load(prefix: &Path) -> Self {
        let path = cache_path(prefix);
        let Ok(bytes) = fs::read(&path) else {
            return Self::default_builtin();
        };
        match serde_json::from_slice::<PlatformsCache>(&bytes) {
            Ok(cache) if cache.schema == PLATFORMS_SCHEMA && !cache.platforms.is_empty() => {
                Self::from_entries(cache.platforms, cache.etag)
            }
            _ => Self::default_builtin(),
        }
    }

    /// Atomically persists this registry to `<prefix>/device/store/platforms.json`.
    pub fn save(&self, prefix: &Path) -> Result<(), String> {
        let cache = PlatformsCache {
            schema: PLATFORMS_SCHEMA,
            etag: self.etag.clone(),
            platforms: self.entries.clone(),
        };
        let bytes = serde_json::to_vec(&cache).map_err(|e| e.to_string())?;
        write_atomic(&cache_path(prefix), &bytes).map_err(|e| e.to_string())
    }

    /// Compiled-in 36-platform catalog matching `migrations/pg/0036_platforms.sql`.
    pub fn default_builtin() -> Self {
        fn entry(
            id: &str,
            name: &str,
            names: &[(&str, &str)],
            color: &str,
            aliases: &[&str],
            folder_hints: &[&str],
            sort_order: i32,
            enabled: bool,
            system: bool,
        ) -> PlatformEntry {
            PlatformEntry {
                id: id.into(),
                name: name.into(),
                names: names.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
                color: color.into(),
                aliases: aliases.iter().map(|s| (*s).into()).collect(),
                folder_hints: folder_hints.iter().map(|s| (*s).into()).collect(),
                sort_order,
                enabled,
                system,
                preserves_rom_stem: PlatformRegistry::builtin_preserves_rom_stem(id).then_some(true),
            }
        }
        Self::from_entries(
            vec![
                entry("native", "Gizlet", &[("en", "Gizlet"), ("zh-CN", "Gizlet"), ("zh-TW", "Gizlet"), ("ja", "Gizlet")], "#16a2a0", &[], &[], 10, true, true),
                entry("port", "Ports", &[("en", "Ports"), ("zh-CN", "移植"), ("zh-TW", "移植"), ("ja", "移植")], "#8b5294", &["ports"], &[], 20, true, true),
                entry("portmaster", "PortMaster", &[], "#6e6e6e", &[], &[], 30, false, false),
                entry("nes", "NES", &[], "#d9484d", &["fc", "famicom", "红白机", "紅白機"], &["nes", "fc", "famicom"], 40, true, false),
                entry("snes", "SNES", &[], "#5b5fe0", &["sfc", "超任"], &["snes", "sfc", "super"], 50, true, false),
                entry("gb", "GB", &[], "#5f8f2b", &["gbc", "gameboy", "gameboycolor"], &["/gb/", "gbc", "gameboy"], 60, true, false),
                entry("gba", "GBA", &[], "#4b42c9", &["gameboyadvance"], &["gba"], 70, true, false),
                entry("pce", "PCE", &[], "#d63b72", &["pcengine", "pc-engine"], &["pce", "pcengine", "tg16"], 80, true, false),
                entry("wswan", "WSwan", &[], "#1ca3d8", &["wonderswan", "wsc", "wonderswancolor"], &["wswan", "wonderswan", "/ws/"], 90, true, false),
                entry("psp", "PSP", &[], "#2a66c9", &["playstationportable"], &["psp"], 100, true, false),
                entry("dc", "DC", &[], "#e86f1c", &["dreamcast"], &["dc", "dreamcast"], 110, true, false),
                entry("naomi", "NAOMI", &[], "#4a628a", &["naomi2"], &["naomi"], 120, true, false),
                entry("atomiswave", "Atomiswave", &[], "#e09a14", &[], &["atomiswave"], 130, true, false),
                entry("fbneo", "FBNeo", &[], "#d9534f", &["cps1", "cps2", "cps3", "arcade", "varcade", "fba", "fbalpha", "finalburn", "finalburnneo"], &["fbneo", "fba", "fbalpha", "finalburn", "/cps/", "cps1", "cps2", "cps3", "arcade"], 140, true, false),
                entry("neogeo", "Neo Geo", &[], "#c89b2b", &["neo-geo", "neogeoaes", "neogeomvs"], &["neogeo", "neo-geo", "neogeomvs", "neogeoaes", "arcade", "fbneo", "fba"], 150, true, false),
                entry("mame", "MAME", &[], "#2b85c9", &["mame2003", "mame2003plus", "mame2003-plus"], &["mame", "arcade"], 160, true, false),
                entry("md", "MD", &[], "#2f5ec4", &["megadrive", "mega-drive", "genesis", "sega-genesis", "gen"], &["/md/", "megadrive", "mega-drive", "genesis", "/gen/", "/smd/"], 170, true, false),
                entry("sms", "SMS", &[], "#c43c3c", &["mastersystem", "master-system"], &["sms", "mastersystem", "master-system"], 180, true, false),
                entry("gg", "GG", &[], "#3b72b8", &["gamegear", "game-gear"], &["/gg/", "gamegear", "game-gear"], 190, true, false),
                entry("sega32x", "32X", &[], "#a8385c", &["32x", "sega-32x"], &["sega32x", "32x", "sega-32x"], 200, true, false),
                entry("segacd", "Sega CD", &[], "#3668a8", &["megacd", "mega-cd", "sega-cd"], &["segacd", "sega-cd", "megacd", "mega-cd", "/scd/"], 210, true, false),
                entry("saturn", "Saturn", &[], "#5c6f9c", &["segasaturn", "sega-saturn"], &["saturn"], 220, true, false),
                entry("psx", "PSX", &[], "#4568c7", &["ps1", "ps", "psone", "playstation"], &["psx", "ps1", "psone", "playstation"], 230, true, false),
                entry("n64", "N64", &[], "#2b9158", &["nintendo64", "nintendo-64"], &["n64", "nintendo64", "nintendo-64"], 240, true, false),
                entry("nds", "NDS", &[], "#6b7c93", &["ds", "nintendods", "nintendo-ds"], &["nds", "/ds/", "nintendods", "nintendo-ds"], 250, true, false),
                entry("atari2600", "Atari 2600", &[], "#c76d2b", &["atari-2600", "a2600", "2600"], &["atari2600", "atari-2600", "a2600", "2600"], 260, true, false),
                entry("lynx", "Lynx", &[], "#c25438", &["atarilynx", "atari-lynx"], &["lynx", "atarilynx", "atari-lynx"], 270, true, false),
                entry("ngp", "NGP", &[], "#2e88a6", &["ngpc", "neogeopocket", "neogeo-pocket"], &["ngp", "ngpc", "neogeopocket", "neogeo-pocket"], 280, true, false),
                entry("msx", "MSX", &[], "#4c78a8", &["msx1", "msx2", "msx2+"], &["msx"], 290, true, false),
                entry("vb", "Virtual Boy", &[], "#c92a35", &["virtualboy", "virtual-boy"], &["/vb/", "virtualboy", "virtual-boy"], 300, true, false),
                entry("gw", "G&W", &[], "#9c7a3c", &["gameandwatch", "game-and-watch", "gamewatch"], &["/gw/", "gameandwatch", "game-and-watch", "gamewatch"], 310, true, false),
                entry("pico8", "PICO-8", &[], "#d9387a", &["pico-8"], &["pico8", "pico-8", "/pico/"], 320, true, false),
                entry("dos", "DOS", &[], "#526e8c", &["dosbox", "msdos", "ms-dos"], &["/dos/", "dosbox", "msdos", "ms-dos", "/pc/"], 330, true, false),
                entry("j2me", "J2ME", &[], "#d46a28", &["java", "java2me", "freej2me"], &["j2me", "java2me", "freej2me", "/java/"], 340, true, false),
                entry("openbor", "OpenBOR", &[], "#8c4ab8", &["open-bor"], &["openbor", "open-bor", "/bor/"], 350, true, false),
                entry("easyrpg", "EasyRPG", &[], "#36966b", &["easy-rpg", "rpgmaker", "rpg2000", "rpg2003"], &["easyrpg", "easy-rpg", "rpgmaker", "rpg2000", "rpg2003"], 360, true, false),
            ],
            None,
        )
    }
}

pub fn cache_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(PLATFORMS_FILE)
}

static ACTIVE: LazyLock<RwLock<Arc<PlatformRegistry>>> =
    LazyLock::new(|| RwLock::new(Arc::new(PlatformRegistry::default_builtin())));

/// Current in-process platform registry snapshot.
pub fn current() -> Arc<PlatformRegistry> {
    ACTIVE
        .read()
        .map(|g| Arc::clone(&g))
        .unwrap_or_else(|_| Arc::new(PlatformRegistry::default_builtin()))
}

/// Replaces the in-process active platform registry snapshot.
pub fn update_current(registry: PlatformRegistry) -> Arc<PlatformRegistry> {
    let arc = Arc::new(registry);
    if let Ok(mut guard) = ACTIVE.write() {
        *guard = Arc::clone(&arc);
    }
    arc
}

/// Loads cached `<prefix>/device/store/platforms.json` into the active snapshot.
pub fn load_into_current(prefix: &Path) -> Arc<PlatformRegistry> {
    update_current(PlatformRegistry::load(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_registry_covers_all_36_platforms_and_aliases() {
        let reg = PlatformRegistry::default_builtin();
        assert_eq!(reg.entries().len(), 36);
        assert_eq!(reg.canonical_id("FC"), Some("nes"));
        assert_eq!(reg.canonical_id("MegaDrive"), Some("md"));
        assert_eq!(reg.canonical_id("PS1"), Some("psx"));
        assert_eq!(reg.canonical_id("java"), Some("j2me"));
        assert_eq!(reg.resolve("portmaster").map(|p| p.enabled), Some(false));
        assert_eq!(reg.resolve("native").map(|p| p.system), Some(true));
        assert_eq!(reg.resolve("port").map(|p| p.system), Some(true));
        assert_eq!(reg.color_hex("nes"), Some(0xd9484d));
        assert!(reg.sort_order("atomiswave") < reg.sort_order("fbneo"));
        assert!(reg.sort_order("easyrpg") < reg.sort_order("other"));
    }

    #[test]
    fn custom_platform_roundtrips_and_drives_folder_hints_and_display_name() {
        let dir = std::env::temp_dir().join(format!(
            "gizlet-platforms-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut entries = PlatformRegistry::default_builtin().entries().to_vec();
        entries.push(PlatformEntry {
            id: "c64".into(),
            name: "C64".into(),
            names: BTreeMap::from([("zh-CN".into(), "康懋达64".into())]),
            color: "#3f51b5".into(),
            aliases: vec!["commodore64".into()],
            folder_hints: vec!["c64".into(), "commodore64".into()],
            sort_order: 370,
            enabled: true,
            system: false,
            preserves_rom_stem: None,
        });
        let reg = PlatformRegistry::from_entries(entries, Some("W/\"etag-1\"".into()));
        reg.save(&dir).unwrap();

        let loaded = PlatformRegistry::load(&dir);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(loaded.etag(), Some("W/\"etag-1\""));
        assert_eq!(loaded.canonical_id("Commodore64"), Some("c64"));
        assert_eq!(loaded.display_name("c64", "zh-CN"), Some("康懋达64"));
        assert_eq!(loaded.display_name("c64", "en"), Some("C64"));
        assert_eq!(loaded.color_hex("c64"), Some(0x3f51b5));
        assert!(loaded.folder_plausible(Some("c64"), "roms/c64/maniac.zip"));
        assert!(!loaded.folder_plausible(Some("c64"), "roms/nes/mario.zip"));
        assert!(loaded.sort_order("c64") < loaded.sort_order("other"));
    }

    #[test]
    fn preserves_rom_stem_covers_arcade_platforms_and_survives_legacy_server_payloads() {
        let builtin = PlatformRegistry::default_builtin();
        for plat in ["fbneo", "neogeo", "mame", "naomi", "atomiswave", "CPS2", "MAME2003Plus"] {
            assert!(builtin.preserves_rom_stem(plat), "{plat} must preserve ROMset stem");
        }
        for plat in ["psx", "PS1", "psp", "dc", "nes", "gba", "pico8", "dos", "j2me", "native"] {
            assert!(!builtin.preserves_rom_stem(plat), "{plat} must keep placeholder stem");
        }

        // Simulate a legacy `/api/v1/platforms` payload omitting `preserves_rom_stem`:
        // known arcade platforms fall back to builtin true, while explicit server flags win.
        let payload = serde_json::json!({
            "schema": 1,
            "platforms": [
                {
                    "id": "fbneo",
                    "name": "FBNeo",
                    "color": "#d9534f",
                    "aliases": ["cps2"],
                    "sort_order": 140,
                    "enabled": true
                },
                {
                    "id": "psx",
                    "name": "PSX",
                    "color": "#4568c7",
                    "sort_order": 230,
                    "enabled": true
                },
                {
                    "id": "cps_custom",
                    "name": "Custom Arcade",
                    "color": "#112233",
                    "sort_order": 400,
                    "enabled": true,
                    "preserves_rom_stem": true
                },
                {
                    "id": "mame",
                    "name": "MAME",
                    "color": "#2b85c9",
                    "sort_order": 160,
                    "enabled": true,
                    "preserves_rom_stem": false
                }
            ]
        });
        let cache: PlatformsCache = serde_json::from_value(payload).unwrap();
        let reg = PlatformRegistry::from_entries(cache.platforms, None);
        assert!(reg.preserves_rom_stem("fbneo"));
        assert!(reg.preserves_rom_stem("cps2"));
        assert!(reg.preserves_rom_stem("neogeo"), "unlisted builtin arcade still falls back");
        assert!(!reg.preserves_rom_stem("psx"));
        assert!(reg.preserves_rom_stem("cps_custom"), "explicit server true honored");
        assert!(!reg.preserves_rom_stem("mame"), "explicit server false honored");
    }
}
