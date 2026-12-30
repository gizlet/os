//! Per-volume persisted filename index (`asset-file-index/<hash>.json.gz`).
//!
//! Captures every non-symlink file path, byte length, and mtime under a scanned
//! storage volume using pure directory traversal (`read_dir` + `metadata`) without
//! ever opening regular files or `.zip` archives. Stored gzip-compressed inside
//! Launcher's own `device/store/asset-file-index/` directory so:
//! - Settings displays exact indexed file & ZIP counts per volume UUID.
//! - Game matching runs filename-first against this cached index and opens/extracts
//!   only candidate matches (avoiding thousands of unrelated `.zip` opens).
//! - Installing a new game or refreshing Store rules rematches against mounted
//!   volumes in milliseconds without re-walking the SD card.

use super::rule_tree::{ScanPhase, ScanProgress, ScanRunError, MAX_SCAN_DEPTH};
use super::{is_forbidden_dir_name, is_forbidden_path, now_iso8601, VolumeInfo};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Current on-disk format version of per-volume `.json.gz` file indices.
pub const FILE_INDEX_VERSION: u32 = 1;

/// Safety cap on decompressed file-index JSON size (64 MiB).
const MAX_DECOMPRESSED_INDEX_BYTES: u64 = 64 * 1024 * 1024;

fn default_file_index_version() -> u32 {
    FILE_INDEX_VERSION
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

/// Compact filename record for one indexed file on a storage volume.
///
/// Built from `getdents64` (`d_type`) alone without per-file `lstat()` calls, avoiding
/// Linux FAT32's $O(N^2)$ linear directory lookup inside large flat ROM folders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedFileEntry {
    /// Relative POSIX path under the volume's base root (no `..` or leading `/`).
    pub p: String,
    /// Optional cached byte length (`0` when deferred until candidate open).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub s: u64,
    /// Optional cached modification timestamp (`0` when not queried).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub m: i64,
}

/// Persisted filename catalog for one storage volume UUID (or path key).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeFileIndex {
    #[serde(default = "default_file_index_version")]
    pub version: u32,
    pub volume_key: String,
    #[serde(default)]
    pub label: String,
    /// Base root that `files[].p` entries are relative to (typically `vol.mount_root`
    /// for removable volumes, or the validated subtree root when `vol.mount_root` is `/`).
    pub root: String,
    /// Explicit validated scan roots covered by this file index (used to enforce subtree
    /// containment when `root` itself is a protected mountpoint like `/`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scanned_roots: Vec<String>,
    #[serde(default)]
    pub indexed_at: String,
    /// Mode used when this volume's L1 file index was built/refreshed.
    #[serde(default)]
    pub scan_mode: super::ScanMode,
    #[serde(default)]
    pub dirs_count: usize,
    #[serde(default)]
    pub zips_count: usize,
    /// Visited relative directory paths (including boundary dirs at `MAX_SCAN_DEPTH`)
    /// so `detect.dirs` rules match directories even when their children are beyond max depth.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
    #[serde(default)]
    pub files: Vec<IndexedFileEntry>,
}

/// Directory inside Launcher's store folder holding per-volume `.json.gz` file indices.
pub fn file_index_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/store/asset-file-index")
}

/// Deterministic, path-traversal-safe `.json.gz` path for `volume_key`.
pub fn file_index_path(prefix: &Path, volume_key: &str) -> PathBuf {
    let digest = Sha256::digest(volume_key.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    file_index_dir(prefix).join(format!("{hex}.json.gz"))
}

/// Companion lightweight metadata sidecar path for a `.json.gz` volume file index.
fn file_index_meta_path_for_gz(gz_path: &Path) -> PathBuf {
    let mut name = gz_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(stem) = name.strip_suffix(".json.gz") {
        name = format!("{stem}.meta.json");
    } else {
        name.push_str(".meta.json");
    }
    gz_path.with_file_name(name)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct VolumeFileIndexMeta {
    #[serde(default = "default_file_index_version")]
    version: u32,
    volume_key: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    root: String,
    #[serde(default)]
    indexed_at: String,
    #[serde(default)]
    scan_mode: super::ScanMode,
    #[serde(default)]
    dirs_count: usize,
    #[serde(default)]
    files_count: usize,
    #[serde(default)]
    zips_count: usize,
}

impl VolumeFileIndexMeta {
    fn from_summary(s: &VolumeFileIndexSummary) -> Self {
        Self {
            version: FILE_INDEX_VERSION,
            volume_key: s.volume_key.clone(),
            label: s.label.clone(),
            root: s.root.clone(),
            indexed_at: s.indexed_at.clone(),
            scan_mode: s.scan_mode,
            dirs_count: s.dirs_count,
            files_count: s.files_count,
            zips_count: s.zips_count,
        }
    }

    fn into_summary(self) -> VolumeFileIndexSummary {
        VolumeFileIndexSummary {
            volume_key: self.volume_key,
            label: self.label,
            root: self.root,
            indexed_at: self.indexed_at,
            scan_mode: self.scan_mode,
            dirs_count: self.dirs_count,
            files_count: self.files_count,
            zips_count: self.zips_count,
        }
    }
}

fn write_volume_file_index_meta(gz_path: &Path, summary: &VolumeFileIndexSummary) {
    let meta = VolumeFileIndexMeta::from_summary(summary);
    if let Ok(bytes) = serde_json::to_vec(&meta) {
        let _ = gizlet_base::write_atomic(&file_index_meta_path_for_gz(gz_path), &bytes);
    }
}

fn read_fresh_volume_file_index_meta(gz_path: &Path) -> Option<VolumeFileIndexSummary> {
    let meta_path = file_index_meta_path_for_gz(gz_path);
    let gz_mtime = fs::metadata(gz_path).ok()?.modified().ok();
    let meta_mtime = fs::metadata(&meta_path).ok()?.modified().ok();
    if let (Some(gm), Some(mm)) = (gz_mtime, meta_mtime) {
        if mm < gm {
            return None;
        }
    }
    let bytes = fs::read(&meta_path).ok()?;
    let parsed: VolumeFileIndexMeta = serde_json::from_slice(&bytes).ok()?;
    if parsed.version != FILE_INDEX_VERSION || parsed.volume_key.trim().is_empty() {
        return None;
    }
    Some(parsed.into_summary())
}

/// Writes `index` gzip-compressed and atomically to `file_index_path(prefix, &index.volume_key)`.
/// Also writes a tiny `.meta.json` sidecar so card summaries load in <1 ms without decompressing
/// multi-megabyte `.json.gz` catalogs. Returns the compressed byte size on disk.
pub fn save_volume_file_index(prefix: &Path, index: &VolumeFileIndex) -> Result<u64, String> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    serde_json::to_writer(&mut encoder, index).map_err(|e| e.to_string())?;
    let gz = encoder.finish().map_err(|e| e.to_string())?;
    let path = file_index_path(prefix, &index.volume_key);
    gizlet_base::write_atomic(&path, &gz).map_err(|e| e.to_string())?;
    write_volume_file_index_meta(
        &path,
        &VolumeFileIndexSummary {
            volume_key: index.volume_key.clone(),
            label: index.label.clone(),
            root: index.root.clone(),
            indexed_at: index.indexed_at.clone(),
            scan_mode: index.scan_mode,
            dirs_count: index.dirs_count,
            files_count: index.files.len(),
            zips_count: index.zips_count,
        },
    );
    Ok(gz.len() as u64)
}

/// Loads and validates a cached per-volume file index if present and readable.
pub fn load_volume_file_index(prefix: &Path, volume_key: &str) -> Option<VolumeFileIndex> {
    let path = file_index_path(prefix, volume_key);
    let file = File::open(&path).ok()?;
    let decoder = GzDecoder::new(file);
    let mut raw = Vec::new();
    decoder
        .take(MAX_DECOMPRESSED_INDEX_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_DECOMPRESSED_INDEX_BYTES {
        return None;
    }
    let parsed: VolumeFileIndex = serde_json::from_slice(&raw).ok()?;
    if parsed.version != FILE_INDEX_VERSION || parsed.volume_key != volume_key {
        return None;
    }
    Some(parsed)
}

/// Lightweight metadata summary of a persisted per-volume `.json.gz` file index,
/// loaded without retaining every filename string in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeFileIndexSummary {
    pub volume_key: String,
    pub label: String,
    pub root: String,
    pub indexed_at: String,
    pub scan_mode: super::ScanMode,
    pub dirs_count: usize,
    pub files_count: usize,
    pub zips_count: usize,
}

#[derive(Deserialize)]
struct VolumeFileIndexHeader {
    #[serde(default = "default_file_index_version")]
    version: u32,
    volume_key: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    root: String,
    #[serde(default)]
    indexed_at: String,
    #[serde(default)]
    scan_mode: super::ScanMode,
    #[serde(default)]
    dirs_count: usize,
    #[serde(default)]
    zips_count: usize,
    #[serde(default)]
    files: Vec<serde::de::IgnoredAny>,
}

/// Lists all readable persisted L1 volume file indices under `asset-file-index/*.json.gz`
/// (both currently mounted and offline/unplugged cards), sorted newest-indexed first.
pub fn list_volume_file_index_summaries(prefix: &Path) -> Vec<VolumeFileIndexSummary> {
    let dir = file_index_dir(prefix);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".json.gz") {
            continue;
        }
        if let Some(summary) = read_fresh_volume_file_index_meta(&path) {
            out.push(summary);
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let decoder = GzDecoder::new(file);
        let mut raw = Vec::new();
        if decoder
            .take(MAX_DECOMPRESSED_INDEX_BYTES + 1)
            .read_to_end(&mut raw)
            .is_err()
        {
            continue;
        }
        if raw.len() as u64 > MAX_DECOMPRESSED_INDEX_BYTES {
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<VolumeFileIndexHeader>(&raw) else {
            continue;
        };
        if parsed.version != FILE_INDEX_VERSION || parsed.volume_key.trim().is_empty() {
            continue;
        }
        let summary = VolumeFileIndexSummary {
            volume_key: parsed.volume_key,
            label: parsed.label,
            root: parsed.root,
            indexed_at: parsed.indexed_at,
            scan_mode: parsed.scan_mode,
            dirs_count: parsed.dirs_count,
            files_count: parsed.files.len(),
            zips_count: parsed.zips_count,
        };
        write_volume_file_index_meta(&path, &summary);
        out.push(summary);
    }
    out.sort_by(|a, b| {
        b.indexed_at
            .cmp(&a.indexed_at)
            .then_with(|| a.volume_key.cmp(&b.volume_key))
    });
    out
}

/// Deletes the cached `.json.gz` file index and its `.meta.json` sidecar for `volume_key` if present.
pub fn delete_volume_file_index(prefix: &Path, volume_key: &str) {
    let gz = file_index_path(prefix, volume_key);
    let _ = fs::remove_file(&gz);
    let _ = fs::remove_file(file_index_meta_path_for_gz(&gz));
}

/// Returns `true` if `rel` is a safe relative path (normal segments only, no `..` or root).
pub fn is_safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\0') {
        return false;
    }
    let p = Path::new(rel);
    let mut count = 0usize;
    for comp in p.components() {
        match comp {
            Component::Normal(_) => count += 1,
            _ => return false,
        }
    }
    count > 0
}

/// Traverses `roots` (all belonging to `vol`) up to [`MAX_SCAN_DEPTH`] using pure
/// directory reads + `metadata` (ZERO file opens, ZERO `.zip` reads) and builds
/// a [`VolumeFileIndex`] relative to `base_root`.
pub fn build_volume_file_index_with_control<F>(
    roots: &[PathBuf],
    vol: &VolumeInfo,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<VolumeFileIndex, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let canonical_mount = fs::canonicalize(&vol.mount_root).unwrap_or_else(|_| vol.mount_root.clone());
    let mut canonical_roots: Vec<PathBuf> = Vec::with_capacity(roots.len());
    for root in roots {
        let canonical = fs::canonicalize(root)
            .map_err(|e| ScanRunError::Message(format!("{}: {e}", root.display())))?;
        if is_forbidden_path(&canonical, true) {
            return Err(ScanRunError::Message(format!(
                "refusing to scan protected directory {}",
                canonical.display()
            )));
        }
        let meta = fs::symlink_metadata(&canonical)
            .map_err(|e| ScanRunError::Message(format!("{}: {e}", canonical.display())))?;
        if !meta.file_type().is_dir() {
            return Err(ScanRunError::Message(format!(
                "{} is not a directory",
                canonical.display()
            )));
        }
        canonical_roots.push(canonical);
    }

    // Choose `base_root`:
    // 1. Prefer `canonical_mount` when it is NOT a protected root (e.g. `/media/tf2`) and
    //    encloses all scan roots, so mountpoint relocation across replugs works seamlessly.
    // 2. When the containing volume is mounted at a protected path (e.g. `/` on standard Linux
    //    systems where `/home/user/roms` or `/tmp/...` lives on rootfs), keep `base_root` at
    //    the validated scan root (or their safe common ancestor) instead of `/`.
    let base_root = if !canonical_roots.is_empty()
        && !is_forbidden_path(&canonical_mount, true)
        && canonical_roots.iter().all(|r| r.starts_with(&canonical_mount))
    {
        canonical_mount
    } else if canonical_roots.len() == 1 {
        canonical_roots[0].clone()
    } else if let Some(anc) = common_ancestor(&canonical_roots) {
        if !is_forbidden_path(&anc, true) {
            anc
        } else {
            canonical_mount
        }
    } else {
        canonical_mount
    };

    let root_label = if !vol.label.is_empty() {
        vol.label.clone()
    } else {
        base_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| base_root.to_string_lossy().into_owned())
    };

    let mut dirs: Vec<String> = Vec::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut files: Vec<IndexedFileEntry> = Vec::new();
    let mut seen_rel: HashSet<String> = HashSet::new();
    let mut dirs_count = 0usize;
    let mut zips_count = 0usize;
    let mut last_report = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    let emit = |dir: &Path,
                dirs: usize,
                file_count: usize,
                last_report: &mut Instant,
                force: bool,
                on_progress: &mut F| {
        let now = Instant::now();
        if !force && now.duration_since(*last_report) < Duration::from_millis(120) {
            return;
        }
        *last_report = now;
        let rel = dir
            .strip_prefix(&base_root)
            .ok()
            .map(|r| r.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| root_label.clone());
        on_progress(&ScanProgress {
            phase: ScanPhase::IndexingFiles,
            current_dir: rel,
            dirs_visited: dirs,
            files_visited: file_count,
            files_checked: 0,
            files_total: 0,
            zips_inspected: 0,
            matches_found: 0,
        });
    };

    let usb = super::usb::is_usb_root(&vol.mount_root);
    for root in &canonical_roots {
        let mut stack: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if cancel.load(Ordering::Acquire) {
                return Err(ScanRunError::Cancelled);
            }
            dirs_count += 1;
            if let Ok(rel_dir) = dir.strip_prefix(&base_root) {
                let rel_str = path_to_posix(rel_dir);
                if is_safe_relative_path(&rel_str) && seen_dirs.insert(rel_str.clone()) {
                    dirs.push(rel_str);
                }
            }
            emit(&dir, dirs_count, files.len(), &mut last_report, dirs_count == 1, on_progress);
            if depth >= MAX_SCAN_DEPTH {
                continue;
            }
            // A disappearing drive can fail mid-directory before its mount is
            // gone. Never commit a partial file list on a USB read error.
            let read_error = |e: std::io::Error| ScanRunError::Message(format!("{}: {e}", dir.display()));
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if usb => return Err(read_error(e)),
                Err(_) => continue,
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) if usb => return Err(read_error(e)),
                    Err(_) => continue,
                };
                if files.len() & 63 == 0 && cancel.load(Ordering::Acquire) {
                    return Err(ScanRunError::Cancelled);
                }
                let ft = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(e) if usb => return Err(read_error(e)),
                    Err(_) => continue,
                };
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
                    // When indexing the internal TF1 user volume (`/media/tf1` / `GIZLETDATA`),
                    // skip top-level `apps/` and `shared/` (case-insensitive) while still scanning
                    // user folders and deeper subdirectories.
                    if !usb && dir == base_root
                        && crate::storage_v2::is_tf1_excluded_asset_dir(&base_root, &vol.label, &lower)
                    {
                        continue;
                    }
                    stack.push((path, depth + 1));
                } else if ft.is_file() {
                    let Ok(rel_path) = path.strip_prefix(&base_root) else { continue };
                    let rel_str = path_to_posix(rel_path);
                    if !is_safe_relative_path(&rel_str) || !seen_rel.insert(rel_str.clone()) {
                        continue;
                    }
                    if lower.ends_with(".zip") {
                        zips_count += 1;
                    }
                    // Intentionally omit `entry.metadata()` (`lstat`): on FAT32 cards, calling
                    // `lstat` per file inside flat 5,000+ file ROM folders triggers O(N^2) kernel
                    // `vfat_lookup` scans (~50-150s vs <1s for pure `getdents64` `d_type`).
                    files.push(IndexedFileEntry { p: rel_str, s: 0, m: 0 });
                    if files.len() & 127 == 0 {
                        emit(&dir, dirs_count, files.len(), &mut last_report, false, on_progress);
                    }
                }
            }
        }
    }

    emit(&base_root, dirs_count, files.len(), &mut last_report, true, on_progress);
    Ok(VolumeFileIndex {
        version: FILE_INDEX_VERSION,
        volume_key: vol.key.clone(),
        label: vol.label.clone(),
        root: base_root.to_string_lossy().into_owned(),
        scanned_roots: canonical_roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect(),
        indexed_at: now_iso8601(),
        scan_mode: super::ScanMode::Fast,
        dirs_count,
        zips_count,
        dirs,
        files,
    })
}

fn common_ancestor(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let mut cur = first.as_path();
    loop {
        if paths.iter().all(|p| p.starts_with(cur)) {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

fn path_to_posix(rel: &Path) -> String {
    let mut out = String::new();
    for (idx, comp) in rel.components().enumerate() {
        if let Component::Normal(seg) = comp {
            if idx > 0 {
                out.push('/');
            }
            out.push_str(&seg.to_string_lossy());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_file_index_gzip_round_trips_and_deletes_cleanly() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-file-index-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let idx = VolumeFileIndex {
            version: FILE_INDEX_VERSION,
            volume_key: "uuid:8A70-4B24".into(),
            label: "TB_CN_64G".into(),
            root: "/media/tf2".into(),
            scanned_roots: vec!["/media/tf2".into()],
            indexed_at: "2026-12-17T12:00:00Z".into(),
            scan_mode: super::super::ScanMode::Fast,
            dirs_count: 12,
            zips_count: 2,
            dirs: vec!["Roms".into(), "Roms/SFC".into(), "Roms/FC".into()],
            files: vec![
                IndexedFileEntry { p: "Roms/SFC/超级银河战士[简].zip".into(), s: 1_800_000, m: 1700000000 },
                IndexedFileEntry { p: "Roms/FC/超级玛丽.nes".into(), s: 40_976, m: 1700000001 },
            ],
        };
        let bytes = save_volume_file_index(&base, &idx).unwrap();
        assert!(bytes > 0);
        let gz_path = file_index_path(&base, "uuid:8A70-4B24");
        let meta_path = file_index_meta_path_for_gz(&gz_path);
        assert!(meta_path.is_file(), "save_volume_file_index writes .meta.json sidecar");

        let summaries = list_volume_file_index_summaries(&base);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].volume_key, "uuid:8A70-4B24");
        assert_eq!(summaries[0].files_count, 2);

        // Removing .meta.json falls back to gunzip and lazily regenerates the sidecar.
        fs::remove_file(&meta_path).unwrap();
        let regenerated = list_volume_file_index_summaries(&base);
        assert_eq!(regenerated, summaries);
        assert!(meta_path.is_file(), "list_volume_file_index_summaries regenerates missing .meta.json");

        let loaded = load_volume_file_index(&base, "uuid:8A70-4B24").expect("round-trip load");
        assert_eq!(loaded, idx);
        assert!(load_volume_file_index(&base, "uuid:OTHER").is_none());

        delete_volume_file_index(&base, "uuid:8A70-4B24");
        assert!(load_volume_file_index(&base, "uuid:8A70-4B24").is_none());
        assert!(!meta_path.exists(), "delete_volume_file_index removes .meta.json sidecar");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rejects_unsafe_relative_paths() {
        assert!(is_safe_relative_path("Roms/GBA/game.zip"));
        assert!(!is_safe_relative_path(""));
        assert!(!is_safe_relative_path("/etc/passwd"));
        assert!(!is_safe_relative_path("../escape.zip"));
        assert!(!is_safe_relative_path("Roms/../../escape.zip"));
    }
}
