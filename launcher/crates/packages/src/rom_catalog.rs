//! Native ROM & Port discovery catalog (`我的 ROM`), incremental rule sync
//! (`GET /api/v1/asset-rules?since=<rev>`), per-card persisted match caches,
//! multi-card online/offline enumeration, and offline direct-launch shell
//! provisioning for zero-code shared-runtime retro games.

use crate::apps::{self, App, AssetKind, Library, Manifest};
use crate::local_assets::file_index::{self, VolumeFileIndex, VolumeFileIndexSummary};
use crate::local_assets::{
    self, AssetBindings, AssetRuleEntry, AssetRuleSource, CompiledStatelessMatcher, MountedVolumes,
    ScanMode, ScanPhase, ScanProgress, ScanRunError, StatelessMatch, StatelessRuleResult,
    VolumeInfo,
};
use crate::rom_overrides::{
    generic_rom_synthetic_id, generic_rom_title, rom_file_key, ManualRomEntry, RomOverridesFile,
};
use crate::store::{Channel, Origin, Store};
pub use gizlet_rom::rules::{
    AssetRuleDiffPage, AssetRulePlatformSummary, AssetRulesSummary, RomRuleDelete, RomRuleEntry,
    RomRuleShardMeta, RomRulesIndex, ROM_RULES_SCHEMA,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ROM_MATCH_CACHE_SCHEMA: u32 = 1;
/// Synthetic version tag written to offline direct-launch shells so Store updates
/// seamlessly upgrade them to the full Store package while preserving user saves.
pub const DIRECT_LAUNCH_VERSION: &str = "0.0.0-direct";

const ROM_RULES_FILE: &str = "rom-rules.json";
const ROM_RULES_DIR: &str = "rom-rules";
const ROM_RULES_INDEX_FILE: &str = "index.json";
const ROM_MATCHES_DIR: &str = "rom-matches";
const MAX_RULE_DIFF_PAGES: usize = 256;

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

/// Converts a [`RomRuleEntry`] into an [`AssetRuleEntry`] for `local_assets::CompiledStatelessMatcher`.
pub fn rom_rule_to_asset_rule_entry(entry: &RomRuleEntry) -> AssetRuleEntry {
    AssetRuleEntry {
        source: AssetRuleSource::External,
        repo: entry.repo.clone(),
        id: entry.id.clone(),
        name: entry.name.clone(),
        names: entry.names.clone(),
        asset: entry.asset.clone(),
        kind: entry.kind,
        mount: entry.mount.clone(),
        required: entry.required,
        download: entry.download,
        detect: entry.detect.clone(),
    }
}

/// One per-platform shard file (`<prefix>/device/store/rom-rules/<platform>.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RomRuleShardFile {
    #[serde(default = "default_one_u32")]
    pub schema: u32,
    #[serde(default = "default_one_u64")]
    pub epoch: u64,
    pub platform: String,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub entries: Vec<RomRuleEntry>,
}

/// Local incrementally synchronized rule cache (sharded under `<prefix>/device/store/rom-rules/`
/// with transparent fallback read of legacy `rom-rules.json`).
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shard_revs: BTreeMap<String, u64>,
}

impl Default for RomRulesCache {
    fn default() -> Self {
        Self {
            schema: ROM_RULES_SCHEMA,
            epoch: 1,
            rev: 0,
            updated_at: String::new(),
            entries: Vec::new(),
            shard_revs: BTreeMap::new(),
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
            .filter(|e| !e.generic)
            .map(|e| e.id.as_str())
            .collect::<HashSet<_>>()
            .len()
    }

    /// Deterministic non-zero fingerprint over `(epoch, rev, shard_revs)` so adding an older
    /// platform shard (whose `rev` is below `self.rev`) still invalidates cached volume matches.
    pub fn fingerprint(&self) -> u64 {
        let mut h = Sha256::new();
        h.update(self.epoch.to_le_bytes());
        h.update(self.rev.to_le_bytes());
        for (plat, rev) in &self.shard_revs {
            h.update(plat.as_bytes());
            h.update([0u8]);
            h.update(rev.to_le_bytes());
        }
        let digest = h.finalize();
        let val = u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
        val.max(1)
    }
}

fn normalized_rule_platform(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        "native".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn is_safe_platform_shard_key(plat: &str) -> bool {
    !plat.is_empty()
        && plat.len() <= 64
        && plat
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

pub fn rom_rules_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(ROM_RULES_FILE)
}

pub fn rom_rules_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/store").join(ROM_RULES_DIR)
}

pub fn rom_rules_index_path(prefix: &Path) -> PathBuf {
    rom_rules_dir(prefix).join(ROM_RULES_INDEX_FILE)
}

pub fn rom_rules_shard_path(prefix: &Path, platform: &str) -> PathBuf {
    let plat = normalized_rule_platform(Some(platform));
    let safe = if is_safe_platform_shard_key(&plat) {
        plat
    } else {
        "other".to_string()
    };
    rom_rules_dir(prefix).join(format!("{safe}.json"))
}

/// Lightweight `(mtime, byte_len)` metadata stamp for the active rule cache index
/// (`rom-rules/index.json`, falling back to legacy `rom-rules.json`) so background
/// reloads can skip re-reading and parsing multi-MB rule caches when unchanged.
pub fn rom_rules_stamp(prefix: &Path) -> Option<(SystemTime, u64)> {
    let idx_path = rom_rules_index_path(prefix);
    let meta = fs::metadata(&idx_path)
        .or_else(|_| fs::metadata(rom_rules_path(prefix)))
        .ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn load_rom_rules_index(prefix: &Path) -> Option<RomRulesIndex> {
    let bytes = fs::read(rom_rules_index_path(prefix)).ok()?;
    serde_json::from_slice::<RomRulesIndex>(&bytes)
        .ok()
        .filter(|idx| idx.schema == ROM_RULES_SCHEMA)
}

fn load_rom_rule_shard(prefix: &Path, platform: &str) -> Option<RomRuleShardFile> {
    let bytes = fs::read(rom_rules_shard_path(prefix, platform)).ok()?;
    serde_json::from_slice::<RomRuleShardFile>(&bytes)
        .ok()
        .filter(|s| s.schema == ROM_RULES_SCHEMA)
}

fn save_rom_rule_shard(prefix: &Path, shard: &RomRuleShardFile) -> Result<(), String> {
    let path = rom_rules_shard_path(prefix, &shard.platform);
    let bytes = serde_json::to_vec(shard).map_err(|e| e.to_string())?;
    gizlet_base::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

fn save_rom_rules_index(prefix: &Path, index: &RomRulesIndex) -> Result<(), String> {
    let path = rom_rules_index_path(prefix);
    let bytes = serde_json::to_vec(index).map_err(|e| e.to_string())?;
    gizlet_base::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

fn load_legacy_rom_rules(prefix: &Path) -> Option<RomRulesCache> {
    let bytes = fs::read(rom_rules_path(prefix)).ok()?;
    let mut cache = serde_json::from_slice::<RomRulesCache>(&bytes)
        .ok()
        .filter(|c| c.schema == ROM_RULES_SCHEMA)?;
    if cache.shard_revs.is_empty() && cache.rev > 0 {
        for e in &cache.entries {
            cache
                .shard_revs
                .entry(normalized_rule_platform(e.platform.as_deref()))
                .or_insert(cache.rev);
        }
    }
    Some(cache)
}

pub fn load_rom_rules(prefix: &Path) -> RomRulesCache {
    if let Some(index) = load_rom_rules_index(prefix) {
        let mut entries = Vec::new();
        let mut shard_revs = BTreeMap::new();
        for (plat, meta) in &index.shards {
            if let Some(shard) = load_rom_rule_shard(prefix, plat) {
                entries.extend(shard.entries);
                shard_revs.insert(plat.clone(), meta.rev.max(shard.rev));
            }
        }
        return RomRulesCache {
            schema: ROM_RULES_SCHEMA,
            epoch: index.epoch.max(1),
            rev: index.rev,
            updated_at: index.updated_at,
            entries,
            shard_revs,
        };
    }
    load_legacy_rom_rules(prefix).unwrap_or_default()
}

pub fn save_rom_rules(prefix: &Path, cache: &RomRulesCache) -> Result<(), String> {
    let prev_global = load_rom_rules_index(prefix).map_or(0, |idx| idx.global_complete_rev);
    let global_rev = if cache.shard_revs.is_empty() {
        cache.rev
    } else {
        prev_global.min(cache.rev)
    };
    save_rom_rules_with_global_rev(prefix, cache, global_rev)
}

fn save_rom_rules_with_global_rev(
    prefix: &Path,
    cache: &RomRulesCache,
    global_complete_rev: u64,
) -> Result<(), String> {
    let mut by_plat: BTreeMap<String, Vec<RomRuleEntry>> = BTreeMap::new();
    for entry in &cache.entries {
        let plat = normalized_rule_platform(entry.platform.as_deref());
        by_plat.entry(plat).or_default().push(entry.clone());
    }
    let updated_at = if cache.updated_at.is_empty() {
        now_iso8601()
    } else {
        cache.updated_at.clone()
    };
    let mut all_plats: BTreeSet<String> = by_plat.keys().cloned().collect();
    for plat in cache.shard_revs.keys() {
        all_plats.insert(plat.clone());
    }
    let mut shards_meta = BTreeMap::new();
    for plat in &all_plats {
        let entries = by_plat.remove(plat).unwrap_or_default();
        let rev = cache.shard_revs.get(plat).copied().unwrap_or(cache.rev);
        let includes_generic = entries.iter().any(|e| e.generic)
            || load_rom_rules_index(prefix)
                .and_then(|idx| idx.shards.get(plat).map(|m| m.includes_generic))
                .unwrap_or(false);
        let shard = RomRuleShardFile {
            schema: ROM_RULES_SCHEMA,
            epoch: cache.epoch.max(1),
            platform: plat.clone(),
            rev,
            updated_at: updated_at.clone(),
            entries,
        };
        save_rom_rule_shard(prefix, &shard)?;
        shards_meta.insert(
            plat.clone(),
            RomRuleShardMeta {
                rev,
                updated_at: updated_at.clone(),
                entry_count: shard.entries.len(),
                includes_generic,
            },
        );
    }
    // Prune stale shard files no longer in the active index.
    if let Ok(rd) = fs::read_dir(rom_rules_dir(prefix)) {
        for ent in rd.flatten() {
            let fname = ent.file_name().to_string_lossy().into_owned();
            if fname == ROM_RULES_INDEX_FILE || !fname.ends_with(".json") {
                continue;
            }
            let stem = fname.trim_end_matches(".json");
            if !shards_meta.contains_key(stem) {
                let _ = fs::remove_file(ent.path());
            }
        }
    }
    let index = RomRulesIndex {
        schema: ROM_RULES_SCHEMA,
        epoch: cache.epoch.max(1),
        rev: cache.rev,
        global_complete_rev,
        updated_at,
        shards: shards_meta,
    };
    save_rom_rules_index(prefix, &index)?;
    let legacy = rom_rules_path(prefix);
    if legacy.exists() {
        let _ = fs::remove_file(legacy);
    }
    Ok(())
}

fn platform_for_distinctive_extension(ext_lower: &str) -> Option<&'static str> {
    match ext_lower {
        ".nes" | ".unf" | ".fds" => Some("nes"),
        ".sfc" | ".smc" => Some("snes"),
        ".gb" | ".gbc" => Some("gb"),
        ".gba" => Some("gba"),
        ".pce" => Some("pce"),
        ".ws" | ".wsc" => Some("wswan"),
        ".cso" | ".pbp" => Some("psp"),
        ".cdi" | ".gdi" => Some("dc"),
        ".md" | ".gen" | ".smd" => Some("md"),
        ".sms" | ".sg" => Some("sms"),
        ".gg" => Some("gg"),
        ".32x" => Some("sega32x"),
        ".n64" | ".z64" | ".v64" => Some("n64"),
        ".nds" => Some("nds"),
        ".a26" => Some("atari2600"),
        ".lnx" => Some("lynx"),
        ".ngp" | ".ngc" => Some("ngp"),
        ".mx1" | ".mx2" | ".dsk" | ".cas" => Some("msx"),
        ".vb" => Some("vb"),
        ".mgw" => Some("gw"),
        ".p8" => Some("pico8"),
        ".jar" | ".jad" => Some("j2me"),
        ".pak" => Some("openbor"),
        ".ldb" | ".lmu" => Some("easyrpg"),
        _ => None,
    }
}

fn is_ambiguous_rom_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        ".bin" | ".iso" | ".cue" | ".chd" | ".zip" | ".img" | ".rom" | ".dat" | ".7z"
    )
}

/// Infers candidate ROM platforms present across cached/mounted L1 file indices, installed
/// local-asset apps, and already-synced rule shards so sharded sync fetches ONLY relevant
/// platforms. Returns `None` (sync all active platforms) when no volumes are indexed yet or
/// when ambiguous archives/images live outside any recognized platform folder.
pub fn detect_candidate_platforms(
    prefix: &Path,
    indices: &[&VolumeFileIndex],
    installed_apps: &[App],
) -> Option<BTreeSet<String>> {
    if indices.is_empty() {
        return None;
    }
    let reg = gizlet_base::platforms::current();
    let mut candidates = BTreeSet::new();

    // Always keep already-synced local shards & installed local-asset apps' platforms up to date.
    if let Some(idx) = load_rom_rules_index(prefix) {
        for plat in idx.shards.keys() {
            candidates.insert(plat.clone());
        }
    }
    for app in installed_apps {
        if let Some(plat) = app.manifest.platform.as_deref() {
            if let Some(canon) = reg.canonical_id(plat) {
                if canon != "native" {
                    candidates.insert(canon.to_string());
                }
            }
        }
    }

    let hint_entries: Vec<(&str, Vec<String>)> = reg
        .enabled_entries()
        .filter(|e| e.id != "native" && !e.folder_hints.is_empty())
        .map(|e| {
            (
                e.id.as_str(),
                e.folder_hints
                    .iter()
                    .map(|h| h.to_ascii_lowercase())
                    .collect(),
            )
        })
        .collect();

    let mut saw_any_files = false;
    let mut saw_any_dirs = false;
    for file_idx in indices {
        if !file_idx.files.is_empty() || !file_idx.dirs.is_empty() {
            saw_any_files = true;
        }
        if !file_idx.dirs.is_empty() {
            saw_any_dirs = true;
        }
        // 1. Folder hints from indexed directories.
        for dir in &file_idx.dirs {
            let dl = format!("/{}/", dir.trim_matches('/').replace('\\', "/").to_ascii_lowercase());
            if dl.contains("/ports/") || dl.contains("/portmaster/") || dl.contains("/gamedata/") {
                candidates.insert("port".to_string());
                candidates.insert("portmaster".to_string());
            }
            for (plat_id, hints) in &hint_entries {
                if hints.iter().any(|h| dl.contains(h.as_str())) {
                    candidates.insert((*plat_id).to_string());
                }
            }
        }
        // 2. File extensions and parent directory hints.
        for f in &file_idx.files {
            let pl = format!("/{}", f.p.trim_start_matches('/').replace('\\', "/").to_ascii_lowercase());
            if f.p.contains('/') || f.p.contains('\\') {
                saw_any_dirs = true;
            }
            let mut matched_hint = false;
            for (plat_id, hints) in &hint_entries {
                if hints.iter().any(|h| pl.contains(h.as_str())) {
                    candidates.insert((*plat_id).to_string());
                    matched_hint = true;
                }
            }
            if pl.ends_with(".p8.png") {
                candidates.insert("pico8".to_string());
                continue;
            }
            let fname = pl.rsplit('/').next().unwrap_or(&pl);
            if let Some(dot) = fname.rfind('.') {
                let ext = &fname[dot..];
                if let Some(plat) = platform_for_distinctive_extension(ext) {
                    candidates.insert(plat.to_string());
                    if ext == ".pak" {
                        candidates.insert("port".to_string());
                    }
                } else if matches!(ext, ".exe" | ".bat" | ".com") {
                    candidates.insert("dos".to_string());
                    candidates.insert("port".to_string());
                } else if matches!(ext, ".so" | ".esm" | ".wad" | ".pk3" | ".sh") {
                    candidates.insert("port".to_string());
                    candidates.insert("portmaster".to_string());
                } else if is_ambiguous_rom_extension(ext) && !matched_hint {
                    // Ambiguous ROM/image outside any known platform folder: fall back to syncing
                    // all active summary platforms (still skipping up-to-date shards).
                    return None;
                }
            }
        }
    }

    // Directory-based game layouts (e.g. `games/Undertale/data.win`, arbitrary DOS/ScummVM/EasyRPG
    // folders, or future DB platforms without folder hints) do not rely on console ROM extensions
    // or fixed folder names, so keep them eligible whenever storage has any directories.
    if saw_any_dirs {
        for dir_plat in ["port", "portmaster", "dos", "scummvm", "easyrpg", "native"] {
            candidates.insert(dir_plat.to_string());
        }
        for e in reg.enabled_entries() {
            if e.folder_hints.is_empty() {
                candidates.insert(e.id.clone());
            }
        }
    }

    if !saw_any_files && candidates.is_empty() {
        return None;
    }
    Some(candidates)
}

fn sync_rom_rules_legacy(prefix: &Path, store: &Store) -> Result<(RomRulesCache, bool), String> {
    let mut cache = load_rom_rules(prefix);
    // Only use an incremental cursor if it is proven globally complete across all platforms.
    // A partial sharded cache has `global_complete_rev == 0`, forcing a clean full fetch so
    // previously unfetched platforms at older revisions are never skipped.
    let initial_global_rev = match load_rom_rules_index(prefix) {
        Some(idx) => idx.global_complete_rev,
        None => {
            if cache.entries.is_empty() {
                0
            } else {
                cache.rev
            }
        }
    };
    let mut since = initial_global_rev;
    if since == 0 {
        cache.entries.clear();
        cache.shard_revs.clear();
        cache.rev = 0;
    }
    let mut changed = false;
    let mut did_reset_retry = false;
    let mut reached_end = false;

    for _ in 0..MAX_RULE_DIFF_PAGES {
        let page = store
            .asset_rules_diff_scoped(since, 500, None, true)
            .map_err(|e| e.to_string())?;
        if since > 0 && page.epoch != cache.epoch && !did_reset_retry {
            did_reset_retry = true;
            cache.entries.clear();
            cache.shard_revs.clear();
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
            reached_end = true;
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

    let global_complete_rev = if reached_end { cache.rev } else { initial_global_rev };
    if changed
        || global_complete_rev != initial_global_rev
        || (!rom_rules_index_path(prefix).exists() && !rom_rules_path(prefix).exists())
    {
        save_rom_rules_with_global_rev(prefix, &cache, global_complete_rev)?;
    }
    Ok((cache, changed))
}

/// Syncs asset rules per platform using `GET /api/v1/asset-rules/summary` and scoped
/// `GET /api/v1/asset-rules?platform=<p>&since=<rev>&generic=1`, persisting sharded
/// `<prefix>/device/store/rom-rules/<platform>.json` + `index.json` files.
/// Falls back cleanly to legacy unscoped sync when the server returns `404`/`405` on `/summary`.
pub fn sync_rom_rules_for_platforms(
    prefix: &Path,
    store: &Store,
    candidate_platforms: Option<&BTreeSet<String>>,
) -> Result<(RomRulesCache, bool), String> {
    let _ = store.sync_platforms();
    let Some(summary) = store.asset_rules_summary().map_err(|e| e.to_string())? else {
        return sync_rom_rules_legacy(prefix, store);
    };

    let mut migrated_from_legacy = false;
    let mut index = match load_rom_rules_index(prefix) {
        Some(idx) => idx,
        None => {
            if let Some(legacy) = load_legacy_rom_rules(prefix) {
                migrated_from_legacy = true;
                // Persist legacy entries into per-platform shards with `includes_generic = false`
                // so platforms with generic descriptors refresh once cleanly.
                let mut by_plat: BTreeMap<String, Vec<RomRuleEntry>> = BTreeMap::new();
                for entry in legacy.entries {
                    let plat = normalized_rule_platform(entry.platform.as_deref());
                    by_plat.entry(plat).or_default().push(entry);
                }
                let mut shards = BTreeMap::new();
                let updated_at = if legacy.updated_at.is_empty() {
                    now_iso8601()
                } else {
                    legacy.updated_at.clone()
                };
                for (plat, entries) in by_plat {
                    let shard = RomRuleShardFile {
                        schema: ROM_RULES_SCHEMA,
                        epoch: legacy.epoch.max(1),
                        platform: plat.clone(),
                        rev: legacy.rev,
                        updated_at: updated_at.clone(),
                        entries,
                    };
                    save_rom_rule_shard(prefix, &shard)?;
                    shards.insert(
                        plat,
                        RomRuleShardMeta {
                            rev: legacy.rev,
                            updated_at: updated_at.clone(),
                            entry_count: shard.entries.len(),
                            includes_generic: false,
                        },
                    );
                }
                RomRulesIndex {
                    schema: ROM_RULES_SCHEMA,
                    epoch: legacy.epoch.max(1),
                    rev: legacy.rev,
                    global_complete_rev: legacy.rev,
                    updated_at,
                    shards,
                }
            } else {
                RomRulesIndex {
                    schema: ROM_RULES_SCHEMA,
                    epoch: summary.epoch.max(1),
                    rev: 0,
                    global_complete_rev: 0,
                    updated_at: String::new(),
                    shards: BTreeMap::new(),
                }
            }
        }
    };

    let mut changed = false;
    let server_epoch = summary.epoch.max(1);
    if index.epoch != 0 && server_epoch != index.epoch {
        index.shards.clear();
        index.epoch = server_epoch;
        index.rev = 0;
        index.global_complete_rev = 0;
        changed = true;
    } else if index.epoch == 0 {
        index.epoch = server_epoch;
    }

    let server_by_plat: BTreeMap<String, &AssetRulePlatformSummary> = summary
        .platforms
        .iter()
        .map(|p| (normalized_rule_platform(Some(&p.platform)), p))
        .collect();

    let mut target_plats: BTreeSet<String> = match candidate_platforms {
        Some(cands) => {
            let mut set: BTreeSet<String> = cands
                .iter()
                .map(|p| normalized_rule_platform(Some(p)))
                .collect();
            for existing in index.shards.keys() {
                set.insert(existing.clone());
            }
            set
        }
        None => server_by_plat.keys().cloned().collect(),
    };
    target_plats.retain(|p| server_by_plat.contains_key(p));

    for plat in target_plats {
        let Some(&srv) = server_by_plat.get(&plat) else {
            continue;
        };
        let local_meta = index.shards.get(&plat).cloned();
        let shard_exists = rom_rules_shard_path(prefix, &plat).is_file();

        // Skip empty server platforms we have never synced.
        if local_meta.is_none() && srv.rule_count == 0 && srv.generic_count == 0 {
            continue;
        }

        let need_full_refetch = match &local_meta {
            None => true,
            Some(m) => !shard_exists || (!m.includes_generic && srv.generic_count > 0),
        };
        let need_incremental = local_meta
            .as_ref()
            .is_some_and(|m| srv.latest_rev > m.rev);

        if !need_full_refetch && !need_incremental {
            // If legacy shard simply lacked the `includes_generic` flag while server has 0 generic
            // rules, mark it up-to-date in index without refetching.
            if let Some(m) = index.shards.get_mut(&plat) {
                if !m.includes_generic && srv.generic_count == 0 {
                    m.includes_generic = true;
                }
            }
            continue;
        }

        let mut plat_map: BTreeMap<(String, String), RomRuleEntry> = if need_full_refetch {
            BTreeMap::new()
        } else {
            load_rom_rule_shard(prefix, &plat)
                .map(|s| {
                    s.entries
                        .into_iter()
                        .map(|e| ((e.repo.to_ascii_lowercase(), e.asset.clone()), e))
                        .collect()
                })
                .unwrap_or_default()
        };

        let mut since = if need_full_refetch {
            0
        } else {
            local_meta.as_ref().map_or(0, |m| m.rev)
        };
        let mut final_rev = since;
        let mut shard_changed = need_full_refetch;
        let mut did_epoch_retry = false;

        for _ in 0..MAX_RULE_DIFF_PAGES {
            let page = store
                .asset_rules_diff_scoped(since, 500, Some(&plat), true)
                .map_err(|e| e.to_string())?;
            if since > 0 && page.epoch != index.epoch && !did_epoch_retry {
                did_epoch_retry = true;
                plat_map.clear();
                index.shards.clear();
                index.rev = 0;
                index.global_complete_rev = 0;
                index.epoch = page.epoch.max(1);
                since = 0;
                final_rev = 0;
                shard_changed = true;
                changed = true;
                continue;
            }
            if page.reset {
                plat_map.clear();
                final_rev = 0;
                shard_changed = true;
                index.epoch = page.epoch.max(1);
            }
            for del in page.deleted {
                if plat_map
                    .remove(&(del.repo.to_ascii_lowercase(), del.asset))
                    .is_some()
                {
                    shard_changed = true;
                }
            }
            for mut entry in page.entries {
                let key = (entry.repo.to_ascii_lowercase(), entry.asset.clone());
                if entry.tags.is_empty() {
                    if let Some(prev) = plat_map.get(&key) {
                        if !prev.tags.is_empty() {
                            entry.tags = prev.tags.clone();
                        }
                    }
                }
                if plat_map.get(&key) != Some(&entry) {
                    shard_changed = true;
                }
                plat_map.insert(key, entry);
            }
            if page.rev != final_rev {
                final_rev = page.rev;
                shard_changed = true;
            }
            if !page.has_more {
                break;
            }
            let Some(next_since) = page.next_since.filter(|&n| n > since) else {
                if page.rev > since {
                    since = page.rev;
                    continue;
                }
                break;
            };
            since = next_since;
        }

        let updated_at = now_iso8601();
        let shard = RomRuleShardFile {
            schema: ROM_RULES_SCHEMA,
            epoch: index.epoch.max(1),
            platform: plat.clone(),
            rev: final_rev,
            updated_at: updated_at.clone(),
            entries: plat_map.into_values().collect(),
        };
        if shard_changed || !shard_exists {
            save_rom_rule_shard(prefix, &shard)?;
            changed = true;
        }
        index.shards.insert(
            plat,
            RomRuleShardMeta {
                rev: final_rev,
                updated_at,
                entry_count: shard.entries.len(),
                includes_generic: true,
            },
        );
    }

    let next_rev = index.shards.values().map(|s| s.rev).max().unwrap_or(0);
    if next_rev != index.rev {
        index.rev = next_rev;
        changed = true;
    }
    let covers_all_nonempty = server_by_plat.iter().all(|(plat, srv)| {
        (srv.rule_count == 0 && srv.generic_count == 0)
            || index
                .shards
                .get(plat)
                .is_some_and(|m| m.rev >= srv.latest_rev)
    });
    if covers_all_nonempty && next_rev > index.global_complete_rev {
        index.global_complete_rev = next_rev;
        changed = true;
    }
    if changed || migrated_from_legacy || !rom_rules_index_path(prefix).exists() {
        index.updated_at = now_iso8601();
        save_rom_rules_index(prefix, &index)?;
        let legacy = rom_rules_path(prefix);
        if legacy.exists() {
            let _ = fs::remove_file(legacy);
        }
    }

    Ok((load_rom_rules(prefix), changed))
}

/// Incrementally pulls all pending rule updates (sharded per platform when supported by the
/// server, with transparent fallback to legacy unscoped `GET /api/v1/asset-rules`).
pub fn sync_rom_rules_incremental(
    prefix: &Path,
    store: &Store,
) -> Result<(RomRulesCache, bool), String> {
    sync_rom_rules_for_platforms(prefix, store, None)
}

/// One local ROM discovered via a generic platform descriptor GZL (`generic = true`),
/// persisted inside `VolumeMatchCache.generic_matches`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericRomMatch {
    /// Deterministic reverse-DNS synthetic app ID (`io.gizlet.rom.<plat>.<hash12>`).
    pub synthetic_id: String,
    /// Canonical platform ID (e.g. `"nes"`, `"gba"`).
    pub platform: String,
    /// Clean human-friendly title derived from the ROM filename stem.
    pub title: String,
    /// Winning generic descriptor repository (e.g. `"gizlet.io/idy/platform-nes"`).
    pub descriptor_repo: String,
    /// Winning generic descriptor app ID (e.g. `"io.gizlet.platform.nes"`).
    pub descriptor_id: String,
    /// Generic asset slot name (e.g. `"rom"`).
    pub asset: String,
    /// Relative path on the volume (e.g. `"roms/nes/Homebrew.nes"`).
    pub display_path: String,
    /// Inner entry path when matched inside a transparent single-ROM `.zip`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry: Option<String>,
    /// Base64 raw member name bytes when the `.zip` entry differs from UTF-8 `zip_entry`
    /// (e.g. legacy GBK/Shift-JIS or Info-ZIP `0x7075`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry_b64: Option<String>,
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
    /// Deterministic fingerprint over `(rules.epoch, rules.rev, rules.shard_revs)` so adding an
    /// older platform shard invalidates cached matches cleanly.
    #[serde(default)]
    pub rules_hash: u64,
    /// True when generated offline via filename-only preview without touching the card.
    #[serde(default)]
    pub offline_preview: bool,
    /// True when `generic_matches` retains all generic candidates (including paths also
    /// hit by exact rules) so T#329 1-to-1 collision spillover needs zero extra ZIP I/O.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generic_complete: bool,
    #[serde(default)]
    pub results: Vec<StatelessRuleResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generic_matches: Vec<GenericRomMatch>,
    /// Local boxart covers and preview videos discovered during scan (`rel_path_lower -> ResolvedLocalMedia`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub local_media: BTreeMap<String, crate::rom_media::ResolvedLocalMedia>,
    /// True once `local_media` has been populated for this volume index (old caches without it re-index cleanly).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub media_indexed: bool,
}

impl VolumeMatchCache {
    pub fn matched_game_ids(&self) -> HashSet<&str> {
        let mut ids: HashSet<&str> = HashSet::new();
        let mut exact_paths: HashSet<String> = HashSet::new();
        for r in &self.results {
            if !r.matches.is_empty() {
                ids.insert(r.id.as_str());
                for m in &r.matches {
                    exact_paths.insert(m.display_path.replace('\\', "/").to_ascii_lowercase());
                }
            }
        }
        for gm in &self.generic_matches {
            let p = gm.display_path.replace('\\', "/").to_ascii_lowercase();
            if !exact_paths.contains(&p) {
                ids.insert(gm.synthetic_id.as_str());
            }
        }
        ids
    }

    fn rules_match(&self, rules: &RomRulesCache) -> bool {
        if self.rules_epoch != rules.epoch {
            return false;
        }
        if self.rules_hash != 0 {
            self.rules_hash == rules.fingerprint()
        } else {
            self.rules_rev == rules.rev
        }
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
    gizlet_base::write_atomic(&path, &bytes).map_err(|e| e.to_string())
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

fn load_installed_generic_context(prefix: &Path) -> (HashSet<String>, HashSet<String>) {
    let library = Library::new(prefix.to_path_buf());
    let installed_ids: HashSet<String> = library
        .scan()
        .into_iter()
        .map(|a| a.id().to_string())
        .collect();
    let mut installed_runtimes = HashSet::new();
    for rt in library.runtimes() {
        installed_runtimes.insert(rt.id().to_ascii_lowercase());
        if let Some(repo) = library.runtime_origin_repo(rt.id()) {
            installed_runtimes.insert(repo.to_ascii_lowercase());
        }
    }
    (installed_ids, installed_runtimes)
}

fn descriptor_runtimes_installed(
    entry: &RomRuleEntry,
    installed_runtimes: &HashSet<String>,
) -> bool {
    let Some(runner) = entry.runner.as_deref().filter(|r| !r.trim().is_empty()) else {
        return false;
    };
    if !installed_runtimes.contains(&runner.to_ascii_lowercase()) {
        return false;
    }
    entry
        .runtimes
        .iter()
        .all(|rt| installed_runtimes.contains(&rt.to_ascii_lowercase()))
}

/// Compiled-in generic platform ROM auto-discovery descriptors covering all 32 shared-runtime
/// retro platforms from `gizlet-rom` (`spec/generic_rules.json`) so brand-new offline cards can
/// discover and direct-launch local ROMs before their first network sync.
pub fn builtin_generic_descriptors() -> &'static [RomRuleEntry] {
    gizlet_rom::generic::builtin_generic_rules()
}

/// Picks at most one winning generic platform descriptor per platform using deterministic
/// precedence: (1) installed descriptor -> (2) installed runner+runtimes -> (3) highest fame ->
/// (4) highest downloads -> (5) lexicographically smallest repo.
///
/// Platforms without any cloud-synced or installed `generic = true` entry fall back to
/// [`builtin_generic_descriptors`] so offline cold-boot scans still discover local ROMs.
fn select_winning_generic_descriptors<'a>(
    rules: &'a RomRulesCache,
    installed_ids: &HashSet<String>,
    installed_runtimes: &HashSet<String>,
) -> Vec<(String, &'a RomRuleEntry)> {
    let mut by_plat: BTreeMap<String, Vec<&'a RomRuleEntry>> = BTreeMap::new();
    let mut cloud_generic_platforms: HashSet<String> = HashSet::new();
    for entry in &rules.entries {
        if !entry.generic {
            continue;
        }
        let plat = normalized_rule_platform(entry.platform.as_deref());
        if plat == "native" {
            continue;
        }
        // Record any platform where the rules cache explicitly supplied a `generic = true`
        // entry (even one with `can_direct_launch = false`) so the compiled-in offline seed
        // never overrides an explicit cloud/test decision for that platform.
        cloud_generic_platforms.insert(plat.clone());
        if !entry.can_direct_launch
            || entry.detect.is_empty()
            || entry.runner.as_deref().is_none_or(|r| r.trim().is_empty())
            || entry.entry.as_deref().is_none_or(|e| e.trim().is_empty())
        {
            continue;
        }
        by_plat.entry(plat).or_default().push(entry);
    }

    for entry in builtin_generic_descriptors() {
        let plat = normalized_rule_platform(entry.platform.as_deref());
        if plat == "native" || cloud_generic_platforms.contains(&plat) {
            continue;
        }
        by_plat.entry(plat).or_default().push(entry);
    }

    let reg = gizlet_base::platforms::current();
    let mut winners: Vec<(String, &'a RomRuleEntry)> = Vec::with_capacity(by_plat.len());
    for (plat, mut candidates) in by_plat {
        candidates.sort_by(|a, b| {
            let a_inst = installed_ids.contains(&a.id);
            let b_inst = installed_ids.contains(&b.id);
            let a_rt = descriptor_runtimes_installed(a, installed_runtimes);
            let b_rt = descriptor_runtimes_installed(b, installed_runtimes);
            b_inst
                .cmp(&a_inst)
                .then_with(|| b_rt.cmp(&a_rt))
                .then_with(|| b.fame.cmp(&a.fame))
                .then_with(|| b.downloads.cmp(&a.downloads))
                .then_with(|| cmp_ignore_ascii_case(&a.repo, &b.repo))
        });
        if let Some(win) = candidates.into_iter().next() {
            winners.push((plat, win));
        }
    }
    winners.sort_by(|(pa, _), (pb, _)| reg.sort_order(pa).cmp(&reg.sort_order(pb)).then_with(|| pa.cmp(pb)));
    winners
}

fn generic_rule_excludes(rel_path_lower: &str, fname_lower: &str, exclude: &[String]) -> bool {
    for ex in exclude {
        let ex_l = ex.trim_start_matches('/').replace('\\', "/").to_ascii_lowercase();
        if ex_l.is_empty() {
            continue;
        }
        if ex_l.contains('/') {
            if rel_path_lower == ex_l || rel_path_lower.ends_with(&format!("/{ex_l}")) {
                return true;
            }
        } else if fname_lower == ex_l {
            return true;
        }
    }
    false
}

fn generic_rule_dirs_match(rel_path_lower: &str, dirs: &[String]) -> bool {
    if dirs.is_empty() {
        return true;
    }
    let Some(slash) = rel_path_lower.rfind('/') else {
        return false;
    };
    let parent = &rel_path_lower[..slash];
    parent
        .split('/')
        .any(|seg| dirs.iter().any(|d| d.eq_ignore_ascii_case(seg)))
}

fn match_generic_volume_entries(
    rules: &RomRulesCache,
    file_idx: &VolumeFileIndex,
    resolve_root: Option<&Path>,
    _exact_results: &[StatelessRuleResult],
    installed_ids: &HashSet<String>,
    installed_runtimes: &HashSet<String>,
    cancel: &AtomicBool,
) -> Result<Vec<GenericRomMatch>, ScanRunError> {
    let winners = select_winning_generic_descriptors(rules, installed_ids, installed_runtimes);
    if winners.is_empty() || file_idx.files.is_empty() {
        return Ok(Vec::new());
    }

    // Deduplicate only across generic descriptors (NOT against `exact_results`) so that
    // any ROM spilled from a 1-to-1 exact-rule collision (T#329) already has its generic
    // descriptor entry cached with zero redundant ZIP I/O.
    let mut generic_seen_paths: HashSet<String> = HashSet::new();
    let mut matches: Vec<GenericRomMatch> = Vec::new();

    for (platform, desc) in winners {
        for (idx, f) in file_idx.files.iter().enumerate() {
            if idx % 256 == 0 && cancel.load(Ordering::Relaxed) {
                return Err(ScanRunError::Cancelled);
            }
            if !file_index::is_safe_relative_path(&f.p) {
                continue;
            }
            let rel_lower = f.p.replace('\\', "/").to_ascii_lowercase();
            if generic_seen_paths.contains(&rel_lower) {
                continue;
            }
            let fname_lower = rel_lower.rsplit('/').next().unwrap_or(&rel_lower);
            let ext_lower = fname_lower.rfind('.').map(|d| &fname_lower[d..]).unwrap_or("");

            let mut matched_file: Option<local_assets::rule_tree::GenericFileMatch> = None;
            for rule in &desc.detect {
                if rule.extensions.is_empty() {
                    continue;
                }
                if generic_rule_excludes(&rel_lower, fname_lower, &rule.exclude) {
                    continue;
                }
                let direct_ext = rule.extensions.iter().any(|e| {
                    let el = e.to_ascii_lowercase();
                    rel_lower.ends_with(&el)
                });
                let transparent_zip = !direct_ext
                    && ext_lower == ".zip"
                    && resolve_root.is_some();
                if !direct_ext && !transparent_zip {
                    continue;
                }
                if !rule.dirs.is_empty() {
                    if !generic_rule_dirs_match(&rel_lower, &rule.dirs) {
                        continue;
                    }
                } else if (transparent_zip || is_ambiguous_rom_extension(ext_lower))
                    && !platform_folder_plausible(Some(&platform), &f.p)
                {
                    continue;
                }

                if let Some(root) = resolve_root {
                    let full_path = root.join(&f.p);
                    if let Some(m) = local_assets::rule_tree::verify_generic_file_candidate(
                        &full_path, &f.p, f.s, rule,
                    ) {
                        matched_file = Some(m);
                        break;
                    }
                } else if direct_ext {
                    matched_file = Some(local_assets::rule_tree::GenericFileMatch::Direct);
                    break;
                }
            }

            if let Some(matched) = matched_file {
                let (zip_entry, zip_entry_b64) = match matched {
                    local_assets::rule_tree::GenericFileMatch::Direct => (None, None),
                    local_assets::rule_tree::GenericFileMatch::ZipEntry {
                        display_name,
                        raw_name_b64,
                    } => (Some(display_name), raw_name_b64),
                };
                generic_seen_paths.insert(rel_lower);
                let title = generic_rom_title(&f.p);
                let synthetic_id = generic_rom_synthetic_id(
                    &platform,
                    &file_idx.volume_key,
                    &f.p,
                    zip_entry.as_deref(),
                    zip_entry_b64.as_deref(),
                );
                matches.push(GenericRomMatch {
                    synthetic_id,
                    platform: platform.clone(),
                    title,
                    descriptor_repo: desc.repo.clone(),
                    descriptor_id: desc.id.clone(),
                    asset: desc.asset.clone(),
                    display_path: f.p.clone(),
                    zip_entry,
                    zip_entry_b64,
                });
            }
        }
    }

    Ok(matches)
}

#[allow(clippy::too_many_arguments)]
fn match_loaded_volume_and_save<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    matcher: &CompiledStatelessMatcher,
    installed_ids: &HashSet<String>,
    installed_runtimes: &HashSet<String>,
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
    let resolve_root = local_assets::resolve_file_index_root(vol, file_idx);
    let generic_matches = match_generic_volume_entries(
        rules,
        file_idx,
        Some(&resolve_root),
        &results,
        installed_ids,
        installed_runtimes,
        cancel,
    )?;
    // Resolve local boxart & preview video paths from the already-scanned VolumeFileIndex
    // (ZERO extra SD directory walks; reads only discovered Pegasus/ES manifests with O_NOFOLLOW).
    let plat_by_id: HashMap<&str, Option<&str>> = rules
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.platform.as_deref()))
        .collect();
    let mut media_targets: Vec<(&str, Option<&str>, Option<&str>)> = Vec::new();
    for r in &results {
        let plat = plat_by_id.get(r.id.as_str()).copied().flatten();
        for m in &r.matches {
            media_targets.push((m.display_path.as_str(), m.zip_entry.as_deref(), plat));
        }
    }
    for gm in &generic_matches {
        media_targets.push((
            gm.display_path.as_str(),
            gm.zip_entry.as_deref(),
            Some(gm.platform.as_str()),
        ));
    }
    let local_media =
        crate::rom_media::resolve_volume_media_map(&resolve_root, file_idx, &media_targets);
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
        rules_hash: rules.fingerprint(),
        offline_preview: false,
        generic_complete: true,
        results,
        generic_matches,
        local_media,
        media_indexed: true,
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
        .filter(|e| !e.generic)
        .map(rom_rule_to_asset_rule_entry)
        .collect();
    let matcher = CompiledStatelessMatcher::compile(&asset_entries);
    let (installed_ids, installed_runtimes) = load_installed_generic_context(prefix);
    match_loaded_volume_and_save(
        prefix,
        rules,
        &matcher,
        &installed_ids,
        &installed_runtimes,
        vol,
        &file_idx,
        mode,
        cancel,
        on_progress,
    )
    .map(Some)
}

/// Matches a pre-built batch of `(VolumeInfo, VolumeFileIndex)` against `rules` in memory
/// (used by `AutoInit` after indexing first and syncing candidate-platform rules) and updates
/// offline preview caches when `volume_key.is_none()`.
#[allow(clippy::too_many_arguments)]
pub fn match_built_volumes_and_save<F>(
    prefix: &Path,
    rules: &RomRulesCache,
    vols: &[VolumeInfo],
    built_indices: &[(VolumeInfo, VolumeFileIndex)],
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<usize, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    let matched_vols =
        match_volume_batch_and_save(prefix, rules, built_indices, mode, cancel, on_progress)?;
    if volume_key.is_none() {
        generate_offline_preview_caches(prefix, rules, vols, cancel)?;
    }
    Ok(matched_vols)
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
        .filter(|e| !e.generic)
        .map(rom_rule_to_asset_rule_entry)
        .collect();
    let matcher = CompiledStatelessMatcher::compile(&asset_entries);
    let (installed_ids, installed_runtimes) = load_installed_generic_context(prefix);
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
            &installed_ids,
            &installed_runtimes,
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
    if rules.entries.is_empty() && builtin_generic_descriptors().is_empty() {
        return Ok(());
    }
    let mounted_keys: HashSet<&str> = mounted_vols.iter().map(|v| v.key.as_str()).collect();
    let (installed_ids, installed_runtimes) = load_installed_generic_context(prefix);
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
                    && (!existing.rules_match(rules) || existing.indexed_at != summary.indexed_at)
            }
        };
        if needs_preview {
            if let Some(file_idx) = file_index::load_volume_file_index(prefix, &summary.volume_key)
            {
                let cache = build_offline_preview_match_cache_with_context(
                    rules,
                    &file_idx,
                    &installed_ids,
                    &installed_runtimes,
                );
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
                    && existing.rules_match(rules)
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
                    && existing.rules_match(rules)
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
    build_offline_preview_match_cache_with_context(rules, file_idx, &HashSet::new(), &HashSet::new())
}

fn build_offline_preview_match_cache_with_context(
    rules: &RomRulesCache,
    file_idx: &VolumeFileIndex,
    installed_ids: &HashSet<String>,
    installed_runtimes: &HashSet<String>,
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
            if entry.generic || entry.detect.is_empty() {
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
                                            zip_entry_b64: None,
                                            hash_verified: false,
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
                                        zip_entry_b64: None,
                                        hash_verified: false,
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
                                            zip_entry_b64: None,
                                            hash_verified: false,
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
    let cancel = AtomicBool::new(false);
    let generic_matches = match_generic_volume_entries(
        rules,
        file_idx,
        None,
        &results,
        installed_ids,
        installed_runtimes,
        &cancel,
    )
    .unwrap_or_default();
    VolumeMatchCache {
        schema: ROM_MATCH_CACHE_SCHEMA,
        volume_key: file_idx.volume_key.clone(),
        label: file_idx.label.clone(),
        indexed_at: file_idx.indexed_at.clone(),
        scan_mode: file_idx.scan_mode,
        rules_epoch: rules.epoch,
        rules_rev: rules.rev,
        rules_hash: rules.fingerprint(),
        offline_preview: true,
        generic_complete: true,
        results,
        generic_matches,
        local_media: BTreeMap::new(),
        media_indexed: false,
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
    gizlet_base::platforms::current().folder_plausible(platform, rel_path)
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

/// Provenance for an exact-rule or positive `AdditionalBinding` winning ROM file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactRomSource {
    pub slot_name: String,
    pub volume_key: String,
    pub display_path: String,
    pub root: String,
    pub zip_entry: Option<String>,
    pub zip_entry_b64: Option<String>,
    pub file_key: String,
    /// True when bound by a user `additional_bindings` entry rather than automatic rules.
    pub is_additional_binding: bool,
}

/// Provenance for a local ROM discovered via a generic platform descriptor GZL (`generic = true`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenericRomSource {
    pub descriptor_repo: String,
    pub descriptor_id: String,
    pub asset: String,
    pub volume_key: String,
    pub display_path: String,
    pub zip_entry: Option<String>,
    pub zip_entry_b64: Option<String>,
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
    /// Canonical `Kind::Runtime` package ID (e.g. `io.gizlet.runtime-rag`) for direct
    /// runtime installation without installing hidden `io.gizlet.platform.*` dummy apps.
    pub runner_id: Option<String>,
    pub runtimes: Vec<String>,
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
    /// Present when this row was auto-discovered by a generic platform descriptor (`generic = true`)
    /// or spilled over from a 1-to-1 exact-rule collision.
    pub generic_source: Option<GenericRomSource>,
    /// Present when this row's primary ROM file won global 1-to-1 projection or came from
    /// pure positive `additional_bindings`.
    pub exact_source: Option<ExactRomSource>,
    /// Present when this row belongs to the orthogonal dedicated "Manual Add" tab.
    pub manual_source: Option<ManualRomEntry>,
    /// Locally discovered boxart cover & preview video on the ROM's storage volume.
    pub local_media: Option<crate::rom_media::ResolvedLocalMedia>,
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

    /// Canonical `RomFileKey` for this row's local ROM file (used by custom titles and
    /// pure positive `additional_bindings`).
    pub fn file_key(&self) -> Option<String> {
        if let Some(m) = &self.manual_source {
            return Some(m.file_key());
        }
        if let Some(ex) = &self.exact_source {
            return Some(ex.file_key.clone());
        }
        if let Some(g) = &self.generic_source {
            return Some(rom_file_key(
                &g.volume_key,
                &g.display_path,
                g.zip_entry.as_deref(),
                g.zip_entry_b64.as_deref(),
            ));
        }
        None
    }

    /// Returns `(runner_repo, runner_id)` for direct `Kind::Runtime` installation when
    /// this generic/manual ROM needs its shared emulator runtime downloaded.
    pub fn runtime_install_target(&self) -> Option<(String, String)> {
        let runner = self.runner.as_deref()?.trim();
        if runner.is_empty() {
            return None;
        }
        let runner_id = self
            .runner_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| gizlet_rom::generic::runtime_id_for_runner(runner))?;
        Some((runner.to_string(), runner_id))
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

fn runtime_spec_installed(
    spec: &str,
    id_hint: Option<&str>,
    installed_runtime_specs: &HashSet<String>,
) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return true;
    }
    installed_runtime_specs.contains(&trimmed.to_ascii_lowercase())
        || id_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|rid| installed_runtime_specs.contains(&rid.to_ascii_lowercase()))
        || gizlet_rom::generic::runtime_id_for_runner(trimmed)
            .is_some_and(|rid| installed_runtime_specs.contains(&rid.to_ascii_lowercase()))
}

fn all_runtimes_installed(
    runner: Option<&str>,
    runner_id: Option<&str>,
    runtimes: &[String],
    installed_runtime_specs: &HashSet<String>,
) -> bool {
    let runner_ok = runner.is_none_or(|r| runtime_spec_installed(r, runner_id, installed_runtime_specs));
    let extra_ok = runtimes
        .iter()
        .all(|rt| runtime_spec_installed(rt, None, installed_runtime_specs));
    runner_ok && extra_ok
}

fn any_runtime_installing(
    runner: Option<&str>,
    runner_id: Option<&str>,
    runtimes: &[String],
    installing_ids: &HashSet<String>,
) -> bool {
    if runner_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|rid| installing_ids.contains(rid))
    {
        return true;
    }
    if let Some(r) = runner {
        if installing_ids.contains(r)
            || gizlet_rom::generic::runtime_id_for_runner(r)
                .is_some_and(|rid| installing_ids.contains(&rid))
        {
            return true;
        }
    }
    runtimes.iter().any(|rt| {
        installing_ids.contains(rt)
            || gizlet_rom::generic::runtime_id_for_runner(rt)
                .is_some_and(|rid| installing_ids.contains(&rid))
    })
}

/// True when every runtime declared by an installed `app` (`runner` + `runtimes`) is currently
/// installed. Native apps without `runner`/`runtimes` return `true`.
pub fn app_runtimes_installed(app: &App, installed_runtime_specs: &HashSet<String>) -> bool {
    all_runtimes_installed(
        app.manifest.runner.as_deref(),
        None,
        &app.manifest.runtimes,
        installed_runtime_specs,
    )
}

/// True when any runtime declared by `app` (`runner` or `runtimes`) is currently being installed.
pub fn app_runtime_installing(app: &App, installing_ids: &HashSet<String>) -> bool {
    any_runtime_installing(
        app.manifest.runner.as_deref(),
        None,
        &app.manifest.runtimes,
        installing_ids,
    )
}

/// Returns `(volume_key, display_path, zip_entry)` for the primary local ROM file of `game`.
pub fn primary_rom_source_for_game(game: &RomGameRow) -> Option<(&str, &str, Option<&str>)> {
    if let Some(m) = &game.manual_source {
        return Some((
            m.volume_key.as_str(),
            m.display_path.as_str(),
            m.zip_entry.as_deref(),
        ));
    }
    if let Some(g) = &game.generic_source {
        return Some((
            g.volume_key.as_str(),
            g.display_path.as_str(),
            g.zip_entry.as_deref(),
        ));
    }
    if let Some(ex) = &game.exact_source {
        return Some((
            ex.volume_key.as_str(),
            ex.display_path.as_str(),
            ex.zip_entry.as_deref(),
        ));
    }
    None
}

/// Resolves the exact target battery-save filename stem (`<entry_stem>` under
/// `<profile>/apps/<id>/saves/<entry_stem>.srm`) matching runtime launch mount resolution.
pub fn resolve_rom_entry_stem(
    game: &RomGameRow,
    rel_path: &str,
    zip_entry: Option<&str>,
) -> Option<String> {
    let declared_entry = game
        .entry
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            game.slots
                .iter()
                .find(|s| s.kind == AssetKind::File && !s.is_bios_slot() && !s.mount.is_empty())
                .map(|s| s.mount.as_str())
        })
        .unwrap_or("rom/game.rom");
    let preserve_stem = game
        .platform
        .as_deref()
        .is_some_and(|p| gizlet_base::platforms::current().preserves_rom_stem(p));
    let source_name = zip_entry.unwrap_or(rel_path);
    let resolved =
        local_assets::resolve_file_mount_for_source(declared_entry, source_name, preserve_stem);
    gizlet_rom::saves::rom_filename_stem(&resolved)
}

/// Full result of [`build_rom_games_full`], including the set of Store shell IDs
/// occupied by automatic rules or active additional bindings (used by `Page::RomMatchPicker`).
#[derive(Clone, Debug, Default)]
pub struct BuiltRomCatalog {
    pub games: Vec<RomGameRow>,
    pub auto_occupied_game_ids: HashSet<String>,
    pub occupied_game_ids: HashSet<String>,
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
    let bindings = local_assets::load_bindings(library.prefix());
    let overrides = crate::rom_overrides::load(library.prefix());
    build_rom_games_full(
        rules,
        cards,
        match_caches,
        selected_volume_key,
        installed_apps,
        &installed_runtime_specs,
        installing_ids,
        &bindings,
        &overrides,
        lang,
    )
    .games
}

fn cmp_ignore_ascii_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

fn slot_binding_matches_candidate(
    binding: &local_assets::SlotBinding,
    volume_key: &str,
    display_path: &str,
    zip_entry: Option<&str>,
    zip_entry_b64: Option<&str>,
) -> bool {
    if !binding
        .volume
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case(volume_key))
    {
        return false;
    }
    let bound_rel = if let Some(root) = binding.volume_root.as_deref().filter(|r| !r.is_empty()) {
        let root_norm = root.replace('\\', "/");
        let root_trim = root_norm.trim_end_matches('/');
        let path_norm = binding.path.replace('\\', "/");
        path_norm
            .strip_prefix(root_trim)
            .map(|rest| rest.trim_start_matches('/').to_string())
            .unwrap_or(path_norm)
    } else {
        binding.path.replace('\\', "/").trim_start_matches('/').to_string()
    };
    let cand_rel = display_path.replace('\\', "/").trim_start_matches('/').to_string();
    let path_ok = bound_rel.eq_ignore_ascii_case(&cand_rel)
        || bound_rel
            .to_ascii_lowercase()
            .ends_with(&format!("/{}", cand_rel.to_ascii_lowercase()));
    if !path_ok {
        return false;
    }
    let bound_anchor = crate::rom_overrides::canonical_zip_entry_anchor(
        binding.zip_entry.as_deref(),
        binding.zip_entry_b64.as_deref(),
    );
    let cand_anchor = crate::rom_overrides::canonical_zip_entry_anchor(zip_entry, zip_entry_b64);
    bound_anchor == cand_anchor
}

/// Pure in-memory variant of [`build_rom_games`] without disk access (uses empty bindings/overrides).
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
    build_rom_games_full(
        rules,
        cards,
        match_caches,
        selected_volume_key,
        installed_apps,
        installed_runtime_specs,
        installing_ids,
        &AssetBindings::default(),
        &RomOverridesFile::default(),
        lang,
    )
    .games
}

/// Full pure in-memory catalog projection integrating `gizlet_rom::matcher::project_exact_matches`
/// (global 1-to-1 primary-slot assignment, Defenses A/B/C, pure positive `additional_bindings`,
/// custom titles, and pre-OTA spillover fallback).
#[allow(clippy::too_many_arguments)]
pub fn build_rom_games_full(
    rules: &RomRulesCache,
    cards: &[RomCard],
    match_caches: &HashMap<String, VolumeMatchCache>,
    selected_volume_key: Option<&str>,
    installed_apps: &[App],
    installed_runtime_specs: &HashSet<String>,
    installing_ids: &HashSet<String>,
    bindings: &AssetBindings,
    overrides: &RomOverridesFile,
    lang: &str,
) -> BuiltRomCatalog {
    if cards.is_empty() || (rules.entries.is_empty() && builtin_generic_descriptors().is_empty()) {
        return BuiltRomCatalog::default();
    }
    let card_map: HashMap<&str, &RomCard> = cards
        .iter()
        .map(|c| (c.volume_key.as_str(), c))
        .collect();
    let card_order_map: HashMap<&str, usize> = cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.volume_key.as_str(), i))
        .collect();
    let installed_by_id: HashMap<&str, &App> = installed_apps.iter().map(|a| (a.id(), a)).collect();

    // Collect exact rule slots and generic descriptors.
    let mut all_exact_by_id: HashMap<&str, Vec<(&str, Vec<&RomRuleEntry>)>> = HashMap::new();
    let mut generic_descriptors: HashMap<(String, &str), &RomRuleEntry> = HashMap::new();
    let mut cloud_generic_platforms: HashSet<String> = HashSet::new();
    for entry in &rules.entries {
        if entry.generic {
            let plat = normalized_rule_platform(entry.platform.as_deref());
            if plat != "native" {
                cloud_generic_platforms.insert(plat);
            }
            generic_descriptors.insert(
                (entry.repo.to_ascii_lowercase(), entry.asset.as_str()),
                entry,
            );
            continue;
        }
        let repos = all_exact_by_id.entry(entry.id.as_str()).or_default();
        if let Some((_, list)) = repos
            .iter_mut()
            .find(|(repo, _)| repo.eq_ignore_ascii_case(&entry.repo))
        {
            list.push(entry);
        } else {
            repos.push((entry.repo.as_str(), vec![entry]));
        }
    }
    let mut builtin_generic_repos: HashSet<String> = HashSet::new();
    for entry in builtin_generic_descriptors() {
        if entry.generic {
            let repo_lower = entry.repo.to_ascii_lowercase();
            builtin_generic_repos.insert(repo_lower.clone());
            let plat = normalized_rule_platform(entry.platform.as_deref());
            if plat != "native" && cloud_generic_platforms.contains(&plat) {
                continue;
            }
            generic_descriptors
                .entry((repo_lower, entry.asset.as_str()))
                .or_insert(entry);
        }
    }
    let installed_ids_set: HashSet<String> =
        installed_apps.iter().map(|a| a.id().to_string()).collect();
    let winning_generic_by_plat: HashMap<String, &RomRuleEntry> =
        select_winning_generic_descriptors(rules, &installed_ids_set, installed_runtime_specs)
            .into_iter()
            .collect();
    let cloud_generic_winners: HashMap<String, &RomRuleEntry> = winning_generic_by_plat
        .iter()
        .filter(|(plat, _)| cloud_generic_platforms.contains(*plat))
        .map(|(k, &v)| (k.clone(), v))
        .collect();

    // Gather all raw exact hits across ALL cards (`hits_by_slot`) and index generic files
    // by `rom_file_key` for additional_bindings resolution.
    let mut hits_by_slot: HashMap<(&str, &str), Vec<(&str, &RomCard, &StatelessMatch)>> =
        HashMap::new();
    let mut matched_ids: HashSet<&str> = HashSet::new();
    let mut has_generic_matches = false;
    let mut generic_by_file_key: HashMap<String, (&RomCard, &GenericRomMatch)> = HashMap::new();
    for card in cards {
        let Some(mc) = match_caches.get(&card.volume_key) else {
            continue;
        };
        if !mc.generic_matches.is_empty() {
            has_generic_matches = true;
            for gm in &mc.generic_matches {
                let fk = rom_file_key(
                    &card.volume_key,
                    &gm.display_path,
                    gm.zip_entry.as_deref(),
                    gm.zip_entry_b64.as_deref(),
                );
                generic_by_file_key.entry(fk).or_insert((card, gm));
            }
        }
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

    // Build global 1-to-1 primary-slot ExactCandidate list across ALL cards.
    let mut exact_candidates: Vec<gizlet_rom::matcher::ExactCandidate> = Vec::new();
    // Remember (file_key -> (platform, card, match)) so pre-OTA caches without generic_complete
    // can still synthesize spillover generic rows on the fly!
    let mut exact_meta_by_fk: HashMap<String, (Option<String>, &RomCard, &StatelessMatch)> =
        HashMap::new();
    // Track which `(id, repo)` pairs have a primary content file slot (subject to 1-to-1 projection).
    let mut primary_slot_by_game_repo: HashMap<(&str, &str), String> = HashMap::new();

    for &id in &matched_ids {
        let Some(repos) = all_exact_by_id.get(id) else {
            continue;
        };
        // When multiple repositories share the same `id`, check which ones have all their
        // required non-primary slots (e.g. BIOS) satisfied so a broken/incomplete fork cannot
        // steal the primary ROM slot from a complete repository.
        let repo_non_primary_complete = |repo: &str, slots: &[&RomRuleEntry], primary_asset: &str| {
            slots.iter().all(|s| {
                if !s.required || s.asset == primary_asset {
                    return true;
                }
                let Some(hits) = hits_by_slot.get(&(id, s.asset.as_str())) else {
                    return false;
                };
                let use_exact = hits.iter().any(|(r, _, _)| r.eq_ignore_ascii_case(repo));
                hits.iter().any(|(r, _, _)| {
                    if use_exact {
                        r.eq_ignore_ascii_case(repo)
                    } else {
                        r.is_empty()
                    }
                })
            })
        };
        let mut repo_primaries: Vec<(&str, &RomRuleEntry, bool)> = Vec::new();
        for (repo, slots) in repos {
            let owned_slots: Vec<RomRuleEntry> = slots.iter().map(|s| (*s).clone()).collect();
            let primary_slots: Vec<&RomRuleEntry> = slots
                .iter()
                .copied()
                .filter(|s| gizlet_rom::matcher::is_primary_content_slot(s, &owned_slots))
                .collect();
            if primary_slots.len() != 1 {
                continue;
            }
            let primary = primary_slots[0];
            let complete = repo_non_primary_complete(repo, slots, &primary.asset);
            repo_primaries.push((*repo, primary, complete));
        }
        let any_complete = repo_primaries.iter().any(|(_, _, c)| *c);

        for (repo, primary, complete) in repo_primaries {
            primary_slot_by_game_repo.insert((id, repo), primary.asset.clone());
            if any_complete && !complete {
                continue;
            }

            let Some(all_hits) = hits_by_slot.get(&(id, primary.asset.as_str())) else {
                continue;
            };
            let use_exact = all_hits
                .iter()
                .any(|(r, _, _)| r.eq_ignore_ascii_case(repo));
            let existing_binding = installed_by_id
                .get(id)
                .and_then(|_| bindings.apps.get(id))
                .and_then(|s| s.get(&primary.asset));

            let mut per_repo_idx = 0usize;
            for &(hit_repo, card, m) in all_hits.iter() {
                let matched_repo = if use_exact {
                    hit_repo.eq_ignore_ascii_case(repo)
                } else {
                    hit_repo.is_empty()
                };
                if !matched_repo {
                    continue;
                }
                let hit_idx = per_repo_idx;
                per_repo_idx += 1;
                let fk = rom_file_key(
                    &card.volume_key,
                    &m.display_path,
                    m.zip_entry.as_deref(),
                    m.zip_entry_b64.as_deref(),
                );
                exact_meta_by_fk
                    .entry(fk.clone())
                    .or_insert_with(|| (primary.platform.clone(), card, m));
                let already_bound = existing_binding.is_some_and(|b| {
                    slot_binding_matches_candidate(
                        b,
                        &card.volume_key,
                        &m.display_path,
                        m.zip_entry.as_deref(),
                        m.zip_entry_b64.as_deref(),
                    )
                });
                let title_affinity = local_assets::rule_tree::filename_matches_game_title(
                    &m.display_path,
                    m.zip_entry.as_deref(),
                    &primary.id,
                    &primary.name,
                    &primary.names,
                );
                exact_candidates.push(gizlet_rom::matcher::ExactCandidate {
                    game_id: primary.id.clone(),
                    game_repo: primary.repo.clone(),
                    slot_name: primary.asset.clone(),
                    volume_key: card.volume_key.clone(),
                    display_path: m.display_path.clone(),
                    root: String::new(),
                    zip_entry: m.zip_entry.clone(),
                    zip_entry_b64: m.zip_entry_b64.clone(),
                    file_key: fk,
                    already_bound,
                    hash_verified: m.hash_verified,
                    hack_penalty: gizlet_rom::matcher::hack_penalty(
                        &m.display_path,
                        m.zip_entry.as_deref(),
                    ),
                    title_affinity,
                    online: card.online,
                    card_order: card_order_map.get(card.volume_key.as_str()).copied().unwrap_or(usize::MAX),
                    rule_index: hit_idx,
                });
            }
        }
    }

    // Build AdditionalCandidate list from pure positive `overrides.additional_bindings`.
    let mut additional_candidates: Vec<gizlet_rom::matcher::AdditionalCandidate> = Vec::new();
    for (fk, binding) in &overrides.additional_bindings {
        // Resolve the target shell's primary slot name from rules.
        let Some(repos) = all_exact_by_id.get(binding.id.as_str()) else {
            continue;
        };
        let target_slots = repos
            .iter()
            .find(|(r, _)| r.eq_ignore_ascii_case(&binding.repo))
            .or_else(|| repos.first())
            .map(|(_, s)| s);
        let Some(target_slots) = target_slots else {
            continue;
        };
        let owned_target: Vec<RomRuleEntry> = target_slots.iter().map(|s| (*s).clone()).collect();
        let Some(primary_slot) = target_slots
            .iter()
            .copied()
            .find(|s| gizlet_rom::matcher::is_primary_content_slot(s, &owned_target))
        else {
            continue;
        };

        // Resolve source card + relative path from generic_matches, exact_meta_by_fk, or binding metadata.
        let resolved: Option<(&RomCard, String, Option<String>, Option<String>)> =
            if let Some(&(card, gm)) = generic_by_file_key.get(fk) {
                Some((
                    card,
                    gm.display_path.clone(),
                    gm.zip_entry.clone(),
                    gm.zip_entry_b64.clone(),
                ))
            } else if let Some(&(_, card, m)) = exact_meta_by_fk.get(fk) {
                Some((
                    card,
                    m.display_path.clone(),
                    m.zip_entry.clone(),
                    m.zip_entry_b64.clone(),
                ))
            } else if let (Some(vk), Some(dp)) =
                (binding.volume_key.as_deref(), binding.display_path.as_deref())
            {
                card_map.get(vk).map(|&card| {
                    (
                        card,
                        dp.to_string(),
                        binding.zip_entry.clone(),
                        binding.zip_entry_b64.clone(),
                    )
                })
            } else {
                None
            };

        if let Some((card, display_path, zip_entry, zip_entry_b64)) = resolved {
            additional_candidates.push(gizlet_rom::matcher::AdditionalCandidate {
                file_key: fk.clone(),
                binding: binding.clone(),
                slot_name: primary_slot.asset.clone(),
                volume_key: card.volume_key.clone(),
                display_path,
                zip_entry,
                zip_entry_b64,
                online: card.online,
                card_order: card_order_map.get(card.volume_key.as_str()).copied().unwrap_or(usize::MAX),
            });
        }
    }

    let projection =
        gizlet_rom::matcher::project_exact_matches(&exact_candidates, &additional_candidates);

    let mut rows: Vec<RomGameRow> = Vec::new();
    let mut active_game_ids: BTreeSet<&str> = matched_ids.iter().copied().collect();
    for gid in projection.additional_winners.keys() {
        active_game_ids.insert(gid.as_str());
    }

    for id in active_game_ids {
        let Some(repos) = all_exact_by_id.get(id) else {
            continue;
        };
        let exact_winner = projection.exact_winners.get(id);
        let add_winner = projection.additional_winners.get(id);

        let mut best_row: Option<RomGameRow> = None;
        for (repo, slots) in repos {
            let Some(first) = slots.first().copied() else {
                continue;
            };
            let primary_slot_name = primary_slot_by_game_repo
                .get(&(id, *repo))
                .map(String::as_str)
                .or_else(|| {
                    add_winner
                        .filter(|a| a.binding.repo.eq_ignore_ascii_case(repo) || repos.len() == 1)
                        .map(|a| a.slot_name.as_str())
                });

            // If this repo is a single-ROM file game and neither won exact 1-to-1 nor additional binding, skip it!
            let is_primary_file_game = primary_slot_name.is_some();
            if is_primary_file_game {
                let exact_matches_repo = exact_winner.is_some_and(|w| {
                    std::iter::once(&w.primary)
                        .chain(w.extra_verified_copies.iter())
                        .any(|c| c.game_repo.eq_ignore_ascii_case(repo))
                });
                let add_matches_repo = add_winner
                    .is_some_and(|a| a.binding.repo.eq_ignore_ascii_case(repo) || repos.len() == 1);
                if !exact_matches_repo && !add_matches_repo {
                    continue;
                }
            }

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
            let mut resolved_exact_source: Option<ExactRomSource> = None;

            for slot in slots {
                if slot.required {
                    required_slots += 1;
                }
                let mut has_any = false;
                let mut has_online = false;

                if primary_slot_name == Some(slot.asset.as_str()) {
                    if let Some(winner) = exact_winner.filter(|w| {
                        std::iter::once(&w.primary)
                            .chain(w.extra_verified_copies.iter())
                            .any(|c| c.game_repo.eq_ignore_ascii_case(repo))
                    }) {
                        let all_copies = std::iter::once(&winner.primary)
                            .chain(winner.extra_verified_copies.iter())
                            .filter(|c| c.game_repo.eq_ignore_ascii_case(repo));
                        for copy in all_copies {
                            if let Some(&card) = card_map.get(copy.volume_key.as_str()) {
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
                                    primary_path = copy.display_path.as_str();
                                    primary_is_online = card.online;
                                    primary_is_selected = is_sel;
                                    resolved_exact_source = Some(ExactRomSource {
                                        slot_name: slot.asset.clone(),
                                        volume_key: copy.volume_key.clone(),
                                        display_path: copy.display_path.clone(),
                                        root: copy.root.clone(),
                                        zip_entry: copy.zip_entry.clone(),
                                        zip_entry_b64: copy.zip_entry_b64.clone(),
                                        file_key: copy.file_key.clone(),
                                        is_additional_binding: false,
                                    });
                                }
                            }
                        }
                    } else if let Some(add) = add_winner {
                        if let Some(&card) = card_map.get(add.volume_key.as_str()) {
                            has_any = true;
                            if card.online {
                                has_online = true;
                            }
                            matched_volumes.insert(card.volume_key.as_str());
                            primary_card_name = card.display_name.as_str();
                            primary_path = add.display_path.as_str();
                            primary_is_online = card.online;
                            primary_is_selected =
                                selected_volume_key == Some(card.volume_key.as_str());
                            resolved_exact_source = Some(ExactRomSource {
                                slot_name: slot.asset.clone(),
                                volume_key: add.volume_key.clone(),
                                display_path: add.display_path.clone(),
                                root: String::new(),
                                zip_entry: add.zip_entry.clone(),
                                zip_entry_b64: add.zip_entry_b64.clone(),
                                file_key: add.file_key.clone(),
                                is_additional_binding: true,
                            });
                        }
                    }
                } else {
                    let all_hits = hits_by_slot.get(&(id, slot.asset.as_str()));
                    let use_exact = all_hits.is_some_and(|h| {
                        h.iter().any(|(r, _, _)| r.eq_ignore_ascii_case(repo))
                    });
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
            let runner_id = first.runner_id.clone().or_else(|| {
                first
                    .runner
                    .as_deref()
                    .and_then(gizlet_rom::generic::runtime_id_for_runner)
            });
            let rule_runtime_installed = first.runner.is_some()
                && all_runtimes_installed(
                    first.runner.as_deref(),
                    runner_id.as_deref(),
                    &first.runtimes,
                    installed_runtime_specs,
                );
            let runtime_installed = match installed_app {
                Some(app) => app_runtimes_installed(app, installed_runtime_specs),
                None => rule_runtime_installed,
            };
            let is_installing = installing_ids.contains(id)
                || any_runtime_installing(
                    first.runner.as_deref(),
                    runner_id.as_deref(),
                    &first.runtimes,
                    installing_ids,
                )
                || installed_app.is_some_and(|app| app_runtime_installing(app, installing_ids));
            let all_required_online =
                required_slots == 0 || matched_required_online >= required_slots;
            let all_required_any = required_slots == 0 || matched_required_any >= required_slots;

            let state = if is_installing {
                RomGameState::Installing
            } else if !all_required_any {
                RomGameState::MissingSlots
            } else if !all_required_online || !any_online_match {
                RomGameState::CardOffline
            } else if installed && runtime_installed {
                RomGameState::ReadyInstalled
            } else if !installed && can_direct_launch && runtime_installed {
                RomGameState::ReadyDirectLaunch
            } else {
                RomGameState::NeedPrepare
            };

            if primary_card_name.is_empty() {
                if let Some(&vk) = matched_volumes.iter().next() {
                    if let Some(card) = card_map.get(vk) {
                        primary_card_name = card.display_name.as_str();
                    }
                }
            }

            let mut row_name = first.name.clone();
            let mut row_names = first.names.clone();
            if let Some(ex) = &resolved_exact_source {
                if let Some(custom) = overrides.title_for(&ex.file_key) {
                    row_name = custom.to_string();
                    row_names.clear();
                }
            }

            let local_media = resolved_exact_source.as_ref().and_then(|ex| {
                let key = crate::rom_media::normalize_rel_path(&ex.display_path)?
                    .to_ascii_lowercase();
                match_caches
                    .get(&ex.volume_key)
                    .and_then(|mc| mc.local_media.get(&key))
                    .cloned()
            });

            let cand = RomGameRow {
                repo: first.repo.clone(),
                id: first.id.clone(),
                platform: first.platform.clone(),
                name: row_name,
                names: row_names,
                tags,
                color: first.color.clone(),
                device_icon_url: first.device_icon_url.clone(),
                runner: first.runner.clone(),
                runner_id,
                runtimes: first.runtimes.clone(),
                args: first.args.clone(),
                entry: first.entry.clone(),
                can_direct_launch,
                slots: Arc::from(slots.iter().copied().cloned().collect::<Vec<_>>()),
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
                generic_source: None,
                exact_source: resolved_exact_source,
                manual_source: None,
                local_media,
            };

            let cand_is_primary = exact_winner
                .is_some_and(|w| w.primary.game_repo.eq_ignore_ascii_case(&cand.repo));
            let replace = match &best_row {
                None => true,
                Some(best) => {
                    let best_is_primary = exact_winner
                        .is_some_and(|w| w.primary.game_repo.eq_ignore_ascii_case(&best.repo));
                    cand.state < best.state
                        || (cand.state == best.state
                            && ((cand_is_primary && !best_is_primary)
                                || (cand_is_primary == best_is_primary
                                    && cmp_ignore_ascii_case(&cand.repo, &best.repo).is_lt())))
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

    // Merge generic platform auto-discovered ROMs + 1-to-1 collision spillover ROMs.
    let mut emitted_idx: HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.clone(), i))
        .collect();
    let mut emitted_generic_fks: HashSet<String> = HashSet::new();
    let reg = gizlet_base::platforms::current();

    if has_generic_matches && !generic_descriptors.is_empty() {
        for card in cards {
            if let Some(sel_vk) = selected_volume_key {
                if card.volume_key != sel_vk {
                    continue;
                }
            }
            let Some(mc) = match_caches.get(&card.volume_key) else {
                continue;
            };
            for gm in &mc.generic_matches {
                let fk = rom_file_key(
                    &card.volume_key,
                    &gm.display_path,
                    gm.zip_entry.as_deref(),
                    gm.zip_entry_b64.as_deref(),
                );
                if projection.claimed_file_keys.contains(&fk) {
                    continue;
                }
                let repo_lower = gm.descriptor_repo.to_ascii_lowercase();
                let desc = match generic_descriptors.get(&(repo_lower.clone(), gm.asset.as_str())) {
                    Some(&d) => d,
                    None if builtin_generic_repos.contains(&repo_lower) => {
                        let plat = normalized_rule_platform(Some(gm.platform.as_str()));
                        match cloud_generic_winners.get(&plat) {
                            Some(&cloud_desc) => cloud_desc,
                            None => continue,
                        }
                    }
                    None => continue,
                };
                emitted_generic_fks.insert(fk.clone());
                let effective_repo = desc.repo.clone();
                let effective_id = desc.id.clone();
                let effective_asset = desc.asset.clone();
                if let Some(&idx) = emitted_idx.get(&gm.synthetic_id) {
                    let row = &mut rows[idx];
                    if !row.volume_keys.iter().any(|v| v == &card.volume_key) {
                        row.volume_keys.push(card.volume_key.clone());
                    }
                    if !row.online && card.online && row.generic_source.is_some() {
                        row.online = true;
                        row.primary_card_name = card.display_name.clone();
                        row.primary_path = gm.display_path.clone();
                        row.generic_source = Some(GenericRomSource {
                            descriptor_repo: effective_repo.clone(),
                            descriptor_id: effective_id.clone(),
                            asset: effective_asset.clone(),
                            volume_key: card.volume_key.clone(),
                            display_path: gm.display_path.clone(),
                            zip_entry: gm.zip_entry.clone(),
                            zip_entry_b64: gm.zip_entry_b64.clone(),
                        });
                        if row.state == RomGameState::CardOffline {
                            row.state = if row.installed {
                                RomGameState::ReadyInstalled
                            } else if row.can_direct_launch && row.runtime_installed {
                                RomGameState::ReadyDirectLaunch
                            } else {
                                RomGameState::NeedPrepare
                            };
                        }
                    }
                    continue;
                }
                let installed_app = installed_by_id.get(gm.synthetic_id.as_str()).copied();
                let installed = installed_app.is_some();
                let runner_id = desc.runner_id.clone().or_else(|| {
                    desc.runner
                        .as_deref()
                        .and_then(gizlet_rom::generic::runtime_id_for_runner)
                });
                let desc_runtime_installed =
                    descriptor_runtimes_installed(desc, installed_runtime_specs)
                        || (desc.runner.is_some()
                            && all_runtimes_installed(
                                desc.runner.as_deref(),
                                runner_id.as_deref(),
                                &desc.runtimes,
                                installed_runtime_specs,
                            ));
                let runtime_installed = match installed_app {
                    Some(app) => app_runtimes_installed(app, installed_runtime_specs),
                    None => desc_runtime_installed,
                };
                let can_direct_launch = desc.can_direct_launch
                    && desc.runner.as_deref().is_some_and(|r| !r.trim().is_empty())
                    && desc.entry.as_deref().is_some_and(|e| !e.trim().is_empty());
                if !can_direct_launch && !installed {
                    continue;
                }
                let is_installing = installing_ids.contains(&gm.synthetic_id)
                    || installing_ids.contains(&desc.id)
                    || any_runtime_installing(
                        desc.runner.as_deref(),
                        runner_id.as_deref(),
                        &desc.runtimes,
                        installing_ids,
                    )
                    || installed_app.is_some_and(|app| app_runtime_installing(app, installing_ids));
                let state = if is_installing {
                    RomGameState::Installing
                } else if !card.online {
                    RomGameState::CardOffline
                } else if installed && runtime_installed {
                    RomGameState::ReadyInstalled
                } else if !installed && can_direct_launch && runtime_installed {
                    RomGameState::ReadyDirectLaunch
                } else {
                    RomGameState::NeedPrepare
                };
                let color = desc.color.clone().or_else(|| {
                    reg.resolve(&gm.platform)
                        .filter(|p| !p.color.trim().is_empty())
                        .map(|p| p.color.clone())
                });
                let display_title = overrides
                    .title_for(&fk)
                    .map(str::to_string)
                    .unwrap_or_else(|| generic_rom_title(&gm.display_path));
                let local_media = crate::rom_media::normalize_rel_path(&gm.display_path)
                    .map(|k| k.to_ascii_lowercase())
                    .and_then(|k| mc.local_media.get(&k).cloned());
                rows.push(RomGameRow {
                    repo: String::new(),
                    id: gm.synthetic_id.clone(),
                    platform: Some(gm.platform.clone()),
                    name: display_title,
                    names: BTreeMap::new(),
                    tags: desc.tags.clone(),
                    color,
                    device_icon_url: None,
                    runner: desc.runner.clone(),
                    runner_id,
                    runtimes: desc.runtimes.clone(),
                    args: desc.args.clone(),
                    entry: desc.entry.clone(),
                    can_direct_launch,
                    slots: Arc::from([desc.clone()]),
                    state,
                    installed,
                    runtime_installed,
                    matched_slots: 1,
                    required_slots: 1,
                    missing_slot_names: Vec::new(),
                    volume_keys: vec![card.volume_key.clone()],
                    primary_card_name: card.display_name.clone(),
                    primary_path: gm.display_path.clone(),
                    online: card.online,
                    generic_source: Some(GenericRomSource {
                        descriptor_repo: effective_repo,
                        descriptor_id: effective_id,
                        asset: effective_asset,
                        volume_key: card.volume_key.clone(),
                        display_path: gm.display_path.clone(),
                        zip_entry: gm.zip_entry.clone(),
                        zip_entry_b64: gm.zip_entry_b64.clone(),
                    }),
                    exact_source: None,
                    manual_source: None,
                    local_media,
                });
                emitted_idx.insert(gm.synthetic_id.clone(), rows.len() - 1);
            }
        }
    }

    // Pre-OTA cache fallback: if a file spilled over from a 1-to-1 exact collision on an older
    // `VolumeMatchCache` (`generic_complete == false`) that lacked a `GenericRomMatch`, synthesize
    // its isolated generic row immediately so no hack vanishes even before the next rescan!
    for fk in &projection.spilled_file_keys {
        if emitted_generic_fks.contains(fk) {
            continue;
        }
        let Some((plat_opt, card, m)) = exact_meta_by_fk.get(fk) else {
            continue;
        };
        if let Some(sel_vk) = selected_volume_key {
            if card.volume_key != sel_vk {
                continue;
            }
        }
        let plat = normalized_rule_platform(plat_opt.as_deref());
        let Some(&desc) = winning_generic_by_plat.get(&plat) else {
            continue;
        };
        let synthetic_id = generic_rom_synthetic_id(
            &plat,
            &card.volume_key,
            &m.display_path,
            m.zip_entry.as_deref(),
            m.zip_entry_b64.as_deref(),
        );
        if emitted_idx.contains_key(&synthetic_id) {
            continue;
        }
        let installed_app = installed_by_id.get(synthetic_id.as_str()).copied();
        let installed = installed_app.is_some();
        let runner_id = desc.runner_id.clone().or_else(|| {
            desc.runner
                .as_deref()
                .and_then(gizlet_rom::generic::runtime_id_for_runner)
        });
        let desc_runtime_installed = descriptor_runtimes_installed(desc, installed_runtime_specs)
            || (desc.runner.is_some()
                && all_runtimes_installed(
                    desc.runner.as_deref(),
                    runner_id.as_deref(),
                    &desc.runtimes,
                    installed_runtime_specs,
                ));
        let runtime_installed = match installed_app {
            Some(app) => app_runtimes_installed(app, installed_runtime_specs),
            None => desc_runtime_installed,
        };
        let can_direct_launch = desc.can_direct_launch
            && desc.runner.as_deref().is_some_and(|r| !r.trim().is_empty())
            && desc.entry.as_deref().is_some_and(|e| !e.trim().is_empty());
        if !can_direct_launch && !installed {
            continue;
        }
        let is_installing = installing_ids.contains(&synthetic_id)
            || installing_ids.contains(&desc.id)
            || any_runtime_installing(
                desc.runner.as_deref(),
                runner_id.as_deref(),
                &desc.runtimes,
                installing_ids,
            )
            || installed_app.is_some_and(|app| app_runtime_installing(app, installing_ids));
        let state = if is_installing {
            RomGameState::Installing
        } else if !card.online {
            RomGameState::CardOffline
        } else if installed && runtime_installed {
            RomGameState::ReadyInstalled
        } else if !installed && can_direct_launch && runtime_installed {
            RomGameState::ReadyDirectLaunch
        } else {
            RomGameState::NeedPrepare
        };
        let color = desc.color.clone().or_else(|| {
            reg.resolve(&plat)
                .filter(|p| !p.color.trim().is_empty())
                .map(|p| p.color.clone())
        });
        let display_title = overrides
            .title_for(fk)
            .map(str::to_string)
            .unwrap_or_else(|| generic_rom_title(&m.display_path));
        rows.push(RomGameRow {
            repo: String::new(),
            id: synthetic_id.clone(),
            platform: Some(plat.clone()),
            name: display_title,
            names: BTreeMap::new(),
            tags: desc.tags.clone(),
            color,
            device_icon_url: None,
            runner: desc.runner.clone(),
            runner_id,
            runtimes: desc.runtimes.clone(),
            args: desc.args.clone(),
            entry: desc.entry.clone(),
            can_direct_launch,
            slots: Arc::from([desc.clone()]),
            state,
            installed,
            runtime_installed,
            matched_slots: 1,
            required_slots: 1,
            missing_slot_names: Vec::new(),
            volume_keys: vec![card.volume_key.clone()],
            primary_card_name: card.display_name.clone(),
            primary_path: m.display_path.clone(),
            online: card.online,
            generic_source: Some(GenericRomSource {
                descriptor_repo: desc.repo.clone(),
                descriptor_id: desc.id.clone(),
                asset: desc.asset.clone(),
                volume_key: card.volume_key.clone(),
                display_path: m.display_path.clone(),
                zip_entry: m.zip_entry.clone(),
                zip_entry_b64: m.zip_entry_b64.clone(),
            }),
            exact_source: None,
            manual_source: None,
            local_media: crate::rom_media::normalize_rel_path(&m.display_path)
                .map(|k| k.to_ascii_lowercase())
                .and_then(|k| match_caches.get(&card.volume_key).and_then(|mc| mc.local_media.get(&k)).cloned()),
        });
        emitted_idx.insert(synthetic_id, rows.len() - 1);
    }

    rows.sort_by(|a, b| {
        a.state
            .cmp(&b.state)
            .then_with(|| cmp_ignore_ascii_case(a.name_for(lang), b.name_for(lang)))
            .then_with(|| a.id.cmp(&b.id))
    });

    BuiltRomCatalog {
        games: rows,
        auto_occupied_game_ids: projection.auto_occupied_game_ids,
        occupied_game_ids: projection.occupied_game_ids,
    }
}

/// Builds the completely orthogonal game list for the dedicated "Manual Add" tab
/// (`RomsScope::Manual`) directly from `overrides.manual_games`, never interfering
/// with automatic scanning.
#[allow(clippy::too_many_arguments)]
pub fn build_manual_rom_games(
    overrides: &RomOverridesFile,
    cards: &[RomCard],
    installed_apps: &[App],
    installed_runtime_specs: &HashSet<String>,
    installing_ids: &HashSet<String>,
    lang: &str,
) -> Vec<RomGameRow> {
    if overrides.manual_games.is_empty() {
        return Vec::new();
    }
    let card_map: HashMap<&str, &RomCard> = cards
        .iter()
        .map(|c| (c.volume_key.as_str(), c))
        .collect();
    let installed_by_id: HashMap<&str, &App> = installed_apps.iter().map(|a| (a.id(), a)).collect();
    let reg = gizlet_base::platforms::current();
    let mut rows = Vec::with_capacity(overrides.manual_games.len());
    let mut media_cache = crate::rom_media::MediaDirCache::default();

    for entry in &overrides.manual_games {
        let desc = gizlet_rom::generic::generic_rule_for_platform(&entry.platform);
        let card = card_map.get(entry.volume_key.as_str()).copied();
        let online = card.is_some_and(|c| c.online);
        let primary_card_name = card
            .map(|c| c.display_name.clone())
            .unwrap_or_else(|| short_volume_tag(&entry.volume_key));
        let installed_app = installed_by_id.get(entry.id.as_str()).copied();
        let installed = installed_app.is_some();
        let runner_id = entry
            .runner_id
            .clone()
            .or_else(|| desc.and_then(|d| d.runner_id.clone()))
            .or_else(|| gizlet_rom::generic::runtime_id_for_runner(&entry.runner));
        let extra_runtimes: &[String] = desc.map(|d| d.runtimes.as_slice()).unwrap_or(&[]);
        let entry_runtime_installed = all_runtimes_installed(
            Some(entry.runner.as_str()),
            runner_id.as_deref(),
            extra_runtimes,
            installed_runtime_specs,
        );
        let runtime_installed = match installed_app {
            Some(app) => app_runtimes_installed(app, installed_runtime_specs),
            None => entry_runtime_installed,
        };
        let entry_path = entry
            .entry
            .clone()
            .or_else(|| desc.and_then(|d| d.entry.clone()))
            .unwrap_or_else(|| "rom/game.rom".into());
        let is_installing = installing_ids.contains(&entry.id)
            || any_runtime_installing(
                Some(entry.runner.as_str()),
                runner_id.as_deref(),
                extra_runtimes,
                installing_ids,
            )
            || installed_app.is_some_and(|app| app_runtime_installing(app, installing_ids));
        let state = if is_installing {
            RomGameState::Installing
        } else if !online {
            RomGameState::CardOffline
        } else if installed && runtime_installed {
            RomGameState::ReadyInstalled
        } else if !installed && runtime_installed {
            RomGameState::ReadyDirectLaunch
        } else {
            RomGameState::NeedPrepare
        };
        let color = reg
            .resolve(&entry.platform)
            .filter(|p| !p.color.trim().is_empty())
            .map(|p| p.color.clone())
            .or_else(|| desc.and_then(|d| d.color.clone()));
        let fk = entry.file_key();
        let title = overrides
            .title_for(&fk)
            .map(str::to_string)
            .unwrap_or_else(|| entry.display_title());
        let slots: Arc<[RomRuleEntry]> = desc
            .map(|d| Arc::from([d.clone()]))
            .unwrap_or_else(|| Arc::from([]));

        let local_media = card
            .filter(|c| c.online)
            .and_then(|c| c.mount_root.as_deref())
            .and_then(|vol_root| {
                let res = media_cache.resolve_single_rom(
                    vol_root,
                    &entry.display_path,
                    entry.zip_entry.as_deref(),
                    Some(entry.platform.as_str()),
                    &reg,
                );
                res.has_media().then_some(res)
            });

        rows.push(RomGameRow {
            repo: String::new(),
            id: entry.id.clone(),
            platform: Some(entry.platform.clone()),
            name: title,
            names: BTreeMap::new(),
            tags: desc.map(|d| d.tags.clone()).unwrap_or_default(),
            color,
            device_icon_url: None,
            runner: Some(entry.runner.clone()),
            runner_id,
            runtimes: desc.map(|d| d.runtimes.clone()).unwrap_or_default(),
            args: entry.args.clone(),
            entry: Some(entry_path),
            can_direct_launch: true,
            slots,
            state,
            installed,
            runtime_installed,
            matched_slots: 1,
            required_slots: 1,
            missing_slot_names: Vec::new(),
            volume_keys: vec![entry.volume_key.clone()],
            primary_card_name,
            primary_path: entry.display_path.clone(),
            online,
            generic_source: None,
            exact_source: None,
            manual_source: Some(entry.clone()),
            local_media,
        });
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
    if !gizlet_base::names::is_valid_id(&game.id) {
        return Err(format!("invalid app id {:?}", game.id));
    }

    let resolve_single_file_binding = |slot_name: &str,
                                       mode: local_assets::BindingMode,
                                       volume_key: &str,
                                       display_path: &str,
                                       zip_entry: &Option<String>,
                                       zip_entry_b64: &Option<String>|
     -> Result<(String, local_assets::SlotBinding), String> {
        let Some(vol) = mounted.volumes.iter().find(|v| v.key == volume_key) else {
            return Err("storage card containing this ROM is not mounted".into());
        };
        let resolve_root = file_index::load_volume_file_index(prefix, &vol.key)
            .map(|fi| local_assets::resolve_file_index_root(vol, &fi))
            .unwrap_or_else(|| vol.mount_root.clone());
        let vol_root = if !local_assets::is_forbidden_path(&vol.mount_root, true) {
            vol.mount_root.to_string_lossy().into_owned()
        } else {
            resolve_root.to_string_lossy().into_owned()
        };
        let full_path = resolve_root.join(display_path);
        if !full_path.is_file() {
            return Err(format!("ROM file not found: {display_path}"));
        }
        Ok((
            slot_name.to_string(),
            local_assets::SlotBinding {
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

    let explicit_binding = if let Some(m) = &game.manual_source {
        Some(resolve_single_file_binding(
            "rom",
            local_assets::BindingMode::Manual,
            &m.volume_key,
            &m.display_path,
            &m.zip_entry,
            &m.zip_entry_b64,
        )?)
    } else if let Some(src) = &game.generic_source {
        if let Some(desc_app) = library.scan().into_iter().find(|a| a.id() == src.descriptor_id) {
            if desc_app
                .manifest
                .assets
                .iter()
                .any(|a| a.required && a.name != src.asset)
            {
                return Err(
                    "generic descriptor requires additional assets that cannot be provisioned in a single-slot shell"
                        .into(),
                );
            }
        }
        Some(resolve_single_file_binding(
            &src.asset,
            local_assets::BindingMode::Manual,
            &src.volume_key,
            &src.display_path,
            &src.zip_entry,
            &src.zip_entry_b64,
        )?)
    } else if let Some(ex) = &game.exact_source {
        let mode = if ex.is_additional_binding {
            local_assets::BindingMode::Manual
        } else {
            local_assets::BindingMode::Auto
        };
        Some(resolve_single_file_binding(
            &ex.slot_name,
            mode,
            &ex.volume_key,
            &ex.display_path,
            &ex.zip_entry,
            &ex.zip_entry_b64,
        )?)
    } else {
        None
    };

    let is_standalone_shell = game.generic_source.is_some() || game.manual_source.is_some();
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

    let assets_json: Vec<serde_json::Value> = if let Some(m) = &game.manual_source {
        let _ = m;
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
    }

    // Record Store origin under the Store + Library locks via `install_recorded_app` so concurrent
    // inbox / Wi-Fi / Store installs never overwrite each other's packages or `origins.json` entries
    // and any lock or origin-write error is propagated. Generic per-ROM shells keep `repo = ""` so
    // Store updates never clobber an individual ROM shell with its platform descriptor.
    let prev_prefer_store_icon = store
        .origin(&game.id)
        .is_some_and(|o| o.prefer_store_icon);
    let is_pure_rom_plat = game
        .platform
        .as_deref()
        .map(str::trim)
        .is_some_and(|p| {
            !p.is_empty()
                && !matches!(
                    p.to_ascii_lowercase().as_str(),
                    "native" | "port" | "portmaster"
                )
        });
    let origin = Origin {
        repo: if is_standalone_shell {
            String::new()
        } else {
            game.repo.clone()
        },
        category: Some("game".into()),
        platform: game.platform.clone(),
        requires_local_assets: true,
        managed_by_rom_index: is_pure_rom_plat,
        prefer_store_icon: prev_prefer_store_icon,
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
        let _lib_lock = library.lock_waiting()?;
        let apps_lock_dir = library.apps_lock_dir();
        let _ = fs::create_dir_all(&apps_lock_dir);
        let _not_running = library.not_running(&apps_lock_dir, &game.id)?;
        library.resolve_runtime(runner)?;
        for rt in &game.runtimes {
            library.resolve_runtime(rt)?;
        }
        library.check_app_kind_conflict(&game.id)?;

        // Refresh an existing user-renamed ROM directory in place (4-partition TF1) instead of
        // duplicating into canonical `apps/<id>/`, and never clobber native/Port packages.
        if let Ok(existing) = library.lookup(&game.id) {
            if existing.is_pending_gzl() || !existing.is_pure_rom_shell() {
                return Err(format!(
                    "{} is installed as a non-ROM or pending package",
                    game.id
                ));
            }
        }
        let app_dir = library.resolve_writable_app_dir_for_write(&game.id)?;
        fs::create_dir_all(&app_dir).map_err(|e| format!("{}: {e}", app_dir.display()))?;
        let _ = gizlet_base::users::set_mode(&app_dir, 0o755);

        let mut preserved_icon: Option<String> = None;
        if let Some(src) = cached_icon_path.filter(|p| p.is_file()) {
            let dst = app_dir.join("icon.png");
            if fs::copy(src, &dst).is_ok() {
                let _ = gizlet_base::users::set_mode(&dst, 0o644);
                preserved_icon = Some("icon.png".into());
            }
        } else if let Ok(existing) = library.lookup(&game.id) {
            if let Some(rel) = existing.manifest.icon.as_deref() {
                if !rel.trim().is_empty() && app_dir.join(rel).is_file() {
                    preserved_icon = Some(rel.to_string());
                }
            }
        }
        if preserved_icon.is_none() && app_dir.join("icon.png").is_file() {
            preserved_icon = Some("icon.png".into());
        }
        if let Some(icon) = &preserved_icon {
            if let Some(obj) = manifest_obj.as_object_mut() {
                obj.insert("icon".into(), serde_json::json!(icon));
            }
        }

        let manifest_text =
            serde_json::to_string_pretty(&manifest_obj).map_err(|e| e.to_string())?;
        let manifest = Manifest::parse(&manifest_text)?;

        // Pre-create placeholder bind targets for local slots so read-only TF1 public mounts succeed at launch.
        for asset in &manifest.assets {
            if !asset.mount.is_empty() {
                let target = app_dir.join(&asset.mount);
                let _ = local_assets::ensure_bind_target(&target, asset.kind);
            }
        }

        let manifest_path = app_dir.join("manifest.json");
        gizlet_base::write_atomic(&manifest_path, manifest_text.as_bytes())
            .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
        let _ = gizlet_base::users::set_mode(&manifest_path, 0o644);

        library.lookup(&game.id)
    })?;

    if let Some((slot_name, binding)) = explicit_binding {
        let app_id = installed.id().to_string();
        let needs_extra_slots = !is_standalone_shell
            && installed
                .manifest
                .assets
                .iter()
                .any(|a| a.name != slot_name && a.is_local_capable() && !a.detect.is_empty());
        local_assets::update_bindings(prefix, |bindings| {
            bindings
                .apps
                .entry(app_id)
                .or_default()
                .insert(slot_name, binding);
            Ok((true, ()))
        })?;
        if needs_extra_slots {
            let _ = local_assets::bind_single_app_from_file_index(prefix, &installed.manifest, mounted);
        }
    } else {
        let bound = local_assets::bind_single_app_from_file_index(prefix, &installed.manifest, mounted)?;
        if bound == 0 && installed.manifest.assets.iter().any(|a| a.required) {
            return Err("could not bind required local ROM from storage card".into());
        }
    }
    Ok(game.id.clone())
}

/// Computes the catalog-projected primary ROM binding for `app_id` using the same
/// global 1-to-1 `build_rom_games_full` projection (Defenses A/B/C + `additional_bindings`)
/// shown in "My ROMs", so Store online installs and post-install auto-binding always pick
/// the exact same ROM file as the catalog.
///
/// Returns `None` when no cached `rom-rules.json` / `rom-matches/*.json` projection exists
/// for `app_id` (or the projected file is currently unmounted/missing), allowing callers
/// to fall back to single-app matching.
pub fn projected_primary_binding_for_app_id(
    prefix: &Path,
    app_id: &str,
    mounted: &MountedVolumes,
) -> Option<(String, local_assets::SlotBinding)> {
    let library = Library::new(prefix.to_path_buf());
    let cached = load_rom_rules(prefix);
    let rules = if cached.entries.is_empty() {
        crate::rom_index::load_active_rom_index(&library).to_rules_cache()
    } else {
        cached
    };
    if rules.entries.is_empty() {
        return None;
    }
    let mut cards: Vec<RomCard> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for vol in mounted
        .scannable_volumes(prefix)
        .into_iter()
        .chain(mounted.volumes.iter().cloned())
    {
        if local_assets::is_forbidden_path(&vol.mount_root, true)
            || !seen_keys.insert(vol.key.clone())
        {
            continue;
        }
        cards.push(RomCard {
            volume_key: vol.key.clone(),
            label: vol.label.clone(),
            display_name: vol.label.clone(),
            online: true,
            indexed: true,
            indexed_at: None,
            scan_mode: None,
            files_count: 0,
            zips_count: 0,
            mount_root: Some(vol.mount_root.clone()),
            matched_games: 0,
        });
    }
    for sum in file_index::list_volume_file_index_summaries(prefix) {
        if !local_assets::is_uuid_volume_key(&sum.volume_key)
            || !seen_keys.insert(sum.volume_key.clone())
        {
            continue;
        }
        cards.push(RomCard {
            volume_key: sum.volume_key,
            label: sum.label.clone(),
            display_name: sum.label,
            online: false,
            indexed: true,
            indexed_at: Some(sum.indexed_at),
            scan_mode: Some(sum.scan_mode),
            files_count: sum.files_count,
            zips_count: sum.zips_count,
            mount_root: None,
            matched_games: 0,
        });
    }
    if cards.is_empty() {
        return None;
    }

    let mut match_caches: HashMap<String, VolumeMatchCache> = HashMap::new();
    for card in &cards {
        if let Some(mc) = load_volume_match_cache(prefix, &card.volume_key) {
            match_caches.insert(card.volume_key.clone(), mc);
        }
    }
    if match_caches.is_empty() {
        return None;
    }

    let installed_apps = Library::new(prefix.to_path_buf()).scan();
    let bindings = local_assets::load_bindings(prefix);
    let overrides = crate::rom_overrides::load(prefix);
    let built = build_rom_games_full(
        &rules,
        &cards,
        &match_caches,
        None,
        &installed_apps,
        &HashSet::new(),
        &HashSet::new(),
        &bindings,
        &overrides,
        "en",
    );
    let row = built.games.into_iter().find(|g| g.id == app_id)?;
    let ex = row.exact_source?;
    if !file_index::is_safe_relative_path(&ex.display_path) {
        return None;
    }
    let vol = mounted.volumes.iter().find(|v| v.key == ex.volume_key)?;
    let resolve_root = file_index::load_volume_file_index(prefix, &vol.key)
        .map(|fi| local_assets::resolve_file_index_root(vol, &fi))
        .unwrap_or_else(|| vol.mount_root.clone());
    let full_path = resolve_root.join(&ex.display_path);
    if !full_path.is_file() {
        return None;
    }
    let vol_root = if !local_assets::is_forbidden_path(&vol.mount_root, true) {
        vol.mount_root.to_string_lossy().into_owned()
    } else {
        resolve_root.to_string_lossy().into_owned()
    };
    let mode = if ex.is_additional_binding {
        local_assets::BindingMode::Manual
    } else {
        local_assets::BindingMode::Auto
    };
    Some((
        ex.slot_name,
        local_assets::SlotBinding {
            mode,
            kind: AssetKind::File,
            volume: Some(vol.key.clone()),
            volume_root: Some(vol_root),
            path: full_path.to_string_lossy().into_owned(),
            zip_entry: ex.zip_entry,
            zip_entry_b64: ex.zip_entry_b64,
        },
    ))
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
            runner_id: None,
            runtimes: Vec::new(),
            args: vec!["--core".into(), "fceumm".into()],
            entry: Some("rom/game.nes".into()),
            can_direct_launch: true,
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/game.nes".into(),
            required: true,
            download: false,
            generic: false,
            downloads: 0,
            fame: 0,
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
            shard_revs: BTreeMap::new(),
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
                        zip_entry_b64: None,
                        hash_verified: false,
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
            runner_id: None,
            runtimes: Vec::new(),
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
            generic_source: None,
            exact_source: None,
            manual_source: None,
            local_media: None,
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
                    runner_id: None,
                    runtimes: Vec::new(),
                    args: Vec::new(),
                    entry: Some("bin/run".into()),
                    can_direct_launch: false,
                    asset: "bios".into(),
                    kind: AssetKind::File,
                    mount: "bios/dc_boot.bin".into(),
                    download: false,
                    required: true,
                    generic: false,
                    downloads: 0,
                    fame: 0,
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
                    runner_id: None,
                    runtimes: Vec::new(),
                    args: Vec::new(),
                    entry: Some("bin/run".into()),
                    can_direct_launch: true,
                    asset: "rom".into(),
                    kind: AssetKind::File,
                    mount: "rom/game.chd".into(),
                    download: false,
                    required: true,
                    generic: false,
                    downloads: 0,
                    fame: 0,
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
                        zip_entry_b64: None,
                        hash_verified: false,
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
                        zip_entry_b64: None,
                        hash_verified: false,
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
            runner_id: None,
            runtimes: Vec::new(),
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
            generic_source: None,
            exact_source: None,
            manual_source: None,
            local_media: None,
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
            shard_revs: BTreeMap::new(),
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
            shard_revs: BTreeMap::new(),
        };
        match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel).unwrap();
        let (cards, caches) = list_rom_cards(&base, &mounted);
        let rows = build_rom_games(&rules, &cards, &caches, None, &[], &library, &HashSet::new(), "en");
        let row = rows[0].clone();

        // Hold the Store lock in the main thread while simulating a concurrent installer
        // writing another app's origin before releasing the lock.
        let store_dir = base.join("device/store");
        let lock_file = gizlet_base::FileLock::lock(&store_dir.join(".lock")).unwrap();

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
                        zip_entry_b64: None,
                        hash_verified: false,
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
            shard_revs: BTreeMap::new(),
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
                runner_id: None,
                runtimes: Vec::new(),
                args: Vec::new(),
                entry: Some("n64".into()),
                can_direct_launch: true,
                asset: "rom".into(),
                kind: AssetKind::File,
                mount: "rom/game.z64".into(),
                required: true,
                download: false,
                generic: false,
                downloads: 0,
                fame: 0,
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
            shard_revs: BTreeMap::new(),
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
        gizlet_base::write_atomic(&bindings_path, &serde_json::to_vec(&bindings).unwrap()).unwrap();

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
