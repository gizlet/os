//! Compiled in-memory rule dispatch tree (`CompiledRuleTree`) for O(1) ROM/file
//! routing, single-pass Aho-Corasick scanning, rarest-anchor directory matching,
//! and transparent `.zip` single-ROM inspection.

use super::aho_corasick::AhoCorasickTrie;
use super::zip_inspect::{self, ZipEntryInfo, MAX_ZIP_ROM_BYTES};
use super::{is_forbidden_dir_name, is_forbidden_path, is_home_root, IndexMatch};
use crate::apps::{self, open_nofollow, AssetKind, DetectCheck, DetectRule};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Live scan progress snapshot reported during [`CompiledRuleTree::scan_root_with_control`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanProgress {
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
    /// Compiles flattened rules into extension buckets, O(1) offset/hash tables,
    /// Aho-Corasick multi-pattern tries, and rarest-anchor directory indices.
    pub fn compile(rules: Vec<RuleSource>) -> Self {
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

        Self { rules, file_buckets, dir_index }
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

    fn inspect_regular_file(
        &self,
        path: &Path,
        bucket: &FileBucket,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) {
        let Ok(mut file) = open_nofollow(path) else { return };
        let Ok(meta) = file.metadata() else { return };
        if !meta.file_type().is_file() || meta.len() == 0 {
            return;
        }
        let mut reader = LazyFileReader::new(path, &mut file, meta.len());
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
        let Ok(mut file) = open_nofollow(path) else { return };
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
        let Ok(mut f) = open_nofollow(path) else { return false };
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
            } else if let Ok(mut f) = open_nofollow(path) {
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
}
