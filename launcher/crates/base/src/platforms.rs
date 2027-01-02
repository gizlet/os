//! Database-backed runtime platform registry (`GET /api/v1/platforms`), persisted atomically
//! to `<prefix>/device/store/platforms.json` with a compiled-in 36-platform fallback
//! provided by `gizlet-rom` (`spec/platforms.json`).

use crate::write_atomic;
pub use gizlet_rom::platforms::{
    PlatformEntry, PlatformRegistry, PlatformsCache, SaveImportField, SaveImportPolicy,
    DEFAULT_MAX_SAVE_BYTES, PLATFORMS_SCHEMA,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

const PLATFORMS_FILE: &str = "platforms.json";

pub fn cache_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(PLATFORMS_FILE)
}

/// Loads `<prefix>/device/store/platforms.json`, falling back to `PlatformRegistry::default_builtin()`.
pub fn load(prefix: &Path) -> PlatformRegistry {
    let path = cache_path(prefix);
    let Ok(bytes) = fs::read(&path) else {
        return PlatformRegistry::default_builtin();
    };
    PlatformRegistry::from_cache_json(&bytes).unwrap_or_else(PlatformRegistry::default_builtin)
}

/// Atomically persists `registry` to `<prefix>/device/store/platforms.json`.
pub fn save(registry: &PlatformRegistry, prefix: &Path) -> Result<(), String> {
    let bytes = registry.to_cache_json().map_err(|e| e.to_string())?;
    write_atomic(&cache_path(prefix), &bytes).map_err(|e| e.to_string())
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
    update_current(load(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn custom_platform_roundtrips_through_disk_cache() {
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
            save_import: SaveImportField::Unspecified,
        });
        let reg = PlatformRegistry::from_entries(entries, Some("W/\"etag-1\"".into()));
        save(&reg, &dir).unwrap();

        let loaded = load(&dir);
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
}
