//! Compiled in-memory rule dispatch tree (`CompiledRuleTree`) for O(1) ROM/file
//! routing, single-pass Aho-Corasick scanning, rarest-anchor directory matching,
//! and transparent `.zip` single-ROM inspection.

use super::aho_corasick::AhoCorasickTrie;
use super::file_index::{is_safe_relative_path, VolumeFileIndex};
use super::zip_inspect::{self, ZipEntryInfo, MAX_ZIP_ROM_BYTES};
use super::{is_forbidden_dir_name, is_forbidden_path, is_home_root, IndexMatch};
use crate::apps::{self, AssetKind, DetectCheck, DetectRule};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Execution phase of a local asset scan/index job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    #[default]
    IndexingFiles,
    Matching,
}

/// Strategy used when scanning or rematching a volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanMode {
    /// Build/refresh the per-UUID filename index, then locate `.zip` ROM candidates
    /// by normalized multilingual game names before inspecting ZIP contents (default).
    #[default]
    Fast,
    /// Build/refresh the per-UUID filename index, then inspect every `.zip` archive
    /// (for unnamed or numerically named `.zip` ROM collections).
    Deep,
    /// Skip directory traversal and reuse the cached per-UUID filename index on disk,
    /// running fast filename-first matching against the current rules & installed apps.
    Rematch,
}

/// Live scan progress snapshot reported during file indexing and rule matching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub phase: ScanPhase,
    pub current_dir: String,
    pub dirs_visited: usize,
    pub files_visited: usize,
    pub zips_inspected: usize,
    pub matches_found: usize,
}

/// Error returned by cancellable scan functions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanRunError {
    Cancelled,
    Message(String),
}

impl std::fmt::Display for ScanRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("scan cancelled"),
            Self::Message(msg) => f.write_str(msg),
        }
    }
}

impl From<String> for ScanRunError {
    fn from(value: String) -> Self {
        Self::Message(value)
    }
}

/// Maximum directory traversal depth from each scan root (inclusive).
pub const MAX_SCAN_DEPTH: usize = 5;
/// Directories with more than this many direct files use filename-first candidate filtering
/// for bare ROM files in `Fast` / `Rematch` mode to avoid FAT32 O(N^2) `openat` scans
/// inside multi-thousand-file flat ROM collections.
const MEGA_DIR_FILE_THRESHOLD: usize = 256;
/// Maximum prefix bytes read into the shared head buffer (64 KiB).
const HEAD_BUF_LEN: usize = 65_536;
/// Maximum file size eligible for full-file SHA-256 matching (64 MiB).
const MAX_SHA256_BYTES: u64 = 64 * 1024 * 1024;

/// Flattened input rule compiled into [`CompiledRuleTree`].
#[derive(Clone, Debug)]
pub struct RuleSource {
    pub app_id: String,
    pub asset_name: String,
    pub kind: AssetKind,
    pub rule_index: usize,
    pub rule: DetectRule,
}

#[derive(Debug)]
struct OffsetTable {
    offset: u64,
    len: usize,
    by_bytes: HashMap<Vec<u8>, Vec<usize>>,
}

#[derive(Debug)]
struct FileBucket {
    offset_tables: Vec<OffsetTable>,
    sha256_by_size: HashMap<Option<u64>, HashMap<String, Vec<usize>>>,
    head_sha256_map: HashMap<String, Vec<usize>>,
    head_ac: AhoCorasickTrie,
    /// For each pattern ID in `head_ac`: `(rule_ref, max_head_bytes)`.
    ac_targets: Vec<Vec<(usize, usize)>>,
    fallback_rules: Vec<usize>,
    /// Maximum head buffer size needed by any rule in this bucket.
    max_head_needed: usize,
    /// When `Some`, every rule in this bucket declares a byte-size range; any file/zip-entry
    /// whose uncompressed byte size falls outside all ranges is skipped in O(1) with zero I/O.
    allowed_size_ranges: Option<Vec<(u64, u64)>>,
}

impl FileBucket {
    fn needs_head(&self) -> bool {
        !self.head_ac.is_empty() || !self.head_sha256_map.is_empty()
    }

    fn allows_size(&self, size: u64) -> bool {
        match &self.allowed_size_ranges {
            None => true,
            Some(ranges) => ranges.iter().any(|&(min, max)| size >= min && size <= max),
        }
    }
}

#[derive(Debug)]
struct AnchorEntry {
    rule_ref: usize,
    /// Normalized lowercase relative path segments of the anchor file.
    rel_parts_lower: Vec<String>,
    /// Number of parent directories above the anchor file (`rel_parts_lower.len() - 1`).
    parent_depth: usize,
}

#[derive(Debug, Default)]
struct DirRuleIndex {
    dir_name_map: HashMap<String, Vec<usize>>,
    anchor_map: HashMap<String, Vec<AnchorEntry>>,
}

/// Compiled rule dispatch structure built in memory right before a manual scan.
/// Avoids linear `O(files * rules)` evaluation.
#[derive(Debug)]
pub struct CompiledRuleTree {
    rules: Vec<RuleSource>,
    file_buckets: HashMap<String, FileBucket>,
    dir_index: DirRuleIndex,
    /// Aho-Corasick trie over normalized multilingual game-title tokens for filename-first
    /// `.zip` candidate selection in [`ScanMode::Fast`] and [`ScanMode::Rematch`].
    zip_name_ac: AhoCorasickTrie,
    /// True when at least one single-file rule (for a non-`.zip` extension) has no name tokens,
    /// requiring fallback inspection of all `.zip` archives even in fast mode.
    zip_has_unnamed_rules: bool,
}

/// Matches keyed by `app_id -> asset_name -> Vec<IndexMatch>`.
pub type MatchMap = BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>;

/// Statistics collected during one root scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootScanStats {
    pub files_visited: usize,
    pub dirs_visited: usize,
    pub zips_inspected: usize,
    pub matches_found: usize,
}

impl CompiledRuleTree {
    /// Compiles flattened rules without filename hints (all `.zip` archives remain eligible).
    pub fn compile(rules: Vec<RuleSource>) -> Self {
        Self::compile_with_hints(rules, &HashMap::new())
    }

    /// Compiles flattened rules into extension buckets, O(1) offset/hash tables,
    /// Aho-Corasick multi-pattern tries, rarest-anchor directory indices, and
    /// filename-first `.zip` candidate tokens keyed by `app_id`.
    pub fn compile_with_hints(
        rules: Vec<RuleSource>,
        name_hints: &HashMap<String, Vec<String>>,
    ) -> Self {
        #[derive(Default)]
        struct BucketBuilder {
            offset_groups: BTreeMap<(u64, usize), HashMap<Vec<u8>, Vec<usize>>>,
            sha256_by_size: HashMap<Option<u64>, HashMap<String, Vec<usize>>>,
            head_sha256_map: HashMap<String, Vec<usize>>,
            ac_patterns: HashMap<Vec<u8>, Vec<(usize, usize)>>,
            fallback_rules: Vec<usize>,
            max_head_needed: usize,
            size_ranges: Vec<(u64, u64)>,
            has_unbounded_size: bool,
        }

        let mut builders: HashMap<String, BucketBuilder> = HashMap::new();
        let mut dir_index = DirRuleIndex::default();

        // Count global lowercase filename frequency across all dir rules to select the rarest anchor.
        let mut file_freq: HashMap<String, usize> = HashMap::new();
        for src in &rules {
            if src.kind == AssetKind::Dir {
                for rel in &src.rule.files {
                    let base = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
                    *file_freq.entry(base).or_insert(0) += 1;
                }
            }
        }

        for (rule_ref, src) in rules.iter().enumerate() {
            match src.kind {
                AssetKind::File => {
                    let exact_size = exact_size_constraint(&src.rule.checks);
                    let rule_size_range = size_range_constraint(&src.rule.checks);
                    let first_offset = src
                        .rule
                        .checks
                        .iter()
                        .find_map(|c| Some((c.offset?, c.equals.as_ref()?)));
                    let first_head_sha = src
                        .rule
                        .checks
                        .iter()
                        .find(|c| !c.head_sha256.is_empty());
                    let first_contains = src
                        .rule
                        .checks
                        .iter()
                        .find_map(|c| Some((c.contains.as_ref()?, c.head_bytes.unwrap_or(4096).min(HEAD_BUF_LEN as u64) as usize)));

                    for ext in &src.rule.extensions {
                        let ext_lower = ext.to_ascii_lowercase();
                        let b = builders.entry(ext_lower).or_default();
                        match rule_size_range {
                            Some(range) => b.size_ranges.push(range),
                            None => b.has_unbounded_size = true,
                        }

                        // Track max head needed for fast in-memory slice serving.
                        for c in &src.rule.checks {
                            if c.contains.is_some() {
                                let hb = c.head_bytes.unwrap_or(4096).min(HEAD_BUF_LEN as u64) as usize;
                                b.max_head_needed = b.max_head_needed.max(hb);
                            }
                            if !c.head_sha256.is_empty() {
                                b.max_head_needed = HEAD_BUF_LEN;
                            }
                            if let (Some(off), Some(eq)) = (c.offset, &c.equals) {
                                let max_pat = eq.0.iter().map(String::len).max().unwrap_or(0) as u64;
                                if let Some(end) = off.checked_add(max_pat) {
                                    if end <= HEAD_BUF_LEN as u64 {
                                        b.max_head_needed = b.max_head_needed.max(end as usize);
                                    }
                                }
                            }
                        }

                        // Index under the strongest primary O(1)/single-pass selector.
                        if !src.rule.sha256.is_empty() {
                            let size_map = b.sha256_by_size.entry(exact_size).or_default();
                            for h in &src.rule.sha256 {
                                size_map.entry(h.to_ascii_lowercase()).or_default().push(rule_ref);
                            }
                        } else if let Some((offset, equals)) = first_offset {
                            for lit in &equals.0 {
                                let bytes = lit.as_bytes().to_vec();
                                b.offset_groups
                                    .entry((offset, bytes.len()))
                                    .or_default()
                                    .entry(bytes)
                                    .or_default()
                                    .push(rule_ref);
                            }
                        } else if let Some(check) = first_head_sha {
                            for h in &check.head_sha256 {
                                b.head_sha256_map
                                    .entry(h.to_ascii_lowercase())
                                    .or_default()
                                    .push(rule_ref);
                            }
                        } else if let Some((contains, head_bytes)) = first_contains {
                            for lit in &contains.0 {
                                b.ac_patterns
                                    .entry(lit.as_bytes().to_vec())
                                    .or_default()
                                    .push((rule_ref, head_bytes));
                            }
                        } else {
                            b.fallback_rules.push(rule_ref);
                        }
                    }
                }
                AssetKind::Dir => {
                    for dir_name in &src.rule.dirs {
                        dir_index
                            .dir_name_map
                            .entry(dir_name.to_ascii_lowercase())
                            .or_default()
                            .push(rule_ref);
                    }
                    // Pick the globally rarest file in `files[]` as the anchor.
                    if let Some(rarest) = src.rule.files.iter().min_by_key(|rel| {
                        let base = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
                        let freq = file_freq.get(&base).copied().unwrap_or(usize::MAX);
                        // Break ties by preferring deeper nested paths and longer basenames.
                        (freq, std::cmp::Reverse(rel.matches('/').count()), std::cmp::Reverse(base.len()), base)
                    }) {
                        let rel_parts_lower: Vec<String> = rarest
                            .split('/')
                            .map(|s| s.to_ascii_lowercase())
                            .collect();
                        if let Some(base) = rel_parts_lower.last().cloned() {
                            let parent_depth = rel_parts_lower.len().saturating_sub(1);
                            dir_index.anchor_map.entry(base).or_default().push(AnchorEntry {
                                rule_ref,
                                rel_parts_lower,
                                parent_depth,
                            });
                        }
                    }
                }
            }
        }

        let mut file_buckets = HashMap::with_capacity(builders.len());
        for (ext, b) in builders {
            let offset_tables = b
                .offset_groups
                .into_iter()
                .map(|((offset, len), by_bytes)| OffsetTable { offset, len, by_bytes })
                .collect();
            let mut pat_bytes: Vec<Vec<u8>> = Vec::with_capacity(b.ac_patterns.len());
            let mut ac_targets: Vec<Vec<(usize, usize)>> = Vec::with_capacity(b.ac_patterns.len());
            for (pat, targets) in b.ac_patterns {
                pat_bytes.push(pat);
                ac_targets.push(targets);
            }
            let head_ac = AhoCorasickTrie::build(&pat_bytes);
            let allowed_size_ranges = if !b.has_unbounded_size && !b.size_ranges.is_empty() {
                Some(b.size_ranges)
            } else {
                None
            };
            file_buckets.insert(
                ext,
                FileBucket {
                    offset_tables,
                    sha256_by_size: b.sha256_by_size,
                    head_sha256_map: b.head_sha256_map,
                    head_ac,
                    ac_targets,
                    fallback_rules: b.fallback_rules,
                    max_head_needed: b.max_head_needed,
                    allowed_size_ranges,
                },
            );
        }

        let mut zip_token_set: BTreeSet<String> = BTreeSet::new();
        let mut zip_has_unnamed_rules = false;
        for src in &rules {
            if src.kind == AssetKind::File
                && src
                    .rule
                    .extensions
                    .iter()
                    .any(|e| !e.eq_ignore_ascii_case(".zip"))
            {
                match name_hints.get(&src.app_id) {
                    Some(tokens) if !tokens.is_empty() => {
                        for tok in tokens {
                            if !tok.is_empty() {
                                zip_token_set.insert(tok.clone());
                            }
                        }
                    }
                    _ => {
                        zip_has_unnamed_rules = true;
                    }
                }
            }
        }
        let zip_patterns: Vec<Vec<u8>> = zip_token_set.into_iter().map(String::into_bytes).collect();
        let zip_name_ac = AhoCorasickTrie::build(&zip_patterns);

        Self {
            rules,
            file_buckets,
            dir_index,
            zip_name_ac,
            zip_has_unnamed_rules,
        }
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn active_extensions(&self) -> impl Iterator<Item = &str> {
        self.file_buckets.keys().map(String::as_str)
    }

    /// Returns the chosen anchor basenames per dir rule (exposed for tests).
    #[cfg(test)]
    pub fn anchor_keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.dir_index.anchor_map.keys().map(String::as_str).collect();
        keys.sort();
        keys
    }

    /// Manually traverses `root` (up to [`MAX_SCAN_DEPTH`]) without following symlinks,
    /// evaluating files via O(1)/Aho-Corasick `file_buckets` and directories via
    /// `dir_name_map` + rarest `anchor_map`.
    ///
    /// Returns `matches[app_id][asset_name] -> Vec<IndexMatch>` and scan statistics.
    pub fn scan_root(&self, root: &Path) -> Result<(MatchMap, RootScanStats), String> {
        let cancel = AtomicBool::new(false);
        self.scan_root_with_control(root, &cancel, &mut |_| {})
            .map_err(|e| e.to_string())
    }

    /// Like [`Self::scan_root`], with cooperative cancellation and throttled progress callbacks.
    pub fn scan_root_with_control<F>(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(MatchMap, RootScanStats), ScanRunError>
    where
        F: FnMut(&ScanProgress),
    {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let canonical_root = fs::canonicalize(root)
            .map_err(|e| ScanRunError::Message(format!("{}: {e}", root.display())))?;
        if is_forbidden_path(&canonical_root, true) {
            return Err(ScanRunError::Message(format!(
                "refusing to scan protected directory {}",
                canonical_root.display()
            )));
        }
        let meta = fs::symlink_metadata(&canonical_root)
            .map_err(|e| ScanRunError::Message(format!("{}: {e}", canonical_root.display())))?;
        if !meta.file_type().is_dir() {
            return Err(ScanRunError::Message(format!(
                "{} is not a directory",
                canonical_root.display()
            )));
        }

        let mut matches: BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>> = BTreeMap::new();
        let mut stats = RootScanStats::default();
        let mut dir_candidates: BTreeSet<(PathBuf, usize)> = BTreeSet::new();
        let mut last_report = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let root_label = canonical_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| canonical_root.to_string_lossy().into_owned());

        let emit = |dir: &Path,
                    stats: &RootScanStats,
                    last_report: &mut Instant,
                    force: bool,
                    on_progress: &mut F| {
            let now = Instant::now();
            if !force && now.duration_since(*last_report) < Duration::from_millis(120) {
                return;
            }
            *last_report = now;
            let rel = dir
                .strip_prefix(&canonical_root)
                .ok()
                .map(|r| r.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| root_label.clone());
            on_progress(&ScanProgress {
                phase: ScanPhase::Matching,
                current_dir: rel,
                dirs_visited: stats.dirs_visited,
                files_visited: stats.files_visited,
                zips_inspected: stats.zips_inspected,
                matches_found: stats.matches_found,
            });
        };

        // Single-pass stack-based traversal up to MAX_SCAN_DEPTH.
        let mut stack: Vec<(PathBuf, usize)> = vec![(canonical_root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            stats.dirs_visited += 1;
            emit(&dir, &stats, &mut last_report, stats.dirs_visited == 1, on_progress);
            if depth > 0 || !is_home_root(&dir) {
                if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
                    let lower = name.to_ascii_lowercase();
                    if let Some(rule_refs) = self.dir_index.dir_name_map.get(&lower) {
                        for &rr in rule_refs {
                            dir_candidates.insert((dir.clone(), rr));
                        }
                    }
                }
            }
            if depth >= MAX_SCAN_DEPTH {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                if stats.files_visited & 31 == 0 && cancel.load(Ordering::Acquire) {
                    return Err(ScanRunError::Cancelled);
                }
                let Ok(ft) = entry.file_type() else { continue };
                if ft.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let name_os = entry.file_name();
                let name_lossy = name_os.to_string_lossy();
                let lower = name_lossy.to_ascii_lowercase();
                if ft.is_dir() {
                    if is_forbidden_dir_name(&lower) {
                        continue;
                    }
                    stack.push((path, depth + 1));
                } else if ft.is_file() {
                    stats.files_visited += 1;
                    let prev_matches = stats.matches_found;
                    // 1) Dir rule rarest-anchor trigger.
                    if let Some(anchors) = self.dir_index.anchor_map.get(&lower) {
                        for anchor in anchors {
                            if let Some(cand_dir) = resolve_anchor_dir(&canonical_root, &path, anchor) {
                                if !is_home_root(&cand_dir) {
                                    dir_candidates.insert((cand_dir, anchor.rule_ref));
                                }
                            }
                        }
                    }
                    // 2) Single-file ROM bucket dispatch (bare file or transparent `.zip`).
                    if let Some(ext) = file_ext_lower(&name_lossy) {
                        if let Some(bucket) = self.file_buckets.get(&ext) {
                            self.inspect_regular_file(&path, bucket, &mut matches, &mut stats);
                        }
                        if ext == ".zip" && self.file_buckets.keys().any(|k| k != ".zip") {
                            if cancel.load(Ordering::Acquire) {
                                return Err(ScanRunError::Cancelled);
                            }
                            stats.zips_inspected += 1;
                            self.inspect_zip_file(&path, &mut matches, &mut stats);
                        }
                    }
                    if stats.matches_found != prev_matches || stats.files_visited & 63 == 0 {
                        emit(&dir, &stats, &mut last_report, stats.matches_found != prev_matches, on_progress);
                    }
                }
            }
        }

        // Verify deduplicated directory candidates, sharing a head buffer cache per file path.
        let mut head_cache: HashMap<PathBuf, (u64, Vec<u8>)> = HashMap::new();
        for (cand_dir, rule_ref) in dir_candidates {
            if cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            let src = &self.rules[rule_ref];
            if let Some(resolved_root) = verify_dir_rule(&cand_dir, &src.rule, &mut head_cache) {
                let entry = IndexMatch {
                    path: cand_dir.to_string_lossy().into_owned(),
                    root: resolved_root,
                    zip_entry: None,
                    zip_entry_b64: None,
                    rule_index: src.rule_index,
                };
                if record_match(&mut matches, &src.app_id, &src.asset_name, entry) {
                    stats.matches_found += 1;
                    emit(&cand_dir, &stats, &mut last_report, true, on_progress);
                }
            }
        }

        emit(&canonical_root, &stats, &mut last_report, true, on_progress);
        Ok((matches, stats))
    }

    /// Evaluates compiled rules against a persisted [`VolumeFileIndex`] without traversing
    /// directories on disk.
    ///
    /// - Port directory rules locate candidate directories directly in memory via `anchor_map`
    ///   and `dir_name_map` before calling `verify_dir_rule`.
    /// - Loose ROM files check extension + `bucket.allows_size(entry.s)` in memory BEFORE
    ///   opening the file.
    /// - `.zip` ROM archives in [`ScanMode::Fast`] / [`ScanMode::Rematch`] filter by
    ///   normalized multilingual game-title tokens (`zip_name_ac`) AND revalidate any archive
    ///   listed in `known_zip_rel_paths` (so previously discovered Deep Scan bindings are never
    ///   lost by a subsequent Fast Scan or Rematch); [`ScanMode::Deep`] inspects all `.zip`s.
    pub fn match_file_index_with_control<F>(
        &self,
        file_index: &VolumeFileIndex,
        resolve_root: &Path,
        mode: ScanMode,
        known_zip_rel_paths: &HashSet<String>,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(MatchMap, RootScanStats), ScanRunError>
    where
        F: FnMut(&ScanProgress),
    {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let canonical_root = fs::canonicalize(resolve_root)
            .map_err(|e| ScanRunError::Message(format!("{}: {e}", resolve_root.display())))?;
        let root_is_protected = is_forbidden_path(&canonical_root, true);
        let allowed_subtrees: Vec<PathBuf> = if root_is_protected {
            let mut valid = Vec::new();
            for sr in &file_index.scanned_roots {
                if let Ok(canon) = fs::canonicalize(sr) {
                    if !is_forbidden_path(&canon, true) && canon.starts_with(&canonical_root) {
                        valid.push(canon);
                    }
                }
            }
            if valid.is_empty() {
                return Err(ScanRunError::Message(format!(
                    "refusing to scan protected directory {}",
                    canonical_root.display()
                )));
            }
            valid
        } else {
            Vec::new()
        };

        let mut matches: BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>> = BTreeMap::new();
        let mut stats = RootScanStats {
            dirs_visited: file_index.dirs_count,
            files_visited: file_index.files.len(),
            zips_inspected: 0,
            matches_found: 0,
        };
        let mut dir_candidates: BTreeSet<(PathBuf, usize)> = BTreeSet::new();
        let mut seen_dirs: HashSet<&str> = HashSet::new();
        let inspect_any_zip = self.file_buckets.keys().any(|k| k != ".zip");
        let inspect_all_files = mode == ScanMode::Deep || self.zip_has_unnamed_rules;

        // Pre-count direct files per parent directory (pure in-memory pass, <2ms for 50k files)
        // so giant flat FAT32 directories (e.g. 4,000+ loose `.nes` ROMs) apply filename-first
        // filtering before `openat` in `Fast`/`Rematch` mode while normal folders check all bare ROMs.
        let mut dir_file_counts: HashMap<&str, usize> = HashMap::new();
        if !inspect_all_files {
            for entry in &file_index.files {
                let parent = entry.p.rsplit_once('/').map_or("", |(d, _)| d);
                *dir_file_counts.entry(parent).or_insert(0) += 1;
            }
        }

        // Check root directory itself (or validated subtrees) against `dir_name_map`.
        if !root_is_protected && !is_home_root(&canonical_root) {
            if let Some(name) = canonical_root.file_name().and_then(|n| n.to_str()) {
                let lower = name.to_ascii_lowercase();
                if let Some(rule_refs) = self.dir_index.dir_name_map.get(&lower) {
                    for &rr in rule_refs {
                        dir_candidates.insert((canonical_root.clone(), rr));
                    }
                }
            }
        } else {
            for sub in &allowed_subtrees {
                if !is_home_root(sub) {
                    if let Some(name) = sub.file_name().and_then(|n| n.to_str()) {
                        let lower = name.to_ascii_lowercase();
                        if let Some(rule_refs) = self.dir_index.dir_name_map.get(&lower) {
                            for &rr in rule_refs {
                                dir_candidates.insert((sub.clone(), rr));
                            }
                        }
                    }
                }
            }
        }

        let root_label = if !file_index.label.is_empty() {
            file_index.label.clone()
        } else {
            canonical_root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| canonical_root.to_string_lossy().into_owned())
        };

        let mut last_report = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let emit = |dir_label: &str,
                    stats: &RootScanStats,
                    last_report: &mut Instant,
                    force: bool,
                    on_progress: &mut F| {
            let now = Instant::now();
            if !force && now.duration_since(*last_report) < Duration::from_millis(120) {
                return;
            }
            *last_report = now;
            let current_dir = if dir_label.is_empty() {
                root_label.clone()
            } else {
                dir_label.to_string()
            };
            on_progress(&ScanProgress {
                phase: ScanPhase::Matching,
                current_dir,
                dirs_visited: stats.dirs_visited,
                files_visited: stats.files_visited,
                zips_inspected: stats.zips_inspected,
                matches_found: stats.matches_found,
            });
        };

        emit(&root_label, &stats, &mut last_report, true, on_progress);

        // 0) Evaluate all persisted directory paths (including dirs at `MAX_SCAN_DEPTH` whose
        //    children were not traversed) against `dir_name_map`.
        if !self.dir_index.dir_name_map.is_empty() {
            for dir_rel in &file_index.dirs {
                if !is_safe_relative_path(dir_rel) || !seen_dirs.insert(dir_rel.as_str()) {
                    continue;
                }
                let seg = dir_rel.rsplit_once('/').map_or(dir_rel.as_str(), |(_, s)| s);
                let seg_lower = seg.to_ascii_lowercase();
                if let Some(rule_refs) = self.dir_index.dir_name_map.get(&seg_lower) {
                    if !has_no_symlink_ancestor(&canonical_root, dir_rel) {
                        continue;
                    }
                    let cand_dir = canonical_root.join(dir_rel);
                    let in_scope = !root_is_protected
                        || allowed_subtrees.iter().any(|sub| cand_dir.starts_with(sub));
                    if in_scope && !is_home_root(&cand_dir) {
                        for &rr in rule_refs {
                            dir_candidates.insert((cand_dir.clone(), rr));
                        }
                    }
                }
            }
        }

        for (idx, entry) in file_index.files.iter().enumerate() {
            if idx & 127 == 0 && cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            if !is_safe_relative_path(&entry.p) {
                continue;
            }
            let entry_full = if root_is_protected {
                let p = canonical_root.join(&entry.p);
                if !allowed_subtrees.iter().any(|sub| p.starts_with(sub)) {
                    continue;
                }
                Some(p)
            } else {
                None
            };
            let (parent_rel, basename) = match entry.p.rsplit_once('/') {
                Some((dir, base)) => (dir, base),
                None => ("", entry.p.as_str()),
            };
            let base_lower = basename.to_ascii_lowercase();

            // 1) Dir rules via `dir_name_map` (deduplicated per ancestor dir).
            if !self.dir_index.dir_name_map.is_empty() && !parent_rel.is_empty() {
                let mut prefix = parent_rel;
                loop {
                    if !seen_dirs.insert(prefix) {
                        break;
                    }
                    let seg = prefix.rsplit_once('/').map_or(prefix, |(_, s)| s);
                    let seg_lower = seg.to_ascii_lowercase();
                    if let Some(rule_refs) = self.dir_index.dir_name_map.get(&seg_lower) {
                        if has_no_symlink_ancestor(&canonical_root, prefix) {
                            let cand_dir = canonical_root.join(prefix);
                            let in_scope = !root_is_protected
                                || allowed_subtrees.iter().any(|sub| cand_dir.starts_with(sub));
                            if in_scope && !is_home_root(&cand_dir) {
                                for &rr in rule_refs {
                                    dir_candidates.insert((cand_dir.clone(), rr));
                                }
                            }
                        }
                    }
                    match prefix.rsplit_once('/') {
                        Some((up, _)) => prefix = up,
                        None => break,
                    }
                }
            }

            // 2) Dir rules via rarest file anchor (`anchor_map`).
            if let Some(anchors) = self.dir_index.anchor_map.get(&base_lower) {
                if has_no_symlink_ancestor(&canonical_root, &entry.p) {
                    let full_path = entry_full
                        .clone()
                        .unwrap_or_else(|| canonical_root.join(&entry.p));
                    for anchor in anchors {
                        if let Some(cand_dir) = resolve_anchor_dir(&canonical_root, &full_path, anchor) {
                            let in_scope = !root_is_protected
                                || allowed_subtrees.iter().any(|sub| cand_dir.starts_with(sub));
                            if in_scope && !is_home_root(&cand_dir) {
                                dir_candidates.insert((cand_dir, anchor.rule_ref));
                            }
                        }
                    }
                }
            }

            // 3) Single-file ROM rules (opened component-by-component with `O_NOFOLLOW | O_NONBLOCK`).
            //    When `entry.s > 0`, pre-filter by size before opening; when `entry.s == 0`
            //    (pure filename index), `inspect_regular_opened` enforces `allows_size(fstat_len)`
            //    before reading any file bytes. Inside giant flat directories (>256 files), apply
            //    filename-first filtering in Fast/Rematch mode to avoid FAT32 O(N^2) lookups.
            let prev_matches = stats.matches_found;
            if let Some(ext) = file_ext_lower(basename) {
                if let Some(bucket) = self.file_buckets.get(&ext) {
                    let size_ok = entry.s == 0 || bucket.allows_size(entry.s);
                    let in_mega_dir = !inspect_all_files
                        && dir_file_counts
                            .get(parent_rel)
                            .copied()
                            .unwrap_or(0)
                            > MEGA_DIR_FILE_THRESHOLD;
                    let name_ok = !in_mega_dir
                        || known_zip_rel_paths.contains(entry.p.as_str())
                        || {
                            let stem = &basename[..basename.len().saturating_sub(ext.len())];
                            let norm = normalize_match_key(stem);
                            !norm.is_empty() && self.zip_name_ac.matches_any(norm.as_bytes())
                        };
                    if size_ok && name_ok {
                        let full_path = entry_full
                            .clone()
                            .unwrap_or_else(|| canonical_root.join(&entry.p));
                        if let Some((file, len)) = open_regular_under_root(&canonical_root, &entry.p) {
                            self.inspect_regular_opened(&full_path, file, len, bucket, &mut matches, &mut stats);
                        }
                    }
                }
                if ext == ".zip" && inspect_any_zip {
                    let should_inspect = if inspect_all_files
                        || known_zip_rel_paths.contains(entry.p.as_str())
                    {
                        true
                    } else {
                        let stem = &basename[..basename.len().saturating_sub(4)];
                        let norm = normalize_match_key(stem);
                        !norm.is_empty() && self.zip_name_ac.matches_any(norm.as_bytes())
                    };
                    if should_inspect {
                        if cancel.load(Ordering::Acquire) {
                            return Err(ScanRunError::Cancelled);
                        }
                        stats.zips_inspected += 1;
                        let full_path = entry_full
                            .unwrap_or_else(|| canonical_root.join(&entry.p));
                        if let Some((file, len)) = open_regular_under_root(&canonical_root, &entry.p) {
                            self.inspect_zip_opened(&full_path, file, len, &mut matches, &mut stats);
                        }
                        emit(
                            parent_rel,
                            &stats,
                            &mut last_report,
                            stats.matches_found != prev_matches,
                            on_progress,
                        );
                    }
                }
            }
            if stats.matches_found != prev_matches {
                emit(parent_rel, &stats, &mut last_report, true, on_progress);
            }
        }

        // Verify deduplicated directory candidates, sharing a head buffer cache per file path.
        let mut head_cache: HashMap<PathBuf, (u64, Vec<u8>)> = HashMap::new();
        for (cand_dir, rule_ref) in dir_candidates {
            if cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            let src = &self.rules[rule_ref];
            if let Some(resolved_root) = verify_dir_rule(&cand_dir, &src.rule, &mut head_cache) {
                let entry = IndexMatch {
                    path: cand_dir.to_string_lossy().into_owned(),
                    root: resolved_root,
                    zip_entry: None,
                    zip_entry_b64: None,
                    rule_index: src.rule_index,
                };
                if record_match(&mut matches, &src.app_id, &src.asset_name, entry) {
                    stats.matches_found += 1;
                    let rel = cand_dir
                        .strip_prefix(&canonical_root)
                        .ok()
                        .map(|r| r.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    emit(&rel, &stats, &mut last_report, true, on_progress);
                }
            }
        }

        emit(&root_label, &stats, &mut last_report, true, on_progress);
        Ok((matches, stats))
    }

    fn inspect_regular_file(
        &self,
        path: &Path,
        bucket: &FileBucket,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) {
        let Some((file, len)) = open_regular_nofollow(path) else { return };
        self.inspect_regular_opened(path, file, len, bucket, matches, stats);
    }

    fn inspect_regular_opened(
        &self,
        path: &Path,
        mut file: File,
        len: u64,
        bucket: &FileBucket,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) {
        if len == 0 {
            return;
        }
        let mut reader = LazyFileReader::new(path, &mut file, len);
        let matched_refs = self.match_bucket(bucket, &mut reader);
        for rr in matched_refs {
            let src = &self.rules[rr];
            let entry = IndexMatch {
                path: path.to_string_lossy().into_owned(),
                root: String::new(),
                zip_entry: None,
                zip_entry_b64: None,
                rule_index: src.rule_index,
            };
            if record_match(matches, &src.app_id, &src.asset_name, entry) {
                stats.matches_found += 1;
            }
        }
    }

    fn inspect_zip_file(
        &self,
        path: &Path,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) {
        let Some((file, len)) = open_regular_nofollow(path) else { return };
        self.inspect_zip_opened(path, file, len, matches, stats);
    }

    fn inspect_zip_opened(
        &self,
        path: &Path,
        mut file: File,
        len: u64,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) {
        if len == 0 {
            return;
        }
        let Ok(Some(single)) =
            zip_inspect::find_single_rom_in_zip(&mut file, |ext| self.file_buckets.contains_key(ext))
        else {
            return;
        };
        let Some(bucket) = self.file_buckets.get(&single.ext_lower) else { return };
        let mut reader = LazyZipEntryReader::new(&mut file, &single.entry);
        let matched_refs = self.match_bucket(bucket, &mut reader);
        if matched_refs.is_empty() {
            return;
        }
        let zip_entry_b64 = if std::str::from_utf8(&single.entry.raw_name).is_ok() {
            None
        } else {
            Some(base64::engine::general_purpose::STANDARD.encode(&single.entry.raw_name))
        };
        for rr in matched_refs {
            let src = &self.rules[rr];
            let entry = IndexMatch {
                path: path.to_string_lossy().into_owned(),
                root: String::new(),
                zip_entry: Some(single.entry.display_name.clone()),
                zip_entry_b64: zip_entry_b64.clone(),
                rule_index: src.rule_index,
            };
            if record_match(matches, &src.app_id, &src.asset_name, entry) {
                stats.matches_found += 1;
            }
        }
    }

    fn match_bucket<R: ByteSource>(&self, bucket: &FileBucket, source: &mut R) -> Vec<usize> {
        let size = source.size();
        if !bucket.allows_size(size) {
            return Vec::new();
        }
        let mut candidates: BTreeSet<usize> = BTreeSet::new();

        // 1) O(1) size-gated SHA-256 table (hashes the file at most ONCE, only if <= 64 MiB).
        if size <= MAX_SHA256_BYTES
            && (bucket.sha256_by_size.contains_key(&Some(size))
                || bucket.sha256_by_size.contains_key(&None))
        {
            if let Some(sha) = source.full_sha256() {
                if let Some(by_hash) = bucket.sha256_by_size.get(&Some(size)) {
                    if let Some(refs) = by_hash.get(sha) {
                        candidates.extend(refs.iter().copied());
                    }
                }
                if let Some(by_hash) = bucket.sha256_by_size.get(&None) {
                    if let Some(refs) = by_hash.get(sha) {
                        candidates.extend(refs.iter().copied());
                    }
                }
            }
        }

        // 2) O(1) fixed-offset lookup tables (GBA 0xA0/0xAC, GB 0x134, SNES 0x7FC0/0xFFC0).
        for table in &bucket.offset_tables {
            if let Some(bytes) = source.read_at(table.offset, table.len) {
                if let Some(refs) = table.by_bytes.get(&bytes) {
                    candidates.extend(refs.iter().copied());
                }
            }
        }

        // 3) Shared <= 64 KiB head buffer: head_sha256 + single-pass Aho-Corasick trie.
        if bucket.needs_head() {
            let want_head = if !bucket.head_sha256_map.is_empty() {
                HEAD_BUF_LEN
            } else {
                bucket.max_head_needed.clamp(1, HEAD_BUF_LEN)
            };
            if let Some(head) = source.head(want_head) {
                if !bucket.head_sha256_map.is_empty() {
                    let h = apps::hex(&Sha256::digest(head));
                    if let Some(refs) = bucket.head_sha256_map.get(&h) {
                        candidates.extend(refs.iter().copied());
                    }
                }
                if !bucket.head_ac.is_empty() {
                    bucket.head_ac.find_all(head, |pat_id, end_exclusive| {
                        for &(rr, max_head) in &bucket.ac_targets[pat_id] {
                            if end_exclusive <= max_head {
                                candidates.insert(rr);
                            }
                        }
                    });
                }
            }
        }

        // 4) Fallback rules (size-only or zip_entries-only).
        candidates.extend(bucket.fallback_rules.iter().copied());

        // Exact verification of every check on each surviving candidate.
        let mut matched = Vec::new();
        for rr in candidates {
            let rule = &self.rules[rr].rule;
            if verify_file_rule(rule, source) {
                matched.push(rr);
            }
        }
        matched
    }
}

fn exact_size_constraint(checks: &[DetectCheck]) -> Option<u64> {
    checks
        .iter()
        .find_map(|c| match (c.min_bytes, c.max_bytes) {
            (Some(min), Some(max)) if min == max => Some(min),
            _ => None,
        })
}

fn size_range_constraint(checks: &[DetectCheck]) -> Option<(u64, u64)> {
    let mut min_b = 0u64;
    let mut max_b = u64::MAX;
    let mut bounded = false;
    for c in checks {
        if let Some(min) = c.min_bytes {
            min_b = min_b.max(min);
            bounded = true;
        }
        if let Some(max) = c.max_bytes {
            max_b = max_b.min(max);
            bounded = true;
        }
    }
    if bounded && min_b <= max_b {
        Some((min_b, max_b))
    } else {
        None
    }
}

fn file_ext_lower(name: &str) -> Option<String> {
    let dot = name.rfind('.')?;
    let ext = &name[dot..];
    if ext.len() < 2 || ext.len() > 16 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn record_match(
    matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
    app_id: &str,
    asset_name: &str,
    entry: IndexMatch,
) -> bool {
    let slot_list = matches
        .entry(app_id.to_string())
        .or_default()
        .entry(asset_name.to_string())
        .or_default();
    if slot_list.iter().any(|existing| {
        existing.path == entry.path
            && existing.root == entry.root
            && existing.zip_entry == entry.zip_entry
    }) {
        return false;
    }
    slot_list.push(entry);
    true
}

fn resolve_anchor_dir(scan_root: &Path, file_path: &Path, anchor: &AnchorEntry) -> Option<PathBuf> {
    let rel = file_path.strip_prefix(scan_root).ok()?;
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let need = anchor.rel_parts_lower.len();
    if comps.len() < need {
        return None;
    }
    if comps[comps.len() - need..] != anchor.rel_parts_lower[..] {
        return None;
    }
    let mut cur = file_path.parent()?;
    for _ in 0..anchor.parent_depth {
        cur = cur.parent()?;
    }
    if !cur.starts_with(scan_root) {
        return None;
    }
    Some(cur.to_path_buf())
}

/// Abstract read-only byte source over either a regular file on disk or a single `.zip` ROM entry.
trait ByteSource {
    fn size(&self) -> u64;
    fn head(&mut self, len: usize) -> Option<&[u8]>;
    fn read_at(&mut self, offset: u64, len: usize) -> Option<Vec<u8>>;
    fn full_sha256(&mut self) -> Option<&str>;
    fn has_zip_entries(&self, required: &[String]) -> bool;
}

struct LazyFileReader<'a> {
    path: &'a Path,
    file: &'a mut File,
    len: u64,
    head_buf: Option<Vec<u8>>,
    sha256: Option<Option<String>>,
}

impl<'a> LazyFileReader<'a> {
    fn new(path: &'a Path, file: &'a mut File, len: u64) -> Self {
        Self { path, file, len, head_buf: None, sha256: None }
    }
}

impl ByteSource for LazyFileReader<'_> {
    fn size(&self) -> u64 {
        self.len
    }

    fn head(&mut self, want: usize) -> Option<&[u8]> {
        let want = want.min(HEAD_BUF_LEN).min(self.len as usize);
        let need_read = self.head_buf.as_ref().is_none_or(|b| b.len() < want);
        if need_read {
            let mut buf = vec![0u8; want];
            self.file.seek(SeekFrom::Start(0)).ok()?;
            self.file.read_exact(&mut buf).ok()?;
            self.head_buf = Some(buf);
        }
        self.head_buf.as_deref().map(|b| &b[..want])
    }

    fn read_at(&mut self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(len as u64)?;
        if end > self.len {
            return None;
        }
        if end <= HEAD_BUF_LEN as u64 {
            let h = self.head(end as usize)?;
            return Some(h[offset as usize..end as usize].to_vec());
        }
        let mut buf = vec![0u8; len];
        self.file.seek(SeekFrom::Start(offset)).ok()?;
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    fn full_sha256(&mut self) -> Option<&str> {
        if self.sha256.is_none() {
            if self.len > MAX_SHA256_BYTES {
                self.sha256 = Some(None);
            } else {
                let res = (|| -> Option<String> {
                    self.file.seek(SeekFrom::Start(0)).ok()?;
                    let mut hasher = Sha256::new();
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut total = 0u64;
                    loop {
                        let n = self.file.read(&mut buf).ok()?;
                        if n == 0 {
                            break;
                        }
                        total += n as u64;
                        if total > MAX_SHA256_BYTES {
                            return None;
                        }
                        hasher.update(&buf[..n]);
                    }
                    Some(apps::hex(&hasher.finalize()))
                })();
                self.sha256 = Some(res);
            }
        }
        self.sha256.as_ref().and_then(Option::as_deref)
    }

    fn has_zip_entries(&self, required: &[String]) -> bool {
        zip_inspect::has_zip_entries(self.path, required)
    }
}

struct LazyZipEntryReader<'a> {
    file: &'a mut File,
    entry: &'a ZipEntryInfo,
    prefix: Option<Vec<u8>>,
    sha256: Option<Option<String>>,
}

impl<'a> LazyZipEntryReader<'a> {
    fn new(file: &'a mut File, entry: &'a ZipEntryInfo) -> Self {
        Self { file, entry, prefix: None, sha256: None }
    }

    fn ensure_prefix(&mut self, want: usize) -> Option<&[u8]> {
        let capped = (want as u64).min(self.entry.uncompressed).min(MAX_ZIP_ROM_BYTES) as usize;
        if self.prefix.as_ref().is_none_or(|b| b.len() < capped) {
            let bytes = zip_inspect::read_zip_entry_prefix(self.file, self.entry, capped).ok()?;
            self.prefix = Some(bytes);
        }
        self.prefix.as_deref().filter(|b| b.len() >= capped).map(|b| &b[..capped])
    }
}

impl ByteSource for LazyZipEntryReader<'_> {
    fn size(&self) -> u64 {
        self.entry.uncompressed
    }

    fn head(&mut self, want: usize) -> Option<&[u8]> {
        let capped = want.min(HEAD_BUF_LEN);
        self.ensure_prefix(capped)
    }

    fn read_at(&mut self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(len as u64)?;
        if end > self.entry.uncompressed || end > (1024 * 1024 + 64) {
            return None;
        }
        let buf = self.ensure_prefix(end as usize)?;
        Some(buf[offset as usize..end as usize].to_vec())
    }

    fn full_sha256(&mut self) -> Option<&str> {
        if self.sha256.is_none() {
            let res = zip_inspect::sha256_zip_entry(self.file, self.entry).ok();
            self.sha256 = Some(res);
        }
        self.sha256.as_ref().and_then(Option::as_deref)
    }

    fn has_zip_entries(&self, _required: &[String]) -> bool {
        // Nested zip archives inside a zip are forbidden by spec.
        false
    }
}

fn verify_file_rule<R: ByteSource>(rule: &DetectRule, source: &mut R) -> bool {
    if !rule.sha256.is_empty() {
        let Some(actual) = source.full_sha256() else { return false };
        if !rule.sha256.iter().any(|want| want.eq_ignore_ascii_case(actual)) {
            return false;
        }
    }
    for check in &rule.checks {
        if !verify_check(check, source) {
            return false;
        }
    }
    true
}

fn verify_check<R: ByteSource>(check: &DetectCheck, source: &mut R) -> bool {
    let size = source.size();
    if let Some(min) = check.min_bytes {
        if size < min {
            return false;
        }
    }
    if let Some(max) = check.max_bytes {
        if size > max {
            return false;
        }
    }
    if let (Some(offset), Some(equals)) = (check.offset, &check.equals) {
        let mut matched = false;
        for lit in &equals.0 {
            if let Some(bytes) = source.read_at(offset, lit.len()) {
                if bytes == lit.as_bytes() {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            return false;
        }
    }
    if let Some(contains) = &check.contains {
        let limit = check.head_bytes.unwrap_or(4096).min(HEAD_BUF_LEN as u64) as usize;
        let Some(head) = source.head(limit) else { return false };
        if !contains.0.iter().any(|lit| find_subslice(head, lit.as_bytes())) {
            return false;
        }
    }
    if !check.head_sha256.is_empty() {
        let Some(head) = source.head(HEAD_BUF_LEN) else { return false };
        let actual = apps::hex(&Sha256::digest(head));
        if !check.head_sha256.iter().any(|want| want.eq_ignore_ascii_case(&actual)) {
            return false;
        }
    }
    check.zip_entries.is_empty() || source.has_zip_entries(&check.zip_entries)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Resolves a normalized relative POSIX path case-insensitively inside `base` without following
/// any symlinks.
pub(crate) fn resolve_case_insensitive_nofollow(base: &Path, rel: &str) -> Option<(PathBuf, fs::Metadata)> {
    let mut cur = base.to_path_buf();
    let mut last_meta = fs::symlink_metadata(&cur).ok()?;
    if !last_meta.file_type().is_dir() {
        return None;
    }
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        if part == "." || part == ".." {
            return None;
        }
        let direct = cur.join(part);
        if let Ok(meta) = fs::symlink_metadata(&direct) {
            if meta.file_type().is_symlink() {
                return None;
            }
            cur = direct;
            last_meta = meta;
            continue;
        }
        // Fallback: scan directory entries for case-insensitive match (needed on case-sensitive ext4).
        let mut found = None;
        for entry in fs::read_dir(&cur).ok()?.flatten() {
            if entry.file_name().to_string_lossy().eq_ignore_ascii_case(part) {
                let p = entry.path();
                let meta = fs::symlink_metadata(&p).ok()?;
                if meta.file_type().is_symlink() {
                    return None;
                }
                found = Some((p, meta));
                break;
            }
        }
        let (next_path, next_meta) = found?;
        cur = next_path;
        last_meta = next_meta;
    }
    Some((cur, last_meta))
}

fn verify_dir_rule(
    cand_dir: &Path,
    rule: &DetectRule,
    head_cache: &mut HashMap<PathBuf, (u64, Vec<u8>)>,
) -> Option<String> {
    // 1) Exclusions: if any excluded relative path exists, reject.
    for ex in &rule.exclude {
        if resolve_case_insensitive_nofollow(cand_dir, ex).is_some() {
            return None;
        }
    }
    // 2) Required files: all must exist and be non-empty regular files (no symlinks).
    let mut resolved_files: HashMap<String, (PathBuf, u64)> = HashMap::with_capacity(rule.files.len());
    for rel in &rule.files {
        let (p, meta) = resolve_case_insensitive_nofollow(cand_dir, rel)?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return None;
        }
        resolved_files.insert(rel.to_ascii_lowercase(), (p, meta.len()));
    }
    // 3) Checks on specific listed files.
    for check in &rule.checks {
        let file_key = check.file.as_deref()?.to_ascii_lowercase();
        let (path, size) = resolved_files.get(&file_key)?;
        if !verify_dir_file_check(path, *size, check, head_cache) {
            return None;
        }
    }
    // 4) Optional `root` subdirectory inside matched directory.
    if rule.root.is_empty() {
        return Some(String::new());
    }
    let (root_path, root_meta) = resolve_case_insensitive_nofollow(cand_dir, &rule.root)?;
    if !root_meta.file_type().is_dir() {
        return None;
    }
    let rel_root = root_path
        .strip_prefix(cand_dir)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    Some(rel_root)
}

fn verify_dir_file_check(
    path: &Path,
    size: u64,
    check: &DetectCheck,
    head_cache: &mut HashMap<PathBuf, (u64, Vec<u8>)>,
) -> bool {
    if let Some(min) = check.min_bytes {
        if size < min {
            return false;
        }
    }
    if let Some(max) = check.max_bytes {
        if size > max {
            return false;
        }
    }
    let needs_head = check.contains.is_some()
        || !check.head_sha256.is_empty()
        || check
            .offset
            .zip(check.equals.as_ref())
            .is_some_and(|(off, eq)| {
                off.saturating_add(eq.0.iter().map(String::len).max().unwrap_or(0) as u64)
                    <= HEAD_BUF_LEN as u64
            });
    if needs_head && !head_cache.contains_key(path) {
        let Some((mut f, _)) = open_regular_nofollow(path) else { return false };
        let cap = (size as usize).min(HEAD_BUF_LEN);
        let mut buf = vec![0u8; cap];
        if f.read_exact(&mut buf).is_err() {
            return false;
        }
        head_cache.insert(path.to_path_buf(), (size, buf));
    }
    if let (Some(offset), Some(equals)) = (check.offset, &check.equals) {
        let mut matched = false;
        for lit in &equals.0 {
            let Some(end) = offset.checked_add(lit.len() as u64) else { continue };
            if end > size {
                continue;
            }
            if end <= HEAD_BUF_LEN as u64 {
                if let Some((_, head)) = head_cache.get(path) {
                    if head.get(offset as usize..end as usize) == Some(lit.as_bytes()) {
                        matched = true;
                        break;
                    }
                }
            } else if let Some((mut f, _)) = open_regular_nofollow(path) {
                let mut buf = vec![0u8; lit.len()];
                if f.seek(SeekFrom::Start(offset)).is_ok()
                    && f.read_exact(&mut buf).is_ok()
                    && buf == lit.as_bytes()
                {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            return false;
        }
    }
    if let Some(contains) = &check.contains {
        let limit = check.head_bytes.unwrap_or(4096).min(HEAD_BUF_LEN as u64) as usize;
        let Some((_, head)) = head_cache.get(path) else { return false };
        let slice = &head[..limit.min(head.len())];
        if !contains.0.iter().any(|lit| find_subslice(slice, lit.as_bytes())) {
            return false;
        }
    }
    if !check.head_sha256.is_empty() {
        let Some((_, head)) = head_cache.get(path) else { return false };
        let actual = apps::hex(&Sha256::digest(head));
        if !check.head_sha256.iter().any(|want| want.eq_ignore_ascii_case(&actual)) {
            return false;
        }
    }
    check.zip_entries.is_empty() || zip_inspect::has_zip_entries(path, &check.zip_entries)
}

/// Opens `path` read-only without following symlinks and without blocking on FIFOs
/// (`O_NOFOLLOW | O_NONBLOCK` on Unix), then verifies via `fstat` that the opened
/// descriptor is a regular file before returning `(file, byte_len)`.
fn open_regular_nofollow(path: &Path) -> Option<(File, u64)> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some((file, meta.len()))
}

/// Checks that every relative path component under `root` is a real directory/file (no symlinks
/// and no forbidden directory segments), used before evaluating cached directory candidates.
fn has_no_symlink_ancestor(root: &Path, rel: &str) -> bool {
    let mut cur = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.is_empty() {
        return false;
    }
    for (idx, seg) in parts.iter().enumerate() {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return false;
        }
        if idx + 1 < parts.len() && is_forbidden_dir_name(&seg.to_ascii_lowercase()) {
            return false;
        }
        cur.push(seg);
        let Ok(meta) = fs::symlink_metadata(&cur) else { return false };
        if meta.file_type().is_symlink() {
            return false;
        }
        if idx + 1 < parts.len() && !meta.file_type().is_dir() {
            return false;
        }
    }
    true
}

/// Opens `rel` beneath `root` component-by-component with `openat(..., O_NOFOLLOW)` on Unix
/// so an ancestor directory replaced with a symlink after indexing can NEVER escape `root`
/// (and `O_NONBLOCK` + `fstat` prevents hanging on FIFOs).
fn open_regular_under_root(root: &Path, rel: &str) -> Option<(File, u64)> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;

        let parts: Vec<&str> = rel.split('/').collect();
        if parts.is_empty() {
            return None;
        }
        let c_root = CString::new(root.as_os_str().as_bytes()).ok()?;
        let root_fd = unsafe {
            libc::open(
                c_root.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if root_fd < 0 {
            return None;
        }
        let mut dir_fd = unsafe { OwnedFd::from_raw_fd(root_fd) };
        for &seg in &parts[..parts.len() - 1] {
            if seg.is_empty()
                || seg == "."
                || seg == ".."
                || is_forbidden_dir_name(&seg.to_ascii_lowercase())
            {
                return None;
            }
            let c_seg = CString::new(seg.as_bytes()).ok()?;
            let next_fd = unsafe {
                libc::openat(
                    dir_fd.as_raw_fd(),
                    c_seg.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if next_fd < 0 {
                return None;
            }
            dir_fd = unsafe { OwnedFd::from_raw_fd(next_fd) };
        }
        let last = *parts.last()?;
        if last.is_empty() || last == "." || last == ".." {
            return None;
        }
        let c_last = CString::new(last.as_bytes()).ok()?;
        let file_fd = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_last.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if file_fd < 0 {
            return None;
        }
        let file = File::from(unsafe { OwnedFd::from_raw_fd(file_fd) });
        let meta = file.metadata().ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        Some((file, meta.len()))
    }
    #[cfg(not(unix))]
    {
        if !has_no_symlink_ancestor(root, rel) {
            return None;
        }
        open_regular_nofollow(&root.join(rel))
    }
}

// ── Multilingual Filename-First Candidate Tokenization ───────────────────────

fn is_cjk_or_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3400..=0x4DBF // CJK Unified Ideographs Ext A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

/// Normalizes titles and filename stems identically for candidate selection.
/// Content checks still decide whether a candidate is a match.
pub fn normalize_match_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if matches!(c, 'é' | 'É') {
            // Match both spellings of Pokémon, including decomposed e + combining accent.
            out.push('e');
        } else if is_cjk_or_kana(c) {
            out.push(c);
        }
    }
    out
}

fn cjk_char_count(s: &str) -> usize {
    s.chars().filter(|&c| is_cjk_or_kana(c)).count()
}

fn is_en_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "with"
            | "from"
            | "into"
            | "part"
            | "game"
            | "games"
            | "edition"
            | "version"
            | "deluxe"
            | "portable"
            | "legend"
            | "adventure"
            | "adventures"
            | "super"
            | "ultra"
            | "mega"
            | "hyper"
            | "world"
            | "story"
            | "land"
            | "bros"
            | "plus"
            | "zero"
            | "gold"
            | "silver"
            | "blue"
            | "red"
            | "dark"
            | "star"
            | "king"
            | "hero"
            | "time"
            | "life"
            | "wars"
            | "city"
            | "dream"
            | "past"
            | "link"
            | "chains"
            | "mini"
            | "remake"
            | "classic"
            | "collection"
    )
}

fn is_cjk_stopword(s: &str) -> bool {
    matches!(
        s,
        "传说"
            | "傳說"
            | "世界"
            | "物语"
            | "物語"
            | "冒险"
            | "冒險"
            | "英雄"
            | "无双"
            | "無雙"
            | "大战"
            | "大戰"
            | "风暴"
            | "風暴"
            | "时代"
            | "時代"
            | "携带"
            | "攜帶"
            | "携带版"
            | "攜帶版"
            | "系列"
            | "超级"
            | "超級"
            | "终极"
            | "終極"
            | "完全"
            | "重置"
            | "复刻"
            | "兄弟"
            | "力量"
            | "梦想"
            | "夢想"
            | "梦幻"
            | "夢幻"
            | "之旅"
            | "之章"
            | "传奇"
            | "傳奇"
            | "外传"
            | "外傳"
            | "特别"
            | "特別"
            | "中文"
            | "汉化"
            | "漢化"
            | "游戏"
            | "遊戲"
            | "经典"
            | "經典"
            | "合集"
    )
}

fn push_cjk_variants(segment: &str, out: &mut BTreeSet<String>) {
    let compact = normalize_match_key(segment);
    let cjk = cjk_char_count(&compact);
    if cjk < 2 {
        return;
    }
    if !is_cjk_stopword(&compact) {
        out.insert(compact.clone());
    }
    // Strip trailing ASCII edition markers / numbers (e.g. `炸弹人94` -> `炸弹人`, `梦见岛dx` -> `梦见岛`).
    let stripped_tail = compact.trim_end_matches(|c: char| c.is_ascii_alphanumeric());
    if stripped_tail.len() != compact.len()
        && cjk_char_count(stripped_tail) >= 2
        && !is_cjk_stopword(stripped_tail)
    {
        out.insert(stripped_tail.to_string());
    }
    // Strip common leading/trailing series wrappers when a specific stem remains.
    let mut base = stripped_tail;
    for prefix in ["超级", "超級"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            if cjk_char_count(rest) >= 3 && !is_cjk_stopword(rest) {
                out.insert(rest.to_string());
                base = rest;
            }
        }
    }
    for suffix in ["传说", "傳說", "兄弟", "物语", "物語", "携带版", "攜帶版"] {
        if let Some(rest) = base.strip_suffix(suffix) {
            if cjk_char_count(rest) >= 2 && !is_cjk_stopword(rest) {
                out.insert(rest.to_string());
            }
        }
    }
    // Split on CJK structural particles (`之`, `的`, `与`, `和`, `の`) so regional translation
    // differences like `超时空之轮` vs `超时空之钥` or `星之卡比` vs `卡比的梦幻之地` still hit.
    for part in segment.split(|c| matches!(c, '之' | '的' | '与' | '與' | '和' | 'の')) {
        let p = normalize_match_key(part);
        let p_trim = p.trim_end_matches(|c: char| c.is_ascii_alphanumeric());
        let p_cjk = cjk_char_count(p_trim);
        if p_cjk >= 2 && !is_cjk_stopword(p_trim) {
            out.insert(p_trim.to_string());
        }
    }
}

/// Extracts normalized lowercase search tokens from an app's ID and multilingual titles
/// for filename-first `.zip` candidate selection.
pub fn extract_name_tokens(
    app_id: &str,
    name: &str,
    names: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let all_titles = std::iter::once(name).chain(names.values().map(String::as_str));

    for title in all_titles {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            continue;
        }
        let full_compact = normalize_match_key(trimmed);
        let full_cjk = cjk_char_count(&full_compact);
        if full_cjk >= 2 && !is_cjk_stopword(&full_compact) {
            out.insert(full_compact.clone());
        } else if full_cjk == 0 && full_compact.len() >= 5 && !is_en_stopword(&full_compact) {
            out.insert(full_compact.clone());
        }

        for piece in trimmed.split(|c: char| {
            matches!(
                c,
                ':' | '：'
                    | '-'
                    | '—'
                    | '–'
                    | '/'
                    | '|'
                    | '('
                    | ')'
                    | '（'
                    | '）'
                    | '['
                    | ']'
                    | '【'
                    | '】'
                    | '·'
                    | '・'
                    | '.'
                    | '!'
                    | '?'
                    | ','
                    | '，'
                    | ' '
                    | '\t'
                    | '_'
            )
        }) {
            let p = piece.trim();
            if p.is_empty() {
                continue;
            }
            if cjk_char_count(p) >= 2 {
                push_cjk_variants(p, &mut out);
            } else {
                // Handle possessive ASCII tokens like `Bonk's` -> `bonk`, `Kirby's` -> `kirby`.
                let unposs = p
                    .strip_suffix("'s")
                    .or_else(|| p.strip_suffix("’s"))
                    .or_else(|| p.strip_suffix("'S"))
                    .or_else(|| p.strip_suffix("’S"))
                    .unwrap_or(p);
                let word = normalize_match_key(unposs);
                // A leading number can be the entire game name (e.g. "1943: …").
                // Avoid adding bare sequel numbers and trailing release years.
                let numeric_title = p.len() >= 4
                    && p.bytes().all(|b| b.is_ascii_digit())
                    && trimmed.starts_with(p);
                if word.len() >= 4
                    && (numeric_title || !word.bytes().all(|b| b.is_ascii_digit()))
                    && !is_en_stopword(&word)
                {
                    out.insert(word);
                }
            }
        }
    }

    // Fallback to app_id slug words when no title yielded any token.
    if out.is_empty() {
        let slug = app_id.rsplit('.').next().unwrap_or(app_id);
        for part in slug.split(|c| c == '-' || c == '_') {
            let word = normalize_match_key(part);
            if word.len() >= 4
                && !word.bytes().all(|b| b.is_ascii_digit())
                && !is_en_stopword(&word)
            {
                out.insert(word);
            }
        }
    }

    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_globally_rarest_anchor_over_shared_data_win() {
        let mk = |app: &str, rare: &str| RuleSource {
            app_id: app.into(),
            asset_name: "gamedata".into(),
            kind: AssetKind::Dir,
            rule_index: 0,
            rule: DetectRule {
                files: vec!["data.win".into(), rare.into()],
                ..DetectRule::default()
            },
        };
        let tree = CompiledRuleTree::compile(vec![
            mk("io.gizlet.g1", "unique_alpha.pak"),
            mk("io.gizlet.g2", "sub/unique_beta.bin"),
            mk("io.gizlet.g3", "unique_gamma.ogg"),
        ]);
        let keys = tree.anchor_keys();
        assert!(!keys.contains(&"data.win"), "common filename data.win must NOT be chosen as anchor: {keys:?}");
        assert_eq!(keys, vec!["unique_alpha.pak", "unique_beta.bin", "unique_gamma.ogg"]);
    }

    #[test]
    fn filename_hints_keep_alternate_titles_without_matching_isolated_numbers() {
        let names = BTreeMap::from([
            ("zh-CN".into(), "宝可梦：蓝".into()),
            ("zh".into(), "口袋妖怪 蓝".into()),
        ]);
        let tokens = extract_name_tokens("game.blue", "Pokémon Blue", &names);
        let ac = AhoCorasickTrie::build(&tokens);
        for stem in ["口袋妖怪-蓝(汉化版)", "宝可梦蓝", "Pokemon Blue", "Poke\u{301}mon Blue"] {
            assert!(ac.matches_any(normalize_match_key(stem).as_bytes()), "{stem}");
        }
        assert!(!ac.matches_any(normalize_match_key("蓝天").as_bytes()));
        let tokens = extract_name_tokens("game.sports", "Soccer 2024", &BTreeMap::new());
        assert!(!tokens.iter().any(|t| t == "2024"));
        let tokens = extract_name_tokens("game.race", "12: Racing", &BTreeMap::new());
        assert!(!tokens.iter().any(|t| t == "12"));
    }

    #[test]
    fn multilingual_name_tokens_match_all_real_tb_cn_64g_zip_filenames() {
        let cases: &[(&str, &str, &str, &str)] = &[
            ("io.gizlet.nes.1943", "1943: The Battle of Midway", "1943 中途岛海战", "1943"),
            ("io.gizlet.gb.bubble-bobble", "Bubble Bobble", "泡泡龙（经典平台版）", "泡泡龙"),
            ("game.puzzle", "Puzzle", "方块【复刻】", "方块"),
            ("io.gizlet.s.contra", "Contra", "魂斗罗", "魂斗罗[简]"),
            ("io.gizlet.s.tetris", "Tetris", "俄罗斯方块", "俄罗斯方块 (世界) (修订版 A)"),
            ("io.gizlet.s.kirby-dream-land-2", "Kirby's Dream Land 2", "星之卡比 2", "卡比的梦幻之地 2 (美版)"),
            ("io.gizlet.s.zelda-links-awakening-dx", "The Legend of Zelda: Link's Awakening DX", "塞尔达传说：梦见岛 DX", "塞尔达传说 - 梦见岛 (简)"),
            ("io.gizlet.s.zelda-a-link-to-the-past", "The Legend of Zelda: A Link to the Past", "塞尔达传说：众神的三角力量", "塞尔达传说-众神的三角力量[简]"),
            ("io.gizlet.s.zelda-the-minish-cap", "The Legend of Zelda: The Minish Cap", "塞尔达传说：缩小帽", "塞尔达传说 缩小帽"),
            ("io.gizlet.s.super-metroid", "Super Metroid", "超级银河战士", "超级银河战士[简]"),
            ("io.gizlet.s.metroid-fusion", "Metroid Fusion", "银河战士：融合", "银河战士1 融合"),
            ("io.gizlet.s.castlevania-aria-of-sorrow", "Castlevania: Aria of Sorrow", "恶魔城：晓月圆舞曲", "恶魔城3 晓月圆舞曲"),
            ("io.gizlet.s.chrono-trigger", "Chrono Trigger", "超时空之轮", "超时空之钥[简]"),
            ("io.gizlet.s.bonks-adventure", "Bonk's Adventure", "PC 原人", "PC原人1"),
            ("io.gizlet.s.bomberman-94", "Bomberman '94", "炸弹人 94", "炸弹人94"),
        ];
        for &(id, en, zh, zip_stem) in cases {
            let mut names = BTreeMap::new();
            names.insert("zh-CN".into(), zh.into());
            let tokens = extract_name_tokens(id, en, &names);
            let ac = AhoCorasickTrie::build(&tokens);
            let norm = normalize_match_key(zip_stem);
            assert!(
                ac.matches_any(norm.as_bytes()),
                "{id} tokens {tokens:?} failed to match normalized zip stem {norm:?}"
            );
            assert!(
                !ac.matches_any(normalize_match_key("完全无关的游戏999").as_bytes()),
                "{id} tokens {tokens:?} falsely matched unrelated filename"
            );
        }
    }
}
