//! Offline ROM catalog index loader, hidden SquashFS runtime updater, and
//! batched `apps/<id>/` shell materializer (`gizlet/rom-index`).
//!
//! Architecture invariants:
//! - **Dual source**: Compiled-in `gizlet-rom-index` crate guarantees 100% offline
//!   readiness; optional hidden `kind = "runtime"` SquashFS (`io.gizlet.runtime-rom-index`)
//!   is adopted whenever its SemVer (or `(epoch, rev)`) is strictly newer than the built-in baseline.
//! - **Single update authority**: Pure retro ROM shells materialized under standard
//!   `apps/<id>/` are refreshed exclusively when `rom-index` updates or re-indexes,
//!   tagged `managed_by_rom_index = true` so `Store::updates()` skips them (zero false badges)
//!   while retaining `origin.repo` for on-demand Store browsing and manual icon fetching.
//! - **Preservation**: Existing `apps/<id>/icon.png`, all `<profile>/apps/<id>/{saves,states,cheats}`,
//!   and every native app / Port (`App::is_pure_rom_shell() == false`) are strictly untouched.
//! - **Write-storm prevention**: Unchanged `manifest.json` files skip disk writes, and
//!   `origins.json` + `asset-bindings.json` are committed ONCE atomically at the end of a batch.

use crate::apps::{self, AssetKind, Library, Manifest};
use crate::layout::RunnerMounts;
use crate::local_assets::{self, file_index, BindingMode, MountedVolumes, SlotBinding};
use crate::rom_catalog::{self, RomGameRow, RomRulesCache, DIRECT_LAUNCH_VERSION};
use crate::store::{Channel, Origin, Store};
pub use gizlet_rom_index::{
    load_builtin_index, load_from_gz_bytes, load_from_gz_path, RomIndexFile, BUILTIN_VERSION,
    ROM_INDEX_RUNTIME_ID, ROM_INDEX_RUNTIME_REPO, ROM_INDEX_SCHEMA, ROM_INDEX_SQFS_ENTRY,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Where the active [`RomIndexFile`] was loaded from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomIndexSource {
    Builtin,
    ExternalSquashFs,
}

/// Active offline ROM catalog index ready for matching and shell materialization.
#[derive(Clone, Debug)]
pub struct ActiveRomIndex {
    pub index: RomIndexFile,
    pub source: RomIndexSource,
}

impl ActiveRomIndex {
    /// Converts this index into a [`RomRulesCache`] compatible with `rom_catalog` matchers.
    pub fn to_rules_cache(&self) -> RomRulesCache {
        let mut shard_revs: BTreeMap<String, u64> = BTreeMap::new();
        for entry in &self.index.entries {
            let plat = entry
                .platform
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "native".into());
            shard_revs.insert(plat, self.index.rev);
        }
        RomRulesCache {
            schema: gizlet_rom::rules::ROM_RULES_SCHEMA,
            epoch: self.index.epoch.max(1),
            rev: self.index.rev,
            updated_at: format!("rom-index-v{}", self.index.version),
            entries: self.index.entries.clone(),
            shard_revs,
        }
    }

    pub fn version(&self) -> &str {
        &self.index.version
    }
}

/// Outcome of checking/updating the hidden `io.gizlet.runtime-rom-index` SquashFS runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncRomIndexOutcome {
    Updated { version: String },
    AlreadyCurrent { version: String },
}

/// Live progress event emitted during Stage 4 (`materialize_rom_shells_batch`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MaterializeProgress {
    pub done: usize,
    pub total: usize,
    pub current_id: String,
}

/// Summary of one batched `apps/<id>/` shell materialization pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaterializeSummary {
    pub created: usize,
    pub refreshed: usize,
    pub unchanged: usize,
    pub cleaned: usize,
}

impl MaterializeSummary {
    pub fn touched_shells(self) -> usize {
        self.created + self.refreshed + self.cleaned
    }
}

/// Error returned by [`materialize_rom_shells_batch`] that preserves partial mutation counts
/// so callers still refresh in-memory app/origin caches while surfacing the failure to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterializeBatchError {
    pub partial: MaterializeSummary,
    pub message: String,
}

impl std::fmt::Display for MaterializeBatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MaterializeBatchError {}

/// Attempts to load `rom-index.json.gz` from an installed `io.gizlet.runtime-rom-index`
/// SquashFS runtime package. Returns `None` if not installed or unreadable (caller falls
/// back transparently to the compiled-in baseline).
fn try_load_external_rom_index(library: &Library) -> Option<RomIndexFile> {
    let rt = library.find_runtime(ROM_INDEX_RUNTIME_ID).ok()?;
    if let Ok((_, mount_dir, _guard)) =
        RunnerMounts::mount_data_runtime(library, ROM_INDEX_RUNTIME_ID)
    {
        let mounted_gz = mount_dir.join(ROM_INDEX_SQFS_ENTRY);
        if mounted_gz.is_file() {
            return load_from_gz_path(&mounted_gz).ok();
        }
    }
    // Non-root / desktop fallback (e.g. macOS tests or host previews where `mount -t squashfs`
    // does not run): try a directly placed `rom-index.json.gz` inside `rt.dir` or `unsquashfs -cat`.
    let fallback_gz = rt.dir.join(ROM_INDEX_SQFS_ENTRY);
    if fallback_gz.is_file() {
        return load_from_gz_path(&fallback_gz).ok();
    }
    if let Some(rootfs_rel) = rt.manifest.rootfs.as_deref() {
        let sqfs_path = rt.dir.join(rootfs_rel);
        if sqfs_path.is_file() {
            let mut cmd = std::process::Command::new("unsquashfs");
            cmd.args(["-cat"])
                .arg(&sqfs_path)
                .arg(ROM_INDEX_SQFS_ENTRY)
                .stdin(std::process::Stdio::null());
            if let Ok(out) = gizlet_base::process::isolate_child(&mut cmd).output() {
                if out.status.success() && !out.stdout.is_empty() {
                    return load_from_gz_bytes(&out.stdout).ok();
                }
            }
        }
    }
    None
}

/// Loads the active offline ROM catalog index: uses the external `io.gizlet.runtime-rom-index`
/// SquashFS package iff it is installed and strictly newer than the compiled-in crate baseline.
pub fn load_active_rom_index(library: &Library) -> ActiveRomIndex {
    let builtin = load_builtin_index();
    if let Some(ext) = try_load_external_rom_index(library) {
        if ext.is_newer_than(&builtin) {
            return ActiveRomIndex {
                index: ext,
                source: RomIndexSource::ExternalSquashFs,
            };
        }
    }
    ActiveRomIndex {
        index: builtin,
        source: RomIndexSource::Builtin,
    }
}

/// Checks Gizlet Store for a newer `github.com/gizlet/rom-index` (`io.gizlet.runtime-rom-index`)
/// SquashFS runtime and installs/updates it when strictly newer than the active index.
///
/// Offline or transient network errors return `Err(...)` so callers can treat them as non-fatal
/// and continue immediately using the compiled-in / existing index.
pub fn sync_rom_index_runtime(
    library: &Library,
    store: &Store,
    channel: Option<Channel>,
) -> Result<SyncRomIndexOutcome, String> {
    let active = load_active_rom_index(library);
    let (offer, resolved_channel) = store
        .offer_on(ROM_INDEX_RUNTIME_REPO, channel)
        .map_err(|e| e.to_string())?;
    let offered_version = offer.version.trim().to_string();
    if offered_version.is_empty() {
        return Err("rom-index Store offer has empty version".into());
    }
    if RomIndexFile::compare_version(&offered_version, active.version()) != std::cmp::Ordering::Greater
    {
        return Ok(SyncRomIndexOutcome::AlreadyCurrent {
            version: active.version().to_string(),
        });
    }
    store
        .install(library, ROM_INDEX_RUNTIME_REPO, Some(resolved_channel), &mut |_| {})
        .map_err(|e| e.to_string())?;
    Ok(SyncRomIndexOutcome::Updated {
        version: offered_version,
    })
}

fn is_pure_rom_platform(platform: Option<&str>) -> bool {
    let plat = platform
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    !plat.is_empty() && !matches!(plat.as_str(), "native" | "port" | "portmaster")
}

/// Detects an existing icon file inside `app_dir` (`icon.png`, or whatever regular file an
/// existing `manifest.json` referenced) so `rom-index` refreshes NEVER clobber user/Store icons.
fn existing_preserved_icon(app_dir: &Path, existing_app: Option<&apps::App>) -> Option<String> {
    if let Some(app) = existing_app {
        if let Some(icon_rel) = app.manifest.icon.as_deref() {
            if !icon_rel.trim().is_empty() && app_dir.join(icon_rel).is_file() {
                return Some(icon_rel.to_string());
            }
        }
    }
    if app_dir.join("icon.png").is_file() {
        return Some("icon.png".to_string());
    }
    None
}

fn resolve_primary_slot_binding(
    mounted: &MountedVolumes,
    resolve_roots: &HashMap<String, PathBuf>,
    game: &RomGameRow,
) -> Option<(String, SlotBinding)> {
    let resolve = |slot_name: &str,
                   mode: BindingMode,
                   vol_key: &str,
                   display_path: &str,
                   zip_entry: &Option<String>,
                   zip_entry_b64: &Option<String>|
     -> Option<(String, SlotBinding)> {
        if !file_index::is_safe_relative_path(display_path) {
            return None;
        }
        let vol = mounted.volumes.iter().find(|v| v.key == vol_key)?;
        let resolve_root = resolve_roots
            .get(&vol.key)
            .cloned()
            .unwrap_or_else(|| vol.mount_root.clone());
        let full_path = resolve_root.join(display_path);
        if !full_path.is_file() {
            return None;
        }
        let vol_root = if !local_assets::is_forbidden_path(&vol.mount_root, true) {
            vol.mount_root.to_string_lossy().into_owned()
        } else {
            resolve_root.to_string_lossy().into_owned()
        };
        Some((
            slot_name.to_string(),
            SlotBinding {
                mode,
                kind: AssetKind::File,
                volume: Some(vol.key.clone()),
                volume_root: Some(vol_root),
                path: full_path.to_string_lossy().into_owned(),
                zip_entry: zip_entry.clone(),
                zip_entry_b64: zip_entry_b64.clone(),
            },
        ))
    };

    if let Some(m) = &game.manual_source {
        resolve(
            "rom",
            BindingMode::Manual,
            &m.volume_key,
            &m.display_path,
            &m.zip_entry,
            &m.zip_entry_b64,
        )
    } else if let Some(g) = &game.generic_source {
        resolve(
            &g.asset,
            BindingMode::Auto,
            &g.volume_key,
            &g.display_path,
            &g.zip_entry,
            &g.zip_entry_b64,
        )
    } else if let Some(ex) = &game.exact_source {
        let mode = if ex.is_additional_binding {
            BindingMode::Manual
        } else {
            BindingMode::Auto
        };
        resolve(
            &ex.slot_name,
            mode,
            &ex.volume_key,
            &ex.display_path,
            &ex.zip_entry,
            &ex.zip_entry_b64,
        )
    } else {
        None
    }
}

fn path_confirmed_missing(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
    )
}

/// Verifies that a removable storage volume is STILL live and mounted (preventing mid-indexing
/// hot-unplug from being mistaken for deleted ROMs) before allowing stale-shell cleanup.
fn volume_confirmed_live(
    vk: &str,
    vol_mount_root: &Path,
    resolve_root: &Path,
    live_mounted: Option<&MountedVolumes>,
) -> bool {
    // On Linux devices, re-verify the live mount table UUID for any real volume outside temp dirs
    // so an ejected card whose empty mountpoint dir still exists under `/media/...` is never cleaned.
    if let Some(live) = live_mounted {
        if !vol_mount_root.starts_with(std::env::temp_dir())
            && !live.volumes.iter().any(|v| v.key == vk)
        {
            return false;
        }
    }
    // Confirm the storage root is currently readable (a yanked card or stale mount yields EIO/ENOENT).
    fs::read_dir(resolve_root).is_ok()
}

/// Batch-materializes and refreshes standard Gizlet empty shells directly in `apps/<id>/`
/// for all matched pure retro ROMs on mounted cards.
///
/// Guarantees:
/// - Writes standard Schema 5 `manifest.json` compatible with legacy installed shells and
///   custom launchers; skips unchanged manifests to avoid flash wear.
/// - Preserves any existing `apps/<id>/icon.png` and NEVER touches `<profile>/apps/<id>/saves/`.
/// - NEVER touches native apps or Ports (`!app.is_pure_rom_shell()`).
/// - Cleans stale auto-managed shells ONLY when their bound card is re-verified as live/online
///   and EVERY bound ROM slot returns `ErrorKind::NotFound` (offline/ejected cards and I/O errors
///   keep their shells intact).
/// - Serializes package validation, in-place manifest writes, stale-shell cleanup, `origins.json`,
///   and `asset-bindings.json` under the canonical `Store::lock -> Library::lock_waiting` locks
///   using a single-pass O(1) directory index (`WritableAppsIndex`).
#[allow(clippy::too_many_arguments)]
pub fn materialize_rom_shells_batch<F>(
    prefix: &Path,
    library: &Library,
    store: &Store,
    rules: &RomRulesCache,
    mounted: &MountedVolumes,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<MaterializeSummary, MaterializeBatchError>
where
    F: FnMut(&MaterializeProgress),
{
    // Phase 1 (unlocked, read-only): collect pure retro ROM candidates from cached card scans
    // and user overrides. All package validation, writes, deletions, and origin commits happen
    // atomically in Phase 2 while holding both Store and Library locks.
    let (cards, match_caches) = rom_catalog::list_rom_cards(prefix, mounted);
    let pre_installed_apps = library.scan();
    let mut installed_runtime_specs = HashSet::new();
    for rt in library.runtimes() {
        installed_runtime_specs.insert(rt.id().to_ascii_lowercase());
        if let Some(repo) = library.runtime_origin_repo(rt.id()) {
            installed_runtime_specs.insert(repo.to_ascii_lowercase());
        }
    }
    let pre_bindings = local_assets::load_bindings(prefix);
    let overrides = crate::rom_overrides::load(prefix);
    // Pre-compute per-volume resolve roots ONCE so materializing thousands of ROM shells
    // never re-reads or re-parses `file-index/*.json.gz` per game.
    let resolve_roots: HashMap<String, PathBuf> = mounted
        .volumes
        .iter()
        .map(|vol| {
            let root = file_index::load_volume_file_index(prefix, &vol.key)
                .map(|fi| local_assets::resolve_file_index_root(vol, &fi))
                .unwrap_or_else(|| vol.mount_root.clone());
            (vol.key.clone(), root)
        })
        .collect();

    let built = rom_catalog::build_rom_games_full(
        rules,
        &cards,
        &match_caches,
        None,
        &pre_installed_apps,
        &installed_runtime_specs,
        &HashSet::new(),
        &pre_bindings,
        &overrides,
        "en",
    );
    let manual_rows = rom_catalog::build_manual_rom_games(
        &overrides,
        &cards,
        &pre_installed_apps,
        &installed_runtime_specs,
        &HashSet::new(),
        "en",
    );

    // Collect pure retro ROM candidates whose required files are on currently online cards.
    let mut candidates: Vec<RomGameRow> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for row in built.games.into_iter().chain(manual_rows) {
        if !row.online
            || !row.can_direct_launch
            || !is_pure_rom_platform(row.platform.as_deref())
            || row.runner.as_deref().is_none_or(|r| r.trim().is_empty())
            || row.entry.as_deref().is_none_or(|e| e.trim().is_empty())
        {
            continue;
        }
        if !gizlet_base::names::is_valid_id(&row.id) {
            continue;
        }
        if seen_ids.insert(row.id.clone()) {
            candidates.push(row);
        }
    }

    let total = candidates.len();
    let apps_lock_dir = library.apps_lock_dir();

    // Phase 2 (locked): hold BOTH `Store::lock` and `Library::lock_waiting` across the entire
    // validation, in-place manifest write, stale-shell cleanup, `origins.json` commit, AND
    // `asset-bindings.json` commit so concurrent Store/inbox/Wi-Fi installs can never race.
    let _store_lock = store.lock_for_batch(library).map_err(|message| MaterializeBatchError {
        partial: MaterializeSummary::default(),
        message,
    })?;
    let _lib_lock = library.lock_waiting().map_err(|message| MaterializeBatchError {
        partial: MaterializeSummary::default(),
        message,
    })?;
    let _ = fs::create_dir_all(&apps_lock_dir);

    let live_installed_apps = library.scan_locked();
    let live_installed_by_id: HashMap<&str, &apps::App> =
        live_installed_apps.iter().map(|a| (a.id(), a)).collect();
    let mut apps_index = library.snapshot_writable_apps_index();
    let mut origins = store.origins();
    let live_bindings = local_assets::load_bindings(prefix);

    let mut summary = MaterializeSummary::default();
    let mut origins_changed = false;
    let mut binding_upserts: BTreeMap<String, BTreeMap<String, SlotBinding>> = BTreeMap::new();
    let mut active_shell_ids: HashSet<String> = HashSet::new();

    for (idx, game) in candidates.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        on_progress(&MaterializeProgress {
            done: idx,
            total,
            current_id: game.id.clone(),
        });

        if library.check_app_kind_conflict(&game.id).is_err() {
            continue;
        }
        let existing_app = live_installed_by_id.get(game.id.as_str()).copied();
        if let Some(existing) = existing_app {
            // Re-verified while locked: never clobber native apps, Ports, or pending `.gzl` files.
            if existing.is_pending_gzl() || !existing.is_pure_rom_shell() {
                continue;
            }
        }
        let Some(runner) = game.runner.as_deref().filter(|r| !r.trim().is_empty()) else {
            continue;
        };
        let Some(entry) = game.entry.as_deref().filter(|e| !e.trim().is_empty()) else {
            continue;
        };
        let Some((primary_slot, primary_binding)) =
            resolve_primary_slot_binding(mounted, &resolve_roots, game)
        else {
            continue;
        };

        // O(1) in-place directory resolution via single-pass `WritableAppsIndex`: preserves
        // user-renamed 4-partition TF1 folders (e.g. `apps/Contra/`) and their `icon.png`
        // without creating duplicates or scanning the growing directory per ROM.
        let Ok(app_dir) = apps_index.resolve_for_write(&game.id) else {
            continue;
        };
        // Skip apps that are currently running so we never mutate active manifests.
        let Ok(_not_running) = library.not_running(&apps_lock_dir, &game.id) else {
            active_shell_ids.insert(game.id.clone());
            continue;
        };

        let is_standalone = game.generic_source.is_some() || game.manual_source.is_some();
        let preserve_stem = game
            .platform
            .as_deref()
            .is_some_and(|p| gizlet_base::platforms::current().preserves_rom_stem(p));
        let resolved_entry = if let Some(m) = &game.manual_source {
            let source_name = m.zip_entry.as_deref().unwrap_or(m.display_path.as_str());
            local_assets::resolve_file_mount_for_source(entry, source_name, preserve_stem)
        } else if let Some(src) = &game.generic_source {
            let source_name = src.zip_entry.as_deref().unwrap_or(src.display_path.as_str());
            local_assets::resolve_file_mount_for_source(entry, source_name, preserve_stem)
        } else {
            entry.to_string()
        };

        let assets_json: Vec<serde_json::Value> = if game.manual_source.is_some() {
            vec![serde_json::json!({
                "name": "rom",
                "kind": AssetKind::File,
                "mount": &resolved_entry,
                "download": false,
                "required": true,
            })]
        } else if let Some(src) = &game.generic_source {
            vec![serde_json::json!({
                "name": src.asset,
                "kind": AssetKind::File,
                "mount": &resolved_entry,
                "download": false,
                "required": true,
            })]
        } else {
            game.slots
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "name": s.asset,
                        "kind": s.kind,
                        "mount": s.mount,
                        "download": false,
                        "required": s.required,
                        "detect": s.detect,
                    })
                })
                .collect()
        };

        let preserved_icon = existing_preserved_icon(&app_dir, existing_app);

        let mut manifest_obj = serde_json::json!({
            "schema": 5,
            "kind": "app",
            "runtime": 1,
            "id": game.id,
            "name": if game.name.trim().is_empty() { &game.id } else { &game.name },
            "names": game.names,
            "category": "game",
            "version": DIRECT_LAUNCH_VERSION,
            "tier": "lite",
            "target": apps::device_target(),
            "entry": &resolved_entry,
            "runner": runner,
            "args": game.args,
            "assets": assets_json,
        });
        if let Some(obj) = manifest_obj.as_object_mut() {
            if !game.runtimes.is_empty() {
                obj.insert("runtimes".into(), serde_json::json!(game.runtimes));
            }
            if let Some(plat) = &game.platform {
                obj.insert("platform".into(), serde_json::json!(plat));
            }
            if let Some(color) = &game.color {
                obj.insert("color".into(), serde_json::json!(color));
            }
            if !game.tags.is_empty() {
                obj.insert("tags".into(), serde_json::json!(game.tags));
            }
            if let Some(icon) = &preserved_icon {
                obj.insert("icon".into(), serde_json::json!(icon));
            }
        }

        let Ok(manifest_text) = serde_json::to_string_pretty(&manifest_obj) else {
            continue;
        };
        let Ok(manifest) = Manifest::parse(&manifest_text) else {
            continue;
        };

        if fs::create_dir_all(&app_dir).is_err() {
            continue;
        }
        let _ = gizlet_base::users::set_mode(&app_dir, 0o755);

        for asset in &manifest.assets {
            if !asset.mount.is_empty() {
                let target = app_dir.join(&asset.mount);
                if !target.exists() {
                    let _ = local_assets::ensure_bind_target(&target, asset.kind);
                }
            }
        }

        let manifest_path = app_dir.join("manifest.json");
        let existed = manifest_path.is_file();
        let unchanged = existed
            && fs::read(&manifest_path)
                .ok()
                .is_some_and(|prev| prev == manifest_text.as_bytes());
        if !unchanged {
            if gizlet_base::write_atomic(&manifest_path, manifest_text.as_bytes()).is_err() {
                continue;
            }
            let _ = gizlet_base::users::set_mode(&manifest_path, 0o644);
            if existed {
                summary.refreshed += 1;
            } else {
                summary.created += 1;
                apps_index.record_created(&game.id, app_dir.clone());
            }
        } else {
            summary.unchanged += 1;
        }

        active_shell_ids.insert(game.id.clone());

        let prev_origin = origins.get(&game.id);
        let origin = Origin {
            repo: if is_standalone {
                String::new()
            } else {
                game.repo.clone()
            },
            category: Some("game".into()),
            platform: game.platform.clone(),
            requires_local_assets: true,
            managed_by_rom_index: true,
            prefer_store_icon: prev_origin.is_some_and(|o| o.prefer_store_icon),
            tags: (!game.tags.is_empty()).then(|| game.tags.clone()),
            repository_id: prev_origin.and_then(|o| o.repository_id),
            version: DIRECT_LAUNCH_VERSION.into(),
            tag: DIRECT_LAUNCH_VERSION.into(),
            sha256: String::new(),
            channel: Channel::Stable,
            assets: None,
            other: prev_origin.map(|o| o.other.clone()).unwrap_or_default(),
        };
        if origins.get(&game.id) != Some(&origin) {
            origins.insert(game.id.clone(), origin);
            origins_changed = true;
        }

        let mut app_slots = BTreeMap::new();
        app_slots.insert(primary_slot.clone(), primary_binding);
        // Also bind any matched secondary slots (e.g., optional/required BIOS slots) from
        // cached volume matches so BIOS-dependent consoles work right after materialization.
        if !is_standalone {
            for slot in game.slots.iter().filter(|s| s.asset != primary_slot) {
                for card in cards.iter().filter(|c| c.online) {
                    let Some(mc) = match_caches.get(&card.volume_key) else {
                        continue;
                    };
                    let hit = mc
                        .results
                        .iter()
                        .find_map(|r| {
                            let repo_matches = game.repo.is_empty()
                                || r.repo.eq_ignore_ascii_case(&game.repo);
                            if r.id == game.id && r.asset == slot.asset && repo_matches {
                                r.matches.first()
                            } else {
                                None
                            }
                        })
                        .or_else(|| {
                            mc.results.iter().find_map(|r| {
                                if r.id == game.id && r.asset == slot.asset && r.repo.is_empty() {
                                    r.matches.first()
                                } else {
                                    None
                                }
                            })
                        });
                    let Some(m) = hit else { continue };
                    let Some(vol) = mounted.volumes.iter().find(|v| v.key == card.volume_key)
                    else {
                        continue;
                    };
                    let resolve_root = resolve_roots
                        .get(&vol.key)
                        .cloned()
                        .unwrap_or_else(|| vol.mount_root.clone());
                    let full_path = resolve_root.join(&m.display_path);
                    let exists = if slot.kind == AssetKind::Dir {
                        full_path.is_dir()
                    } else {
                        full_path.is_file()
                    };
                    if !exists {
                        continue;
                    }
                    let vol_root = if !local_assets::is_forbidden_path(&vol.mount_root, true) {
                        vol.mount_root.to_string_lossy().into_owned()
                    } else {
                        resolve_root.to_string_lossy().into_owned()
                    };
                    app_slots.insert(
                        slot.asset.clone(),
                        SlotBinding {
                            mode: BindingMode::Auto,
                            kind: slot.kind,
                            volume: Some(vol.key.clone()),
                            volume_root: Some(vol_root),
                            path: full_path.to_string_lossy().into_owned(),
                            zip_entry: m.zip_entry.clone(),
                            zip_entry_b64: m.zip_entry_b64.clone(),
                        },
                    );
                    break;
                }
            }
        }
        binding_upserts.insert(game.id.clone(), app_slots);
    }

    // Cleanup stale auto-managed ROM shells whose card is STILL LIVE & ONLINE and whose ROM was
    // confirmed deleted (`ErrorKind::NotFound`). Hot-unplugged cards, I/O errors, offline cards,
    // and saves under `<profile>/apps/<id>/` are NEVER touched.
    let mut binding_removals: Vec<String> = Vec::new();
    if !cancel.load(Ordering::Acquire) {
        let vol_by_key: HashMap<&str, &local_assets::VolumeInfo> = mounted
            .volumes
            .iter()
            .map(|v| (v.key.as_str(), v))
            .collect();
        let mut dead_vols: HashSet<String> = HashSet::new();

        for app in &live_installed_apps {
            let id = app.id();
            if active_shell_ids.contains(id)
                || !app.is_pure_rom_shell()
                || app.is_pending_gzl()
            {
                continue;
            }
            if !origins.get(id).is_some_and(|o| o.managed_by_rom_index) {
                continue;
            }
            let Some(app_slots) = live_bindings.apps.get(id) else {
                continue;
            };
            // Re-verify live mount state before EACH deletion (never trusting a stale pre-loop
            // liveness cache) so a card removed mid-cleanup immediately stops deletions for it.
            let mut candidate_vols: Vec<&str> = Vec::new();
            let all_online_and_missing = !app_slots.is_empty()
                && app_slots.values().all(|slot| {
                    if slot.mode == BindingMode::Unpacked {
                        return false;
                    }
                    let Some(vk) = slot.volume.as_deref() else {
                        return false;
                    };
                    if dead_vols.contains(vk) || !match_caches.contains_key(vk) {
                        return false;
                    }
                    let Some(&vol) = vol_by_key.get(vk) else {
                        return false;
                    };
                    let cur_root = resolve_roots
                        .get(vk)
                        .map(PathBuf::as_path)
                        .unwrap_or(vol.mount_root.as_path());
                    let live_now = cfg!(target_os = "linux").then(MountedVolumes::detect);
                    if !volume_confirmed_live(vk, &vol.mount_root, cur_root, live_now.as_ref()) {
                        dead_vols.insert(vk.to_owned());
                        return false;
                    }
                    if !path_confirmed_missing(Path::new(&slot.path)) {
                        return false;
                    }
                    if let Some(old_root) = slot.volume_root.as_deref() {
                        if let Ok(rel) = Path::new(&slot.path).strip_prefix(old_root) {
                            if !path_confirmed_missing(&cur_root.join(rel)) {
                                return false;
                            }
                        }
                    }
                    candidate_vols.push(vk);
                    true
                });
            if all_online_and_missing {
                let Ok(_not_running) = library.not_running(&apps_lock_dir, id) else {
                    continue;
                };
                // Final post-stat mount liveness check immediately before unlinking the shell dir.
                let live_final = cfg!(target_os = "linux").then(MountedVolumes::detect);
                let still_live = candidate_vols.iter().all(|&vk| {
                    let Some(&vol) = vol_by_key.get(vk) else {
                        return false;
                    };
                    let cur_root = resolve_roots
                        .get(vk)
                        .map(PathBuf::as_path)
                        .unwrap_or(vol.mount_root.as_path());
                    let ok = volume_confirmed_live(vk, &vol.mount_root, cur_root, live_final.as_ref());
                    if !ok {
                        dead_vols.insert(vk.to_owned());
                    }
                    ok
                });
                if !still_live {
                    continue;
                }
                let Some(app_dir) = apps_index.existing_dir(id).cloned() else {
                    continue;
                };
                if app_dir.is_dir() && fs::remove_dir_all(&app_dir).is_ok() {
                    apps_index.record_removed(id);
                    summary.cleaned += 1;
                    if origins.remove(id).is_some() {
                        origins_changed = true;
                    }
                    binding_removals.push(id.to_string());
                }
            }
        }
    }

    // Commit `origins.json` and `asset-bindings.json` WHILE STILL HOLDING BOTH `_store_lock`
    // and `_lib_lock` so no concurrent install can interleave between manifest/origin/binding writes.
    if origins_changed {
        store
            .write_origins_locked(&origins)
            .map_err(|message| MaterializeBatchError {
                partial: summary,
                message,
            })?;
    }
    if !binding_upserts.is_empty() || !binding_removals.is_empty() {
        local_assets::update_bindings(prefix, |bindings| {
            let mut changed = false;
            for id in &binding_removals {
                if bindings.apps.remove(id).is_some() {
                    changed = true;
                }
            }
            for (app_id, slots) in &binding_upserts {
                let entry = bindings.apps.entry(app_id.clone()).or_default();
                for (slot_name, slot_binding) in slots {
                    let existing_protected = entry
                        .get(slot_name)
                        .is_some_and(|prev| prev.mode.is_protected());
                    if existing_protected && !slot_binding.mode.is_protected() {
                        continue;
                    }
                    if entry.get(slot_name) != Some(slot_binding) {
                        entry.insert(slot_name.clone(), slot_binding.clone());
                        changed = true;
                    }
                }
            }
            Ok((changed, ()))
        })
        .map_err(|message| MaterializeBatchError {
            partial: summary,
            message,
        })?;
    }

    drop(_lib_lock);
    drop(_store_lock);

    on_progress(&MaterializeProgress {
        done: total,
        total,
        current_id: String::new(),
    });

    Ok(summary)
}
