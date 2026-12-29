//! Native ROM & Port discovery catalog (`我的 ROM`), incremental rule sync
//! (`GET /api/v1/asset-rules?since=<rev>`), per-card persisted match caches,
//! multi-card online/offline enumeration, and offline direct-launch shell
//! provisioning for zero-code shared-runtime retro games.

use crate::apps::{self, App, AssetKind, DetectRule, Library, Manifest};
use crate::local_assets::file_index::{self, VolumeFileIndex, VolumeFileIndexSummary};
use crate::local_assets::{
    self, AssetRuleEntry, AssetRuleSource, CompiledStatelessMatcher, MountedVolumes, ScanMode,
    ScanPhase, ScanProgress, ScanRunError, StatelessMatch, StatelessRuleResult, VolumeInfo,
};
use crate::store::{Channel, Origin, Store};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ROM_RULES_SCHEMA: u32 = 1;
pub const ROM_MATCH_CACHE_SCHEMA: u32 = 1;
/// Synthetic version tag written to offline direct-launch shells so Store updates
/// seamlessly upgrade them to the full Store package while preserving user saves.
pub const DIRECT_LAUNCH_VERSION: &str = "0.0.0-direct";

const ROM_RULES_FILE: &str = "rom-rules.json";
const ROM_MATCHES_DIR: &str = "rom-matches";

fn default_true() -> bool {
    true
}

fn default_one_u32() -> u32 {
    1
}

fn default_one_u64() -> u64 {
    1
}

fn now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = mp + if mp < 10 { 3 } else { -9 };
    let yr = y + i64::from(mo <= 2);
    format!("{yr:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// One asset-slot rule synchronized from `GET /api/v1/asset-rules`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RomRuleEntry {
    pub repo: String,
    pub id: String,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub device_icon_url: Option<String>,
    #[serde(default)]
    pub runner: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub can_direct_launch: bool,
    pub asset: String,
    #[serde(default)]
    pub kind: AssetKind,
    #[serde(default)]
    pub mount: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub download: bool,
    #[serde(default)]
    pub detect: Vec<DetectRule>,
}

impl RomRuleEntry {
    pub fn name_for(&self, lang: &str) -> &str {
        if let Some(exact) = self.names.get(lang).filter(|s| !s.trim().is_empty()) {
            return exact;
        }
        let lower = lang.to_ascii_lowercase();
        for (k, v) in &self.names {
            if !v.trim().is_empty() && k.to_ascii_lowercase() == lower {
                return v;
            }
        }
        if let Some(prefix) = lower.split(['-', '_']).next() {
            for (k, v) in &self.names {
                if !v.trim().is_empty() && k.to_ascii_lowercase().starts_with(prefix) {
                    return v;
                }
            }
        }
        if !self.name.trim().is_empty() {
            &self.name
        } else {
            &self.id
        }
    }

    pub fn to_asset_rule_entry(&self) -> AssetRuleEntry {
        AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: self.repo.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            names: self.names.clone(),
            asset: self.asset.clone(),
            kind: self.kind,
            mount: self.mount.clone(),
            required: self.required,
            download: self.download,
            detect: self.detect.clone(),
        }
    }
}

/// Tombstone entry from `GET /api/v1/asset-rules`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RomRuleDelete {
    pub repo: String,
    pub asset: String,
}

/// One page returned by `GET /api/v1/asset-rules?since=<rev>&limit=<n>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetRuleDiffPage {
    #[serde(default = "default_one_u32")]
    pub schema: u32,
    #[serde(default = "default_one_u64")]
    pub epoch: u64,
    #[serde(default)]
    pub since: u64,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub latest_rev: Option<u64>,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_since: Option<u64>,
    #[serde(default, alias = "upserts")]
    pub entries: Vec<RomRuleEntry>,
    #[serde(default, alias = "deletes")]
    pub deleted: Vec<RomRuleDelete>,
}

/// Local incrementally synchronized rule cache (`<prefix>/device/store/rom-rules.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RomRulesCache {
    #[serde(default = "default_one_u32")]
    pub schema: u32,
    #[serde(default = "default_one_u64")]
    pub epoch: u64,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub entries: Vec<RomRuleEntry>,
}

impl Default for RomRulesCache {
    fn default() -> Self {
        Self {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 0,
            updated_at: String::new(),
            entries: Vec::new(),
        }
    }
}

impl RomRulesCache {
    /// Applies one diff page, returning `true` when entries, epoch, or rev changed.
    pub fn apply_diff(&mut self, page: AssetRuleDiffPage) -> bool {
        let mut changed = false;
        let reset = page.reset || (self.epoch != 0 && page.epoch != self.epoch);
        if reset {
            if !self.entries.is_empty() || self.epoch != page.epoch {
                changed = true;
            }
            self.entries.clear();
            self.epoch = page.epoch;
        } else if self.epoch == 0 {
            self.epoch = page.epoch.max(1);
        }

        if !page.entries.is_empty() || !page.deleted.is_empty() {
            let mut map: BTreeMap<(String, String), RomRuleEntry> = self
                .entries
                .drain(..)
                .map(|e| ((e.repo.to_ascii_lowercase(), e.asset.clone()), e))
                .collect();
            for del in page.deleted {
                if map
                    .remove(&(del.repo.to_ascii_lowercase(), del.asset))
                    .is_some()
                {
                    changed = true;
                }
            }
            for mut entry in page.entries {
                let key = (entry.repo.to_ascii_lowercase(), entry.asset.clone());
                if entry.tags.is_empty() {
                    if let Some(prev) = map.get(&key) {
                        if !prev.tags.is_empty() {
                            entry.tags = prev.tags.clone();
                        }
                    }
                }
                if map.get(&key) != Some(&entry) {
                    changed = true;
                }
                map.insert(key, entry);
            }
            self.entries = map.into_values().collect();
        }

        if page.rev != self.rev {
            self.rev = page.rev;
            changed = true;
        }
        self.schema = ROM_RULES_SCHEMA;
        if changed || self.updated_at.is_empty() {
            self.updated_at = now_iso8601();
        }
        changed
    }

    pub fn unique_game_count(&self) -> usize {
        self.entries
            .iter()
            .map(|e| e.id.as_str())
            .collect::<HashSet<_>>()
            .len()
    }
}

pub fn rom_rules_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(ROM_RULES_FILE)
}

/// Lightweight `(mtime, byte_len)` metadata stamp for `rom-rules.json` so background
/// reloads can skip re-reading and parsing multi-MB rule caches when unchanged.
pub fn rom_rules_stamp(prefix: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(rom_rules_path(prefix)).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub fn load_rom_rules(prefix: &Path) -> RomRulesCache {
    let path = rom_rules_path(prefix);
    let Ok(bytes) = fs::read(&path) else {
        return RomRulesCache::default();
    };
    serde_json::from_slice::<RomRulesCache>(&bytes)
        .ok()
        .filter(|c| c.schema == ROM_RULES_SCHEMA)
        .unwrap_or_default()
}

pub fn save_rom_rules(prefix: &Path, cache: &RomRulesCache) -> Result<(), String> {
    let path = rom_rules_path(prefix);
    let bytes = serde_json::to_vec(cache).map_err(|e| e.to_string())?;
    crate::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

/// Incrementally pulls all pending diff pages from `GET /api/v1/asset-rules`
/// and saves `rom-rules.json` atomically.
pub fn sync_rom_rules_incremental(
    prefix: &Path,
    store: &Store,
) -> Result<(RomRulesCache, bool), String> {
    let _ = store.sync_platforms();
    let mut cache = load_rom_rules(prefix);
    let mut since = if cache.entries.is_empty() { 0 } else { cache.rev };
    let mut changed = false;
    let mut did_reset_retry = false;

    for _ in 0..32 {
        let page = store
            .asset_rules_diff(since, 500)
            .map_err(|e| e.to_string())?;
        if since > 0 && page.epoch != cache.epoch && !did_reset_retry {
            did_reset_retry = true;
            cache.entries.clear();
            cache.epoch = page.epoch;
            cache.rev = 0;
            since = 0;
            changed = true;
            continue;
        }
        let has_more = page.has_more;
        let next = page.next_since;
        let page_rev = page.rev;
        if cache.apply_diff(page) {
            changed = true;
        }
        if !has_more {
            break;
        }
        let Some(next_since) = next.filter(|&n| n > since) else {
            if page_rev > since {
                since = page_rev;
                continue;
            }
            break;
        };
        since = next_since;
    }

    if changed || !rom_rules_path(prefix).exists() {
        save_rom_rules(prefix, &cache)?;
    }
    Ok((cache, changed))
}

/// Per-volume persisted ROM match results (`<prefix>/device/store/rom-matches/<hash>.json`),
/// enabling instant browsing of both online and unplugged (offline) storage cards.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMatchCache {
    #[serde(default = "default_one_u32")]
    pub schema: u32,
    pub volume_key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub indexed_at: String,
    #[serde(default)]
    pub scan_mode: ScanMode,
    #[serde(default)]
    pub rules_epoch: u64,
    #[serde(default)]
    pub rules_rev: u64,
    /// True when generated offline via filename-only preview without touching the card.
    #[serde(default)]
    pub offline_preview: bool,
    #[serde(default)]
    pub results: Vec<StatelessRuleResult>,
}

impl VolumeMatchCache {
    pub fn matched_game_ids(&self) -> HashSet<&str> {
        self.results
            .iter()
            .filter(|r| !r.matches.is_empty())
            .map(|r| r.id.as_str())
            .collect()
    }
}

pub fn rom_matches_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(ROM_MATCHES_DIR)
}

pub fn volume_match_cache_path(prefix: &Path, volume_key: &str) -> PathBuf {
    let digest = Sha256::digest(volume_key.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    rom_matches_dir(prefix).join(format!("{hex}.json"))
}

pub fn load_volume_match_cache(prefix: &Path, volume_key: &str) -> Option<VolumeMatchCache> {
    let path = volume_match_cache_path(prefix, volume_key);
    let bytes = fs::read(&path).ok()?;
    let parsed: VolumeMatchCache = serde_json::from_slice(&bytes).ok()?;
    (parsed.schema == ROM_MATCH_CACHE_SCHEMA && parsed.volume_key == volume_key).then_some(parsed)
}

pub fn save_volume_match_cache(prefix: &Path, cache: &VolumeMatchCache) -> Result<(), String> {
    let path = volume_match_cache_path(prefix, &cache.volume_key);
    let bytes = serde_json::to_vec(cache).map_err(|e| e.to_string())?;
    crate::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

/// Deletes the persisted My ROMs match cache (`rom-matches/<hash>.json`) for `volume_key` if present.
pub fn delete_volume_match_cache(prefix: &Path, volume_key: &str) {
    let _ = fs::remove_file(volume_match_cache_path(prefix, volume_key));
}

/// Removes stale non-UUID volume caches (legacy `path:/media/*` stubs and unplugged
/// ephemeral `usb:*` entries) from L1 file indices, `rom-matches/*.json`, and
/// `asset-index.json` without ever touching files on storage cards or protected bindings.
pub fn prune_non_uuid_volume_caches(library: &Library, mounted: &MountedVolumes) -> usize {
    let prefix = library.prefix();
    let mut keys: HashSet<String> = HashSet::new();
    for sum in file_index::list_volume_file_index_summaries(prefix) {
        if !local_assets::is_uuid_volume_key(&sum.volume_key)
            && (sum.volume_key.starts_with("path:/media/")
                || !mounted.is_volume_mounted(&sum.volume_key))
        {
            keys.insert(sum.volume_key);
        }
    }
    let mut orphan_match_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(rom_matches_dir(prefix)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_name().to_string_lossy().ends_with(".json") {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            let Ok(parsed) = serde_json::from_slice::<VolumeMatchCache>(&bytes) else { continue };
            if !local_assets::is_uuid_volume_key(&parsed.volume_key)
                && (parsed.volume_key.starts_with("path:/media/")
                    || !mounted.is_volume_mounted(&parsed.volume_key))
            {
                keys.insert(parsed.volume_key);
                orphan_match_files.push(path);
            }
        }
    }
    let mut removed = 0usize;
    for vk in &keys {
        if local_assets::remove_volume_index(library, vk, mounted).is_ok() {
            removed += 1;
        }
    }
    for path in orphan_match_files {
        let _ = fs::remove_file(path);
    }
    removed
}

fn match_loaded_volume_and_save<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    matcher: &CompiledStatelessMatcher,
    vol: &VolumeInfo,
    file_idx: &VolumeFileIndex,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<VolumeMatchCache, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    // Preserve previously matched relative paths (e.g. Deep-Scan-discovered numeric ZIPs or
    // hash-only byte-swapped ROM variants) across subsequent Fast Scan / Rematch passes.
    let mut known_rel_paths: HashSet<String> = HashSet::new();
    if mode != ScanMode::Deep {
        if let Some(prev) = load_volume_match_cache(prefix, &vol.key) {
            if !prev.offline_preview {
                for r in prev.results {
                    for m in r.matches {
                        if file_index::is_safe_relative_path(&m.display_path) {
                            known_rel_paths.insert(m.display_path);
                        }
                    }
                }
            }
        }
    }
    let results = matcher.match_volume_with_known(
        vol,
        file_idx,
        mode,
        &known_rel_paths,
        cancel,
        on_progress,
    )?;
    let label = if !vol.label.is_empty() {
        vol.label.clone()
    } else if !file_idx.label.is_empty() {
        file_idx.label.clone()
    } else {
        vol.key.clone()
    };
    let cache = VolumeMatchCache {
        schema: ROM_MATCH_CACHE_SCHEMA,
        volume_key: vol.key.clone(),
        label,
        indexed_at: file_idx.indexed_at.clone(),
        scan_mode: match mode {
            ScanMode::Deep => ScanMode::Deep,
            ScanMode::Fast | ScanMode::Rematch => file_idx.scan_mode,
        },
        rules_epoch: rules.epoch,
        rules_rev: rules.rev,
        offline_preview: false,
        results,
    };
    save_volume_match_cache(prefix, &cache).map_err(ScanRunError::Message)?;
    Ok(cache)
}

/// Evaluates `rules` against one mounted volume's cached L1 `VolumeFileIndex` and saves
/// `VolumeMatchCache`. Returns `Ok(None)` if the volume has not been indexed yet.
pub fn match_mounted_volume_and_save(
    prefix: &Path,
    rules: &RomRulesCache,
    vol: &VolumeInfo,
    mode: ScanMode,
    cancel: &AtomicBool,
) -> Result<Option<VolumeMatchCache>, ScanRunError> {
    match_mounted_volume_and_save_with_progress(prefix, rules, vol, mode, cancel, &mut |_| {})
}

/// Like [`match_mounted_volume_and_save`], forwarding live matching progress callbacks.
pub fn match_mounted_volume_and_save_with_progress<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    vol: &VolumeInfo,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<Option<VolumeMatchCache>, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let Some(file_idx) = file_index::load_volume_file_index(prefix, &vol.key) else {
        return Ok(None);
    };
    let asset_entries: Vec<AssetRuleEntry> = rules
        .entries
        .iter()
        .map(RomRuleEntry::to_asset_rule_entry)
        .collect();
    let matcher = CompiledStatelessMatcher::compile(&asset_entries);
    match_loaded_volume_and_save(
        prefix,
        rules,
        &matcher,
        vol,
        &file_idx,
        mode,
        cancel,
        on_progress,
    )
    .map(Some)
}

fn match_volume_batch_and_save<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    targets: &[(VolumeInfo, VolumeFileIndex)],
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<usize, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if targets.is_empty() {
        return Ok(0);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let grand_total_files: usize = targets.iter().map(|(_, fi)| fi.files.len()).sum();
    let total_dirs: usize = targets.iter().map(|(_, fi)| fi.dirs_count).sum();
    on_progress(&ScanProgress {
        phase: ScanPhase::Matching,
        current_dir: targets
            .first()
            .map(|(v, _)| v.label.clone())
            .unwrap_or_default(),
        dirs_visited: total_dirs,
        files_visited: grand_total_files,
        files_checked: 0,
        files_total: grand_total_files,
        zips_inspected: 0,
        matches_found: 0,
    });
    let asset_entries: Vec<AssetRuleEntry> = rules
        .entries
        .iter()
        .map(RomRuleEntry::to_asset_rule_entry)
        .collect();
    let matcher = CompiledStatelessMatcher::compile(&asset_entries);
    let mut base_dirs = 0usize;
    let mut base_checked = 0usize;
    let mut base_zips = 0usize;
    let mut base_matches = 0usize;
    let mut matched_vols = 0usize;

    for (vol, file_idx) in targets {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let mut vol_zips = 0usize;
        let mut vol_matches = 0usize;
        match_loaded_volume_and_save(
            prefix,
            rules,
            &matcher,
            vol,
            file_idx,
            mode,
            cancel,
            &mut |p| {
                vol_zips = p.zips_inspected;
                vol_matches = p.matches_found;
                on_progress(&ScanProgress {
                    phase: ScanPhase::Matching,
                    current_dir: p.current_dir.clone(),
                    dirs_visited: base_dirs + p.dirs_visited,
                    files_visited: grand_total_files,
                    files_checked: base_checked + p.files_checked,
                    files_total: grand_total_files,
                    zips_inspected: base_zips + p.zips_inspected,
                    matches_found: base_matches + p.matches_found,
                });
            },
        )?;
        base_dirs += file_idx.dirs_count;
        base_checked += file_idx.files.len();
        base_zips += vol_zips;
        base_matches += vol_matches;
        matched_vols += 1;
    }
    Ok(matched_vols)
}

fn generate_offline_preview_caches(
    prefix: &Path,
    rules: &RomRulesCache,
    mounted_vols: &[VolumeInfo],
    cancel: &AtomicBool,
) -> Result<(), ScanRunError> {
    if rules.entries.is_empty() {
        return Ok(());
    }
    let mounted_keys: HashSet<&str> = mounted_vols.iter().map(|v| v.key.as_str()).collect();
    for summary in file_index::list_volume_file_index_summaries(prefix) {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        if !local_assets::is_uuid_volume_key(&summary.volume_key)
            || mounted_keys.contains(summary.volume_key.as_str())
        {
            continue;
        }
        let needs_preview = match load_volume_match_cache(prefix, &summary.volume_key) {
            None => true,
            Some(existing) => {
                existing.offline_preview
                    && (existing.rules_epoch != rules.epoch
                        || existing.rules_rev != rules.rev
                        || existing.indexed_at != summary.indexed_at)
            }
        };
        if needs_preview {
            if let Some(file_idx) = file_index::load_volume_file_index(prefix, &summary.volume_key)
            {
                let cache = build_offline_preview_match_cache(rules, &file_idx);
                let _ = save_volume_match_cache(prefix, &cache);
            }
        }
    }
    Ok(())
}

/// Matches all mounted volumes that have an L1 file index (and optionally only those
/// whose cached matches are missing or outdated relative to `rules` / `indexed_at`).
pub fn rematch_volumes(
    prefix: &Path,
    rules: &RomRulesCache,
    mounted: &MountedVolumes,
    volume_key: Option<&str>,
    mode: ScanMode,
    force: bool,
    cancel: &AtomicBool,
) -> Result<usize, ScanRunError> {
    rematch_volumes_with_progress(
        prefix,
        rules,
        mounted,
        volume_key,
        mode,
        force,
        cancel,
        &mut |_| {},
    )
}

/// Like [`rematch_volumes`], compiling the rule tree once across all target volumes
/// and streaming live Phase 2 matching progress via `on_progress`.
#[allow(clippy::too_many_arguments)]
pub fn rematch_volumes_with_progress<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    mounted: &MountedVolumes,
    volume_key: Option<&str>,
    mode: ScanMode,
    force: bool,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<usize, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    let vols = mounted.scannable_volumes(prefix);
    rematch_vols_with_progress(prefix, rules, &vols, volume_key, mode, force, cancel, on_progress)
}

#[allow(clippy::too_many_arguments)]
fn rematch_vols_with_progress<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    vols: &[VolumeInfo],
    volume_key: Option<&str>,
    mode: ScanMode,
    force: bool,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<usize, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    let summary_by_key: HashMap<String, VolumeFileIndexSummary> = if force {
        HashMap::new()
    } else {
        file_index::list_volume_file_index_summaries(prefix)
            .into_iter()
            .map(|s| (s.volume_key.clone(), s))
            .collect()
    };

    let mut targets: Vec<(VolumeInfo, VolumeFileIndex)> = Vec::new();
    for vol in vols {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        if let Some(k) = volume_key {
            if vol.key != k {
                continue;
            }
        }
        if !force {
            if let (Some(sum), Some(existing)) = (
                summary_by_key.get(&vol.key),
                load_volume_match_cache(prefix, &vol.key),
            ) {
                let up_to_date = !existing.offline_preview
                    && existing.indexed_at == sum.indexed_at
                    && existing.rules_epoch == rules.epoch
                    && existing.rules_rev == rules.rev
                    && (mode != ScanMode::Deep || existing.scan_mode == ScanMode::Deep);
                if up_to_date {
                    continue;
                }
            }
        }
        let Some(file_idx) = file_index::load_volume_file_index(prefix, &vol.key) else {
            continue;
        };
        if !force {
            if let Some(existing) = load_volume_match_cache(prefix, &vol.key) {
                let up_to_date = !existing.offline_preview
                    && existing.indexed_at == file_idx.indexed_at
                    && existing.rules_epoch == rules.epoch
                    && existing.rules_rev == rules.rev
                    && (mode != ScanMode::Deep || existing.scan_mode == ScanMode::Deep);
                if up_to_date {
                    continue;
                }
            }
        }
        targets.push((vol.clone(), file_idx));
    }

    let matched_vols =
        match_volume_batch_and_save(prefix, rules, &targets, mode, cancel, on_progress)?;

    // Also generate pure-memory filename previews for offline cards that already have an L1
    // index on disk (e.g. from an earlier OS version) but no `rom-matches/*.json` cache yet.
    if volume_key.is_none() {
        generate_offline_preview_caches(prefix, rules, vols, cancel)?;
    }
    Ok(matched_vols)
}

/// Rebuilds L1 file indices for mounted volumes (or one specific `volume_key`),
/// then matches `rules` against them in-memory (without re-reading `.json.gz` or
/// recompiling rules per volume) and saves `VolumeMatchCache`.
pub fn refresh_and_match_volumes<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    mounted: &MountedVolumes,
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<usize, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    let library = Library::new(prefix.to_path_buf());
    let _ = prune_non_uuid_volume_caches(&library, mounted);
    let vols = mounted.scannable_volumes(prefix);
    refresh_and_match_vols(prefix, rules, &vols, mounted, volume_key, mode, cancel, on_progress)
}

#[allow(clippy::too_many_arguments)]
fn refresh_and_match_vols<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    vols: &[VolumeInfo],
    mounted: &MountedVolumes,
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<usize, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    let (_, built_indices) = local_assets::refresh_volume_file_index_with_indices(
        prefix,
        vols,
        mounted,
        volume_key,
        mode,
        cancel,
        on_progress,
    )?;
    let matched_vols =
        match_volume_batch_and_save(prefix, rules, &built_indices, mode, cancel, on_progress)?;
    if volume_key.is_none() {
        generate_offline_preview_caches(prefix, rules, vols, cancel)?;
    }
    Ok(matched_vols)
}

/// Pure-memory filename/directory preview matcher for an offline (unplugged) volume
/// whose L1 `VolumeFileIndex` is cached locally. Never touches the card filesystem.
pub fn build_offline_preview_match_cache(
    rules: &RomRulesCache,
    file_idx: &VolumeFileIndex,
) -> VolumeMatchCache {
    let mut results = Vec::new();
    if !rules.entries.is_empty() && (!file_idx.files.is_empty() || !file_idx.dirs.is_empty()) {
        // Index files by lowercase filename and by parent directory.
        let mut by_file_lower: HashMap<String, Vec<&str>> = HashMap::new();
        let mut by_ext_lower: HashMap<String, Vec<(&str, String)>> = HashMap::new();
        let mut dirs_lower: HashSet<String> = HashSet::new();
        for d in &file_idx.dirs {
            dirs_lower.insert(d.to_ascii_lowercase());
        }
        for f in &file_idx.files {
            let p = f.p.as_str();
            let fname = p.rsplit('/').next().unwrap_or(p);
            let fl = fname.to_ascii_lowercase();
            by_file_lower.entry(fl.clone()).or_default().push(p);
            if let Some(dot) = fl.rfind('.') {
                let ext = fl[dot..].to_string();
                let stem_norm = normalize_offline_token(&fl[..dot]);
                by_ext_lower.entry(ext).or_default().push((p, stem_norm));
            }
            if let Some(idx) = p.rfind('/') {
                dirs_lower.insert(p[..idx].to_ascii_lowercase());
            }
        }

        let label = if !file_idx.label.is_empty() {
            file_idx.label.clone()
        } else {
            file_idx.volume_key.clone()
        };

        for entry in &rules.entries {
            if entry.detect.is_empty() {
                continue;
            }
            let mut hits: Vec<StatelessMatch> = Vec::new();
            match entry.kind {
                AssetKind::Dir => {
                    for rule in &entry.detect {
                        if let Some(first_file) = rule.files.first() {
                            let needle = first_file
                                .trim_start_matches('/')
                                .replace('\\', "/")
                                .to_ascii_lowercase();
                            let needle_name = needle.rsplit('/').next().unwrap_or(&needle);
                            if let Some(paths) = by_file_lower.get(needle_name) {
                                for &p in paths {
                                    let pl = p.to_ascii_lowercase();
                                    let suffix = format!("/{needle}");
                                    let cand_dir = if pl == needle {
                                        ""
                                    } else if let Some(prefix_dir) = pl.strip_suffix(&suffix) {
                                        &p[..prefix_dir.len()]
                                    } else {
                                        continue;
                                    };
                                    if cand_dir.is_empty() {
                                        continue;
                                    }
                                    let all_files_ok = rule.files.iter().all(|rf| {
                                        let rel = format!(
                                            "{}/{}",
                                            cand_dir.to_ascii_lowercase(),
                                            rf.trim_start_matches('/').replace('\\', "/").to_ascii_lowercase()
                                        );
                                        let name = rel.rsplit('/').next().unwrap_or(&rel);
                                        by_file_lower.get(name).is_some_and(|list| {
                                            list.iter().any(|c| c.eq_ignore_ascii_case(&rel))
                                        })
                                    });
                                    let all_dirs_ok = rule.dirs.iter().all(|rd| {
                                        let rel = format!(
                                            "{}/{}",
                                            cand_dir.to_ascii_lowercase(),
                                            rd.trim_matches('/').replace('\\', "/").to_ascii_lowercase()
                                        );
                                        dirs_lower.contains(&rel)
                                    });
                                    if all_files_ok && all_dirs_ok {
                                        let display_path = if rule.root.is_empty() {
                                            cand_dir.to_string()
                                        } else {
                                            format!("{cand_dir}/{}", rule.root.trim_matches('/'))
                                        };
                                        let m = StatelessMatch {
                                            volume: file_idx.volume_key.clone(),
                                            label: label.clone(),
                                            display_path,
                                            zip_entry: None,
                                        };
                                        if !hits.contains(&m) {
                                            hits.push(m);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                AssetKind::File => {
                    let tokens = collect_offline_game_tokens(entry);
                    for rule in &entry.detect {
                        // Exact filename match (e.g. BIOS files like `scph1001.bin`, `dc_boot.bin`)
                        for exact in &rule.files {
                            let el = exact
                                .rsplit('/')
                                .next()
                                .unwrap_or(exact)
                                .to_ascii_lowercase();
                            if let Some(paths) = by_file_lower.get(&el) {
                                for &p in paths {
                                    let m = StatelessMatch {
                                        volume: file_idx.volume_key.clone(),
                                        label: label.clone(),
                                        display_path: p.to_string(),
                                        zip_entry: None,
                                    };
                                    if !hits.contains(&m) {
                                        hits.push(m);
                                    }
                                }
                            }
                        }
                        // Loose ROM / ZIP title-token preview match when extensions are specified.
                        if !rule.extensions.is_empty() && !tokens.is_empty() {
                            let mut exts: Vec<String> = rule
                                .extensions
                                .iter()
                                .map(|e| {
                                    let l = e.to_ascii_lowercase();
                                    if l.starts_with('.') { l } else { format!(".{l}") }
                                })
                                .collect();
                            if !exts.iter().any(|e| e == ".zip") {
                                exts.push(".zip".to_string());
                            }
                            for ext in &exts {
                                let Some(cands) = by_ext_lower.get(ext) else {
                                    continue;
                                };
                                for (p, stem_norm) in cands {
                                    if tokens.iter().any(|tok| stem_norm.contains(tok)) {
                                        // Respect platform folder hint when archive is a generic `.zip`.
                                        if ext == ".zip"
                                            && !platform_folder_plausible(entry.platform.as_deref(), p)
                                        {
                                            continue;
                                        }
                                        let m = StatelessMatch {
                                            volume: file_idx.volume_key.clone(),
                                            label: label.clone(),
                                            display_path: (*p).to_string(),
                                            zip_entry: None,
                                        };
                                        if !hits.contains(&m) {
                                            hits.push(m);
                                        }
                                        if hits.len() >= 3 {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !hits.is_empty() {
                results.push(StatelessRuleResult {
                    id: entry.id.clone(),
                    asset: entry.asset.clone(),
                    repo: entry.repo.clone(),
                    matches: hits,
                });
            }
        }
    }
    VolumeMatchCache {
        schema: ROM_MATCH_CACHE_SCHEMA,
        volume_key: file_idx.volume_key.clone(),
        label: file_idx.label.clone(),
        indexed_at: file_idx.indexed_at.clone(),
        scan_mode: file_idx.scan_mode,
        rules_epoch: rules.epoch,
        rules_rev: rules.rev,
        offline_preview: true,
        results,
    }
}

fn normalize_offline_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || !c.is_ascii())
        .flat_map(char::to_lowercase)
        .collect()
}

fn collect_offline_game_tokens(entry: &RomRuleEntry) -> Vec<String> {
    let mut out = BTreeSet::new();
    for raw in std::iter::once(entry.name.as_str()).chain(entry.names.values().map(String::as_str)) {
        let norm = normalize_offline_token(raw);
        let len = norm.chars().count();
        let has_cjk = norm.chars().any(|c| !c.is_ascii());
        if (has_cjk && len >= 2) || (!has_cjk && len >= 5) {
            out.insert(norm);
        }
    }
    out.into_iter().collect()
}

fn platform_folder_plausible(platform: Option<&str>, rel_path: &str) -> bool {
    crate::platforms::current().folder_plausible(platform, rel_path)
}

/// One storage card / removable drive shown in `我的 ROM`'s left sidebar (online OR offline).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomCard {
    pub volume_key: String,
    pub label: String,
    pub display_name: String,
    pub online: bool,
    pub indexed: bool,
    pub indexed_at: Option<String>,
    pub scan_mode: Option<ScanMode>,
    pub files_count: usize,
    pub zips_count: usize,
    pub mount_root: Option<PathBuf>,
    pub matched_games: usize,
}

fn short_volume_tag(volume_key: &str) -> String {
    let raw = volume_key
        .strip_prefix("uuid:")
        .or_else(|| volume_key.strip_prefix("path:"))
        .unwrap_or(volume_key);
    let tail = raw.rsplit('/').next().unwrap_or(raw);
    if tail.chars().count() <= 9 {
        tail.to_string()
    } else {
        tail.chars().take(8).collect()
    }
}

fn is_generic_card_label(
    label: &str,
    hint_slot: Option<&str>,
    mount_root: Option<&Path>,
    root_hint: Option<&str>,
    volume_key: &str,
) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("untitled")
        || trimmed.eq_ignore_ascii_case("no name")
        || trimmed.eq_ignore_ascii_case("noname")
        || trimmed.eq_ignore_ascii_case("new volume")
        || trimmed == volume_key
    {
        return true;
    }
    let Some(slot) = hint_slot else {
        return false;
    };
    if trimmed.eq_ignore_ascii_case(slot) {
        return true;
    }
    // `parse_linux_mountinfo` falls back to the mountpoint basename (`tf1`, `tf2`,
    // `usb-sda1`, `p4`, etc.) when the partition has no filesystem label.
    let root_basename = mount_root
        .and_then(|p| p.file_name())
        .or_else(|| root_hint.and_then(|r| Path::new(r).file_name()))
        .map(|n| n.to_string_lossy());
    if let Some(base) = root_basename {
        if !base.is_empty()
            && trimmed.eq_ignore_ascii_case(&base)
            && (base.eq_ignore_ascii_case("tf1")
                || base.eq_ignore_ascii_case("tf2")
                || base.to_ascii_lowercase().starts_with("usb-")
                || (slot == "eMMC"
                    && base.starts_with('p')
                    && base[1..].bytes().all(|b| b.is_ascii_digit())))
        {
            return true;
        }
    }
    false
}

fn friendly_card_base_name(
    prefix: &Path,
    label: &str,
    mount_root: Option<&Path>,
    root_hint: Option<&str>,
    volume_key: &str,
) -> String {
    let trimmed = label.trim();
    let live_slot = mount_root.and_then(|r| local_assets::slot_tag_for_root(prefix, r));
    let hint_slot = live_slot
        .or_else(|| root_hint.and_then(|r| local_assets::slot_tag_for_root(prefix, Path::new(r))));
    let generic = is_generic_card_label(trimmed, hint_slot, mount_root, root_hint, volume_key);

    if let Some(slot) = live_slot {
        return if generic {
            slot.to_string()
        } else {
            format!("{slot} · {trimmed}")
        };
    }

    if !generic {
        return trimmed.to_string();
    }

    match hint_slot {
        Some("TF1") => "TF1".to_string(),
        Some(slot) => format!("{slot} ({})", short_volume_tag(volume_key)),
        None => format!("SD ({})", short_volume_tag(volume_key)),
    }
}

/// Enumerates every known UUID-identified storage card: currently mounted scannable
/// volumes first, followed by unplugged/offline UUID volumes that have a cached L1 file index.
/// Legacy path-based (`path:...`) and ephemeral (`usb:...`) entries are ignored.
pub fn list_rom_cards(
    prefix: &Path,
    mounted: &MountedVolumes,
) -> (Vec<RomCard>, HashMap<String, VolumeMatchCache>) {
    let summaries = file_index::list_volume_file_index_summaries(prefix);
    let summary_by_key: HashMap<String, VolumeFileIndexSummary> = summaries
        .iter()
        .cloned()
        .map(|s| (s.volume_key.clone(), s))
        .collect();

    let mut cards: Vec<RomCard> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut match_caches: HashMap<String, VolumeMatchCache> = HashMap::new();

    for vol in mounted.scannable_volumes(prefix) {
        if !local_assets::is_uuid_volume_key(&vol.key) || !seen.insert(vol.key.clone()) {
            continue;
        }
        let sum = summary_by_key.get(&vol.key);
        let match_cache = load_volume_match_cache(prefix, &vol.key);
        let matched_games = match_cache
            .as_ref()
            .map_or(0, |c| c.matched_game_ids().len());
        if let Some(mc) = match_cache {
            match_caches.insert(vol.key.clone(), mc);
        }
        let raw_label = if !vol.label.is_empty() {
            vol.label.clone()
        } else {
            sum.map(|s| s.label.clone()).unwrap_or_default()
        };
        let display_name = friendly_card_base_name(
            prefix,
            &raw_label,
            Some(&vol.mount_root),
            sum.map(|s| s.root.as_str()),
            &vol.key,
        );
        cards.push(RomCard {
            volume_key: vol.key.clone(),
            label: raw_label,
            display_name,
            online: true,
            indexed: sum.is_some(),
            indexed_at: sum.map(|s| s.indexed_at.clone()).filter(|s| !s.is_empty()),
            scan_mode: sum.map(|s| s.scan_mode),
            files_count: sum.map_or(0, |s| s.files_count),
            zips_count: sum.map_or(0, |s| s.zips_count),
            mount_root: Some(vol.mount_root),
            matched_games,
        });
    }

    let mounted_by_key: HashMap<&str, &VolumeInfo> = mounted
        .volumes
        .iter()
        .filter(|v| {
            local_assets::is_uuid_volume_key(&v.key)
                && !local_assets::is_forbidden_path(&v.mount_root, true)
        })
        .map(|v| (v.key.as_str(), v))
        .collect();

    for sum in summaries {
        if !local_assets::is_uuid_volume_key(&sum.volume_key)
            || !seen.insert(sum.volume_key.clone())
        {
            continue;
        }
        let match_cache = load_volume_match_cache(prefix, &sum.volume_key);
        let matched_games = match_cache
            .as_ref()
            .map_or(0, |c| c.matched_game_ids().len());
        if let Some(mc) = match_cache {
            match_caches.insert(sum.volume_key.clone(), mc);
        }
        let mounted_vol = mounted_by_key.get(sum.volume_key.as_str()).copied();
        let online = mounted_vol.is_some();
        let mount_root = mounted_vol.map(|v| v.mount_root.clone());
        let raw_label = mounted_vol
            .map(|v| v.label.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(sum.label.as_str())
            .to_string();
        let display_name = friendly_card_base_name(
            prefix,
            &raw_label,
            mount_root.as_deref(),
            Some(&sum.root),
            &sum.volume_key,
        );
        cards.push(RomCard {
            volume_key: sum.volume_key,
            label: raw_label,
            display_name,
            online,
            indexed: true,
            indexed_at: (!sum.indexed_at.is_empty()).then_some(sum.indexed_at),
            scan_mode: Some(sum.scan_mode),
            files_count: sum.files_count,
            zips_count: sum.zips_count,
            mount_root,
            matched_games,
        });
    }

    // Keep online cards ahead of offline cards while preserving discovery order within each group.
    cards.sort_by(|a, b| b.online.cmp(&a.online));

    // Disambiguate duplicate display names by appending a short UUID suffix.
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for c in &cards {
        *name_counts.entry(c.display_name.clone()).or_default() += 1;
    }
    for c in &mut cards {
        if name_counts.get(&c.display_name).copied().unwrap_or(0) > 1 {
            c.display_name = format!("{} ({})", c.display_name, short_volume_tag(&c.volume_key));
        }
    }

    (cards, match_caches)
}

/// Playability / install readiness state for one matched game in `我的 ROM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RomGameState {
    Installing,
    ReadyInstalled,
    ReadyDirectLaunch,
    NeedPrepare,
    CardOffline,
    MissingSlots,
}

/// One aggregated game row displayed in `我的 ROM`.
#[derive(Clone, Debug)]
pub struct RomGameRow {
    pub repo: String,
    pub id: String,
    pub platform: Option<String>,
    pub name: String,
    pub names: BTreeMap<String, String>,
    pub tags: Vec<String>,
    pub color: Option<String>,
    pub device_icon_url: Option<String>,
    pub runner: Option<String>,
    pub args: Vec<String>,
    pub entry: Option<String>,
    pub can_direct_launch: bool,
    /// Shared across `all_playable_games` / `scope_games` / `games` clones so filtering
    /// or switching platforms never deep-clones every `DetectRule` vector.
    pub slots: Arc<[RomRuleEntry]>,
    pub state: RomGameState,
    pub installed: bool,
    pub runtime_installed: bool,
    pub matched_slots: usize,
    pub required_slots: usize,
    pub missing_slot_names: Vec<String>,
    /// Volume keys where at least one slot matched.
    pub volume_keys: Vec<String>,
    /// Primary display card name + relative path for the focused expanded card.
    pub primary_card_name: String,
    pub primary_path: String,
    pub online: bool,
}

impl RomGameRow {
    pub fn name_for(&self, lang: &str) -> &str {
        if let Some(exact) = self.names.get(lang).filter(|s| !s.trim().is_empty()) {
            return exact;
        }
        let lower = lang.to_ascii_lowercase();
        for (k, v) in &self.names {
            if !v.trim().is_empty() && k.to_ascii_lowercase() == lower {
                return v;
            }
        }
        if let Some(prefix) = lower.split(['-', '_']).next() {
            for (k, v) in &self.names {
                if !v.trim().is_empty() && k.to_ascii_lowercase().starts_with(prefix) {
                    return v;
                }
            }
        }
        if !self.name.trim().is_empty() {
            &self.name
        } else {
            &self.id
        }
    }

    pub fn rgb(&self) -> Option<[u8; 3]> {
        crate::store::parse_rgb(self.color.as_deref()?.trim())
    }

    /// True when every required ROM/asset slot is matched on a currently mounted
    /// (online) storage card and the game can be launched or prepared directly.
    pub fn is_playable(&self) -> bool {
        self.online
            && matches!(
                self.state,
                RomGameState::Installing
                    | RomGameState::ReadyInstalled
                    | RomGameState::ReadyDirectLaunch
                    | RomGameState::NeedPrepare
            )
    }
}

/// Groups rule entries by `(id, repo)` and intersects them with persisted per-card match caches
/// to produce ONLY matched (or partially matched) games for the selected card scope.
pub fn build_rom_games(
    rules: &RomRulesCache,
    cards: &[RomCard],
    match_caches: &HashMap<String, VolumeMatchCache>,
    selected_volume_key: Option<&str>,
    installed_apps: &[App],
    library: &Library,
    installing_ids: &HashSet<String>,
    lang: &str,
) -> Vec<RomGameRow> {
    let mut installed_runtime_specs = HashSet::new();
    for rt in library.runtimes() {
        installed_runtime_specs.insert(rt.id().to_ascii_lowercase());
        if let Some(repo) = library.runtime_origin_repo(rt.id()) {
            installed_runtime_specs.insert(repo.to_ascii_lowercase());
        }
    }
    build_rom_games_with_runtimes(
        rules,
        cards,
        match_caches,
        selected_volume_key,
        installed_apps,
        &installed_runtime_specs,
        installing_ids,
        lang,
    )
}

fn cmp_ignore_ascii_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

/// Pure in-memory variant of [`build_rom_games`] that avoids scanning `packages/runtimes`
/// or `origins.json` on disk (used by the UI thread with pre-cached `App.runtimes` and
/// `App.store.origins`).
#[allow(clippy::too_many_arguments)]
pub fn build_rom_games_with_runtimes(
    rules: &RomRulesCache,
    cards: &[RomCard],
    match_caches: &HashMap<String, VolumeMatchCache>,
    selected_volume_key: Option<&str>,
    installed_apps: &[App],
    installed_runtime_specs: &HashSet<String>,
    installing_ids: &HashSet<String>,
    lang: &str,
) -> Vec<RomGameRow> {
    if rules.entries.is_empty() || cards.is_empty() {
        return Vec::new();
    }
    let card_map: HashMap<&str, &RomCard> = cards
        .iter()
        .map(|c| (c.volume_key.as_str(), c))
        .collect();
    let installed_by_id: HashMap<&str, &App> = installed_apps.iter().map(|a| (a.id(), a)).collect();

    // Build `(id, asset) -> Vec<(repo, &RomCard, &StatelessMatch)>` across ALL cards with
    // zero per-entry String allocations so required assets (e.g. BIOS on TF1 + ROM on TF2)
    // resolve even when viewing a single card, while keeping repositories strictly separate.
    let mut hits_by_slot: HashMap<(&str, &str), Vec<(&str, &RomCard, &StatelessMatch)>> =
        HashMap::new();
    let mut matched_ids: HashSet<&str> = HashSet::new();
    for card in cards {
        let Some(mc) = match_caches.get(&card.volume_key) else {
            continue;
        };
        for res in &mc.results {
            if res.matches.is_empty() {
                continue;
            }
            matched_ids.insert(res.id.as_str());
            let list = hits_by_slot
                .entry((res.id.as_str(), res.asset.as_str()))
                .or_default();
            for m in &res.matches {
                list.push((res.repo.as_str(), card, m));
            }
        }
    }
    if hits_by_slot.is_empty() {
        return Vec::new();
    }

    // Group ONLY rules whose app ID has at least one hit, skipping unmatched catalog rules
    // with zero allocations while keeping repositories strictly separate per app ID.
    let mut grouped: HashMap<&str, Vec<(&str, Vec<&RomRuleEntry>)>> =
        HashMap::with_capacity(matched_ids.len());
    for entry in &rules.entries {
        if !matched_ids.contains(entry.id.as_str()) {
            continue;
        }
        let repos = grouped.entry(entry.id.as_str()).or_default();
        if let Some((_, list)) = repos
            .iter_mut()
            .find(|(repo, _)| repo.eq_ignore_ascii_case(&entry.repo))
        {
            list.push(entry);
        } else {
            repos.push((entry.repo.as_str(), vec![entry]));
        }
    }

    let mut rows: Vec<RomGameRow> = Vec::with_capacity(grouped.len());
    for (id, repos) in grouped {
        let mut best_row: Option<RomGameRow> = None;
        for (repo, slots) in repos {
            let Some(first) = slots.first().copied() else {
                continue;
            };
            let mut any_match = false;
            let mut any_online_match = false;
            let mut required_slots = 0usize;
            let mut matched_required_online = 0usize;
            let mut matched_required_any = 0usize;
            let mut missing_slot_names = Vec::new();
            let mut matched_volumes: BTreeSet<&str> = BTreeSet::new();
            let mut primary_card_name = "";
            let mut primary_path = "";
            let mut primary_is_online = false;
            let mut primary_is_selected = false;

            for slot in &slots {
                if slot.required {
                    required_slots += 1;
                }
                let all_hits = hits_by_slot.get(&(id, slot.asset.as_str()));
                let use_exact = all_hits.is_some_and(|h| {
                    h.iter().any(|(r, _, _)| r.eq_ignore_ascii_case(repo))
                });
                let mut has_any = false;
                let mut has_online = false;
                if let Some(hits) = all_hits {
                    for &(hit_repo, card, m) in hits {
                        let matched_repo = if use_exact {
                            hit_repo.eq_ignore_ascii_case(repo)
                        } else {
                            hit_repo.is_empty()
                        };
                        if !matched_repo {
                            continue;
                        }
                        has_any = true;
                        if card.online {
                            has_online = true;
                        }
                        matched_volumes.insert(card.volume_key.as_str());
                        let is_sel = selected_volume_key == Some(card.volume_key.as_str());
                        let take = primary_path.is_empty()
                            || (is_sel && !primary_is_selected)
                            || (is_sel == primary_is_selected
                                && card.online
                                && !primary_is_online);
                        if take {
                            primary_card_name = card.display_name.as_str();
                            primary_path = m.display_path.as_str();
                            primary_is_online = card.online;
                            primary_is_selected = is_sel;
                        }
                    }
                }
                if has_any {
                    any_match = true;
                }
                if has_online {
                    any_online_match = true;
                }
                if slot.required {
                    if has_any {
                        matched_required_any += 1;
                    } else {
                        missing_slot_names.push(slot.asset.clone());
                    }
                    if has_online {
                        matched_required_online += 1;
                    }
                }
            }

            if !any_match {
                continue;
            }
            if let Some(sel_vk) = selected_volume_key {
                if !matched_volumes.contains(sel_vk) {
                    continue;
                }
            }

            let installed_app = installed_by_id.get(id).copied();
            let installed = installed_app.is_some();
            let can_direct_launch = slots.iter().any(|s| s.can_direct_launch);
            let mut tags: Vec<String> = Vec::new();
            for t in slots
                .iter()
                .flat_map(|s| s.tags.iter())
                .chain(installed_app.into_iter().flat_map(|a| a.manifest.tags.iter()))
            {
                let trimmed = t.trim();
                if !trimmed.is_empty() && !tags.iter().any(|e| e.eq_ignore_ascii_case(trimmed)) {
                    tags.push(trimmed.to_string());
                }
            }
            let runtime_installed = first
                .runner
                .as_deref()
                .is_some_and(|spec| installed_runtime_specs.contains(&spec.to_ascii_lowercase()));
            let all_required_online =
                required_slots == 0 || matched_required_online >= required_slots;
            let all_required_any = required_slots == 0 || matched_required_any >= required_slots;

            let state = if installing_ids.contains(id) {
                RomGameState::Installing
            } else if !all_required_any {
                RomGameState::MissingSlots
            } else if !all_required_online || !any_online_match {
                RomGameState::CardOffline
            } else if installed {
                RomGameState::ReadyInstalled
            } else if can_direct_launch && runtime_installed {
                RomGameState::ReadyDirectLaunch
            } else {
                RomGameState::NeedPrepare
            };

            // Ensure card name reflects latest card label if primary_card_name somehow empty.
            if primary_card_name.is_empty() {
                if let Some(&vk) = matched_volumes.iter().next() {
                    if let Some(card) = card_map.get(vk) {
                        primary_card_name = card.display_name.as_str();
                    }
                }
            }

            let cand = RomGameRow {
                repo: first.repo.clone(),
                id: first.id.clone(),
                platform: first.platform.clone(),
                name: first.name.clone(),
                names: first.names.clone(),
                tags,
                color: first.color.clone(),
                device_icon_url: first.device_icon_url.clone(),
                runner: first.runner.clone(),
                args: first.args.clone(),
                entry: first.entry.clone(),
                can_direct_launch,
                slots: Arc::from(slots.into_iter().cloned().collect::<Vec<_>>()),
                state,
                installed,
                runtime_installed,
                matched_slots: matched_required_any,
                required_slots,
                missing_slot_names,
                volume_keys: matched_volumes.into_iter().map(ToOwned::to_owned).collect(),
                primary_card_name: primary_card_name.to_owned(),
                primary_path: primary_path.to_owned(),
                online: all_required_online && any_online_match,
            };

            let replace = match &best_row {
                None => true,
                Some(best) => {
                    cand.state < best.state
                        || (cand.state == best.state
                            && cmp_ignore_ascii_case(&cand.repo, &best.repo).is_lt())
                }
            };
            if replace {
                best_row = Some(cand);
            }
        }
        if let Some(row) = best_row {
            rows.push(row);
        }
    }

    rows.sort_by(|a, b| {
        a.state
            .cmp(&b.state)
            .then_with(|| cmp_ignore_ascii_case(a.name_for(lang), b.name_for(lang)))
            .then_with(|| a.id.cmp(&b.id))
    });
    rows
}

/// Synthesizes a lightweight Schema 5 direct-launch shell in `library.apps_rw_dir()`
/// for an offline zero-code shared-runtime game (`can_direct_launch == true`), writes
/// `origins.json` pointing at `game.repo` (so online updates upgrade it cleanly while
/// preserving saves), pre-creates bind mountpoint placeholders (for read-only TF1 public
/// mounts), and binds local ROM/BIOS slots from the cached L1 file index.
pub fn provision_direct_launch_shell(
    prefix: &Path,
    library: &Library,
    store: &Store,
    game: &RomGameRow,
    cached_icon_path: Option<&Path>,
    mounted: &MountedVolumes,
) -> Result<String, String> {
    if !game.can_direct_launch {
        return Err("game requires downloading its Store launcher/engine first".into());
    }
    let Some(runner) = game.runner.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Err("missing runner specification".into());
    };
    let Some(entry) = game.entry.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Err("missing entry specification".into());
    };
    if !apps::is_valid_id(&game.id) {
        return Err(format!("invalid app id {:?}", game.id));
    }

    let assets_json: Vec<serde_json::Value> = game
        .slots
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
        .collect();

    let has_icon = cached_icon_path.is_some_and(Path::is_file);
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
        "entry": entry,
        "runner": runner,
        "args": game.args,
        "assets": assets_json,
    });
    if let Some(obj) = manifest_obj.as_object_mut() {
        if let Some(plat) = &game.platform {
            obj.insert("platform".into(), serde_json::json!(plat));
        }
        if let Some(color) = &game.color {
            obj.insert("color".into(), serde_json::json!(color));
        }
        if !game.tags.is_empty() {
            obj.insert("tags".into(), serde_json::json!(game.tags));
        }
        if has_icon {
            obj.insert("icon".into(), serde_json::json!("icon.png"));
        }
    }

    let manifest_text = serde_json::to_string_pretty(&manifest_obj).map_err(|e| e.to_string())?;
    let manifest = Manifest::parse(&manifest_text)?;

    // Record Store origin under the Store lock via `install_recorded_app` so concurrent
    // inbox / Wi-Fi / Store installs never overwrite each other's `origins.json` entries
    // and any origin-write error is propagated.
    let origin = Origin {
        repo: game.repo.clone(),
        category: Some("game".into()),
        platform: game.platform.clone(),
        requires_local_assets: true,
        tags: (!game.tags.is_empty()).then(|| game.tags.clone()),
        repository_id: None,
        version: DIRECT_LAUNCH_VERSION.into(),
        tag: DIRECT_LAUNCH_VERSION.into(),
        sha256: String::new(),
        channel: Channel::Stable,
        assets: None,
        other: BTreeMap::new(),
    };
    let installed = store.install_recorded_app(library, &game.id, origin, || {
        library.resolve_runtime(runner)?;
        library.check_app_kind_conflict(&game.id)?;

        let app_dir = library.apps_rw_dir().join(&game.id);
        fs::create_dir_all(&app_dir).map_err(|e| format!("{}: {e}", app_dir.display()))?;
        let _ = crate::accounts::set_mode(&app_dir, 0o755);

        if let Some(src) = cached_icon_path.filter(|p| p.is_file()) {
            let dst = app_dir.join("icon.png");
            if fs::copy(src, &dst).is_ok() {
                let _ = crate::accounts::set_mode(&dst, 0o644);
            }
        }

        // Pre-create placeholder bind targets for local slots so read-only TF1 public mounts succeed at launch.
        for asset in &manifest.assets {
            if !asset.mount.is_empty() {
                let target = app_dir.join(&asset.mount);
                let _ = local_assets::ensure_bind_target(&target, asset.kind);
            }
        }

        let manifest_path = app_dir.join("manifest.json");
        crate::write_atomic(&manifest_path, manifest_text.as_bytes())
            .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
        let _ = crate::accounts::set_mode(&manifest_path, 0o644);

        library.get(&game.id)
    })?;

    let bound = local_assets::bind_single_app_from_file_index(prefix, &installed.manifest, mounted)?;
    if bound == 0 && installed.manifest.assets.iter().any(|a| a.required) {
        return Err("could not bind required local ROM from storage card".into());
    }
    Ok(game.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::DetectRule;
    use crate::local_assets::file_index::{IndexedFileEntry, VolumeFileIndex, FILE_INDEX_VERSION};

    fn sample_nes_rule() -> RomRuleEntry {
        RomRuleEntry {
            repo: "github.com/gizlet/contra".into(),
            id: "io.gizlet.contra".into(),
            platform: Some("nes".into()),
            name: "Contra".into(),
            names: BTreeMap::from([("zh-CN".into(), "魂斗罗".into())]),
            tags: vec!["action".into(), "shooter".into()],
            color: Some("#d9484d".into()),
            device_icon_url: Some("https://gizlet.io/assets/icons/contra.png".into()),
            runner: Some("github.com/gizlet/runtime-rag".into()),
            args: vec!["--core".into(), "fceumm".into()],
            entry: Some("rom/game.nes".into()),
            can_direct_launch: true,
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/game.nes".into(),
            required: true,
            download: false,
            detect: vec![DetectRule {
                extensions: vec![".nes".into()],
                checks: vec![crate::apps::DetectCheck {
                    offset: Some(0),
                    equals: Some(crate::apps::StringOrVec(vec!["NES\x1a".into()])),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }

    #[test]
    fn rom_rules_diff_applies_upserts_tombstones_and_epoch_resets() {
        let mut cache = RomRulesCache::default();
        let nes = sample_nes_rule();
        let changed = cache.apply_diff(AssetRuleDiffPage {
            schema: 1,
            epoch: 1,
            since: 0,
            rev: 10,
            latest_rev: Some(10),
            reset: false,
            has_more: false,
            next_since: None,
            entries: vec![nes.clone()],
            deleted: vec![],
        });
        assert!(changed);
        assert_eq!(cache.rev, 10);
        assert_eq!(cache.entries.len(), 1);

        // Tombstone deletes the entry.
        let changed2 = cache.apply_diff(AssetRuleDiffPage {
            schema: 1,
            epoch: 1,
            since: 10,
            rev: 11,
            latest_rev: Some(11),
            reset: false,
            has_more: false,
            next_since: None,
            entries: vec![],
            deleted: vec![RomRuleDelete {
                repo: "github.com/gizlet/contra".into(),
                asset: "rom".into(),
            }],
        });
        assert!(changed2);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.rev, 11);

        // Epoch bump resets cleanly.
        cache.entries.push(nes);
        let changed3 = cache.apply_diff(AssetRuleDiffPage {
            schema: 1,
            epoch: 2,
            since: 0,
            rev: 1,
            latest_rev: Some(1),
            reset: true,
            has_more: false,
            next_since: None,
            entries: vec![],
            deleted: vec![],
        });
        assert!(changed3);
        assert_eq!(cache.epoch, 2);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn direct_launch_shell_provisions_valid_manifest_binds_rom_and_loads_in_library() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rom-direct-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let card = base.join("tf2");
        fs::create_dir_all(card.join("roms/nes")).unwrap();
        let rom_path = card.join("roms/nes/contra.nes");
        fs::write(&rom_path, b"NES\x1adummyromdata").unwrap();

        // Install a mock shared runtime matching `github.com/gizlet/runtime-rag`.
        let rt_dir = base.join("device/packages/runtimes/io.gizlet.runtime-rag");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::write(rt_dir.join("rootfs.sqfs"), b"sqfs").unwrap();
        fs::write(
            rt_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "kind": "runtime",
                "runtime": 1,
                "id": "io.gizlet.runtime-rag",
                "name": "RetroArch Gizlet",
                "version": "1.0.0",
                "tier": "lite",
                "target": apps::device_target(),
                "rootfs": "rootfs.sqfs",
                "entry": "bin/run"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            rt_dir.join("origin.json"),
            serde_json::json!({
                "repo": "github.com/gizlet/runtime-rag",
                "version": "1.0.0",
                "tag": "v1.0.0",
                "sha256": ""
            })
            .to_string(),
        )
        .unwrap();

        // Save L1 file index for the card.
        let vol = VolumeInfo {
            key: "uuid:6B27-56B2".into(),
            label: "MyTF2".into(),
            mount_root: card.clone(),
        };
        let file_idx = VolumeFileIndex {
            version: FILE_INDEX_VERSION,
            volume_key: vol.key.clone(),
            label: vol.label.clone(),
            root: card.to_string_lossy().into_owned(),
            scanned_roots: vec![card.to_string_lossy().into_owned()],
            indexed_at: "2026-12-22T12:00:00Z".into(),
            scan_mode: ScanMode::Fast,
            dirs_count: 2,
            zips_count: 0,
            dirs: vec!["roms".into(), "roms/nes".into()],
            files: vec![IndexedFileEntry {
                p: "roms/nes/contra.nes".into(),
                s: 16,
                m: 0,
            }],
        };
        file_index::save_volume_file_index(&base, &file_idx).unwrap();

        let library = Library::new(base.clone());
        let store = Store::new(&library);
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let rules = RomRulesCache {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 5,
            updated_at: "2026-12-22T12:00:00Z".into(),
            entries: vec![sample_nes_rule()],
        };
        let cancel = AtomicBool::new(false);
        let mc = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
            .unwrap()
            .expect("matched cache");
        assert_eq!(mc.matched_game_ids().len(), 1);

        let (cards, caches) = list_rom_cards(&base, &mounted);
        assert_eq!(cards.len(), 1);
        let rows = build_rom_games(
            &rules,
            &cards,
            &caches,
            None,
            &[],
            &library,
            &HashSet::new(),
            "zh-CN",
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, RomGameState::ReadyDirectLaunch);

        let id = provision_direct_launch_shell(&base, &library, &store, &rows[0], None, &mounted)
            .expect("provision direct launch shell");
        assert_eq!(id, "io.gizlet.contra");

        let scanned = library.scan();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].id(), "io.gizlet.contra");
        assert_eq!(scanned[0].manifest.version, DIRECT_LAUNCH_VERSION);
        assert_eq!(
            store.origin("io.gizlet.contra").map(|o| o.repo),
            Some("github.com/gizlet/contra".into())
        );

        let bindings = local_assets::load_bindings(&base);
        assert!(bindings
            .apps
            .get("io.gizlet.contra")
            .and_then(|s| s.get("rom"))
            .is_some());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn live_server_upserts_deletes_schema_and_multislot_direct_launch_parse_cleanly() {
        let json = r##"{
            "epoch": 1,
            "rev": 3,
            "latest_rev": 209,
            "has_more": true,
            "upserts": [
                {
                    "repo": "gizlet.io/idy/atomiswave-pb",
                    "id": "io.gizlet.atomiswave.pb",
                    "platform": "atomiswave",
                    "name": "Puzzle Bobble",
                    "names": {"zh-CN": "泡泡龙"},
                    "color": "#136732",
                    "device_icon_url": "https://gizlet.io/assets/pb.png",
                    "runner": "github.com/gizlet/runtime-flycast",
                    "args": [],
                    "entry": "rom/game.bin",
                    "can_direct_launch": false,
                    "asset": "bios",
                    "kind": "file",
                    "mount": "bios/awbios.zip",
                    "required": false,
                    "download": false,
                    "detect": [{"extensions": [".zip"], "checks": []}]
                },
                {
                    "repo": "gizlet.io/idy/atomiswave-pb",
                    "id": "io.gizlet.atomiswave.pb",
                    "platform": "atomiswave",
                    "name": "Puzzle Bobble",
                    "names": {"zh-CN": "泡泡龙"},
                    "color": "#136732",
                    "device_icon_url": "https://gizlet.io/assets/pb.png",
                    "runner": "github.com/gizlet/runtime-flycast",
                    "args": [],
                    "entry": "rom/game.bin",
                    "can_direct_launch": true,
                    "asset": "rom",
                    "kind": "file",
                    "mount": "rom/game.bin",
                    "required": true,
                    "download": false,
                    "detect": [{"extensions": [".bin"], "checks": []}]
                }
            ],
            "deletes": [{"repo": "gizlet.io/idy/removed", "asset": "rom"}]
        }"##;
        let page: AssetRuleDiffPage = serde_json::from_str(json).expect("live diff schema");
        assert_eq!(page.rev, 3);
        assert_eq!(page.latest_rev, Some(209));
        assert!(page.has_more);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.deleted.len(), 1);

        let mut cache = RomRulesCache::default();
        assert!(cache.apply_diff(page));
        assert_eq!(cache.entries.len(), 2);

        let cards = vec![RomCard {
            volume_key: "uuid:TF2".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: true,
            indexed_at: None,
            scan_mode: Some(ScanMode::Fast),
            files_count: 1,
            zips_count: 0,
            mount_root: None,
            matched_games: 1,
        }];
        let mut match_caches = HashMap::new();
        match_caches.insert(
            "uuid:TF2".into(),
            VolumeMatchCache {
                volume_key: "uuid:TF2".into(),
                results: vec![StatelessRuleResult {
                    id: "io.gizlet.atomiswave.pb".into(),
                    asset: "rom".into(),
                    repo: "gizlet.io/idy/atomiswave-pb".into(),
                    matches: vec![StatelessMatch {
                        volume: "uuid:TF2".into(),
                        label: "TF2".into(),
                        display_path: "atomiswave/pb.bin".into(),
                        zip_entry: None,
                    }],
                }],
                ..Default::default()
            },
        );
        let runtimes = HashSet::from(["github.com/gizlet/runtime-flycast".to_string()]);
        let rows = build_rom_games_with_runtimes(
            &cache,
            &cards,
            &match_caches,
            None,
            &[],
            &runtimes,
            &HashSet::new(),
            "zh-CN",
        );
        assert_eq!(rows.len(), 1);
        assert!(rows[0].can_direct_launch, "multi-slot bios(false)+rom(true) must allow direct launch");
        assert_eq!(rows[0].state, RomGameState::ReadyDirectLaunch);
    }

    #[test]
    fn rgb_rejects_malformed_multibyte_utf8_without_panicking() {
        let mut row = RomGameRow {
            repo: "gizlet/test".into(),
            id: "io.gizlet.test".into(),
            platform: Some("nes".into()),
            name: "Test".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: Some("#€abc".into()), // 6 UTF-8 bytes after '#', non-ASCII boundary
            device_icon_url: None,
            runner: None,
            args: Vec::new(),
            entry: None,
            can_direct_launch: false,
            slots: Arc::from([]),
            state: RomGameState::NeedPrepare,
            installed: false,
            runtime_installed: false,
            matched_slots: 0,
            required_slots: 0,
            missing_slot_names: Vec::new(),
            volume_keys: Vec::new(),
            primary_card_name: String::new(),
            primary_path: String::new(),
            online: true,
        };
        assert_eq!(row.rgb(), None);
        row.color = Some(" #34b6ff ".into());
        assert_eq!(row.rgb(), Some([0x34, 0xb6, 0xff]));
    }

    #[test]
    fn card_filter_resolves_required_bios_across_other_mounted_volumes() {
        let cache = RomRulesCache {
            entries: vec![
                RomRuleEntry {
                    repo: "gizlet/dc-game".into(),
                    id: "io.gizlet.dc.game".into(),
                    platform: Some("dc".into()),
                    name: "DC Game".into(),
                    names: BTreeMap::new(),
                    tags: Vec::new(),
                    color: None,
                    device_icon_url: None,
                    runner: Some("github.com/gizlet/runtime-flycast".into()),
                    args: Vec::new(),
                    entry: Some("bin/run".into()),
                    can_direct_launch: false,
                    asset: "bios".into(),
                    kind: AssetKind::File,
                    mount: "bios/dc_boot.bin".into(),
                    download: false,
                    required: true,
                    detect: Vec::new(),
                },
                RomRuleEntry {
                    repo: "gizlet/dc-game".into(),
                    id: "io.gizlet.dc.game".into(),
                    platform: Some("dc".into()),
                    name: "DC Game".into(),
                    names: BTreeMap::new(),
                    tags: Vec::new(),
                    color: None,
                    device_icon_url: None,
                    runner: Some("github.com/gizlet/runtime-flycast".into()),
                    args: Vec::new(),
                    entry: Some("bin/run".into()),
                    can_direct_launch: true,
                    asset: "rom".into(),
                    kind: AssetKind::File,
                    mount: "rom/game.chd".into(),
                    download: false,
                    required: true,
                    detect: Vec::new(),
                },
            ],
            ..Default::default()
        };
        let cards = vec![
            RomCard {
                volume_key: "tf1".into(),
                label: "TF1".into(),
                display_name: "TF1".into(),
                online: true,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 1,
                zips_count: 0,
                mount_root: None,
                matched_games: 1,
            },
            RomCard {
                volume_key: "tf2".into(),
                label: "TF2".into(),
                display_name: "TF2".into(),
                online: true,
                indexed: true,
                indexed_at: None,
                scan_mode: Some(ScanMode::Fast),
                files_count: 1,
                zips_count: 0,
                mount_root: None,
                matched_games: 1,
            },
        ];
        let mut match_caches = HashMap::new();
        match_caches.insert(
            "tf1".into(),
            VolumeMatchCache {
                volume_key: "tf1".into(),
                results: vec![StatelessRuleResult {
                    id: "io.gizlet.dc.game".into(),
                    asset: "bios".into(),
                    repo: "gizlet/dc-game".into(),
                    matches: vec![StatelessMatch {
                        volume: "tf1".into(),
                        label: "TF1".into(),
                        display_path: "bios/dc_boot.bin".into(),
                        zip_entry: None,
                    }],
                }],
                ..Default::default()
            },
        );
        match_caches.insert(
            "tf2".into(),
            VolumeMatchCache {
                volume_key: "tf2".into(),
                results: vec![StatelessRuleResult {
                    id: "io.gizlet.dc.game".into(),
                    asset: "rom".into(),
                    repo: "gizlet/dc-game".into(),
                    matches: vec![StatelessMatch {
                        volume: "tf2".into(),
                        label: "TF2".into(),
                        display_path: "roms/dc/game.chd".into(),
                        zip_entry: None,
                    }],
                }],
                ..Default::default()
            },
        );
        let runtimes = HashSet::from(["github.com/gizlet/runtime-flycast".to_string()]);
        let rows = build_rom_games_with_runtimes(
            &cache,
            &cards,
            &match_caches,
            Some("tf2"),
            &[],
            &runtimes,
            &HashSet::new(),
            "en",
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, RomGameState::ReadyDirectLaunch);
        assert_eq!(rows[0].primary_card_name, "TF2");
        assert!(rows[0].missing_slot_names.is_empty());
    }

    #[test]
    fn provision_direct_launch_rejects_existing_service_or_runtime_kind_conflict() {
        let base = std::env::temp_dir().join(format!("gizlet-rom-kind-conflict-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let library = Library::new(base.clone());
        let store = Store::new(&library);
        let rt_dir = library.runtimes_dir().join("io.gizlet.runtime.nes");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::write(rt_dir.join("rootfs.sqfs"), b"sqfs").unwrap();
        fs::write(
            rt_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "kind": "runtime",
                "id": "io.gizlet.runtime.nes",
                "name": "NES Runtime",
                "version": "1.0.0",
                "tier": "lite",
                "target": apps::device_target(),
                "entry": "bin/run",
                "rootfs": "rootfs.sqfs",
            })
            .to_string(),
        )
        .unwrap();

        let conflicting_game = RomGameRow {
            repo: "gizlet/conflict".into(),
            id: "io.gizlet.runtime.nes".into(),
            platform: Some("nes".into()),
            name: "Conflict".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: Some("io.gizlet.runtime.nes".into()),
            args: Vec::new(),
            entry: Some("bin/run".into()),
            can_direct_launch: true,
            slots: Arc::from([sample_nes_rule()]),
            state: RomGameState::ReadyDirectLaunch,
            installed: false,
            runtime_installed: true,
            matched_slots: 0,
            required_slots: 0,
            missing_slot_names: Vec::new(),
            volume_keys: Vec::new(),
            primary_card_name: "TF2".into(),
            primary_path: String::new(),
            online: true,
        };
        let err = provision_direct_launch_shell(
            &base,
            &library,
            &store,
            &conflicting_game,
            None,
            &MountedVolumes::from_volumes(Vec::new()),
        )
        .unwrap_err();
        assert!(err.contains("installed as a runtime"), "unexpected error: {err}");
        assert!(!library.apps_rw_dir().join("io.gizlet.runtime.nes").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn duplicate_app_id_across_repos_keeps_rule_sets_and_matches_separate() {
        let base = std::env::temp_dir().join(format!("gizlet-rom-duprepo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let card = base.join("tf2");
        fs::create_dir_all(card.join("roms/nes")).unwrap();
        fs::write(card.join("roms/nes/contra.nes"), b"NES\x1a123456789012").unwrap();
        let card_canon = fs::canonicalize(&card).unwrap();

        let library = Library::new(base.clone());
        let store = Store::new(&library);
        let rt_dir = library.runtimes_dir().join("io.gizlet.runtime.rag");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::write(
            rt_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "id": "io.gizlet.runtime.rag",
                "name": "RetroArch",
                "version": "1.0.0",
                "kind": "runtime",
                "target": apps::device_target(),
                "tier": "lite",
                "entry": "bin/run",
                "rootfs": "rootfs.sqfs",
            })
            .to_string(),
        )
        .unwrap();

        // Two repositories share `io.gizlet.contra`:
        // - `github.com/other/contra` declares BOTH `rom` AND an unmatched required `bios` slot.
        // - `github.com/gizlet/contra` declares only `rom` (complete & direct-launchable).
        let mut other_rom = sample_nes_rule();
        other_rom.repo = "github.com/other/contra".into();
        other_rom.runner = Some("io.gizlet.runtime.rag".into());

        let mut other_bios = sample_nes_rule();
        other_bios.repo = "github.com/other/contra".into();
        other_bios.runner = Some("io.gizlet.runtime.rag".into());
        other_bios.asset = "bios".into();
        other_bios.mount = "bios/disksys.rom".into();
        other_bios.detect = vec![DetectRule {
            files: vec!["disksys.rom".into()],
            ..Default::default()
        }];

        let mut primary_rom = sample_nes_rule();
        primary_rom.repo = "github.com/gizlet/contra".into();
        primary_rom.runner = Some("io.gizlet.runtime.rag".into());

        let rules = RomRulesCache {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 1,
            updated_at: "2026-12-23T12:00:00Z".into(),
            entries: vec![other_rom, other_bios, primary_rom],
        };

        let vol = VolumeInfo {
            key: "uuid:DUPREPO-TF2".into(),
            label: "TF2".into(),
            mount_root: card_canon.clone(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &base,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let mc = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
            .unwrap()
            .expect("match cache");
        // Both repos' `rom` rules matched independently and are stored under their own repo.
        assert_eq!(mc.results.len(), 2);

        let (cards, caches) = list_rom_cards(&base, &mounted);
        let rows = build_rom_games(
            &rules,
            &cards,
            &caches,
            None,
            &[],
            &library,
            &HashSet::new(),
            "en",
        );
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.repo, "github.com/gizlet/contra");
        assert_eq!(row.state, RomGameState::ReadyDirectLaunch);
        assert_eq!(row.slots.len(), 1, "must not merge slots from another repository");
        assert_eq!(row.slots[0].asset, "rom");

        // Provisioning succeeds with a valid Schema 5 manifest (no duplicate `rom` asset).
        let id = provision_direct_launch_shell(&base, &library, &store, row, None, &mounted)
            .expect("direct launch shell must parse cleanly without duplicate slots");
        assert_eq!(id, "io.gizlet.contra");
        let scanned = library.scan();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].manifest.assets.len(), 1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn provision_direct_launch_serializes_under_store_lock_and_preserves_other_origins() {
        let base = std::env::temp_dir().join(format!("gizlet-rom-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let card = base.join("tf2");
        fs::create_dir_all(card.join("roms/nes")).unwrap();
        fs::write(card.join("roms/nes/contra.nes"), b"NES\x1a123456789012").unwrap();
        let card_canon = fs::canonicalize(&card).unwrap();

        let library = Library::new(base.clone());
        let store = Store::new(&library);
        let rt_dir = library.runtimes_dir().join("io.gizlet.runtime.rag");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::write(
            rt_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "id": "io.gizlet.runtime.rag",
                "name": "RetroArch",
                "version": "1.0.0",
                "kind": "runtime",
                "target": apps::device_target(),
                "tier": "lite",
                "entry": "bin/run",
                "rootfs": "rootfs.sqfs",
            })
            .to_string(),
        )
        .unwrap();

        let vol = VolumeInfo {
            key: "uuid:LOCK-TF2".into(),
            label: "TF2".into(),
            mount_root: card_canon,
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &base,
            std::slice::from_ref(&vol),
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let mut rule = sample_nes_rule();
        rule.runner = Some("io.gizlet.runtime.rag".into());
        let rules = RomRulesCache {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 1,
            updated_at: "2026-12-23T12:00:00Z".into(),
            entries: vec![rule],
        };
        match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel).unwrap();
        let (cards, caches) = list_rom_cards(&base, &mounted);
        let rows = build_rom_games(&rules, &cards, &caches, None, &[], &library, &HashSet::new(), "en");
        let row = rows[0].clone();

        // Hold the Store lock in the main thread while simulating a concurrent installer
        // writing another app's origin before releasing the lock.
        let store_dir = base.join("device/store");
        fs::create_dir_all(&store_dir).unwrap();
        let lock_file = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(store_dir.join(".lock"))
            .unwrap();
        lock_file.lock().unwrap();

        let base_bg = base.clone();
        let mounted_bg = mounted.clone();
        let handle = std::thread::spawn(move || {
            let lib = Library::new(base_bg.clone());
            let st = Store::new(&lib);
            provision_direct_launch_shell(&base_bg, &lib, &st, &row, None, &mounted_bg)
        });

        // Give the worker a moment to block on the Store lock, then write a concurrent origin.
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(
            !library.apps_rw_dir().join("io.gizlet.contra").exists(),
            "provisioning must wait for Store lock before writing"
        );
        fs::write(
            store_dir.join("origins.json"),
            serde_json::json!({
                "io.gizlet.concurrent": {
                    "repo": "github.com/gizlet/concurrent",
                    "category": "app",
                    "version": "1.0.0",
                    "tag": "v1.0.0",
                    "sha256": "abc",
                    "channel": "stable"
                }
            })
            .to_string(),
        )
        .unwrap();
        drop(lock_file);

        handle.join().unwrap().expect("provision succeeds once lock released");
        let origins = store.origins();
        assert!(origins.contains_key("io.gizlet.concurrent"), "concurrent origin must be preserved");
        assert!(origins.contains_key("io.gizlet.contra"), "provisioned shell origin must be recorded");

        // Origin-write failure must propagate as Err instead of being silently swallowed.
        fs::remove_file(store_dir.join("origins.json")).unwrap();
        fs::create_dir_all(store_dir.join("origins.json/blocker")).unwrap();
        let err = provision_direct_launch_shell(&base, &library, &store, &rows[0], None, &mounted)
            .expect_err("origin-write failure must propagate");
        assert!(!err.is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn platform_folder_plausible_covers_all_23_new_platforms_and_rejects_mismatches() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            ("fbneo", &["roms/fbneo/mslug.zip", "cps2/sfz3.zip", "arcade/dino.zip"], &["roms/snes/mario.zip"]),
            ("neogeo", &["roms/neogeo/kof97.zip", "neo-geo/mslug.zip", "arcade/kof98.zip"], &["roms/gba/zelda.zip"]),
            ("mame", &["roms/mame/pacman.zip", "arcade/galaga.zip"], &["roms/nes/contra.zip"]),
            ("md", &["md/sonic.zip", "roms/megadrive/sor2.zip", "roms/genesis/gunstar.zip"], &["roms/snes/cmd.zip"]),
            ("sms", &["roms/sms/alex.zip", "mastersystem/phantasy.zip"], &["roms/nes/mario.zip"]),
            ("gg", &["gg/sonic.zip", "roms/gamegear/shinobi.zip"], &["roms/snes/egg.zip"]),
            ("sega32x", &["roms/sega32x/virtua.zip", "32x/knuckles.zip"], &["roms/md/sonic.zip"]),
            ("segacd", &["roms/segacd/lunar.zip", "megacd/snatcher.zip", "roms/scd/sonic.zip"], &["roms/snes/mario.zip"]),
            ("saturn", &["roms/saturn/nights.zip"], &["roms/psx/ff7.zip"]),
            ("psx", &["roms/psx/mgs.zip", "ps1/ff7.zip", "playstation/castlevania.zip"], &["roms/n64/mario64.zip"]),
            ("n64", &["roms/n64/ocarina.zip", "nintendo64/mario64.zip"], &["roms/psx/ff7.zip"]),
            ("nds", &["roms/nds/pokemon.zip", "ds/chrono.zip", "nintendo-ds/mario.zip"], &["roms/gba/emerald.zip"]),
            ("atari2600", &["roms/atari2600/pitfall.zip", "2600/river.zip"], &["roms/nes/contra.zip"]),
            ("lynx", &["roms/lynx/chips.zip", "atarilynx/california.zip"], &["roms/gb/tetris.zip"]),
            ("ngp", &["roms/ngp/snk.zip", "ngpc/biomaze.zip"], &["roms/gba/advance.zip"]),
            ("msx", &["roms/msx/mg.zip", "roms/msx2/mg2.zip"], &["roms/nes/contra.zip"]),
            ("vb", &["vb/wario.zip", "roms/virtualboy/mario.zip"], &["roms/snes/mario.zip"]),
            ("gw", &["gw/octopus.zip", "roms/gameandwatch/ball.zip"], &["roms/nes/contra.zip"]),
            ("pico8", &["roms/pico8/celeste.zip", "pico-8/jelpi.zip", "pico/cart.zip"], &["roms/snes/mario.zip"]),
            ("dos", &["dos/doom.zip", "roms/dosbox/duke.zip", "msdos/keen.zip"], &["roms/nes/dosomething.zip"]),
            ("j2me", &["roms/j2me/bounce.zip", "java/gravity.zip"], &["roms/gba/pokemon.zip"]),
            ("openbor", &["roms/openbor/sor.zip", "bor/heman.zip"], &["roms/snes/finalfight.zip"]),
            ("easyrpg", &["roms/easyrpg/yume.zip", "rpg2000/ib.zip"], &["roms/gba/mother3.zip"]),
        ];
        assert_eq!(cases.len(), 23);
        for &(plat, good, bad) in cases {
            for &p in good {
                assert!(platform_folder_plausible(Some(plat), p), "expected plausible: {plat} <- {p}");
                assert!(
                    platform_folder_plausible(Some(&plat.to_ascii_uppercase()), p),
                    "case-insensitive check failed: {plat} <- {p}"
                );
            }
            for &p in bad {
                assert!(!platform_folder_plausible(Some(plat), p), "expected rejected: {plat} <- {p}");
            }
        }
        // Aliases and unknown/missing platforms remain safe.
        assert!(platform_folder_plausible(Some("MegaDrive"), "roms/genesis/sonic.zip"));
        assert!(!platform_folder_plausible(Some("MegaDrive"), "roms/snes/cmd.zip"));
        assert!(platform_folder_plausible(None, "roms/anything/game.zip"));
        assert!(platform_folder_plausible(Some("future_console"), "roms/anything/game.zip"));
    }

    #[test]
    fn build_rom_games_skips_unmatched_rules_and_matches_case_insensitively() {
        let mut rules = RomRulesCache::default();
        let mut matched = sample_nes_rule();
        matched.repo = "GitHub.com/Gizlet/Contra".into();
        rules.entries.push(matched);
        // Add 200 unmatched catalog rules to verify unmatched entries are skipped cleanly.
        for i in 0..200 {
            let mut r = sample_nes_rule();
            r.id = format!("io.gizlet.unmatched.{i}");
            r.repo = format!("github.com/gizlet/unmatched-{i}");
            rules.entries.push(r);
        }
        let card = RomCard {
            volume_key: "tf2".into(),
            label: "TF2".into(),
            display_name: "TF2".into(),
            online: true,
            indexed: true,
            indexed_at: None,
            scan_mode: Some(ScanMode::Fast),
            files_count: 1,
            zips_count: 0,
            mount_root: None,
            matched_games: 1,
        };
        let mut caches = HashMap::new();
        caches.insert(
            "tf2".into(),
            VolumeMatchCache {
                volume_key: "tf2".into(),
                results: vec![StatelessRuleResult {
                    id: "io.gizlet.contra".into(),
                    asset: "rom".into(),
                    repo: "github.com/gizlet/contra".into(),
                    matches: vec![StatelessMatch {
                        volume: "tf2".into(),
                        label: "TF2".into(),
                        display_path: "roms/nes/contra.nes".into(),
                        zip_entry: None,
                    }],
                }],
                ..Default::default()
            },
        );
        let rows = build_rom_games_with_runtimes(
            &rules,
            &[card],
            &caches,
            None,
            &[],
            &HashSet::new(),
            &HashSet::new(),
            "zh-CN",
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "io.gizlet.contra");
        assert_eq!(rows[0].slots.len(), 1);
        let cloned = rows[0].clone();
        assert!(Arc::ptr_eq(&rows[0].slots, &cloned.slots), "cloning RomGameRow must share slots via Arc");
    }

    #[test]
    fn refresh_and_match_volumes_streams_indexing_and_matching_progress() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rom-progress-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let card = base.join("tf2");
        fs::create_dir_all(card.join("roms/nes")).unwrap();
        fs::write(card.join("roms/nes/contra.nes"), b"NES\x1a123456789012").unwrap();
        for i in 0..40 {
            fs::write(card.join(format!("roms/nes/extra_{i}.txt")), b"note").unwrap();
        }
        let card_canon = fs::canonicalize(&card).unwrap();
        let vol = VolumeInfo {
            key: "uuid:PROG-TF2".into(),
            label: "PROG_TF2".into(),
            mount_root: card_canon,
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let rules = RomRulesCache {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 1,
            updated_at: "2026-12-29T00:00:00Z".into(),
            entries: vec![sample_nes_rule()],
        };
        let cancel = AtomicBool::new(false);
        let mut events: Vec<ScanProgress> = Vec::new();
        let updated = refresh_and_match_vols(
            &base,
            &rules,
            std::slice::from_ref(&vol),
            &mounted,
            Some(&vol.key),
            ScanMode::Fast,
            &cancel,
            &mut |p| events.push(p.clone()),
        )
        .unwrap();
        assert_eq!(updated, 1);

        let saw_indexing = events.iter().any(|p| p.phase == ScanPhase::IndexingFiles);
        let matching_events: Vec<&ScanProgress> = events
            .iter()
            .filter(|p| p.phase == ScanPhase::Matching)
            .collect();
        assert!(saw_indexing, "must emit Phase 1 IndexingFiles progress");
        assert!(
            !matching_events.is_empty(),
            "must emit Phase 2 Matching progress (never swallow callbacks)"
        );
        let last_match = matching_events.last().unwrap();
        assert_eq!(last_match.files_total, 41);
        assert_eq!(last_match.files_checked, 41);
        assert!(last_match.matches_found >= 1);

        // `rematch_vols_with_progress` must also emit Phase 2 Matching progress.
        let mut rematch_events: Vec<ScanProgress> = Vec::new();
        rematch_vols_with_progress(
            &base,
            &rules,
            std::slice::from_ref(&vol),
            Some(&vol.key),
            ScanMode::Fast,
            true,
            &cancel,
            &mut |p| rematch_events.push(p.clone()),
        )
        .unwrap();
        assert!(
            rematch_events
                .iter()
                .any(|p| p.phase == ScanPhase::Matching && p.files_checked == 41 && p.files_total == 41),
            "rematch_vols_with_progress must report live Matching progress"
        );

        // Cancellation during Phase 2 matching must abort cleanly with ScanRunError::Cancelled.
        let cancel_mid = AtomicBool::new(false);
        let cancel_err = rematch_vols_with_progress(
            &base,
            &rules,
            std::slice::from_ref(&vol),
            Some(&vol.key),
            ScanMode::Fast,
            true,
            &cancel_mid,
            &mut |p| {
                if p.phase == ScanPhase::Matching {
                    cancel_mid.store(true, Ordering::Release);
                }
            },
        );
        assert!(
            matches!(cancel_err, Err(ScanRunError::Cancelled)),
            "mid-phase-2 cancel must return Cancelled, got {cancel_err:?}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rom_catalog_deep_then_fast_and_rematch_preserve_hash_only_variant() {
        use sha2::{Digest, Sha256};

        let base = std::env::temp_dir().join(format!(
            "gizlet-rom-deep-fast-rematch-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let card = base.join("tf2");
        fs::create_dir_all(card.join("roms/n64")).unwrap();
        let v64_bytes = vec![0x66u8; 4096];
        let v64_sha = apps::hex(&Sha256::digest(&v64_bytes));
        fs::write(card.join("roms/n64/dezaemon_swapped.v64"), &v64_bytes).unwrap();
        let card_canon = fs::canonicalize(&card).unwrap();
        let vol = VolumeInfo {
            key: "uuid:ROM-DEEP-PRESERVE".into(),
            label: "TF2".into(),
            mount_root: card_canon,
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let rules = RomRulesCache {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 1,
            updated_at: "2026-12-29T00:00:00Z".into(),
            entries: vec![RomRuleEntry {
                repo: "github.com/gizlet/dezaemon".into(),
                id: "io.gizlet.n64.dezaemon".into(),
                platform: Some("n64".into()),
                name: "Dezaemon 3D".into(),
                names: BTreeMap::new(),
                tags: Vec::new(),
                color: None,
                device_icon_url: None,
                runner: Some("io.gizlet.runtime.rag".into()),
                args: Vec::new(),
                entry: Some("n64".into()),
                can_direct_launch: true,
                asset: "rom".into(),
                kind: AssetKind::File,
                mount: "rom/game.z64".into(),
                required: true,
                download: false,
                detect: vec![
                    DetectRule {
                        extensions: vec![".z64".into(), ".v64".into()],
                        checks: vec![crate::apps::DetectCheck {
                            offset: Some(59),
                            equals: Some(apps::StringOrVec(vec!["CDZJ".into()])),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    DetectRule {
                        extensions: vec![".z64".into(), ".v64".into()],
                        sha256: vec![v64_sha],
                        ..Default::default()
                    },
                ],
            }],
        };
        let cancel = AtomicBool::new(false);

        // 1) Deep scan discovers the byte-swapped `.v64`.
        refresh_and_match_vols(
            &base,
            &rules,
            std::slice::from_ref(&vol),
            &mounted,
            Some(&vol.key),
            ScanMode::Deep,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let deep_cache = load_volume_match_cache(&base, &vol.key).unwrap();
        assert_eq!(deep_cache.results.len(), 1);

        // 2) Subsequent Fast scan and Rematch MUST preserve it in `rom-matches/*.json`.
        refresh_and_match_vols(
            &base,
            &rules,
            std::slice::from_ref(&vol),
            &mounted,
            Some(&vol.key),
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let fast_cache = load_volume_match_cache(&base, &vol.key).unwrap();
        assert_eq!(
            fast_cache.results.len(),
            1,
            "My ROMs Fast scan must preserve Deep-discovered hash-only ROM variant"
        );

        rematch_vols_with_progress(
            &base,
            &rules,
            std::slice::from_ref(&vol),
            Some(&vol.key),
            ScanMode::Rematch,
            true,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let rematch_cache = load_volume_match_cache(&base, &vol.key).unwrap();
        assert_eq!(
            rematch_cache.results.len(),
            1,
            "My ROMs Rematch must preserve Deep-discovered hash-only ROM variant"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn list_rom_cards_is_uuid_only_tags_online_slots_and_prunes_non_uuid_caches() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rom-uuid-slots-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let library = Library::new(base.clone());

        // Friendly naming verifies online slot prefixes and deduplication against synthetic basenames.
        assert_eq!(
            friendly_card_base_name(&base, "GIZLETDATA", Some(Path::new("/media/tf1")), None, "uuid:TF1-1111"),
            "TF1 · GIZLETDATA"
        );
        assert_eq!(
            friendly_card_base_name(&base, "系统", Some(Path::new("/media/tf2")), None, "uuid:TF2-2222"),
            "TF2 · 系统"
        );
        assert_eq!(
            friendly_card_base_name(&base, "tf2", Some(Path::new("/media/tf2")), None, "uuid:1852-0E75"),
            "TF2"
        );
        assert_eq!(
            friendly_card_base_name(&base, "KINGSTON", Some(Path::new("/media/usb-sda1")), None, "uuid:USB-3333"),
            "USB · KINGSTON"
        );
        assert_eq!(
            friendly_card_base_name(&base, "usb-sda1", Some(Path::new("/media/usb-sda1")), None, "uuid:USB-4444"),
            "USB"
        );
        assert_eq!(
            friendly_card_base_name(&base, "EEROMS", Some(Path::new("/media/emmc/p4")), None, "uuid:EMMC-5555"),
            "eMMC · EEROMS"
        );
        assert_eq!(
            friendly_card_base_name(&base, "p4", Some(Path::new("/media/emmc/p4")), None, "uuid:EMMC-6666"),
            "eMMC"
        );
        // Offline cards do not falsely claim a live slot unless unlabeled (where UUID disambiguates them).
        assert_eq!(
            friendly_card_base_name(&base, "EASYROMS", None, Some("/media/tf2"), "uuid:EASY-7777"),
            "EASYROMS"
        );
        assert_eq!(
            friendly_card_base_name(&base, "tf2", None, Some("/media/tf2"), "uuid:6A92-A900"),
            "TF2 (6A92-A900)"
        );

        // Persist 2 real offline UUID cards + 1 legacy `path:/media/tf2` + 1 mounted ephemeral `usb:*`
        // + 1 stale unmounted ephemeral `usb:*`.
        for (vk, label, root) in [
            ("uuid:6A92-A900", "tf2", "/media/tf2"),
            ("uuid:EASY-7777", "EASYROMS", "/media/tf2"),
            ("path:/media/tf2", "tf2", "/media/tf2"),
            ("usb:boot:7:41:sda1", "usb-sda1", "/media/usb-sda1"),
            ("usb:boot:8:42:sdb1", "usb-sdb1", "/media/usb-sdb1"),
        ] {
            let idx = VolumeFileIndex {
                version: file_index::FILE_INDEX_VERSION,
                volume_key: vk.into(),
                label: label.into(),
                root: root.into(),
                scanned_roots: vec![root.into()],
                indexed_at: "2026-12-29T12:00:00Z".into(),
                scan_mode: ScanMode::Fast,
                ..Default::default()
            };
            file_index::save_volume_file_index(&base, &idx).unwrap();
            save_volume_match_cache(
                &base,
                &VolumeMatchCache {
                    schema: ROM_MATCH_CACHE_SCHEMA,
                    volume_key: vk.into(),
                    label: label.into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        // Mounted table has a real UUID TF2 card labeled "系统", a currently attached ephemeral USB
        // drive (`usb:boot:8:42:sdb1`), and an un-UUID'd path mount.
        let mounted = MountedVolumes::from_volumes(vec![
            VolumeInfo {
                key: "uuid:TF2-REAL".into(),
                label: "系统".into(),
                mount_root: PathBuf::from("/media/tf2"),
            },
            VolumeInfo {
                key: "usb:boot:8:42:sdb1".into(),
                label: "usb-sdb1".into(),
                mount_root: PathBuf::from("/media/usb-sdb1"),
            },
            VolumeInfo {
                key: "path:/media/usb-sdc1".into(),
                label: "usb-sdc1".into(),
                mount_root: PathBuf::from("/media/usb-sdc1"),
            },
        ]);

        // `list_rom_cards` strictly hides `path:*` and `usb:*` entries, keeping only UUID cards.
        let (cards, _) = list_rom_cards(&base, &mounted);
        assert!(
            cards.iter().all(|c| local_assets::is_uuid_volume_key(&c.volume_key)),
            "list_rom_cards must only emit UUID volumes: {cards:?}"
        );
        let keys: Vec<&str> = cards.iter().map(|c| c.volume_key.as_str()).collect();
        assert!(!keys.contains(&"path:/media/tf2"));
        assert!(!keys.contains(&"usb:boot:7:41:sda1"));
        assert!(!keys.contains(&"usb:boot:8:42:sdb1"));
        assert!(keys.contains(&"uuid:6A92-A900"));
        assert!(keys.contains(&"uuid:EASY-7777"));

        // `prune_non_uuid_volume_caches` deletes legacy `path:/media/*` and unmounted stale `usb:*`
        // caches from disk while preserving both UUID caches AND the currently mounted `usb:*` drive.
        let pruned = prune_non_uuid_volume_caches(&library, &mounted);
        assert_eq!(pruned, 2);
        assert!(!file_index::file_index_path(&base, "path:/media/tf2").exists());
        assert!(!volume_match_cache_path(&base, "path:/media/tf2").exists());
        assert!(!file_index::file_index_path(&base, "usb:boot:7:41:sda1").exists());
        assert!(!volume_match_cache_path(&base, "usb:boot:7:41:sda1").exists());
        assert!(
            file_index::file_index_path(&base, "usb:boot:8:42:sdb1").is_file(),
            "currently attached temporary usb: cache must be preserved until unplugged"
        );
        assert!(
            volume_match_cache_path(&base, "usb:boot:8:42:sdb1").is_file(),
            "currently attached temporary usb: match cache must be preserved until unplugged"
        );
        assert!(file_index::file_index_path(&base, "uuid:6A92-A900").is_file());
        assert!(volume_match_cache_path(&base, "uuid:EASY-7777").is_file());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn remove_volume_index_deletes_my_roms_caches_without_legacy_asset_index_entry() {
        use crate::local_assets::{AssetBindings, BindingMode, SlotBinding};

        let base = std::env::temp_dir().join(format!(
            "gizlet-rom-remove-vol-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let card_dir = base.join("card");
        fs::create_dir_all(&card_dir).unwrap();
        let rom_file = card_dir.join("contra.nes");
        fs::write(&rom_file, b"NES\x1a123456789012").unwrap();
        let library = Library::new(base.clone());
        let vk = "uuid:MYROMS-ONLY-9999";

        // Only write My ROMs L1 index + match cache (NO `asset-index.json` entry!).
        let idx = VolumeFileIndex {
            version: file_index::FILE_INDEX_VERSION,
            volume_key: vk.into(),
            label: "EASYROMS".into(),
            root: "/media/tf2".into(),
            scanned_roots: vec!["/media/tf2".into()],
            indexed_at: "2026-12-29T12:00:00Z".into(),
            scan_mode: ScanMode::Fast,
            ..Default::default()
        };
        file_index::save_volume_file_index(&base, &idx).unwrap();
        save_volume_match_cache(
            &base,
            &VolumeMatchCache {
                schema: ROM_MATCH_CACHE_SCHEMA,
                volume_key: vk.into(),
                label: "EASYROMS".into(),
                ..Default::default()
            },
        )
        .unwrap();

        // Also seed one `Auto` binding and one `Manual` binding on the same UUID.
        let mut bindings = AssetBindings::default();
        bindings.apps.insert(
            "io.gizlet.auto".into(),
            BTreeMap::from([(
                "rom".into(),
                SlotBinding {
                    mode: BindingMode::Auto,
                    kind: AssetKind::File,
                    volume: Some(vk.into()),
                    volume_root: Some("/media/tf2".into()),
                    path: rom_file.to_string_lossy().into_owned(),
                    zip_entry: None,
                    zip_entry_b64: None,
                },
            )]),
        );
        bindings.apps.insert(
            "io.gizlet.manual".into(),
            BTreeMap::from([(
                "rom".into(),
                SlotBinding {
                    mode: BindingMode::Manual,
                    kind: AssetKind::File,
                    volume: Some(vk.into()),
                    volume_root: Some("/media/tf2".into()),
                    path: rom_file.to_string_lossy().into_owned(),
                    zip_entry: None,
                    zip_entry_b64: None,
                },
            )]),
        );
        let bindings_path = base.join("device/store/asset-bindings.json");
        crate::write_atomic(&bindings_path, &serde_json::to_vec(&bindings).unwrap()).unwrap();

        let pruned = local_assets::remove_volume_index(&library, vk, &MountedVolumes::default()).unwrap();
        assert_eq!(pruned, 1, "auto binding must be pruned even without asset-index.json");
        assert!(!file_index::file_index_path(&base, vk).exists());
        assert!(!volume_match_cache_path(&base, vk).exists());
        let after = local_assets::load_bindings(&base);
        assert!(!after.apps.contains_key("io.gizlet.auto"));
        assert!(after.apps.contains_key("io.gizlet.manual"), "manual binding must be preserved");
        assert!(rom_file.is_file(), "files on the storage card must never be deleted");

        let _ = fs::remove_dir_all(&base);
    }
}
