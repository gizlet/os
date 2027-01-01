//! OS wrapper around `gizlet_rom::saves` (T#337):
//! - Uses `gizlet_base::platforms::current()` declarative `save_import` policies
//! - Computes exact runtime target `<entry_stem>` via `rom_catalog::resolve_rom_entry_stem()`
//! - Checks `files::DATA_RESERVE` (256 MiB) before writing to `GIZLETVAR`
//! - Assigns non-root package UID via `library.package_uid()` and normalizes
//!   directory/file ownership (`0700`/`0600`) via `gizlet_base::ownership::own_folder()`

use crate::apps::Library;
use crate::local_assets::{self, file_index, MountedVolumes};
use crate::rom_catalog::{self, RomGameRow};
pub use gizlet_rom::saves::{
    discover_save_for_rom, import_save_candidate, import_save_candidates, migrate_profile_saves,
    rom_filename_stem, DirCache, SaveCandidate, SaveImportAction, SaveImportMode, SaveImportState,
    SaveImportSummary,
};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(unix)]
fn check_profile_free_space(profile_root: &Path, need_bytes: u64) -> Result<(), String> {
    use std::os::fd::AsRawFd as _;
    let _ = std::fs::create_dir_all(profile_root);
    let dir = std::fs::File::open(profile_root)
        .map_err(|e| format!("cannot open profile dir {}: {e}", profile_root.display()))?;
    crate::files::require_space(dir.as_raw_fd(), need_bytes.max(1), crate::files::DATA_RESERVE)
        .map_err(|e| format!("insufficient storage space: {e}"))
}

#[cfg(not(unix))]
fn check_profile_free_space(_profile_root: &Path, _need_bytes: u64) -> Result<(), String> {
    Ok(())
}

/// Ensures `<profile>/apps/<app_id>/` and its `saves/` files are owned by the
/// app's fixed non-root UID when user isolation is enforced.
pub fn normalize_save_ownership(library: &Library, profile_root: &Path, app_id: &str) -> Result<(), String> {
    if !gizlet_base::users::enforced() {
        return Ok(());
    }
    let uid = library.package_uid(app_id)?;
    let app_dir = profile_root.join("apps").join(app_id);
    if app_dir.exists() {
        gizlet_base::ownership::own_folder(&app_dir, uid)
            .map_err(|e| format!("cannot fix ownership for {app_id}: {e}"))?;
    }
    Ok(())
}

/// Discovers an eligible legacy battery save on a mounted storage card for a single [`RomGameRow`].
pub fn discover_save_for_game(
    prefix: &Path,
    profile_root: &Path,
    mounted: &MountedVolumes,
    game: &RomGameRow,
    lang: &str,
    dir_cache: &mut DirCache,
) -> Option<SaveCandidate> {
    let platform = game.platform.as_deref()?;
    let reg = gizlet_base::platforms::current();
    let policy = reg.save_import_policy(platform)?;
    let hints = reg.folder_hints(platform);

    let (vol_key, rel_path, zip_entry) = rom_catalog::primary_rom_source_for_game(game)?;
    let vol = mounted.volumes.iter().find(|v| v.key == vol_key)?;
    let resolve_root = file_index::load_volume_file_index(prefix, &vol.key)
        .map(|fi| local_assets::resolve_file_index_root(vol, &fi))
        .unwrap_or_else(|| vol.mount_root.clone());

    let entry_stem = rom_catalog::resolve_rom_entry_stem(game, rel_path, zip_entry)?;

    discover_save_for_rom(
        policy,
        hints,
        &resolve_root,
        rel_path,
        zip_entry,
        &game.id,
        game.name_for(lang),
        platform,
        &entry_stem,
        profile_root,
        dir_cache,
    )
}

/// Batch-discovers legacy battery saves across all provided [`RomGameRow`] entries
/// (both automatic and manual-tab games), sharing one [`DirCache`] across the pass.
pub fn discover_saves_for_games(
    prefix: &Path,
    profile_root: &Path,
    mounted: &MountedVolumes,
    games: &[RomGameRow],
    lang: &str,
) -> Vec<SaveCandidate> {
    let mut cache = DirCache::default();
    let mut seen_apps = std::collections::HashSet::new();
    let mut out = Vec::new();
    for g in games {
        if !seen_apps.insert(g.id.clone()) {
            continue;
        }
        if let Some(cand) = discover_save_for_game(prefix, profile_root, mounted, g, lang, &mut cache) {
            out.push(cand);
        }
    }
    out
}

/// Imports a single discovered battery save with `DATA_RESERVE` check and UID ownership normalization.
pub fn import_one_for_profile(
    library: &Library,
    profile_root: &Path,
    candidate: &SaveCandidate,
    mode: SaveImportMode,
) -> Result<SaveImportAction, String> {
    let need = candidate.source_size.saturating_mul(2).saturating_add(65_536);
    check_profile_free_space(profile_root, need)?;
    let action = import_save_candidate(candidate, mode, now_unix_secs())?;
    if matches!(
        action,
        SaveImportAction::ImportedNew | SaveImportAction::ImportedWithBackup
    ) {
        normalize_save_ownership(library, profile_root, &candidate.app_id)?;
    }
    Ok(action)
}

/// Imports a batch of discovered battery saves with `DATA_RESERVE` check and UID ownership normalization.
pub fn import_batch_for_profile(
    library: &Library,
    profile_root: &Path,
    candidates: &[SaveCandidate],
    mode: SaveImportMode,
) -> Result<SaveImportSummary, String> {
    let total_need: u64 = candidates
        .iter()
        .filter(|c| {
            c.state == SaveImportState::New
                || (c.state == SaveImportState::Conflict && mode == SaveImportMode::AllWithBackup)
        })
        .map(|c| c.source_size.saturating_mul(2).saturating_add(4096))
        .sum();
    if total_need > 0 {
        check_profile_free_space(profile_root, total_need)?;
    }
    let mut summary = import_save_candidates(candidates, mode, now_unix_secs());
    for app_id in &summary.touched_app_ids {
        if let Err(err) = normalize_save_ownership(library, profile_root, app_id) {
            summary.failed.push((app_id.clone(), err));
        }
    }
    Ok(summary)
}

/// Safely migrates battery saves when an already-played generic shell (`old_app_id`)
/// is attached via `AdditionalBinding` to an official Store shell (`new_app_id`).
pub fn migrate_saves_between_apps(
    library: &Library,
    profile_root: &Path,
    old_app_id: &str,
    new_app_id: &str,
    src_entry_stem: Option<&str>,
    dst_entry_stem: Option<&str>,
) -> Result<usize, String> {
    let src_dir = profile_root.join("apps").join(old_app_id).join("saves");
    let dst_dir = profile_root.join("apps").join(new_app_id).join("saves");
    let moved = migrate_profile_saves(
        &src_dir,
        &dst_dir,
        src_entry_stem,
        dst_entry_stem,
        now_unix_secs(),
    )?;
    if moved > 0 {
        normalize_save_ownership(library, profile_root, new_app_id)?;
    }
    Ok(moved)
}
