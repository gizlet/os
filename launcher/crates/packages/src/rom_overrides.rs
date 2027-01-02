//! OS persistence wrapper for `device/store/rom-overrides.json` (FileLock + atomic write).
//!
//! Pure data model & invariants live in `gizlet_rom::overrides` (zero negative rules).

pub use gizlet_rom::overrides::{
    canonical_zip_entry_anchor, generic_rom_synthetic_id, generic_rom_title,
    manual_rom_synthetic_id, normalize_platform_segment, rom_file_key, AdditionalBinding,
    CustomCoverRef, ManualRomEntry, RomOverridesFile, ROM_OVERRIDES_SCHEMA,
};
use std::fs;
use std::path::{Path, PathBuf};

const OVERRIDES_FILE: &str = "rom-overrides.json";
const OVERRIDES_LOCK: &str = ".rom-overrides.lock";

pub fn overrides_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(OVERRIDES_FILE)
}

fn lock_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(OVERRIDES_LOCK)
}

/// Loads `<prefix>/device/store/rom-overrides.json`, returning an empty default if missing/corrupt.
pub fn load(prefix: &Path) -> RomOverridesFile {
    let Ok(bytes) = fs::read(overrides_path(prefix)) else {
        return RomOverridesFile::default();
    };
    RomOverridesFile::from_json_bytes(&bytes).unwrap_or_default()
}

/// Atomically persists `overrides` under an advisory file lock.
pub fn save(prefix: &Path, overrides: &RomOverridesFile) -> Result<(), String> {
    let _lock = gizlet_base::FileLock::lock(&lock_path(prefix))
        .map_err(|e| format!("rom-overrides lock failed: {e}"))?;
    let bytes = overrides.to_json_bytes().map_err(|e| e.to_string())?;
    gizlet_base::write_atomic(&overrides_path(prefix), &bytes).map_err(|e| e.to_string())
}

/// Acquires the overrides lock, loads the latest file from disk, applies `mutate`,
/// and atomically writes it back.
pub fn update<F, R>(prefix: &Path, mutate: F) -> Result<(RomOverridesFile, R), String>
where
    F: FnOnce(&mut RomOverridesFile) -> R,
{
    let _lock = gizlet_base::FileLock::lock(&lock_path(prefix))
        .map_err(|e| format!("rom-overrides lock failed: {e}"))?;
    let mut file = load(prefix);
    let ret = mutate(&mut file);
    let bytes = file.to_json_bytes().map_err(|e| e.to_string())?;
    gizlet_base::write_atomic(&overrides_path(prefix), &bytes).map_err(|e| e.to_string())?;
    Ok((file, ret))
}
