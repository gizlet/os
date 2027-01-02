//! Compiled in-memory rule dispatch tree (`CompiledRuleTree`) for O(1) ROM/file
//! routing, single-open `FileProbe` inspection, cost-ordered inverted indices
//! (offset tables, `zip_entries` rarest-anchor index, exact-size SHA-256,
//! single-pass Aho-Corasick), rarest-anchor directory matching, and transparent
//! `.zip` single-ROM inspection.

use super::aho_corasick::AhoCorasickTrie;
use super::file_index::{is_safe_relative_path, VolumeFileIndex};
use super::zip_inspect::{self, ZipEntryInfo, MAX_ZIP_ROM_BYTES};
use super::{is_forbidden_dir_name, is_forbidden_path, is_home_root, IndexMatch};
use crate::apps::{self, AssetKind, DetectCheck, DetectRule};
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
    /// Build/refresh the per-UUID filename index, then locate candidates using
    /// O(1) bounded checks and per-bucket filename matching before opening files
    /// or `.zip` archives (default).
    #[default]
    Fast,
    /// Build/refresh the per-UUID filename index, then inspect every matching
    /// file and `.zip` archive (including renamed/numerically named ROMs and
    /// unbounded full-file SHA-256 rules).
    Deep,
    /// Skip directory traversal and reuse the cached per-UUID filename index on disk,
    /// running fast matching against the current rules & installed apps.
    Rematch,
}

/// Live scan progress snapshot reported during file indexing and rule matching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub phase: ScanPhase,
    pub current_dir: String,
    pub dirs_visited: usize,
    pub files_visited: usize,
    /// Indexed entries evaluated so far during [`ScanPhase::Matching`].
    pub files_checked: usize,
    /// Total indexed entries to evaluate during [`ScanPhase::Matching`].
    pub files_total: usize,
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
/// Directories with more than this many direct files use per-bucket filename-first
/// candidate filtering for bare files in `Fast` / `Rematch` mode to avoid FAT32
/// $O(N^2)$ `vfat_lookup` scans inside multi-thousand-file flat folders.
const MEGA_DIR_FILE_THRESHOLD: usize = 256;
/// Maximum prefix bytes read into the shared head buffer (64 KiB).
const HEAD_BUF_LEN: usize = 65_536;
/// Maximum file size eligible for full-file SHA-256 matching (64 MiB).
const MAX_SHA256_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum file size eligible for BIOS-directory unbounded SHA-256 probing in Fast mode (2 MiB).
const MAX_FAST_BIOS_SHA256_BYTES: u64 = 2 * 1024 * 1024;

/// Flattened input rule compiled into [`CompiledRuleTree`].
#[derive(Clone, Debug)]
pub struct RuleSource {
    pub app_id: String,
    pub asset_name: String,
    pub kind: AssetKind,
    pub rule_index: usize,
    pub rule: DetectRule,
    /// Optional target mount path (e.g. `rom/kof98.zip`, `bios/awbios.zip`) whose
    /// non-generic basename stem serves as an exact-match filename hint for this slot.
    pub mount: String,
}

#[derive(Debug)]
struct OffsetTable {
    offset: u64,
    len: usize,
    by_bytes: HashMap<Vec<u8>, Vec<usize>>,
}

/// O(1) exact byte-size set combined with coalesced bounded `(min, max)` intervals.
#[derive(Debug, Default)]
struct SizeFilter {
    exact_sizes: HashSet<u64>,
    ranges: Vec<(u64, u64)>,
}

impl SizeFilter {
    fn allows(&self, size: u64) -> bool {
        self.exact_sizes.contains(&size)
            || self.ranges.iter().any(|&(min, max)| size >= min && size <= max)
    }
}

#[derive(Default)]
struct SizeFilterBuilder {
    exact_sizes: HashSet<u64>,
    ranges: Vec<(u64, u64)>,
    unbounded: bool,
}

impl SizeFilterBuilder {
    fn record(&mut self, exact: Option<u64>, range: Option<(u64, u64)>) {
        if let Some(sz) = exact {
            self.exact_sizes.insert(sz);
        } else if let Some((min, max)) = range {
            self.ranges.push((min, max));
        } else {
            self.unbounded = true;
        }
    }

    fn finish(mut self) -> Option<SizeFilter> {
        if self.unbounded || (self.exact_sizes.is_empty() && self.ranges.is_empty()) {
            return None;
        }
        if self.ranges.len() > 1 {
            self.ranges.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.ranges.len());
            for (min, max) in self.ranges {
                if let Some(last) = merged.last_mut() {
                    if min <= last.1.saturating_add(1) {
                        last.1 = last.1.max(max);
                        continue;
                    }
                }
                merged.push((min, max));
            }
            self.ranges = merged;
        }
        Some(SizeFilter {
            exact_sizes: self.exact_sizes,
            ranges: self.ranges,
        })
    }
}

/// Rarest-entry inverted index for `zip_entries` rules inside a [`FileBucket`].
#[derive(Debug, Default)]
struct ZipEntriesIndex {
    /// Normalized lowercase entry path -> rule_refs anchored on that rarest entry.
    by_anchor: HashMap<String, Vec<usize>>,
    /// Union size bounds across all indexed `zip_entries` rules.
    size_filter: Option<SizeFilter>,
}

impl ZipEntriesIndex {
    fn is_empty(&self) -> bool {
        self.by_anchor.is_empty()
    }

    fn allows_size(&self, size: u64) -> bool {
        self.size_filter.as_ref().is_none_or(|f| f.allows(size))
    }
}

/// Scoped filename pre-filter combining three tiers:
/// 1. O(1) exact normalized stems (arcade MAME shortnames, BIOS filenames, short titles),
/// 2. O(1) word-boundary tokens for short ASCII (<= 4 chars) and all-digit tokens
///    (prevents `"tom"` matching `"CustomHomebrew"` or `"120"` matching `"000120"`),
/// 3. Single-pass Aho-Corasick substring trie for distinctive tokens (>= 5-char non-digit
///    ASCII and CJK) evaluated on the tag-stripped stem (prevents `"Pictionary (USA)"`
///    concatenating across tags into `"pictionaryusa"` and hitting `"ryu"`).
#[derive(Debug, Default)]
struct NameMatcher {
    exact_stems: HashSet<String>,
    word_tokens: HashSet<String>,
    substring_ac: AhoCorasickTrie,
}

impl NameMatcher {
    fn build(exact_stems: HashSet<String>, tokens: BTreeSet<String>) -> Self {
        let mut word_tokens = HashSet::new();
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        for tok in tokens {
            if tok.is_empty() {
                continue;
            }
            let is_short_or_numeric_ascii =
                tok.is_ascii() && (tok.len() <= 4 || tok.bytes().all(|b| b.is_ascii_digit()));
            if is_short_or_numeric_ascii {
                word_tokens.insert(tok);
            } else {
                patterns.push(tok.into_bytes());
            }
        }
        let substring_ac = AhoCorasickTrie::build(&patterns);
        Self { exact_stems, word_tokens, substring_ac }
    }

    fn matches(&self, raw_stem: &str, normalized_stem: &str) -> bool {
        if normalized_stem.is_empty() {
            return false;
        }
        if self.exact_stems.contains(normalized_stem) {
            return true;
        }
        let stripped = strip_bracketed_tags(raw_stem);
        let effective_raw = if stripped.is_empty() { raw_stem } else { stripped.as_str() };
        let effective_norm = if effective_raw.len() == raw_stem.len() {
            std::borrow::Cow::Borrowed(normalized_stem)
        } else {
            let n = normalize_match_key(effective_raw);
            if n.is_empty() {
                std::borrow::Cow::Borrowed(normalized_stem)
            } else {
                std::borrow::Cow::Owned(n)
            }
        };
        if !self.exact_stems.is_empty() && self.exact_stems.contains(effective_norm.as_ref()) {
            return true;
        }
        if !self.word_tokens.is_empty() && stem_matches_any_word(effective_raw, &self.word_tokens) {
            return true;
        }
        self.substring_ac.matches_any(effective_norm.as_bytes())
    }
}

/// Removes parenthesized/bracketed region & dump tags (`(USA)`, `[!]`, `（日版）`, `【汉化】`)
/// anywhere in a filename stem while preserving surrounding words.
fn strip_bracketed_tags(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len());
    let mut depth = 0usize;
    for ch in stem.chars() {
        match ch {
            '(' | '[' | '（' | '【' => {
                if depth == 0 && !out.ends_with(' ') {
                    out.push(' ');
                }
                depth += 1;
            }
            ')' | ']' | '）' | '】' => {
                depth = depth.saturating_sub(1);
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Checks if any delimiter-, CamelCase-, or alpha/digit-bounded word in `stem`
/// appears in `word_tokens` (all lowercase).
fn stem_matches_any_word(stem: &str, word_tokens: &HashSet<String>) -> bool {
    let mut chunk_start = None;
    for (idx, ch) in stem.char_indices() {
        if ch.is_alphanumeric() {
            if chunk_start.is_none() {
                chunk_start = Some(idx);
            }
        } else if let Some(start) = chunk_start.take() {
            if chunk_matches_any_word(&stem[start..idx], word_tokens) {
                return true;
            }
        }
    }
    if let Some(start) = chunk_start {
        if chunk_matches_any_word(&stem[start..], word_tokens) {
            return true;
        }
    }
    false
}

fn chunk_matches_any_word(chunk: &str, word_tokens: &HashSet<String>) -> bool {
    let lower = chunk.to_ascii_lowercase();
    if word_tokens.contains(&lower) {
        return true;
    }
    if !chunk.is_ascii() || chunk.len() <= 2 {
        return false;
    }
    // Split CamelCase (`CustomHomebrew` -> `custom`, `homebrew`) and alpha/digit runs (`mario3` -> `mario`, `3`).
    let bytes = chunk.as_bytes();
    let mut start = 0usize;
    for i in 1..bytes.len() {
        let prev = bytes[i - 1];
        let cur = bytes[i];
        let next = bytes.get(i + 1).copied();
        let camel = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
            || (prev.is_ascii_uppercase()
                && cur.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_lowercase()));
        let alpha_digit = prev.is_ascii_alphabetic() != cur.is_ascii_alphabetic();
        if camel || alpha_digit {
            if i - start >= 2 && word_tokens.contains(&lower[start..i]) {
                return true;
            }
            start = i;
        }
    }
    start > 0 && bytes.len() - start >= 2 && word_tokens.contains(&lower[start..])
}

#[derive(Debug)]
struct FileBucket {
    offset_tables: Vec<OffsetTable>,
    zip_entries_index: ZipEntriesIndex,
    sha256_by_exact_size: HashMap<u64, HashMap<String, Vec<usize>>>,
    /// Unbounded `sha256` rules whose `(app_id, asset_name)` has NO faster O(1) rule.
    sha256_unbounded_primary: HashMap<String, Vec<usize>>,
    /// Unbounded `sha256` rules whose `(app_id, asset_name)` ALREADY has a faster O(1)
    /// rule (e.g. N64/NDS header offset, DOS head_sha256, BIOS zip_entries); skipped in
    /// `Fast`/`Rematch` mode and evaluated only in `Deep` mode.
    sha256_unbounded_redundant: HashMap<String, Vec<usize>>,
    head_sha256_map: HashMap<String, Vec<usize>>,
    head_sha256_size_filter: Option<SizeFilter>,
    head_ac: AhoCorasickTrie,
    /// For each pattern ID in `head_ac`: `(rule_ref, max_head_bytes)`.
    ac_targets: Vec<Vec<(usize, usize)>>,
    fallback_rules: Vec<usize>,
    /// Maximum head buffer size needed by `head_ac` / `offset_tables` (capped at 64 KiB).
    max_head_needed: usize,
    /// Union size filter across ALL rules in this bucket (used when unbounded SHA-256 is enabled).
    all_size_filter: Option<SizeFilter>,
    /// Union size filter across all NON-unbounded-SHA-256 rules in this bucket.
    /// Used in `Fast`/`Rematch` when unbounded SHA-256 is not active for the current file.
    bounded_size_filter: Option<SizeFilter>,
    /// True if this bucket has at least one rule outside unbounded `sha256`.
    has_bounded_rules: bool,
    /// Filename matcher scoped strictly to apps that declare a rule in THIS bucket.
    name_matcher: NameMatcher,
    /// Filename matcher scoped strictly to apps with a `sha256_unbounded_primary` rule in THIS bucket.
    unbounded_sha_matcher: NameMatcher,
    /// True if any `sha256_unbounded_primary` rule in this bucket belongs to a `bios*` slot.
    has_unbounded_bios: bool,
    /// True if any rule in this bucket had zero substring, exact-title, and mount-stem hints.
    has_hintless_rule: bool,
}

impl FileBucket {
    fn size_filter(&self, allow_unbounded_sha: bool) -> Option<&SizeFilter> {
        if allow_unbounded_sha {
            self.all_size_filter.as_ref()
        } else {
            self.bounded_size_filter.as_ref()
        }
    }

    fn allows_size(&self, size: u64, allow_unbounded_sha: bool) -> bool {
        if !allow_unbounded_sha && !self.has_bounded_rules {
            return false;
        }
        self.size_filter(allow_unbounded_sha)
            .is_none_or(|f| f.allows(size))
    }

    fn has_unbounded_sha(&self, include_redundant_sha: bool) -> bool {
        !self.sha256_unbounded_primary.is_empty()
            || (include_redundant_sha && !self.sha256_unbounded_redundant.is_empty())
    }

    fn needs_head_sha(&self, size: u64) -> bool {
        !self.head_sha256_map.is_empty()
            && self
                .head_sha256_size_filter
                .as_ref()
                .is_none_or(|f| f.allows(size))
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

/// Compiled rule dispatch structure built in memory before scanning/matching.
/// Avoids linear `O(files * rules)` evaluation and repeated file opens.
#[derive(Debug)]
pub struct CompiledRuleTree {
    rules: Vec<RuleSource>,
    file_buckets: HashMap<String, FileBucket>,
    /// True when any bucket key contains more than one dot (e.g. `.p8.png`).
    has_multi_dot_ext: bool,
    dir_index: DirRuleIndex,
    /// Filename matcher over non-`.zip` file rules for transparent single-ROM `.zip`
    /// selection in [`ScanMode::Fast`] and [`ScanMode::Rematch`].
    inner_zip_name_matcher: NameMatcher,
    /// True ONLY when compiled without any hints (e.g. [`Self::compile`]), falling back
    /// to inspecting all files/ZIPs even in Fast mode.
    hintless: bool,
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
    /// Compiles flattened rules without filename hints (all files and `.zip` archives remain eligible).
    pub fn compile(rules: Vec<RuleSource>) -> Self {
        Self::compile_with_match_hints(rules, &HashMap::new(), &HashMap::new())
    }

    /// Compiles flattened rules into extension buckets, O(1) offset/zip-entry/hash tables,
    /// Aho-Corasick tries, rarest-anchor directory indices, and per-bucket filename hints.
    pub fn compile_with_hints(
        rules: Vec<RuleSource>,
        name_hints: &HashMap<String, Vec<String>>,
    ) -> Self {
        Self::compile_with_match_hints(rules, name_hints, &HashMap::new())
    }

    /// Like [`Self::compile_with_hints`], also accepting exact-match normalized stem hints
    /// (for short/numeric/stopword-only game titles such as `B.O.B.`, `1942`, `Legend`).
    pub fn compile_with_match_hints(
        rules: Vec<RuleSource>,
        name_hints: &HashMap<String, Vec<String>>,
        exact_hints: &HashMap<String, Vec<String>>,
    ) -> Self {
        #[derive(Default)]
        struct BucketBuilder {
            offset_groups: BTreeMap<(u64, usize), HashMap<Vec<u8>, Vec<usize>>>,
            zip_entries_anchors: HashMap<String, Vec<usize>>,
            zip_entries_size: SizeFilterBuilder,
            sha256_by_exact_size: HashMap<u64, HashMap<String, Vec<usize>>>,
            sha256_unbounded_primary: HashMap<String, Vec<usize>>,
            sha256_unbounded_redundant: HashMap<String, Vec<usize>>,
            head_sha256_map: HashMap<String, Vec<usize>>,
            head_sha256_size: SizeFilterBuilder,
            ac_patterns: HashMap<Vec<u8>, Vec<(usize, usize)>>,
            fallback_rules: Vec<usize>,
            max_head_needed: usize,
            all_size: SizeFilterBuilder,
            bounded_size: SizeFilterBuilder,
            has_bounded_rules: bool,
            name_exact: HashSet<String>,
            name_substrings: BTreeSet<String>,
            unbounded_exact: HashSet<String>,
            unbounded_substrings: BTreeSet<String>,
            has_unbounded_bios: bool,
            has_hintless_rule: bool,
        }

        let hintless = name_hints.is_empty() && exact_hints.is_empty();
        let mut builders: HashMap<String, BucketBuilder> = HashMap::new();
        let mut dir_index = DirRuleIndex::default();

        // Pre-pass 1: count global filename frequencies for dir anchors & zip_entries anchors,
        // and identify `(app_id, asset_name)` slots that already have at least one fast O(1) rule.
        let mut dir_file_freq: HashMap<String, usize> = HashMap::new();
        let mut zip_entry_freq: HashMap<String, usize> = HashMap::new();
        let mut slots_with_fast_rule: HashSet<(&str, &str)> = HashSet::new();

        for src in &rules {
            match src.kind {
                AssetKind::Dir => {
                    for rel in &src.rule.files {
                        let base = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
                        *dir_file_freq.entry(base).or_insert(0) += 1;
                    }
                }
                AssetKind::File => {
                    let exact_size = exact_size_constraint(&src.rule.checks);
                    let has_offset = src
                        .rule
                        .checks
                        .iter()
                        .any(|c| c.offset.is_some() && c.equals.is_some());
                    let has_zip_entries = src
                        .rule
                        .checks
                        .iter()
                        .any(|c| !c.zip_entries.is_empty());
                    let has_head_sha = src
                        .rule
                        .checks
                        .iter()
                        .any(|c| !c.head_sha256.is_empty());
                    let has_contains = src.rule.checks.iter().any(|c| c.contains.is_some());
                    if has_offset
                        || has_zip_entries
                        || has_head_sha
                        || has_contains
                        || (!src.rule.sha256.is_empty() && exact_size.is_some())
                    {
                        slots_with_fast_rule.insert((src.app_id.as_str(), src.asset_name.as_str()));
                    }
                    for c in &src.rule.checks {
                        for ze in &c.zip_entries {
                            *zip_entry_freq
                                .entry(normalize_zip_entry_name(ze))
                                .or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        let mut inner_zip_exact: HashSet<String> = HashSet::new();
        let mut inner_zip_substrings: BTreeSet<String> = BTreeSet::new();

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
                    let first_zip_entries = src
                        .rule
                        .checks
                        .iter()
                        .find(|c| !c.zip_entries.is_empty());
                    let first_head_sha = src
                        .rule
                        .checks
                        .iter()
                        .find(|c| !c.head_sha256.is_empty());
                    let first_contains = src.rule.checks.iter().find_map(|c| {
                        Some((
                            c.contains.as_ref()?,
                            c.head_bytes.unwrap_or(4096).min(HEAD_BUF_LEN as u64) as usize,
                        ))
                    });
                    let mount_stem = extract_mount_stem(&src.mount);
                    let is_bios_slot = src
                        .asset_name
                        .to_ascii_lowercase()
                        .starts_with("bios");

                    let has_non_zip_ext = src
                        .rule
                        .extensions
                        .iter()
                        .any(|e| !e.eq_ignore_ascii_case(".zip"));
                    if has_non_zip_ext {
                        if let Some(tokens) = name_hints.get(&src.app_id) {
                            for tok in tokens {
                                if !tok.is_empty() {
                                    inner_zip_substrings.insert(tok.clone());
                                }
                            }
                        }
                        if let Some(stems) = exact_hints.get(&src.app_id) {
                            for stem in stems {
                                if !stem.is_empty() {
                                    inner_zip_exact.insert(stem.clone());
                                }
                            }
                        }
                        if let Some(ref ms) = mount_stem {
                            inner_zip_exact.insert(ms.clone());
                        }
                    }

                    // Determine primary selector in strict cost order:
                    // 1) Exact-size SHA-256 (0 I/O on size mismatch)
                    // 2) Fixed offset + equals (4..64 B read)
                    // 3) zip_entries rarest-anchor (single 512 B CD parse, handles BIOS + J2ME .jar)
                    // 4) head_sha256 (64 KiB head, size-gated)
                    // 5) contains (single-pass Aho-Corasick over <= 64 KiB head)
                    // 6) Unbounded SHA-256 (split into redundant vs primary)
                    // 7) Fallback (size-only)
                    enum PrimarySelector<'a> {
                        ExactSha256(u64),
                        Offset(u64, &'a crate::apps::StringOrVec),
                        ZipEntries(String),
                        HeadSha256(&'a DetectCheck),
                        Contains(&'a crate::apps::StringOrVec, usize),
                        UnboundedSha256 { redundant: bool },
                        Fallback,
                    }

                    let selector = if !src.rule.sha256.is_empty() && exact_size.is_some() {
                        PrimarySelector::ExactSha256(exact_size.unwrap())
                    } else if let Some((offset, equals)) = first_offset {
                        PrimarySelector::Offset(offset, equals)
                    } else if let Some(zc) = first_zip_entries {
                        let rarest = zc
                            .zip_entries
                            .iter()
                            .map(|z| normalize_zip_entry_name(z))
                            .min_by_key(|norm| {
                                let freq = zip_entry_freq.get(norm).copied().unwrap_or(usize::MAX);
                                (freq, std::cmp::Reverse(norm.len()), norm.clone())
                            })
                            .unwrap_or_default();
                        PrimarySelector::ZipEntries(rarest)
                    } else if let Some(hc) = first_head_sha {
                        PrimarySelector::HeadSha256(hc)
                    } else if let Some((contains, head_bytes)) = first_contains {
                        PrimarySelector::Contains(contains, head_bytes)
                    } else if !src.rule.sha256.is_empty() {
                        let redundant = slots_with_fast_rule
                            .contains(&(src.app_id.as_str(), src.asset_name.as_str()));
                        PrimarySelector::UnboundedSha256 { redundant }
                    } else {
                        PrimarySelector::Fallback
                    };

                    for ext in &src.rule.extensions {
                        let ext_lower = ext.to_ascii_lowercase();
                        let b = builders.entry(ext_lower).or_default();
                        b.all_size.record(exact_size, rule_size_range);

                        // Populate per-bucket filename matcher.
                        let mut rule_has_hint = false;
                        if let Some(tokens) = name_hints.get(&src.app_id) {
                            for tok in tokens {
                                if !tok.is_empty() {
                                    b.name_substrings.insert(tok.clone());
                                    rule_has_hint = true;
                                }
                            }
                        }
                        if let Some(stems) = exact_hints.get(&src.app_id) {
                            for stem in stems {
                                if !stem.is_empty() {
                                    b.name_exact.insert(stem.clone());
                                    rule_has_hint = true;
                                }
                            }
                        }
                        if let Some(ref ms) = mount_stem {
                            b.name_exact.insert(ms.clone());
                            rule_has_hint = true;
                        }
                        if !rule_has_hint {
                            b.has_hintless_rule = true;
                        }

                        // Track max head needed for fast in-memory slice serving.
                        for c in &src.rule.checks {
                            if c.contains.is_some() {
                                let hb = c.head_bytes.unwrap_or(4096).min(HEAD_BUF_LEN as u64) as usize;
                                b.max_head_needed = b.max_head_needed.max(hb);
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

                        match &selector {
                            PrimarySelector::ExactSha256(sz) => {
                                b.has_bounded_rules = true;
                                b.bounded_size.record(exact_size, rule_size_range);
                                let by_hash = b.sha256_by_exact_size.entry(*sz).or_default();
                                for h in &src.rule.sha256 {
                                    by_hash.entry(h.to_ascii_lowercase()).or_default().push(rule_ref);
                                }
                            }
                            PrimarySelector::Offset(offset, equals) => {
                                b.has_bounded_rules = true;
                                b.bounded_size.record(exact_size, rule_size_range);
                                for lit in &equals.0 {
                                    let bytes = lit.as_bytes().to_vec();
                                    b.offset_groups
                                        .entry((*offset, bytes.len()))
                                        .or_default()
                                        .entry(bytes)
                                        .or_default()
                                        .push(rule_ref);
                                }
                            }
                            PrimarySelector::ZipEntries(anchor) => {
                                b.has_bounded_rules = true;
                                b.bounded_size.record(exact_size, rule_size_range);
                                b.zip_entries_size.record(exact_size, rule_size_range);
                                b.zip_entries_anchors
                                    .entry(anchor.clone())
                                    .or_default()
                                    .push(rule_ref);
                            }
                            PrimarySelector::HeadSha256(check) => {
                                b.has_bounded_rules = true;
                                b.bounded_size.record(exact_size, rule_size_range);
                                b.head_sha256_size.record(exact_size, rule_size_range);
                                for h in &check.head_sha256 {
                                    b.head_sha256_map
                                        .entry(h.to_ascii_lowercase())
                                        .or_default()
                                        .push(rule_ref);
                                }
                            }
                            PrimarySelector::Contains(contains, head_bytes) => {
                                b.has_bounded_rules = true;
                                b.bounded_size.record(exact_size, rule_size_range);
                                for lit in &contains.0 {
                                    b.ac_patterns
                                        .entry(lit.as_bytes().to_vec())
                                        .or_default()
                                        .push((rule_ref, *head_bytes));
                                }
                            }
                            PrimarySelector::UnboundedSha256 { redundant } => {
                                if *redundant {
                                    for h in &src.rule.sha256 {
                                        b.sha256_unbounded_redundant
                                            .entry(h.to_ascii_lowercase())
                                            .or_default()
                                            .push(rule_ref);
                                    }
                                } else {
                                    for h in &src.rule.sha256 {
                                        b.sha256_unbounded_primary
                                            .entry(h.to_ascii_lowercase())
                                            .or_default()
                                            .push(rule_ref);
                                    }
                                    if is_bios_slot {
                                        b.has_unbounded_bios = true;
                                    }
                                    if let Some(tokens) = name_hints.get(&src.app_id) {
                                        for tok in tokens {
                                            if !tok.is_empty() {
                                                b.unbounded_substrings.insert(tok.clone());
                                            }
                                        }
                                    }
                                    if let Some(stems) = exact_hints.get(&src.app_id) {
                                        for stem in stems {
                                            if !stem.is_empty() {
                                                b.unbounded_exact.insert(stem.clone());
                                            }
                                        }
                                    }
                                    if let Some(ref ms) = mount_stem {
                                        b.unbounded_exact.insert(ms.clone());
                                    }
                                }
                            }
                            PrimarySelector::Fallback => {
                                b.has_bounded_rules = true;
                                b.bounded_size.record(exact_size, rule_size_range);
                                b.fallback_rules.push(rule_ref);
                            }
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
                        let freq = dir_file_freq.get(&base).copied().unwrap_or(usize::MAX);
                        (
                            freq,
                            std::cmp::Reverse(rel.matches('/').count()),
                            std::cmp::Reverse(base.len()),
                            base,
                        )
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
        let mut has_multi_dot_ext = false;
        for (ext, b) in builders {
            if ext.bytes().filter(|&ch| ch == b'.').count() > 1 {
                has_multi_dot_ext = true;
            }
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
            let zip_entries_index = ZipEntriesIndex {
                by_anchor: b.zip_entries_anchors,
                size_filter: b.zip_entries_size.finish(),
            };
            let name_matcher = NameMatcher::build(b.name_exact, b.name_substrings);
            let unbounded_sha_matcher =
                NameMatcher::build(b.unbounded_exact, b.unbounded_substrings);

            file_buckets.insert(
                ext,
                FileBucket {
                    offset_tables,
                    zip_entries_index,
                    sha256_by_exact_size: b.sha256_by_exact_size,
                    sha256_unbounded_primary: b.sha256_unbounded_primary,
                    sha256_unbounded_redundant: b.sha256_unbounded_redundant,
                    head_sha256_map: b.head_sha256_map,
                    head_sha256_size_filter: b.head_sha256_size.finish(),
                    head_ac,
                    ac_targets,
                    fallback_rules: b.fallback_rules,
                    max_head_needed: b.max_head_needed,
                    all_size_filter: b.all_size.finish(),
                    bounded_size_filter: b.bounded_size.finish(),
                    has_bounded_rules: b.has_bounded_rules,
                    name_matcher,
                    unbounded_sha_matcher,
                    has_unbounded_bios: b.has_unbounded_bios,
                    has_hintless_rule: b.has_hintless_rule,
                },
            );
        }

        let inner_zip_name_matcher = NameMatcher::build(inner_zip_exact, inner_zip_substrings);

        Self {
            rules,
            file_buckets,
            has_multi_dot_ext,
            dir_index,
            inner_zip_name_matcher,
            hintless,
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

    fn buckets_for_filename(&self, basename: &str) -> Vec<(&str, &FileBucket, usize)> {
        let mut out = Vec::with_capacity(2);
        if self.has_multi_dot_ext {
            if let Some(two) = file_two_dot_ext_lower(basename) {
                if let Some((k, b)) = self.file_buckets.get_key_value(&two) {
                    out.push((k.as_str(), b, two.len()));
                }
            }
        }
        if let Some(one) = file_ext_lower(basename) {
            if let Some((k, b)) = self.file_buckets.get_key_value(&one) {
                if !out.iter().any(|(existing, _, _)| *existing == k.as_str()) {
                    out.push((k.as_str(), b, one.len()));
                }
            }
        }
        out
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
        let inspect_any_zip = self.file_buckets.keys().any(|k| k != ".zip");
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
                files_checked: stats.files_visited,
                files_total: 0,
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
                    let is_zip = file_ext_lower(&name_lossy).as_deref() == Some(".zip");
                    if is_zip {
                        let zip_bucket = self.file_buckets.get(".zip");
                        if zip_bucket.is_some() || inspect_any_zip {
                            if cancel.load(Ordering::Acquire) {
                                return Err(ScanRunError::Cancelled);
                            }
                            if let Some((mut file, len)) = open_regular_nofollow(&path) {
                                stats.zips_inspected += 1;
                                self.inspect_zip_unified(
                                    &path,
                                    &mut file,
                                    len,
                                    zip_bucket,
                                    inspect_any_zip,
                                    ScanMode::Deep,
                                    true,
                                    true,
                                    None,
                                    cancel,
                                    &mut matches,
                                    &mut stats,
                                )?;
                            }
                        }
                    } else {
                        let matched_buckets = self.buckets_for_filename(&name_lossy);
                        if !matched_buckets.is_empty() {
                            if cancel.load(Ordering::Acquire) {
                                return Err(ScanRunError::Cancelled);
                            }
                            if let Some((mut file, len)) = open_regular_nofollow(&path) {
                                let mut probe = FileProbe::new(&mut file, len);
                                for &(_, bucket, _) in &matched_buckets {
                                    self.match_bucket_and_record(
                                        &path,
                                        bucket,
                                        &mut probe,
                                        true,
                                        true,
                                        cancel,
                                        &mut matches,
                                        &mut stats,
                                    )?;
                                }
                            }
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
                    hash_verified: src.rule.has_hash_check(),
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
    /// - Reuses opened parent directory descriptors (`openat(..., O_NOFOLLOW)`) across
    ///   consecutive files in the same directory.
    /// - Opens each candidate file or `.zip` archive at most once (`FileProbe`) and parses
    ///   each `.zip` central directory at most once across outer `.zip` rules (`zip_entries`,
    ///   `head_sha256`, `sha256`) and inner single-ROM rules.
    /// - Uses per-bucket filename filtering inside giant flat folders (`> 256` files) and
    ///   for `.zip` single-ROM archives in `Fast` / `Rematch` mode while always revalidating
    ///   `known_zip_rel_paths`.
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

        let total_files = file_index.files.len();
        let mut matches: BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>> = BTreeMap::new();
        let mut stats = RootScanStats {
            dirs_visited: file_index.dirs_count,
            files_visited: total_files,
            zips_inspected: 0,
            matches_found: 0,
        };
        let mut dir_candidates: BTreeSet<(PathBuf, usize)> = BTreeSet::new();
        let mut seen_dirs: HashSet<&str> = HashSet::new();
        let inspect_any_zip = self.file_buckets.keys().any(|k| k != ".zip");
        let inspect_all_files = mode == ScanMode::Deep || self.hintless;

        // Pre-count direct files per parent directory (pure in-memory pass, <2ms for 50k files)
        // so giant flat FAT32 directories (>256 files) apply per-bucket filename-first filtering
        // before `stat`/`openat` in `Fast`/`Rematch` mode.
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
                    checked: usize,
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
                files_checked: checked.min(total_files),
                files_total: total_files,
                zips_inspected: stats.zips_inspected,
                matches_found: stats.matches_found,
            });
        };

        emit(&root_label, 0, &stats, &mut last_report, true, on_progress);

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

        let mut dir_cache = DirFdCache::new(&canonical_root);

        for (idx, entry) in file_index.files.iter().enumerate() {
            if idx & 63 == 0 {
                if cancel.load(Ordering::Acquire) {
                    return Err(ScanRunError::Cancelled);
                }
                let parent_rel = entry.p.rsplit_once('/').map_or("", |(dir, _)| dir);
                emit(parent_rel, idx, &stats, &mut last_report, false, on_progress);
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

            // 3) Single-file ROM rules (unified single-open `FileProbe` with cached parent dir fd).
            let prev_matches = stats.matches_found;
            let single_ext = file_ext_lower(basename);
            let is_zip = single_ext.as_deref() == Some(".zip");

            if is_zip {
                let zip_bucket = self.file_buckets.get(".zip");
                if zip_bucket.is_some() || inspect_any_zip {
                    let is_known = known_zip_rel_paths.contains(entry.p.as_str());
                    let stem = &basename[..basename.len().saturating_sub(4)];
                    let stem_norm = normalize_match_key(stem);
                    let bios_path_hint = is_bios_hint_path(parent_rel, &base_lower);

                    // In Fast/Rematch mode, opening a `.zip` always requires a filename/mount
                    // hint, a BIOS directory hint, or a previously-matched path (unless this
                    // bucket contains a hintless rule). This avoids opening thousands of
                    // unrelated console `.zip`s in small (< 256 file) folders on slow FAT32 SDs.
                    let want_outer_zip = zip_bucket.is_some_and(|zb| {
                        inspect_all_files
                            || is_known
                            || zb.has_hintless_rule
                            || zb.name_matcher.matches(stem, &stem_norm)
                            || ((zb.has_unbounded_bios || !zb.zip_entries_index.is_empty())
                                && bios_path_hint)
                    });
                    let want_inner_zip = inspect_any_zip
                        && (inspect_all_files
                            || is_known
                            || self.inner_zip_name_matcher.matches(stem, &stem_norm));

                    if want_outer_zip || want_inner_zip {
                        if cancel.load(Ordering::Acquire) {
                            return Err(ScanRunError::Cancelled);
                        }
                        let outer_unbounded = zip_bucket.is_some_and(|zb| {
                            inspect_all_files
                                || is_known
                                || zb.unbounded_sha_matcher.matches(stem, &stem_norm)
                                || (zb.has_unbounded_bios && bios_path_hint)
                        });
                        if let Some((mut file, len)) = dir_cache.open_regular(parent_rel, basename)
                        {
                            stats.zips_inspected += 1;
                            let full_path = entry_full
                                .unwrap_or_else(|| canonical_root.join(&entry.p));
                            self.inspect_zip_unified(
                                &full_path,
                                &mut file,
                                len,
                                want_outer_zip.then_some(zip_bucket).flatten(),
                                want_inner_zip,
                                mode,
                                is_known,
                                outer_unbounded,
                                (!inspect_all_files && !is_known).then_some((stem, stem_norm.as_str())),
                                cancel,
                                &mut matches,
                                &mut stats,
                            )?;
                        }
                        emit(
                            parent_rel,
                            idx + 1,
                            &stats,
                            &mut last_report,
                            stats.matches_found != prev_matches,
                            on_progress,
                        );
                    }
                }
            } else if single_ext.is_some() {
                let matched_buckets = self.buckets_for_filename(basename);
                if !matched_buckets.is_empty() {
                    let is_known = known_zip_rel_paths.contains(entry.p.as_str());
                    let in_mega_dir = !inspect_all_files
                        && dir_file_counts.get(parent_rel).copied().unwrap_or(0)
                            > MEGA_DIR_FILE_THRESHOLD;
                    let bios_path_hint = is_bios_hint_path(parent_rel, &base_lower);

                    // Evaluate which buckets actually need this file (in pure RAM first).
                    let mut active: Vec<(&FileBucket, bool, usize)> =
                        Vec::with_capacity(matched_buckets.len());
                    for &(_, bucket, ext_len) in &matched_buckets {
                        let stem = &basename[..basename.len().saturating_sub(ext_len)];
                        let stem_norm = normalize_match_key(stem);
                        let name_ok = !in_mega_dir
                            || is_known
                            || bucket.name_matcher.matches(stem, &stem_norm)
                            || (bucket.has_unbounded_bios && bios_path_hint);
                        if !name_ok {
                            continue;
                        }
                        let allow_unbounded = inspect_all_files
                            || is_known
                            || bucket.unbounded_sha_matcher.matches(stem, &stem_norm)
                            || (bucket.has_unbounded_bios && bios_path_hint);
                        if !allow_unbounded && !bucket.has_bounded_rules {
                            continue;
                        }
                        if entry.s > 0 && !bucket.allows_size(entry.s, allow_unbounded) {
                            continue;
                        }
                        active.push((bucket, allow_unbounded, ext_len));
                    }

                    if !active.is_empty() {
                        if cancel.load(Ordering::Acquire) {
                            return Err(ScanRunError::Cancelled);
                        }
                        // If every active bucket has an O(1) size filter and `entry.s == 0`,
                        // check `fstatat` on the cached dir_fd BEFORE opening the file.
                        let all_size_filtered = entry.s == 0
                            && active
                                .iter()
                                .all(|&(b, unb, _)| b.size_filter(unb).is_some());
                        let should_open = if all_size_filtered {
                            dir_cache
                                .stat_regular(parent_rel, basename)
                                .is_some_and(|len| {
                                    len > 0
                                        && active
                                            .iter()
                                            .any(|&(b, unb, _)| b.allows_size(len, unb))
                                })
                        } else {
                            true
                        };
                        if should_open {
                            if let Some((mut file, len)) =
                                dir_cache.open_regular(parent_rel, basename)
                            {
                                let full_path = entry_full
                                    .unwrap_or_else(|| canonical_root.join(&entry.p));
                                let mut probe = FileProbe::new(&mut file, len);
                                for (bucket, allow_unbounded, ext_len) in active {
                                    // For BIOS-hint-only unbounded probes in Fast mode, cap at 2 MiB
                                    // so multi-hundred-MiB PSX disc `.bin`s never get hashed.
                                    let effective_unbounded = if allow_unbounded
                                        && !inspect_all_files
                                        && !is_known
                                        && bucket.has_unbounded_bios
                                        && bios_path_hint
                                        && len > MAX_FAST_BIOS_SHA256_BYTES
                                    {
                                        let stem =
                                            &basename[..basename.len().saturating_sub(ext_len)];
                                        let stem_norm = normalize_match_key(stem);
                                        bucket.unbounded_sha_matcher.matches(stem, &stem_norm)
                                    } else {
                                        allow_unbounded
                                    };
                                    self.match_bucket_and_record(
                                        &full_path,
                                        bucket,
                                        &mut probe,
                                        mode == ScanMode::Deep || is_known,
                                        effective_unbounded,
                                        cancel,
                                        &mut matches,
                                        &mut stats,
                                    )?;
                                }
                            }
                            emit(
                                parent_rel,
                                idx + 1,
                                &stats,
                                &mut last_report,
                                stats.matches_found != prev_matches,
                                on_progress,
                            );
                        }
                    }
                }
            }
            if stats.matches_found != prev_matches {
                emit(parent_rel, idx + 1, &stats, &mut last_report, true, on_progress);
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
                    hash_verified: src.rule.has_hash_check(),
                };
                if record_match(&mut matches, &src.app_id, &src.asset_name, entry) {
                    stats.matches_found += 1;
                    let rel = cand_dir
                        .strip_prefix(&canonical_root)
                        .ok()
                        .map(|r| r.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    emit(&rel, total_files, &stats, &mut last_report, true, on_progress);
                }
            }
        }

        emit(&root_label, total_files, &stats, &mut last_report, true, on_progress);
        Ok((matches, stats))
    }

    /// Evaluates an already-opened `.zip` archive in a single pass, parsing its central
    /// directory at most once and sharing it between inner single-ROM console rules and
    /// outer `.zip` bucket rules (arcade ROMs, BIOS `zip_entries`, DOS/NAOMI).
    #[allow(clippy::too_many_arguments)]
    fn inspect_zip_unified(
        &self,
        path: &Path,
        file: &mut File,
        len: u64,
        outer_bucket: Option<&FileBucket>,
        inspect_inner: bool,
        mode: ScanMode,
        is_known: bool,
        outer_allow_unbounded_sha: bool,
        fast_outer_stem: Option<(&str, &str)>,
        cancel: &AtomicBool,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) -> Result<(), ScanRunError> {
        if len == 0 {
            return Ok(());
        }
        let include_redundant_sha = mode == ScanMode::Deep || is_known;
        let mut probe = FileProbe::new(file, len);

        // 1) Transparent inner single-ROM rule matching first (parsing the ZIP central
        //    directory at most once and keeping `probe` alive for outer `.zip` rules).
        let mut inner_matched = false;
        if inspect_inner {
            let single_rom = probe.zip_cd().and_then(|cd| {
                zip_inspect::find_single_rom_in_entries(&cd.entries, |ext| {
                    ext != ".zip" && self.file_buckets.contains_key(ext)
                })
                .ok()
                .flatten()
            });
            if let Some(single) = single_rom {
                if let Some(inner_bucket) = self.file_buckets.get(&single.ext_lower) {
                    let allow_inner_unbounded = match fast_outer_stem {
                        None => true,
                        Some((outer_raw, outer_norm)) => {
                            inner_bucket
                                .unbounded_sha_matcher
                                .matches(outer_raw, outer_norm)
                                || {
                                    let inner_base = single
                                        .entry
                                        .display_name
                                        .rsplit(['/', '\\'])
                                        .next()
                                        .unwrap_or(&single.entry.display_name);
                                    let inner_stem = &inner_base
                                        [..inner_base.len().saturating_sub(single.ext_lower.len())];
                                    let inner_norm = normalize_match_key(inner_stem);
                                    inner_bucket
                                        .unbounded_sha_matcher
                                        .matches(inner_stem, &inner_norm)
                                }
                        }
                    };
                    let mut reader = LazyZipEntryReader::new(probe.file_mut(), &single.entry);
                    let matched_refs = self.match_bucket(
                        inner_bucket,
                        &mut reader,
                        include_redundant_sha,
                        allow_inner_unbounded,
                        cancel,
                    )?;
                    if !matched_refs.is_empty() {
                        inner_matched = true;
                        let zip_entry_b64 = single.entry.raw_name_b64();
                        for rr in matched_refs {
                            let src = &self.rules[rr];
                            let entry = IndexMatch {
                                path: path.to_string_lossy().into_owned(),
                                root: String::new(),
                                zip_entry: Some(single.entry.display_name.clone()),
                                zip_entry_b64: zip_entry_b64.clone(),
                                rule_index: src.rule_index,
                                hash_verified: src.rule.has_hash_check(),
                            };
                            if record_match(matches, &src.app_id, &src.asset_name, entry) {
                                stats.matches_found += 1;
                            }
                        }
                    }
                }
            }
        }

        // 2) Outer `.zip` bucket rules (arcade FBNeo/NeoGeo/MAME, BIOS `zip_entries`, DOS).
        //    Only suppress outer unbounded arcade SHA-256 in Fast/Rematch when an inner console
        //    ROM rule actually matched (not merely because an archive has one file whose
        //    extension happens to appear in another bucket) and the path is not already known.
        if let Some(zb) = outer_bucket {
            let effective_outer_unbounded = outer_allow_unbounded_sha
                && (mode == ScanMode::Deep || is_known || !inner_matched);
            self.match_bucket_and_record(
                path,
                zb,
                &mut probe,
                include_redundant_sha,
                effective_outer_unbounded,
                cancel,
                matches,
                stats,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn match_bucket_and_record<R: ByteSource>(
        &self,
        path: &Path,
        bucket: &FileBucket,
        source: &mut R,
        include_redundant_sha: bool,
        allow_unbounded_sha: bool,
        cancel: &AtomicBool,
        matches: &mut BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
        stats: &mut RootScanStats,
    ) -> Result<(), ScanRunError> {
        let matched_refs = self.match_bucket(
            bucket,
            source,
            include_redundant_sha,
            allow_unbounded_sha,
            cancel,
        )?;
        for rr in matched_refs {
            let src = &self.rules[rr];
            let entry = IndexMatch {
                path: path.to_string_lossy().into_owned(),
                root: String::new(),
                zip_entry: None,
                zip_entry_b64: None,
                rule_index: src.rule_index,
                hash_verified: src.rule.has_hash_check(),
            };
            if record_match(matches, &src.app_id, &src.asset_name, entry) {
                stats.matches_found += 1;
            }
        }
        Ok(())
    }

    /// Cost-ordered rule evaluation against `source`:
    /// 1. O(1) size filter (0 bytes read)
    /// 2. Fixed-offset byte tables (4..64 B read)
    /// 3. `zip_entries` rarest-anchor inverted index (single 512 B CD parse)
    /// 4. Shared <= 64 KiB head buffer (`head_sha256` size-gated + Aho-Corasick)
    /// 5. Exact-size-gated full SHA-256 (0 bytes read unless exact byte size matches)
    /// 6. Fallback rules
    /// 7. Unbounded full SHA-256 (only when `allow_unbounded_sha` is true)
    fn match_bucket<R: ByteSource>(
        &self,
        bucket: &FileBucket,
        source: &mut R,
        include_redundant_sha: bool,
        allow_unbounded_sha: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<usize>, ScanRunError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let size = source.size();
        if size == 0 || !bucket.allows_size(size, allow_unbounded_sha) {
            return Ok(Vec::new());
        }
        let mut candidates: BTreeSet<usize> = BTreeSet::new();

        // 1) O(1) fixed-offset lookup tables (GBA 0xA0/0xAC, GB 0x134, SNES 0x7FC0/0xFFC0, N64 0x3B, NDS 0x0C).
        for table in &bucket.offset_tables {
            if let Some(bytes) = source.read_at(table.offset, table.len) {
                if let Some(refs) = table.by_bytes.get(&bytes) {
                    candidates.extend(refs.iter().copied());
                }
            }
        }

        // 2) O(1) `zip_entries` rarest-anchor index against cached central directory.
        if !bucket.zip_entries_index.is_empty() && bucket.zip_entries_index.allows_size(size) {
            if let Some(names) = source.zip_entry_names() {
                for entry_name in names {
                    if let Some(refs) = bucket.zip_entries_index.by_anchor.get(entry_name) {
                        candidates.extend(refs.iter().copied());
                    }
                }
            }
        }

        // 3) Shared <= 64 KiB head buffer: size-gated `head_sha256` + single-pass Aho-Corasick.
        let need_head_sha = bucket.needs_head_sha(size);
        let need_head_ac = !bucket.head_ac.is_empty();
        if need_head_sha || need_head_ac {
            let want_head = if need_head_sha {
                HEAD_BUF_LEN
            } else {
                bucket.max_head_needed.clamp(1, HEAD_BUF_LEN)
            };
            if let Some(head) = source.head(want_head) {
                if need_head_sha {
                    let h = apps::hex(&Sha256::digest(head));
                    if let Some(refs) = bucket.head_sha256_map.get(&h) {
                        candidates.extend(refs.iter().copied());
                    }
                }
                if need_head_ac {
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

        // 4) Fallback rules (size-only).
        candidates.extend(bucket.fallback_rules.iter().copied());

        // 5) Full SHA-256: exact-size table (always O(1) size-gated) + optional unbounded table.
        let exact_sha_hit = bucket.sha256_by_exact_size.contains_key(&size);
        let unbounded_sha_active =
            allow_unbounded_sha && bucket.has_unbounded_sha(include_redundant_sha);
        if size <= MAX_SHA256_BYTES && (exact_sha_hit || unbounded_sha_active) {
            let sha = source.full_sha256(cancel).map(|s| s.to_owned());
            if cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            if let Some(sha) = sha {
                if let Some(by_hash) = bucket.sha256_by_exact_size.get(&size) {
                    if let Some(refs) = by_hash.get(&sha) {
                        candidates.extend(refs.iter().copied());
                    }
                }
                if unbounded_sha_active {
                    if let Some(refs) = bucket.sha256_unbounded_primary.get(&sha) {
                        candidates.extend(refs.iter().copied());
                    }
                    if include_redundant_sha {
                        if let Some(refs) = bucket.sha256_unbounded_redundant.get(&sha) {
                            candidates.extend(refs.iter().copied());
                        }
                    }
                }
            }
        }

        // Exact verification of every check on each surviving candidate.
        let mut matched = Vec::new();
        for rr in candidates {
            if cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            let rule = &self.rules[rr].rule;
            if verify_file_rule(rule, source, cancel) {
                matched.push(rr);
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        Ok(matched)
    }
}

fn normalize_zip_entry_name(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn is_bios_hint_path(parent_rel: &str, base_lower: &str) -> bool {
    if base_lower.contains("bios") || base_lower.starts_with("scph") {
        return true;
    }
    parent_rel.split('/').any(|seg| {
        let s = seg.to_ascii_lowercase();
        s == "bios" || s == "system"
    })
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

fn file_two_dot_ext_lower(name: &str) -> Option<String> {
    let last_dot = name.rfind('.')?;
    let prev_dot = name[..last_dot].rfind('.')?;
    let ext = &name[prev_dot..];
    if ext.len() < 4 || ext.len() > 24 {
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
    if let Some(existing) = slot_list.iter_mut().find(|existing| {
        existing.path == entry.path
            && existing.root == entry.root
            && existing.zip_entry == entry.zip_entry
    }) {
        existing.hash_verified |= entry.hash_verified;
        existing.rule_index = existing.rule_index.min(entry.rule_index);
        if existing.zip_entry_b64.is_none() && entry.zip_entry_b64.is_some() {
            existing.zip_entry_b64 = entry.zip_entry_b64;
        }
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
    fn full_sha256(&mut self, cancel: &AtomicBool) -> Option<&str>;
    fn zip_entry_names(&mut self) -> Option<&HashSet<String>>;

    fn has_zip_entries(&mut self, required: &[String]) -> bool {
        let Some(names) = self.zip_entry_names() else {
            return false;
        };
        required
            .iter()
            .all(|want| names.contains(&normalize_zip_entry_name(want)))
    }
}

struct ParsedZipCd {
    entries: Vec<ZipEntryInfo>,
    entry_names: HashSet<String>,
}

/// Single-open lazy probe for one regular file on disk.
/// Caches head bytes, full SHA-256, and parsed ZIP central directory so a `.zip`
/// is opened once and its central directory is parsed at most once across all rules.
struct FileProbe<'a> {
    file: &'a mut File,
    len: u64,
    head_buf: Option<Vec<u8>>,
    sha256: Option<Option<String>>,
    zip_cd: Option<Option<ParsedZipCd>>,
}

impl<'a> FileProbe<'a> {
    fn new(file: &'a mut File, len: u64) -> Self {
        Self {
            file,
            len,
            head_buf: None,
            sha256: None,
            zip_cd: None,
        }
    }

    fn file_mut(&mut self) -> &mut File {
        self.file
    }

    fn zip_cd(&mut self) -> Option<&ParsedZipCd> {
        if self.zip_cd.is_none() {
            let parsed = zip_inspect::read_central_directory(self.file).ok().map(|entries| {
                let entry_names = entries
                    .iter()
                    .filter(|e| !e.is_dir && !e.is_symlink && !e.encrypted)
                    .map(ZipEntryInfo::normalized_lower)
                    .collect();
                ParsedZipCd { entries, entry_names }
            });
            self.zip_cd = Some(parsed);
        }
        self.zip_cd.as_ref().and_then(Option::as_ref)
    }
}

impl ByteSource for FileProbe<'_> {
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

    fn full_sha256(&mut self, cancel: &AtomicBool) -> Option<&str> {
        if self.sha256.is_none() {
            if self.len > MAX_SHA256_BYTES {
                self.sha256 = Some(None);
            } else {
                let mut cancelled = false;
                let res = (|| -> Option<String> {
                    self.file.seek(SeekFrom::Start(0)).ok()?;
                    let mut hasher = Sha256::new();
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut total = 0u64;
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            cancelled = true;
                            return None;
                        }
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
                if cancelled {
                    return None;
                }
                self.sha256 = Some(res);
            }
        }
        self.sha256.as_ref().and_then(Option::as_deref)
    }

    fn zip_entry_names(&mut self) -> Option<&HashSet<String>> {
        self.zip_cd().map(|cd| &cd.entry_names)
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

    fn full_sha256(&mut self, cancel: &AtomicBool) -> Option<&str> {
        if self.sha256.is_none() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let res = zip_inspect::sha256_zip_entry_with_cancel(self.file, self.entry, cancel).ok();
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            self.sha256 = Some(res);
        }
        self.sha256.as_ref().and_then(Option::as_deref)
    }

    fn zip_entry_names(&mut self) -> Option<&HashSet<String>> {
        // Nested zip archives inside a zip are forbidden by spec.
        None
    }
}

/// Outcome of [`verify_generic_file_candidate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GenericFileMatch {
    /// Bare ROM file (or native `.zip` archive explicitly listed in `rule.extensions`).
    Direct,
    /// Transparent single-ROM entry inside a `.zip` wrapper.
    ZipEntry {
        display_name: String,
        raw_name_b64: Option<String>,
    },
}

/// Verifies one generic platform descriptor's `DetectRule` against a concrete file on a mounted
/// volume (`full_path`, byte length `size`). Supports both bare ROM files (matching `rule.extensions`
/// directly) and transparent single-ROM `.zip` archives (when `.zip` is not in `rule.extensions`).
pub fn verify_generic_file_candidate(
    full_path: &Path,
    rel_path: &str,
    size: u64,
    rule: &DetectRule,
) -> Option<GenericFileMatch> {
    if rule.extensions.is_empty() {
        return None;
    }
    let lower = rel_path.to_ascii_lowercase();
    let direct_ext = rule.extensions.iter().any(|ext| {
        let e = ext.to_ascii_lowercase();
        lower.ends_with(&e)
    });
    if direct_ext {
        if rule.checks.is_empty() {
            let ok = fs::symlink_metadata(full_path).is_ok_and(|m| m.file_type().is_file());
            return ok.then_some(GenericFileMatch::Direct);
        }
        let mut file = apps::open_nofollow(full_path).ok()?;
        let actual_size = if size > 0 {
            size
        } else {
            file.metadata().ok()?.len()
        };
        let mut probe = FileProbe::new(&mut file, actual_size);
        let ok = rule.checks.iter().all(|chk| verify_check(chk, &mut probe));
        return ok.then_some(GenericFileMatch::Direct);
    }

    // Transparent single-ROM `.zip` inspection when `.zip` is not explicitly listed as a ROM ext.
    if lower.ends_with(".zip") {
        let mut file = apps::open_nofollow(full_path).ok()?;
        let single = zip_inspect::find_single_rom_in_zip(&mut file, |ext| {
            rule.extensions
                .iter()
                .any(|want| want.eq_ignore_ascii_case(ext))
        })
        .ok()??;
        if !rule.checks.is_empty() {
            let mut reader = LazyZipEntryReader::new(&mut file, &single.entry);
            if !rule.checks.iter().all(|chk| verify_check(chk, &mut reader)) {
                return None;
            }
        }
        return Some(GenericFileMatch::ZipEntry {
            raw_name_b64: single.entry.raw_name_b64(),
            display_name: single.entry.display_name,
        });
    }
    None
}

fn verify_file_rule<R: ByteSource>(
    rule: &DetectRule,
    source: &mut R,
    cancel: &AtomicBool,
) -> bool {
    if !rule.sha256.is_empty() {
        let Some(actual) = source.full_sha256(cancel) else { return false };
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

/// Single-slot cached parent directory descriptor for safe `O_NOFOLLOW` `fstatat`/`openat`
/// across consecutive files in the same directory.
#[cfg(unix)]
struct DirFdCache {
    root_fd: Option<std::os::fd::OwnedFd>,
    cached_rel: Option<String>,
    cached_fd: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl DirFdCache {
    fn new(root: &Path) -> Self {
        use std::ffi::CString;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;

        let root_fd = CString::new(root.as_os_str().as_bytes())
            .ok()
            .and_then(|c_root| {
                let fd = unsafe {
                    libc::open(
                        c_root.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                    )
                };
                (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
            });
        Self {
            root_fd,
            cached_rel: None,
            cached_fd: None,
        }
    }

    fn resolve_dir_fd(&mut self, parent_rel: &str) -> Option<libc::c_int> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let root_raw = self.root_fd.as_ref()?.as_raw_fd();
        if parent_rel.is_empty() {
            return Some(root_raw);
        }
        if self.cached_rel.as_deref() == Some(parent_rel) {
            return self.cached_fd.as_ref().map(AsRawFd::as_raw_fd);
        }
        self.cached_rel = Some(parent_rel.to_owned());
        self.cached_fd = None;

        let mut cur_raw = root_raw;
        let mut owned: Option<OwnedFd> = None;
        for seg in parent_rel.split('/') {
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
                    cur_raw,
                    c_seg.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if next_fd < 0 {
                return None;
            }
            owned = Some(unsafe { OwnedFd::from_raw_fd(next_fd) });
            cur_raw = owned.as_ref().unwrap().as_raw_fd();
        }
        self.cached_fd = owned;
        self.cached_fd.as_ref().map(AsRawFd::as_raw_fd)
    }

    fn stat_regular(&mut self, parent_rel: &str, basename: &str) -> Option<u64> {
        use std::ffi::CString;

        if basename.is_empty() || basename == "." || basename == ".." {
            return None;
        }
        let dir_fd = self.resolve_dir_fd(parent_rel)?;
        let c_name = CString::new(basename.as_bytes()).ok()?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(dir_fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0
        {
            return None;
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return None;
        }
        u64::try_from(st.st_size).ok()
    }

    fn open_regular(&mut self, parent_rel: &str, basename: &str) -> Option<(File, u64)> {
        use std::ffi::CString;
        use std::os::fd::{FromRawFd, OwnedFd};

        if basename.is_empty() || basename == "." || basename == ".." {
            return None;
        }
        let dir_fd = self.resolve_dir_fd(parent_rel)?;
        let c_name = CString::new(basename.as_bytes()).ok()?;
        let file_fd = unsafe {
            libc::openat(
                dir_fd,
                c_name.as_ptr(),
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
}

#[cfg(not(unix))]
struct DirFdCache {
    root: PathBuf,
}

#[cfg(not(unix))]
impl DirFdCache {
    fn new(root: &Path) -> Self {
        Self { root: root.to_path_buf() }
    }

    fn rel_path(&self, parent_rel: &str, basename: &str) -> String {
        if parent_rel.is_empty() {
            basename.to_owned()
        } else {
            format!("{parent_rel}/{basename}")
        }
    }

    fn stat_regular(&mut self, parent_rel: &str, basename: &str) -> Option<u64> {
        let rel = self.rel_path(parent_rel, basename);
        if !has_no_symlink_ancestor(&self.root, &rel) {
            return None;
        }
        let meta = fs::symlink_metadata(self.root.join(&rel)).ok()?;
        meta.file_type().is_file().then_some(meta.len())
    }

    fn open_regular(&mut self, parent_rel: &str, basename: &str) -> Option<(File, u64)> {
        let rel = self.rel_path(parent_rel, basename);
        if !has_no_symlink_ancestor(&self.root, &rel) {
            return None;
        }
        open_regular_nofollow(&self.root.join(&rel))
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

/// Normalizes a game title or filename stem into a compact lowercase key keeping only
/// ASCII alphanumerics and CJK/kana characters (dropping spaces & punctuation).
pub fn normalize_match_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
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
            | "japan"
            | "europe"
            | "beta"
            | "demo"
            | "proto"
            | "hack"
            | "image"
            | "video"
            | "audio"
            | "pack"
            | "disc"
            | "disk"
            | "bios"
            | "roms"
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

pub(crate) fn is_generic_mount_stem(stem: &str) -> bool {
    matches!(
        stem,
        "game" | "rom" | "roms" | "cart" | "disc" | "disk" | "data" | "main" | "index" | "file"
            | "asset" | "content"
    )
}

/// Extracts an exact-match normalized stem from a slot's `mount` path (e.g.
/// `rom/kof98.zip` -> `"kof98"`, `bios/awbios.zip` -> `"awbios"`, `rom/game.nes` -> `None`).
pub fn extract_mount_stem(mount: &str) -> Option<String> {
    let base = mount.rsplit('/').next()?.trim();
    if base.is_empty() {
        return None;
    }
    let stem = if let Some(two) = file_two_dot_ext_lower(base) {
        if two == ".p8.png" {
            &base[..base.len() - two.len()]
        } else if let Some(dot) = base.rfind('.') {
            &base[..dot]
        } else {
            base
        }
    } else if let Some(dot) = base.rfind('.') {
        &base[..dot]
    } else {
        base
    };
    let norm = normalize_match_key(stem);
    if norm.len() < 2 || is_generic_mount_stem(&norm) {
        return None;
    }
    Some(norm)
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

/// Extracts normalized lowercase substring search tokens from an app's ID and multilingual
/// titles for filename-first candidate selection.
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
                    | '['
                    | ']'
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
                if word.len() >= 4
                    && !word.bytes().all(|b| b.is_ascii_digit())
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

/// Extracts exact-match normalized title stems (e.g. `B.O.B.` -> `"bob"`, `1942` -> `"1942"`,
/// `Legend / 传说` -> `"legend"`, `"传说"`) so short, numeric, or stopword-only game titles
/// still match exact filenames in O(1) without polluting substring tries.
pub fn extract_exact_title_stems(
    app_id: &str,
    name: &str,
    names: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for title in std::iter::once(name).chain(names.values().map(String::as_str)) {
        let norm = normalize_match_key(title);
        if norm.chars().count() >= 2 {
            out.insert(norm);
        }
    }
    if out.is_empty() {
        let slug = app_id.rsplit('.').next().unwrap_or(app_id);
        let norm = normalize_match_key(slug);
        if norm.chars().count() >= 2 {
            out.insert(norm);
        }
    }
    out.into_iter().collect()
}

/// True when the ROM's filename (or `.zip` inner entry name) shares at least one
/// normalized title token with `(app_id, name, names)`. Used for T#329 1-to-1
/// title affinity ranking and `Page::RomMatchPicker` recommendations.
pub fn filename_matches_game_title(
    display_path: &str,
    zip_entry: Option<&str>,
    app_id: &str,
    name: &str,
    names: &BTreeMap<String, String>,
) -> bool {
    let tokens = extract_name_tokens(app_id, name, names);
    if tokens.is_empty() {
        return false;
    }
    let fname = display_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(display_path);
    let stem = fname
        .rfind('.')
        .filter(|&d| d > 0)
        .map_or(fname, |d| &fname[..d]);
    let norm_outer = normalize_match_key(stem);
    let norm_inner = zip_entry.map(|ze| {
        let base = ze.rsplit(['/', '\\']).next().unwrap_or(ze);
        let st = base.rfind('.').filter(|&d| d > 0).map_or(base, |d| &base[..d]);
        normalize_match_key(st)
    });
    tokens.iter().any(|tok| {
        !tok.is_empty()
            && (norm_outer.contains(tok.as_str())
                || norm_inner
                    .as_deref()
                    .is_some_and(|inner| inner.contains(tok.as_str())))
    })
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
            mount: String::new(),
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
    fn multilingual_name_tokens_match_all_real_tb_cn_64g_zip_filenames() {
        let cases: &[(&str, &str, &str, &str)] = &[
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

    fn make_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = crate::zip::ZipWriter::new(&mut cursor);
            for (name, data) in entries {
                let mut reader = std::io::Cursor::new(*data);
                zw.add_file(
                    name,
                    std::time::SystemTime::UNIX_EPOCH,
                    data.len() as u64,
                    &mut reader,
                    &mut |_| {},
                )
                .unwrap();
            }
            zw.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn short_and_stopword_titles_do_not_downgrade_fast_scan_to_deep() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rt-unnamed-guard-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("roms")).unwrap();

        let rom_1942 = b"NES\x1aROM_1942_PAYLOAD";
        let rom_legend = b"GB_LEGEND_PAYLOAD_DATA";
        let rom_contra = b"NES\x1aCONTRA_NUMERIC_ZIP_TEST";
        let rom_other = b"NES\x1aUNRELATED_ZELDA_PAYLOAD";

        fs::write(base.join("roms/1942 (Japan).zip"), make_test_zip(&[("1942.nes", rom_1942)])).unwrap();
        fs::write(base.join("roms/Legend (USA).zip"), make_test_zip(&[("Legend.gb", rom_legend)])).unwrap();
        fs::write(base.join("roms/The Legend of Zelda (USA).zip"), make_test_zip(&[("Zelda.nes", rom_other)])).unwrap();
        fs::write(base.join("roms/999999.zip"), make_test_zip(&[("Contra.nes", rom_contra)])).unwrap();

        let entries: &[(&str, &str, &str, &str, &[u8])] = &[
            ("io.gizlet.nes.1942", "1942", "1942", ".nes", rom_1942),
            ("io.gizlet.gb.legend", "Legend", "传说", ".gb", rom_legend),
            ("io.gizlet.nes.contra", "Contra", "魂斗罗", ".nes", rom_contra),
        ];
        let mut sources = Vec::new();
        let mut hints: HashMap<String, Vec<String>> = HashMap::new();
        let mut exact: HashMap<String, Vec<String>> = HashMap::new();
        for &(id, en, zh, ext, payload) in entries {
            let mut names = BTreeMap::new();
            names.insert("zh-CN".into(), zh.into());
            let toks = extract_name_tokens(id, en, &names);
            if !toks.is_empty() {
                hints.insert(id.into(), toks);
            } else {
                exact.insert(id.into(), extract_exact_title_stems(id, en, &names));
            }
            sources.push(RuleSource {
                app_id: id.into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![ext.into()],
                    sha256: vec![apps::hex(&Sha256::digest(payload))],
                    checks: vec![DetectCheck {
                        min_bytes: Some(payload.len() as u64),
                        max_bytes: Some(payload.len() as u64),
                        ..DetectCheck::default()
                    }],
                    ..DetectRule::default()
                },
                mount: format!("rom/game{ext}"),
            });
        }

        let tree = CompiledRuleTree::compile_with_match_hints(sources, &hints, &exact);
        assert!(!tree.hintless, "short/stopword titles must never poison tree into hintless mode");

        let vol = super::super::VolumeInfo {
            key: "path:test".into(),
            label: "TEST".into(),
            mount_root: fs::canonicalize(&base).unwrap(),
        };
        let cancel = AtomicBool::new(false);
        let idx = super::super::file_index::build_volume_file_index_with_control(
            std::slice::from_ref(&vol.mount_root),
            &vol,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let (fast_matches, fast_stats) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Fast,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!(fast_matches.contains_key("io.gizlet.nes.1942"), "exact stem with (Japan) tag should match");
        assert!(fast_matches.contains_key("io.gizlet.gb.legend"), "stopword-only title Legend (USA) should match");
        assert!(
            !fast_matches.contains_key("io.gizlet.nes.contra"),
            "unrelated numeric 999999.zip must remain skipped in Fast mode"
        );
        assert_eq!(
            fast_stats.zips_inspected, 2,
            "The Legend of Zelda and 999999.zip must not be opened in Fast mode"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn zip_entries_bios_uses_inverted_index_and_per_bucket_p8_png_isolation() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rt-zip-entries-p8png-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("bios")).unwrap();
        fs::create_dir_all(base.join("pico8")).unwrap();
        fs::create_dir_all(base.join("nes/images")).unwrap();

        let neogeo_zip = make_test_zip(&[
            ("000-lo.lo", &[1u8; 64]),
            ("sfix.sfix", &[2u8; 64]),
            ("sm1.sm1", &[3u8; 64]),
        ]);
        fs::write(base.join("bios/neogeo.zip"), &neogeo_zip).unwrap();

        let p8_cart = b"\x89PNG\r\n\x1a\nCELESTE_PICO8_CART_DATA";
        let p8_sha = apps::hex(&Sha256::digest(p8_cart));
        fs::write(base.join("pico8/celeste.p8.png"), p8_cart).unwrap();
        fs::write(base.join("pico8/celeste.png"), p8_cart).unwrap();
        // 300 scraped NES boxart PNGs in a mega-dir (>256 files) with NES game names.
        for i in 0..300 {
            fs::write(base.join(format!("nes/images/Super Mario Bros {i}.png")), b"BOXART").unwrap();
        }

        let mut sources = Vec::new();
        let mut hints: HashMap<String, Vec<String>> = HashMap::new();
        for i in 0..80 {
            let id = format!("io.gizlet.neogeo.g{i}");
            hints.insert(id.clone(), vec![format!("neogame{i}")]);
            sources.push(RuleSource {
                app_id: id,
                asset_name: "bios".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".zip".into()],
                    checks: vec![DetectCheck {
                        min_bytes: Some(100),
                        max_bytes: Some(4_000_000),
                        zip_entries: vec!["000-lo.lo".into(), "sfix.sfix".into(), "sm1.sm1".into()],
                        ..DetectCheck::default()
                    }],
                    ..DetectRule::default()
                },
                mount: "bios/neogeo.zip".into(),
            });
        }
        hints.insert("io.gizlet.nes.mario".into(), vec!["mario".into(), "supermariobros".into()]);
        sources.push(RuleSource {
            app_id: "io.gizlet.nes.mario".into(),
            asset_name: "rom".into(),
            kind: AssetKind::File,
            rule_index: 0,
            rule: DetectRule {
                extensions: vec![".nes".into()],
                checks: vec![DetectCheck { contains: Some(crate::apps::StringOrVec(vec!["MARIO".into()])), ..DetectCheck::default() }],
                ..DetectRule::default()
            },
            mount: "rom/game.nes".into(),
        });
        hints.insert("io.gizlet.pico8.celeste".into(), vec!["celeste".into()]);
        sources.push(RuleSource {
            app_id: "io.gizlet.pico8.celeste".into(),
            asset_name: "rom".into(),
            kind: AssetKind::File,
            rule_index: 0,
            rule: DetectRule {
                extensions: vec![".p8.png".into()],
                sha256: vec![p8_sha],
                checks: vec![DetectCheck {
                    min_bytes: Some(p8_cart.len() as u64),
                    max_bytes: Some(p8_cart.len() as u64),
                    ..DetectCheck::default()
                }],
                ..DetectRule::default()
            },
            mount: "rom/game.p8.png".into(),
        });

        let tree = CompiledRuleTree::compile_with_hints(sources, &hints);
        let zb = &tree.file_buckets[".zip"];
        assert!(zb.fallback_rules.is_empty(), "zip_entries BIOS rules must be indexed, never fallback");
        assert_eq!(zb.zip_entries_index.by_anchor.len(), 1, "80 identical BIOS rules collapse to 1 anchor");
        assert!(tree.has_multi_dot_ext);

        let vol = super::super::VolumeInfo {
            key: "path:p8".into(),
            label: "P8".into(),
            mount_root: fs::canonicalize(&base).unwrap(),
        };
        let cancel = AtomicBool::new(false);
        let idx = super::super::file_index::build_volume_file_index_with_control(
            std::slice::from_ref(&vol.mount_root),
            &vol,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let (matches, _) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Fast,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(matches["io.gizlet.neogeo.g0"]["bios"].len(), 1);
        assert_eq!(matches["io.gizlet.neogeo.g79"]["bios"].len(), 1);
        let p8_hits = &matches["io.gizlet.pico8.celeste"]["rom"];
        assert_eq!(p8_hits.len(), 1, "only .p8.png should match, not plain .png");
        assert!(p8_hits[0].path.ends_with("celeste.p8.png"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn redundant_unbounded_sha_and_mount_stem_arcade_and_bios_behave_cleanly() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rt-redundant-mount-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("n64")).unwrap();
        fs::create_dir_all(base.join("fbneo")).unwrap();
        fs::create_dir_all(base.join("bios")).unwrap();

        // N64 ROM with offset 59 = "CDZJ" + byte-swapped variant only matching unbounded sha256.
        let mut n64_std = vec![0u8; 256];
        n64_std[59..63].copy_from_slice(b"CDZJ");
        let n64_swapped = vec![0xABu8; 256];
        let n64_swapped_sha = apps::hex(&Sha256::digest(&n64_swapped));
        fs::write(base.join("n64/dezaemon.z64"), &n64_std).unwrap();
        fs::write(base.join("n64/swapped.v64"), &n64_swapped).unwrap();

        // FBNeo arcade ROM inside a 300-file mega-dir (>256 files), matched by mount stem `kof98`.
        let kof98_zip = make_test_zip(&[("242-p1.p1", b"KOF98_ROM_DATA"), ("242-s1.s1", b"S1")]);
        let kof98_sha = apps::hex(&Sha256::digest(&kof98_zip));
        fs::write(base.join("fbneo/kof98.zip"), &kof98_zip).unwrap();
        for i in 0..300 {
            fs::write(base.join(format!("fbneo/other_{i:03}.zip")), b"NOT_A_MATCH").unwrap();
        }

        // PSX BIOS variant (`scph1001.bin`) inside `bios/` when mount names `bios/scph5501.bin`.
        let psx_bios = vec![0x55u8; 4096];
        let psx_bios_sha = apps::hex(&Sha256::digest(&psx_bios));
        fs::write(base.join("bios/scph1001.bin"), &psx_bios).unwrap();

        let sources = vec![
            RuleSource {
                app_id: "io.gizlet.n64.dezaemon".into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".z64".into(), ".v64".into()],
                    sha256: vec![n64_swapped_sha],
                    ..DetectRule::default()
                },
                mount: "rom/game.z64".into(),
            },
            RuleSource {
                app_id: "io.gizlet.n64.dezaemon".into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 1,
                rule: DetectRule {
                    extensions: vec![".z64".into(), ".v64".into()],
                    checks: vec![DetectCheck {
                        offset: Some(59),
                        equals: Some(crate::apps::StringOrVec(vec!["CDZJ".into()])),
                        ..DetectCheck::default()
                    }],
                    ..DetectRule::default()
                },
                mount: "rom/game.z64".into(),
            },
            RuleSource {
                app_id: "io.gizlet.fbneo.kof98".into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".zip".into()],
                    sha256: vec![kof98_sha],
                    ..DetectRule::default()
                },
                mount: "rom/kof98.zip".into(),
            },
            RuleSource {
                app_id: "io.gizlet.psx.tekken3".into(),
                asset_name: "bios".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".bin".into()],
                    sha256: vec![psx_bios_sha],
                    ..DetectRule::default()
                },
                mount: "bios/scph5501.bin".into(),
            },
        ];
        let hints = HashMap::from([
            ("io.gizlet.n64.dezaemon".into(), vec!["dezaemon".into()]),
            ("io.gizlet.fbneo.kof98".into(), vec!["kingoffighters".into(), "拳皇98".into()]),
            ("io.gizlet.psx.tekken3".into(), vec!["tekken".into()]),
        ]);
        let tree = CompiledRuleTree::compile_with_hints(sources, &hints);
        assert!(
            tree.file_buckets[".z64"].sha256_unbounded_primary.is_empty(),
            "N64 unbounded sha256 must be classified as redundant when an offset rule exists"
        );
        assert!(!tree.file_buckets[".z64"].sha256_unbounded_redundant.is_empty());

        let vol = super::super::VolumeInfo {
            key: "path:red".into(),
            label: "RED".into(),
            mount_root: fs::canonicalize(&base).unwrap(),
        };
        let cancel = AtomicBool::new(false);
        let idx = super::super::file_index::build_volume_file_index_with_control(
            std::slice::from_ref(&vol.mount_root),
            &vol,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let (fast_matches, fast_stats) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Fast,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(
            fast_matches["io.gizlet.n64.dezaemon"]["rom"].len(),
            1,
            "Fast mode matches offset-59 .z64 without hashing redundant unbounded .v64"
        );
        assert_eq!(
            fast_matches["io.gizlet.fbneo.kof98"]["rom"].len(),
            1,
            "Fast mode matches kof98.zip in mega-dir via mount stem"
        );
        assert_eq!(
            fast_stats.zips_inspected, 1,
            "300 unrelated arcade zips in mega-dir must not be opened in Fast mode"
        );
        assert_eq!(
            fast_matches["io.gizlet.psx.tekken3"]["bios"].len(),
            1,
            "Fast mode matches bios/scph1001.bin variant"
        );

        let (deep_matches, _) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Deep,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(
            deep_matches["io.gizlet.n64.dezaemon"]["rom"].len(),
            2,
            "Deep mode matches both offset-59 .z64 and byte-swapped .v64 via unbounded sha256"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn name_matcher_avoids_short_substring_and_tag_boundary_false_positives() {
        let exact: HashSet<String> = ["1942", "bob", "kof98"]
            .into_iter()
            .map(String::from)
            .collect();
        let tokens: BTreeSet<String> = ["tom", "ryu", "120", "mario", "castlevania", "魂斗罗"]
            .into_iter()
            .map(String::from)
            .collect();
        let matcher = NameMatcher::build(exact, tokens);
        let hits = |raw: &str| matcher.matches(raw, &normalize_match_key(raw));

        // Positive cases: exact stems, tag-wrapped titles, word-bounded short tokens,
        // CamelCase/alpha-digit splits, 5+ char substrings, and CJK substrings.
        assert!(hits("[001] 1942 (Japan)"));
        assert!(hits("B.O.B. (USA) [!]"));
        assert!(hits("kof98"));
        assert!(hits("Tom Clancy's Splinter Cell (USA)"));
        assert!(hits("SuperMarioBros"));
        assert!(hits("supermario"));
        assert!(hits("mario3"));
        assert!(hits("0123 - Castlevania - Aria of Sorrow (USA)"));
        assert!(hits("001魂斗罗无敌版"));

        // Negative cases: short tokens inside larger words, numeric prefixes, and tag-boundary concatenation.
        assert!(!hits("Pictionary (USA)"), "must not join Pictionary + USA into 'ryu'");
        assert!(!hits("CustomHomebrew_nes_0001 (Unl)"), "must not match 'tom' inside 'Custom'");
        assert!(!hits("000120"), "must not match '120' inside '000120'");
        assert!(!hits("Cheetahmen II (USA)"));
    }

    #[test]
    fn deep_fast_rematch_preserves_previously_discovered_redundant_sha_variant() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rule-tree-deep-fast-rematch-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("roms/n64")).unwrap();

        // Byte-swapped N64 ROM that matches ONLY the unbounded sha256 fallback rule,
        // NOT the faster offset-59 rule on the same (app_id, asset) slot.
        let v64_bytes = vec![0x77u8; 4096];
        let v64_sha = apps::hex(&Sha256::digest(&v64_bytes));
        fs::write(base.join("roms/n64/dezaemon_swapped.v64"), &v64_bytes).unwrap();

        let sources = vec![
            RuleSource {
                app_id: "io.gizlet.n64.dezaemon".into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".z64".into(), ".v64".into()],
                    checks: vec![DetectCheck {
                        offset: Some(59),
                        equals: Some(crate::apps::StringOrVec(vec!["CDZJ".into()])),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                mount: "rom/game.z64".into(),
            },
            RuleSource {
                app_id: "io.gizlet.n64.dezaemon".into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 1,
                rule: DetectRule {
                    extensions: vec![".z64".into(), ".v64".into()],
                    sha256: vec![v64_sha],
                    ..Default::default()
                },
                mount: "rom/game.z64".into(),
            },
        ];
        let hints = HashMap::from([(
            "io.gizlet.n64.dezaemon".into(),
            vec!["dezaemon".into()],
        )]);
        let tree = CompiledRuleTree::compile_with_hints(sources, &hints);
        let vol = super::super::VolumeInfo {
            key: "uuid:PRESERVE".into(),
            label: "PRESERVE".into(),
            mount_root: fs::canonicalize(&base).unwrap(),
        };
        let cancel = AtomicBool::new(false);
        let idx = super::super::file_index::build_volume_file_index_with_control(
            std::slice::from_ref(&vol.mount_root),
            &vol,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        // 1) Initial Fast scan without known paths skips redundant unbounded SHA-256.
        let (initial_fast, _) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Fast,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!(
            initial_fast.is_empty(),
            "initial Fast scan should skip redundant unbounded sha256"
        );

        // 2) Deep scan discovers the byte-swapped `.v64` variant.
        let (deep_hits, _) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Deep,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(deep_hits["io.gizlet.n64.dezaemon"]["rom"].len(), 1);

        // 3) Subsequent Fast and Rematch with `known_zip_rel_paths` MUST preserve the variant.
        let known = HashSet::from(["roms/n64/dezaemon_swapped.v64".to_string()]);
        for mode in [ScanMode::Fast, ScanMode::Rematch] {
            let (preserved, _) = tree
                .match_file_index_with_control(
                    &idx,
                    &vol.mount_root,
                    mode,
                    &known,
                    &cancel,
                    &mut |_| {},
                )
                .unwrap();
            assert_eq!(
                preserved["io.gizlet.n64.dezaemon"]["rom"].len(),
                1,
                "{mode:?} must revalidate and preserve previously known hash-only ROM variant"
            );
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn single_bin_inside_arcade_zip_is_not_suppressed_by_unrelated_bin_bucket() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-rule-tree-arcade-single-bin-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("roms/mame")).unwrap();

        // Arcade ZIP containing a single `.bin` ROM chip.
        let arcade_zip = make_test_zip(&[("pong.bin", &[0x99u8; 2048])]);
        let arcade_sha = apps::hex(&Sha256::digest(&arcade_zip));
        fs::write(base.join("roms/mame/pong.zip"), &arcade_zip).unwrap();

        // Also include an unrelated `.bin` BIOS rule so the `.bin` extension bucket is active.
        let sources = vec![
            RuleSource {
                app_id: "io.gizlet.mame.pong".into(),
                asset_name: "rom".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".zip".into()],
                    sha256: vec![arcade_sha],
                    ..Default::default()
                },
                mount: "rom/pong.zip".into(),
            },
            RuleSource {
                app_id: "io.gizlet.psx.other".into(),
                asset_name: "bios".into(),
                kind: AssetKind::File,
                rule_index: 0,
                rule: DetectRule {
                    extensions: vec![".bin".into()],
                    checks: vec![DetectCheck {
                        min_bytes: Some(524_288),
                        max_bytes: Some(524_288),
                        ..Default::default()
                    }],
                    sha256: vec!["0".repeat(64)],
                    ..Default::default()
                },
                mount: "bios/scph5501.bin".into(),
            },
        ];
        let hints = HashMap::from([
            ("io.gizlet.mame.pong".into(), vec!["pong".into()]),
            ("io.gizlet.psx.other".into(), vec!["other".into()]),
        ]);
        let tree = CompiledRuleTree::compile_with_hints(sources, &hints);
        let vol = super::super::VolumeInfo {
            key: "uuid:ARCBIN".into(),
            label: "ARCBIN".into(),
            mount_root: fs::canonicalize(&base).unwrap(),
        };
        let cancel = AtomicBool::new(false);
        let idx = super::super::file_index::build_volume_file_index_with_control(
            std::slice::from_ref(&vol.mount_root),
            &vol,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let (fast_hits, _) = tree
            .match_file_index_with_control(
                &idx,
                &vol.mount_root,
                ScanMode::Fast,
                &HashSet::new(),
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(
            fast_hits["io.gizlet.mame.pong"]["rom"].len(),
            1,
            "arcade ZIP with a single .bin entry must not be suppressed by unrelated .bin bucket"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
