//! Schema 5 local asset slots: manual-only TF2/storage scanner, UUID-keyed
//! index cache (`asset-index.json`), protected user bindings
//! (`asset-bindings.json`), `.zip` single-ROM cache, `runtime-pm` handoff env
//! generation, and Linux read-only bind/OverlayFS mount preparation.
//!
//! # Invariant: Zero Automatic Disk Scanning
//! No function in this module scans user storage on boot, TF2 card plug-in,
//! app install, or app launch. Disk traversal happens ONLY when the user
//! explicitly invokes [`scan_roots`]. App installation reads only the cached
//! `asset-index.json` via [`bind_installed_app_from_cache`].

pub mod aho_corasick;
pub mod file_index;
pub mod jobs;
pub mod rule_tree;
mod usb;
pub use usb::UsbMount;
pub mod zip_inspect;

use crate::apps::{App, AssetKind, DetectRule, Library, Manifest, ManifestAsset};
use base64::Engine as _;
use file_index::VolumeFileIndex;
pub use rule_tree::{ScanMode, ScanPhase, ScanProgress, ScanRunError};
use rule_tree::{
    extract_exact_title_stems, extract_name_tokens, CompiledRuleTree, RootScanStats, RuleSource,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Environment variable passed to ALL Schema 5 apps describing all bound slots
/// (both hosted and local).
pub const ENV_ASSETS_JSON: &str = "GIZLET_ASSETS_JSON";
/// Environment variable passed exclusively to `runtime-pm` apps describing
/// bound local slots so `runtime-pm` mounts them directly onto the OverlayFS.
pub const ENV_LOCAL_ASSETS_JSON: &str = "GIZLET_LOCAL_ASSETS_JSON";
/// Internal root-only handoff environment variable consumed and removed by
/// `gizlet --drop-privileges` before dropping to the app UID.
pub const ENV_INTERNAL_MOUNT_SPEC: &str = "_GIZLET_MOUNT_SPEC";

/// Current schema version of `asset-rules.json`, `asset-index.json`, and `asset-bindings.json`.
pub const RULES_SCHEMA_VERSION: u32 = 2;
pub const RULES_SCHEMA: u32 = RULES_SCHEMA_VERSION;
pub const INDEX_SCHEMA: u32 = 1;
pub const BINDINGS_SCHEMA: u32 = 1;

const RULES_FILE: &str = "asset-rules.json";
const RULES_ETAG_FILE: &str = "asset-rules.etag";
const INDEX_FILE: &str = "asset-index.json";
const BINDINGS_FILE: &str = "asset-bindings.json";

/// Root directory where non-`runtime-pm` apps with `mount == ""` local slots
/// get their private read-only OverlayFS view inside their mount namespace.
pub const APP_VIEW_ROOT: &str = "/run/gizlet-app-view";

/// Provenance of an entry in `device/store/asset-rules.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetRuleSource {
    /// Automatically reconciled from installed Schema 5 apps and services.
    Installed,
    /// Written externally (manually or by another tool); never overwritten or deleted by sync.
    #[default]
    External,
}

/// Local `device/store/asset-rules.json` (schema 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetRulesFile {
    /// Schema version. Defaults to `0` on deserialization so legacy or
    /// missing-schema files are never mistaken for valid v2.
    #[serde(default)]
    pub schema: u32,
    #[serde(default, alias = "generated_at")]
    pub updated_at: String,
    #[serde(default)]
    pub entries: Vec<AssetRuleEntry>,
}

impl Default for AssetRulesFile {
    fn default() -> Self {
        Self {
            schema: RULES_SCHEMA_VERSION,
            updated_at: String::new(),
            entries: Vec::new(),
        }
    }
}

fn default_schema_one() -> u32 {
    1
}

/// One asset-slot entry in `asset-rules.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetRuleEntry {
    #[serde(default)]
    pub source: AssetRuleSource,
    #[serde(default)]
    pub repo: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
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

fn default_true() -> bool {
    true
}

/// Cached local scan results keyed by volume identity (`"uuid:<UUID>"` or `"path:<root>"`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetIndex {
    #[serde(default = "default_schema_one")]
    pub schema: u32,
    #[serde(default)]
    pub volumes: BTreeMap<String, VolumeIndex>,
    /// Volume keys (`uuid:...`) explicitly ignored by the user so plugging them in
    /// does not trigger the first-insert index prompt again.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ignored_volumes: BTreeSet<String>,
}

impl Default for AssetIndex {
    fn default() -> Self {
        Self {
            schema: INDEX_SCHEMA,
            volumes: BTreeMap::new(),
            ignored_volumes: BTreeSet::new(),
        }
    }
}

/// Scan matches belonging to one volume (such as one TF2 SD card UUID).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VolumeIndex {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub scanned_at: String,
    /// Number of regular files captured in this volume's persisted filename index.
    #[serde(default)]
    pub indexed_files: usize,
    /// Number of `.zip` archives present in this volume's filename index.
    #[serde(default)]
    pub indexed_zips: usize,
    /// Number of directories traversed when building this volume's filename index.
    #[serde(default)]
    pub indexed_dirs: usize,
    /// Compressed byte size of `asset-file-index/<hash>.json.gz` on disk.
    #[serde(default)]
    pub file_index_bytes: u64,
    /// Mode used during the most recent scan/match pass on this volume.
    #[serde(default)]
    pub scan_mode: ScanMode,
    /// `matches[app_id][asset_name] -> Vec<IndexMatch>`
    #[serde(default)]
    pub matches: BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>>,
}

impl VolumeIndex {
    /// Count of distinct apps/games with at least one matched slot on this volume.
    pub fn matched_game_count(&self) -> usize {
        self.matches
            .values()
            .filter(|slots| slots.values().any(|list| !list.is_empty()))
            .count()
    }

    /// Total number of individual matched paths across all apps & slots on this volume.
    pub fn total_match_hits(&self) -> usize {
        self.matches
            .values()
            .flat_map(|slots| slots.values())
            .map(Vec::len)
            .sum()
    }
}

/// One matched local path recorded inside [`VolumeIndex`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexMatch {
    /// Local path to the matched directory, bare ROM file, or `.zip` archive.
    pub path: String,
    /// Optional matched subdirectory relative to `path` (from `detect[].root`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub root: String,
    /// Single ROM entry display name when `path` is a `.zip` archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry: Option<String>,
    /// Base64 raw member name bytes when the `.zip` entry is non-UTF-8 (e.g. GBK/Shift-JIS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry_b64: Option<String>,
    /// Index of the matching rule within the slot's `detect[]` array.
    #[serde(default)]
    pub rule_index: usize,
    /// True when the matching rule required a cryptographic hash (`sha256` / `head_sha256`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hash_verified: bool,
}

impl IndexMatch {
    /// Returns the effective path to mount/bind (`path/root` when `root` is non-empty).
    pub fn effective_path(&self) -> String {
        if self.root.is_empty() {
            self.path.clone()
        } else {
            Path::new(&self.path)
                .join(&self.root)
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// How an app slot is bound locally.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BindingMode {
    /// Manually picked by the user; highest priority, never overwritten by index rebuilds.
    Manual,
    /// Unpacked into `/data/device/user-assets/<id>/<name>/`; never overwritten by index rebuilds.
    Unpacked,
    /// Automatically linked from `asset-index.json`.
    Auto,
}

impl BindingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Unpacked => "unpacked",
            Self::Auto => "auto",
        }
    }

    pub fn is_protected(self) -> bool {
        matches!(self, Self::Manual | Self::Unpacked)
    }
}

/// Persisted local binding for one `(app_id, slot_name)` pair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotBinding {
    pub mode: BindingMode,
    #[serde(default)]
    pub kind: AssetKind,
    /// Volume key (`"uuid:<UUID>"` or `"path:<root>"`) when backed by external/local storage;
    /// `None` for `Unpacked` copies stored in `/data/device/user-assets/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    /// Original mount root of `volume` when the binding was created (used to relocate if mountpoint shifts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_root: Option<String>,
    /// Local path (dir, bare file, `.zip` archive, or `user-assets/<id>/<name>`).
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry_b64: Option<String>,
}

/// Persisted local slot bindings across all installed apps (`asset-bindings.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetBindings {
    #[serde(default = "default_schema_one")]
    pub schema: u32,
    /// `apps[app_id][slot_name] -> SlotBinding`
    #[serde(default)]
    pub apps: BTreeMap<String, BTreeMap<String, SlotBinding>>,
}

impl Default for AssetBindings {
    fn default() -> Self {
        Self { schema: BINDINGS_SCHEMA, apps: BTreeMap::new() }
    }
}

/// One mounted filesystem volume visible to the scanner / resolver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    /// `uuid:<UUID>` for known volumes. Unidentified USB media use a key scoped
    /// to this mount, other paths fall back to `path:<root>`.
    pub key: String,
    pub label: String,
    pub mount_root: PathBuf,
}

/// Snapshot of currently mounted volumes (real Linux `/proc/self/mountinfo` or test fixture).
#[derive(Clone, Debug, Default)]
pub struct MountedVolumes {
    pub volumes: Vec<VolumeInfo>,
    usb: Vec<UsbMount>,
}

impl MountedVolumes {
    /// Probes currently mounted volumes without scanning any files.
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            detect_linux_volumes()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::default()
        }
    }

    /// Constructs a mounted-volume table from explicit entries (for tests and custom roots).
    pub fn from_volumes(volumes: Vec<VolumeInfo>) -> Self {
        Self { volumes, usb: Vec::new() }
    }

    /// An ejected TF2 can leave an empty directory on /media's tmpfs. On the
    /// handheld, neither the scanner nor the file picker should offer that stub.
    pub fn media_root_present(&self, prefix: &Path, path: &Path) -> bool {
        if gizlet_base::paths::is_system_data_root(prefix) {
            self.volumes.iter().any(|v| v.mount_root == path)
        } else {
            path.is_dir()
        }
    }

    /// Default starting directory for local asset browsing and manual path entry:
    /// 1. Mounted TF2 root (respecting `disks.conf` and legacy `*-disks.conf`),
    /// 2. Active TF1 public volume (`/media/tf1` or `GIZLET_TF1_PUBLIC_ROOT`),
    /// 3. First other mounted default scan root (USB drive / eMMC partition),
    /// 4. `/home` (when present), `$HOME`, or `/`.
    pub fn default_browse_root(&self, prefix: &Path) -> PathBuf {
        let tf1_public = crate::storage_v2::detect_tf1(prefix).map(|t| t.public_root);
        self.default_browse_root_with_tf1(prefix, tf1_public.as_deref())
    }

    /// Variant of [`Self::default_browse_root`] accepting an explicit TF1 public root.
    pub fn default_browse_root_with_tf1(
        &self,
        prefix: &Path,
        tf1_public_root: Option<&Path>,
    ) -> PathBuf {
        if let Some(tf2) = crate::storage_v2::tf2_mount(prefix) {
            if self.media_root_present(prefix, &tf2) {
                return tf2;
            }
        }
        if let Some(tf1) = tf1_public_root {
            if is_existing_dir(tf1) && !is_forbidden_path(tf1, true) {
                return tf1.to_path_buf();
            }
        }
        let default_tf1 = Path::new(crate::storage_v2::TF1_PUBLIC_ROOT);
        if self.media_root_present(prefix, default_tf1) {
            return default_tf1.to_path_buf();
        }
        if let Some(first_scan) = self
            .default_scan_roots_with_tf1(prefix, tf1_public_root)
            .into_iter()
            .next()
        {
            return first_scan;
        }
        let home = Path::new("/home");
        if home.is_dir() {
            return home.to_path_buf();
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    /// Returns default manual scan roots on Gizlet OS (mounted USB drives, TF1, TF2, eMMC,
    /// or custom `/media/*` directories configured in `disks.conf` or legacy `*-disks.conf`).
    /// Never called automatically; only used when the user triggers a manual scan without `--root`.
    pub fn default_scan_roots(&self) -> Vec<PathBuf> {
        self.default_scan_roots_for_prefix(Path::new(gizlet_base::paths::system_data_root()))
    }

    /// Like [`Self::default_scan_roots`], reading optional disk remap config under `prefix`.
    pub fn default_scan_roots_for_prefix(&self, prefix: &Path) -> Vec<PathBuf> {
        let tf1_public = crate::storage_v2::detect_tf1(prefix).map(|t| t.public_root);
        self.default_scan_roots_with_tf1(prefix, tf1_public.as_deref())
    }

    /// Like [`Self::default_scan_roots_for_prefix`], with an explicit optional TF1 public root
    /// (e.g. `/media/tf1`). Never returns protected system directories (such as
    /// `/run/gizlet/tf1-rw/mnt` or `/run/gizlet/profile`) and never matches arbitrary paths by
    /// volume label alone (on 3-partition cards `p3` ext4 is also labeled `GIZLETDATA`).
    pub fn default_scan_roots_with_tf1(
        &self,
        prefix: &Path,
        tf1_public_root: Option<&Path>,
    ) -> Vec<PathBuf> {
        let configured = crate::storage_v2::configured_disk_mounts(prefix);
        let mut roots = Vec::new();
        let mut seen_canon: HashSet<PathBuf> = HashSet::new();
        let mut push_root = |p: PathBuf| {
            if !is_existing_dir(&p) || is_forbidden_path(&p, true) {
                return;
            }
            let Ok(canon) = fs::canonicalize(&p) else { return };
            if is_forbidden_path(&canon, true) {
                return;
            }
            if seen_canon.insert(canon) {
                roots.push(p);
            }
        };

        if let Some(tf1_root) = tf1_public_root {
            push_root(tf1_root.to_path_buf());
        }
        if let Some((tf2_root, emmc_root)) = &configured {
            if self.media_root_present(prefix, tf2_root) {
                push_root(tf2_root.clone());
            }
            if let Ok(entries) = fs::read_dir(emmc_root) {
                let mut parts: Vec<PathBuf> = entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        let p = e.path();
                        if name.starts_with('p') && is_existing_dir(&p) { Some(p) } else { None }
                    })
                    .collect();
                parts.sort();
                for p in parts {
                    push_root(p);
                }
            }
        }
        let tf2_str = configured.as_ref().map(|(t, _)| t.to_string_lossy().into_owned());
        let emmc_prefix = configured
            .as_ref()
            .map(|(_, e)| format!("{}/p", e.to_string_lossy().trim_end_matches('/')));
        for v in &self.volumes {
            let s = v.mount_root.to_string_lossy();
            let is_tf1 = crate::storage_v2::is_tf1_volume_root(&v.mount_root)
                || tf1_public_root.is_some_and(|r| v.mount_root == r)
                || s == "/media/tf1";
            let is_tf2 = tf2_str.as_deref() == Some(s.as_ref()) || s == "/media/tf2";
            let is_emmc = emmc_prefix
                .as_deref()
                .is_some_and(|p| s.starts_with(p))
                || s.starts_with("/media/emmc/p");
            if is_tf1 || is_tf2 || is_emmc {
                push_root(v.mount_root.clone());
            }
        }
        // USB roots come exclusively from the mount snapshot, never from a
        // directory listing. Ejected disks may leave empty directories behind.
        for mount in &self.usb {
            let root = mount.root();
            if seen_canon.insert(root.clone()) {
                roots.push(root);
            }
        }
        roots
    }

    /// Returns metadata for each currently mounted UUID-identified default scan root
    /// (TF1 / TF2 / eMMC / USB) without traversing any files on disk.
    /// Mounts lacking a real filesystem UUID (`path:...`) or ephemeral attachment-only
    /// keys (`usb:...`) are skipped so storage cards are identified strictly by UUID.
    pub fn scannable_volumes(&self, prefix: &Path) -> Vec<VolumeInfo> {
        self.default_scan_roots_for_prefix(prefix)
            .into_iter()
            .filter_map(|root| {
                let vol = self.volume_for_path(&root);
                if is_forbidden_path(&vol.mount_root, true) || !is_uuid_volume_key(&vol.key) {
                    return None;
                }
                Some(vol)
            })
            .collect()
    }

    /// Returns currently mounted default scan roots whose volume already has a persisted
    /// filename index (`asset-file-index/<hash>.json.gz`) for implicit `ScanMode::Rematch`.
    pub fn rematchable_roots_for_prefix(&self, prefix: &Path) -> Vec<PathBuf> {
        Self::filter_rematchable_roots(prefix, self.scannable_volumes(prefix))
    }

    /// Pure filtering helper for implicit `ScanMode::Rematch` over a volume list.
    pub fn filter_rematchable_roots(
        prefix: &Path,
        volumes: impl IntoIterator<Item = VolumeInfo>,
    ) -> Vec<PathBuf> {
        volumes
            .into_iter()
            .filter(|v| {
                !is_forbidden_path(&v.mount_root, true)
                    && file_index::file_index_path(prefix, &v.key).is_file()
            })
            .map(|v| v.mount_root)
            .collect()
    }

    /// Returns the first currently mounted identifiable external volume (`uuid:...`) that has
    /// never been indexed, has not been ignored by the user, and has not been dismissed during
    /// the current mount session. Used for the one-time new-card prompt on insertion.
    pub fn unindexed_promptable_volume(
        &self,
        prefix: &Path,
        index: &AssetIndex,
        dismissed: &BTreeSet<String>,
    ) -> Option<VolumeInfo> {
        Self::unindexed_promptable_volume_in(self.scannable_volumes(prefix), index, dismissed)
    }

    /// Pure selection logic over an explicit volume list (exposed for tests and caller filtering).
    /// Internal TF1 user volume (`/media/tf1` / `GIZLETDATA`) is never treated as an external card.
    pub fn unindexed_promptable_volume_in(
        volumes: impl IntoIterator<Item = VolumeInfo>,
        index: &AssetIndex,
        dismissed: &BTreeSet<String>,
    ) -> Option<VolumeInfo> {
        volumes.into_iter().find(|vol| {
            vol.key.starts_with("uuid:")
                && !crate::storage_v2::is_tf1_volume_root(&vol.mount_root)
                && (usb::is_usb_root(&vol.mount_root)
                    || !vol.label.eq_ignore_ascii_case(crate::storage_v2::P4_LABEL_V2))
                && !is_forbidden_path(&vol.mount_root, true)
                && !index.volumes.contains_key(&vol.key)
                && !index.ignored_volumes.contains(&vol.key)
                && !dismissed.contains(&vol.key)
        })
    }

    /// Finds the most specific mounted volume containing `path`, falling back to `path:<path>`.
    pub fn volume_for_path(&self, path: &Path) -> VolumeInfo {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut best: Option<&VolumeInfo> = None;
        let mut best_len = 0usize;
        for v in &self.volumes {
            let v_canon = fs::canonicalize(&v.mount_root).unwrap_or_else(|_| v.mount_root.clone());
            let matched_len = if canonical.starts_with(&v_canon) {
                Some(v_canon.as_os_str().len())
            } else if path.starts_with(&v.mount_root) {
                Some(v.mount_root.as_os_str().len())
            } else {
                None
            };
            if let Some(len) = matched_len {
                if len >= best_len {
                    best = Some(v);
                    best_len = len;
                }
            }
        }
        if let Some(v) = best {
            return v.clone();
        }
        let s = canonical.to_string_lossy().into_owned();
        let label = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| s.clone());
        VolumeInfo { key: format!("path:{s}"), label, mount_root: canonical }
    }

    /// Returns true if `volume_key` is available for asset lookup.
    pub fn is_volume_mounted(&self, volume_key: &str) -> bool {
        if volume_key.starts_with("uuid:") || volume_key.starts_with("usb:") {
            return self.find_volume_including_rootfs(volume_key).is_some();
        }
        volume_key.strip_prefix("path:").is_some_and(|root| {
            let root = Path::new(root);
            if cfg!(feature = "gizlet-os") && root.parent() == Some(Path::new("/media")) {
                return self.find_volume_including_rootfs(volume_key).is_some();
            }
            self.find_volume_including_rootfs(volume_key).is_some()
                || (!is_forbidden_path(root, true) && root.exists())
        })
    }

    /// Finds a mount that can be used as a scan root or relocation destination.
    pub fn find_volume(&self, volume_key: &str) -> Option<&VolumeInfo> {
        self.volumes
            .iter()
            .find(|v| v.key == volume_key && !is_forbidden_path(&v.mount_root, true))
    }

    // An explicitly scanned subtree can belong to the root filesystem.
    fn find_volume_including_rootfs(&self, volume_key: &str) -> Option<&VolumeInfo> {
        self.find_volume(volume_key).or_else(|| {
            self.volumes
                .iter()
                .find(|v| v.key == volume_key && v.mount_root == Path::new("/"))
        })
    }

    /// Resolves `stored_path` for `volume_key`, preserving an existing matching mount root
    /// (so bind mounts sharing one filesystem UUID such as `/data`, `/home`, and
    /// `/run/gizlet/profile` are never cross-relocated) and remapping its relative suffix only
    /// when the exact same volume (`uuid:<UUID>` or `uuid:<UUID>:<fs_root>`) moved to a new
    /// mountpoint.
    pub fn resolve_bound_path(
        &self,
        volume_key: Option<&str>,
        volume_root: Option<&str>,
        stored_path: &str,
    ) -> Option<PathBuf> {
        let raw = PathBuf::from(stored_path);
        let Some(vk) = volume_key else {
            return Some(raw);
        };
        if is_forbidden_path(&raw, true) || !self.is_volume_mounted(vk) {
            return None;
        }
        if let Some(old_root) = volume_root {
            let old = Path::new(old_root);
            let old_canon = fs::canonicalize(old).ok();
            let sub_prefix = vk.starts_with("uuid:").then(|| format!("{vk}:/"));
            // 1) Preserve an existing matching mount root (exact key OR a subtree bind mount
            //    sharing a legacy bare `uuid:<UUID>` key) without relocating.
            let same_root_still_mounted = self.volumes.iter().any(|v| {
                let key_ok = v.key == vk
                    || sub_prefix
                        .as_deref()
                        .is_some_and(|pref| v.key.starts_with(pref));
                if !key_ok {
                    return false;
                }
                if v.mount_root == old {
                    return true;
                }
                match (&old_canon, fs::canonicalize(&v.mount_root).ok()) {
                    (Some(a), Some(b)) => a == &b,
                    _ => false,
                }
            });
            if same_root_still_mounted {
                return Some(raw);
            }
            // 2) Only relocate to an exact-key match (same filesystem UUID AND same fs_root).
            if let Some(v) = self.find_volume(vk) {
                if old != v.mount_root {
                    if let Ok(rel) = raw.strip_prefix(old) {
                        return Some(v.mount_root.join(rel));
                    }
                }
            }
        }
        Some(raw)
    }
}

fn is_existing_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir())
}

// ── Paths & Persistence ──────────────────────────────────────────────────────

pub fn store_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/store")
}

pub fn rules_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join(RULES_FILE)
}

pub fn rules_lock_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join("asset-rules.lock")
}

pub fn rules_etag_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join(RULES_ETAG_FILE)
}

pub fn index_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join(INDEX_FILE)
}

pub fn index_lock_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join("asset-index.lock")
}

pub fn bindings_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join(BINDINGS_FILE)
}

pub fn bindings_lock_path(prefix: &Path) -> PathBuf {
    store_dir(prefix).join("asset-bindings.lock")
}

fn lock_store_file(path: &Path) -> Result<gizlet_base::FileLock, String> {
    gizlet_base::FileLock::lock(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn try_read_v2_rules(prefix: &Path) -> Option<AssetRulesFile> {
    let text = fs::read_to_string(rules_path(prefix)).ok()?;
    let parsed: AssetRulesFile = serde_json::from_str(&text).ok()?;
    (parsed.schema == RULES_SCHEMA_VERSION).then_some(parsed)
}

/// Loads `asset-rules.json` from local storage.
/// Returns an empty `schema: 2` [`AssetRulesFile`] if the file is missing, unreadable,
/// invalid JSON, or has `schema != 2` (including legacy `schema: 1` files).
pub fn load_rules(prefix: &Path) -> AssetRulesFile {
    try_read_v2_rules(prefix).unwrap_or_default()
}

fn sort_rule_entries(entries: &mut [AssetRuleEntry]) {
    entries.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then_with(|| a.asset.cmp(&b.asset))
            .then_with(|| a.source.cmp(&b.source))
    });
}

fn installed_entries_for_manifest(manifest: &Manifest, repo: &str) -> Vec<AssetRuleEntry> {
    if manifest.schema() < 5
        || manifest.kind() == crate::apps::Kind::Runtime
        || manifest.is_generic_rom_descriptor()
    {
        return Vec::new();
    }
    manifest
        .assets
        .iter()
        .filter(|asset| !asset.detect.is_empty())
        .map(|asset| AssetRuleEntry {
            source: AssetRuleSource::Installed,
            repo: repo.to_string(),
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            names: manifest.names.clone(),
            asset: asset.name.clone(),
            kind: asset.kind,
            mount: asset.mount.clone(),
            required: asset.required,
            download: asset.download,
            detect: asset.detect.clone(),
        })
        .collect()
}

fn write_rules_unlocked(prefix: &Path, rules: &AssetRulesFile) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::AtomicU64;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = store_dir(prefix);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = rules_path(prefix);
    let bytes = serde_json::to_vec_pretty(rules).map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let candidate = dir.join(format!(".asset-rules.{pid}.{seq}.{nanos}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", candidate.display())),
        }
    };
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {err}", tmp.display()));
    }
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{} -> {}: {err}", tmp.display(), path.display()));
    }
    gizlet_base::sync_parent_dir(&path).map_err(|e| format!("{}: {e}", dir.display()))
}

fn remove_legacy_etag_unlocked(prefix: &Path) -> Result<bool, String> {
    let etag_path = rules_etag_path(prefix);
    match fs::remove_file(&etag_path) {
        Ok(()) => {
            let _ = gizlet_base::sync_parent_dir(&etag_path);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", etag_path.display())),
    }
}

fn prune_orphaned_index_entries(prefix: &Path, keep_ids: &BTreeSet<String>) -> Result<usize, String> {
    if !index_path(prefix).is_file() {
        return Ok(0);
    }
    update_index(prefix, |index| {
        let has_candidate = index
            .volumes
            .values()
            .any(|vol| vol.matches.keys().any(|id| !keep_ids.contains(id)));
        if !has_candidate {
            return Ok((false, 0));
        }
        // Re-read the atomically-replaced `asset-rules.json` without taking `asset-rules.lock`
        // so an entry added after we released `asset-rules.lock` is never pruned.
        let latest_rule_ids: HashSet<String> = load_rules(prefix)
            .entries
            .into_iter()
            .map(|e| e.id)
            .collect();
        let mut removed = 0usize;
        for vol in index.volumes.values_mut() {
            let before = vol.matches.len();
            vol.matches
                .retain(|app_id, _| keep_ids.contains(app_id) || latest_rule_ids.contains(app_id));
            removed += before - vol.matches.len();
        }
        Ok((removed > 0, removed))
    })
}

fn prune_app_from_index(prefix: &Path, app_id: &str) -> Result<bool, String> {
    if !index_path(prefix).is_file() {
        return Ok(false);
    }
    update_index(prefix, |index| {
        let present = index
            .volumes
            .values()
            .any(|vol| vol.matches.contains_key(app_id));
        if !present {
            return Ok((false, false));
        }
        // Lock-free atomic check so a concurrent re-install or external rule isn't pruned.
        if load_rules(prefix).entries.iter().any(|e| e.id == app_id) {
            return Ok((false, false));
        }
        let mut changed = false;
        for vol in index.volumes.values_mut() {
            if vol.matches.remove(app_id).is_some() {
                changed = true;
            }
        }
        Ok((changed, changed))
    })
}

/// Reconciles `device/store/asset-rules.json` (schema 2) against all currently installed
/// Schema 5 apps and services (preserving `external` entries intact), removes any legacy
/// `asset-rules.etag`, and prunes orphaned `app_id` entries from `asset-index.json` once
/// `asset-rules.lock` is released.
///
/// Only rewrites `asset-rules.json` when missing, invalid/`schema != 2`, or when the
/// sorted `entries` differ from disk. Never nests `asset-rules.lock` with `asset-index.lock`.
pub fn sync_local_rules(library: &Library) -> Result<AssetRulesFile, String> {
    let apps = library.scan_without_rules_sync();
    sync_local_rules_impl(library, &apps, None)
}

fn sync_local_rules_impl(
    library: &Library,
    apps: &[App],
    override_pkg: Option<(&Manifest, &str)>,
) -> Result<AssetRulesFile, String> {
    let prefix = library.prefix();
    let origins = crate::store::Store::new(library).origins();
    let mut installed_ids: BTreeSet<String> = BTreeSet::new();
    let mut installed_entries: Vec<AssetRuleEntry> = Vec::new();
    let override_id = override_pkg.map(|(m, _)| m.id.as_str());

    for pkg in apps.iter().cloned().chain(library.service_packages()) {
        if pkg.manifest.kind() == crate::apps::Kind::Runtime
            || pkg.manifest.is_generic_rom_descriptor()
        {
            continue;
        }
        installed_ids.insert(pkg.id().to_string());
        if override_id == Some(pkg.id()) {
            continue;
        }
        let repo = origins.get(pkg.id()).map(|o| o.repo.as_str()).unwrap_or("");
        installed_entries.extend(installed_entries_for_manifest(&pkg.manifest, repo));
    }
    if let Some((manifest, repo)) = override_pkg {
        if manifest.kind() != crate::apps::Kind::Runtime && !manifest.is_generic_rom_descriptor() {
            installed_ids.insert(manifest.id.clone());
            installed_entries.extend(installed_entries_for_manifest(manifest, repo));
        }
    }

    let (result, should_prune, keep_ids) = {
        let _lock = lock_store_file(&rules_lock_path(prefix))?;
        let _ = remove_legacy_etag_unlocked(prefix)?;
        let existing_v2 = try_read_v2_rules(prefix);
        let mut combined = installed_entries;
        let (needs_write, should_prune, existing_updated_at) = match existing_v2 {
            Some(prev) => {
                let removed_installed = prev
                    .entries
                    .iter()
                    .filter(|e| e.source == AssetRuleSource::Installed)
                    .any(|e| !installed_ids.contains(&e.id));
                combined.extend(
                    prev.entries
                        .iter()
                        .filter(|e| e.source == AssetRuleSource::External)
                        .cloned(),
                );
                sort_rule_entries(&mut combined);
                let changed = combined != prev.entries;
                (changed, removed_installed, Some(prev.updated_at))
            }
            None => {
                sort_rule_entries(&mut combined);
                (true, true, None)
            }
        };
        let rules = if needs_write {
            let next = AssetRulesFile {
                schema: RULES_SCHEMA_VERSION,
                updated_at: now_iso8601(),
                entries: combined,
            };
            write_rules_unlocked(prefix, &next)?;
            next
        } else {
            AssetRulesFile {
                schema: RULES_SCHEMA_VERSION,
                updated_at: existing_updated_at.unwrap_or_default(),
                entries: combined,
            }
        };
        let mut keep = installed_ids;
        for entry in &rules.entries {
            keep.insert(entry.id.clone());
        }
        (rules, should_prune, keep)
    };

    if should_prune {
        let _ = prune_orphaned_index_entries(prefix, &keep_ids);
    }
    Ok(result)
}

/// Like [`sync_local_rules`], skipping instead of blocking when `device/store/.lock` or
/// `apps/.lock` is currently held by a concurrent install/uninstall. Returns `true` when
/// reconciliation ran, or `false` if deferred due to a busy lock.
pub fn try_sync_local_rules(library: &Library) -> bool {
    let dir = store_dir(library.prefix());
    let _store_lock = if dir.is_dir() {
        match gizlet_base::FileLock::try_lock(&dir.join(".lock")) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) | Err(_) => return false,
        }
    } else {
        None
    };
    let Some(_lib_lock) = library.try_lock_exclusive() else {
        return false;
    };
    let _ = sync_local_rules(library);
    true
}

/// Updates only the `installed` entries for `manifest.id` in `asset-rules.json`, preserving
/// all other `installed` entries and all `external` entries. If `asset-rules.json` is missing,
/// unreadable, invalid JSON, or `schema != 2`, falls back to a full reconciliation so other
/// already-installed packages are retained.
pub fn upsert_installed_rules_for_package(
    library: &Library,
    manifest: &Manifest,
    repo: &str,
) -> Result<AssetRulesFile, String> {
    let prefix = library.prefix();
    if manifest.kind() == crate::apps::Kind::Runtime {
        return Ok(load_rules(prefix));
    }
    let new_entries = installed_entries_for_manifest(manifest, repo);
    {
        let _lock = lock_store_file(&rules_lock_path(prefix))?;
        if let Some(mut rules) = try_read_v2_rules(prefix) {
            let _ = remove_legacy_etag_unlocked(prefix)?;
            let mut next_entries: Vec<AssetRuleEntry> = rules
                .entries
                .iter()
                .filter(|e| !(e.source == AssetRuleSource::Installed && e.id == manifest.id))
                .cloned()
                .collect();
            next_entries.extend(new_entries);
            sort_rule_entries(&mut next_entries);
            if next_entries != rules.entries {
                rules.entries = next_entries;
                rules.updated_at = now_iso8601();
                write_rules_unlocked(prefix, &rules)?;
            }
            return Ok(rules);
        }
    }
    let apps = library.scan_without_rules_sync();
    sync_local_rules_impl(library, &apps, Some((manifest, repo)))
}

/// Removes all `installed` entries for `app_id` from `asset-rules.json`, preserving any
/// `external` entries. If `app_id` has no remaining `external` entry, prunes `app_id` from
/// `asset-index.json` after releasing `asset-rules.lock`.
pub fn remove_installed_rules_for_package(prefix: &Path, app_id: &str) -> Result<(), String> {
    if !store_dir(prefix).is_dir() {
        return Ok(());
    }
    let has_external = {
        let _lock = lock_store_file(&rules_lock_path(prefix))?;
        if let Some(mut rules) = try_read_v2_rules(prefix) {
            let before = rules.entries.len();
            rules
                .entries
                .retain(|e| !(e.source == AssetRuleSource::Installed && e.id == app_id));
            if rules.entries.len() != before {
                rules.updated_at = now_iso8601();
                write_rules_unlocked(prefix, &rules)?;
            }
            rules
                .entries
                .iter()
                .any(|e| e.source == AssetRuleSource::External && e.id == app_id)
        } else {
            false
        }
    };
    if !has_external {
        let _ = prune_app_from_index(prefix, app_id);
    }
    Ok(())
}

pub fn load_index(prefix: &Path) -> AssetIndex {
    let Ok(text) = fs::read_to_string(index_path(prefix)) else {
        return AssetIndex::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_index_unlocked(prefix: &Path, index: &AssetIndex) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(index).map_err(|e| e.to_string())?;
    gizlet_base::write_atomic(&index_path(prefix), &bytes).map_err(|e| e.to_string())
}

pub fn save_index(prefix: &Path, index: &AssetIndex) -> Result<(), String> {
    let _lock = lock_store_file(&index_lock_path(prefix))?;
    save_index_unlocked(prefix, index)
}

/// Runs an exclusive read-modify-write transaction on `asset-index.json` under
/// `<store_dir>/asset-index.lock`, reloading the latest file after acquiring the lock.
pub fn update_index<T>(
    prefix: &Path,
    f: impl FnOnce(&mut AssetIndex) -> Result<(bool, T), String>,
) -> Result<T, String> {
    let _lock = lock_store_file(&index_lock_path(prefix))?;
    let mut index = load_index(prefix);
    let (changed, result) = f(&mut index)?;
    if changed {
        save_index_unlocked(prefix, &index)?;
    }
    Ok(result)
}

pub fn load_bindings(prefix: &Path) -> AssetBindings {
    let Ok(text) = fs::read_to_string(bindings_path(prefix)) else {
        return AssetBindings::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_bindings_unlocked(prefix: &Path, bindings: &AssetBindings) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(bindings).map_err(|e| e.to_string())?;
    gizlet_base::write_atomic(&bindings_path(prefix), &bytes).map_err(|e| e.to_string())
}

pub fn save_bindings(prefix: &Path, bindings: &AssetBindings) -> Result<(), String> {
    let _lock = lock_store_file(&bindings_lock_path(prefix))?;
    save_bindings_unlocked(prefix, bindings)
}

/// Runs an exclusive read-modify-write transaction on `asset-bindings.json` under
/// `<store_dir>/asset-bindings.lock`, reloading the latest file after acquiring the lock
/// so concurrent scans, manual binds, archive imports, and Store updates never clobber
/// each other.
pub fn update_bindings<T>(
    prefix: &Path,
    f: impl FnOnce(&mut AssetBindings) -> Result<(bool, T), String>,
) -> Result<T, String> {
    let _lock = lock_store_file(&bindings_lock_path(prefix))?;
    let mut bindings = load_bindings(prefix);
    let (changed, result) = f(&mut bindings)?;
    if changed {
        save_bindings_unlocked(prefix, &bindings)?;
    }
    Ok(result)
}

/// Runs an atomic read-modify-write transaction across both `asset-index.json`
/// and `asset-bindings.json`, always acquiring `asset-index.lock` before
/// `asset-bindings.lock` to prevent deadlocks and keep bindings consistent with
/// concurrent scans, volume index removals, and post-install cache binding.
pub fn update_index_and_bindings<T>(
    prefix: &Path,
    f: impl FnOnce(&mut AssetIndex, &mut AssetBindings) -> Result<(bool, bool, T), String>,
) -> Result<T, String> {
    let _index_lock = lock_store_file(&index_lock_path(prefix))?;
    let _bindings_lock = lock_store_file(&bindings_lock_path(prefix))?;
    let mut index = load_index(prefix);
    let mut bindings = load_bindings(prefix);
    let (index_changed, bindings_changed, result) = f(&mut index, &mut bindings)?;
    if index_changed {
        save_index_unlocked(prefix, &index)?;
    }
    if bindings_changed {
        save_bindings_unlocked(prefix, &bindings)?;
    }
    Ok(result)
}

// ── Security Hardening & Path Blacklist ──────────────────────────────────────

/// Directory basenames that must never be entered during scanning or bound manually.
pub fn is_forbidden_dir_name(lower: &str) -> bool {
    matches!(
        lower,
        ".ssh"
            | ".gnupg"
            | ".aws"
            | ".kube"
            | "keychains"
            | "node_modules"
            | ".git"
            | "$recycle.bin"
            | "system volume information"
            | ".spotlight-v100"
            | ".trashes"
            | ".fseventsd"
    )
}

/// Returns true if `path` is a user home root directory (`/home` itself, `/Users`,
/// `/Users/<user>` on macOS, or `$HOME` itself).
///
/// Regular files (e.g. `/home/game.gba` or `$HOME/game.gba`) and children directly under
/// Gizlet OS's shared `/home` (e.g. `/home/GameData`) are NOT treated as home roots;
/// sensitive subdirectories such as `/home/.ssh` remain blocked by [`is_forbidden_dir_name`].
pub fn is_home_root(path: &Path) -> bool {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()) {
        return false;
    }
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if matches!(comps.as_slice(), [a] if a == "home" || a == "users") {
        return true;
    }
    if matches!(comps.as_slice(), [a, _] if a == "users") {
        return true;
    }
    if let Ok(home) = std::env::var("HOME") {
        let hp = PathBuf::from(&home);
        if path == hp {
            return true;
        }
        if let (Ok(ca), Ok(cb)) = (fs::canonicalize(path), fs::canonicalize(&hp)) {
            if ca == cb {
                return true;
            }
        }
    }
    false
}

/// Returns true if `path` is in the forbidden sensitive-path list.
///
/// When `for_scan` is `false` (manual binding), home roots (`/home/<user>`) are
/// also rejected so a user cannot bind their entire home directory to an app.
pub fn is_forbidden_path(path: &Path, for_scan: bool) -> bool {
    if !path.is_absolute() {
        return true;
    }
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    // Root directory `/` is always forbidden.
    if comps.is_empty() {
        return true;
    }
    // System trees.
    let first = comps[0].as_str();
    if matches!(
        first,
        "system" | "etc" | "proc" | "sys" | "dev" | "usr" | "root" | "sbin" | "bin" | "boot" | "lib" | "lib64" | "windows" | "run"
    ) {
        return true;
    }
    if comps.len() >= 2 && first == "private" && matches!(comps[1].as_str(), "etc" | "var") {
        // Allow macOS `/private/var/folders/...` (std::env::temp_dir) while blocking `/private/etc` and `/private/var/root`.
        if comps[1] == "etc" || (comps.len() >= 3 && comps[2] == "root") {
            return true;
        }
    }
    if comps.len() >= 2 && first == "var" && matches!(comps[1].as_str(), "run" | "root") {
        return true;
    }
    // Any forbidden directory component or `AppData/Roaming`.
    for (i, c) in comps.iter().enumerate() {
        if is_forbidden_dir_name(c) {
            return true;
        }
        if c == "appdata" && comps.get(i + 1).is_some_and(|next| next == "roaming") {
            return true;
        }
    }
    !for_scan && is_home_root(path)
}

/// Validates a user-chosen local path for manual binding:
/// - must be absolute and contain no `..`
/// - must exist and NOT be a symlink (`lstat`)
/// - neither raw nor canonical path may fall in the sensitive blacklist (including home root)
/// - file type must match `expected_kind` (and files must be non-empty)
pub fn validate_manual_path(path: &Path, expected_kind: AssetKind) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("path must be absolute".into());
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("path must not contain '..'".into());
    }
    if is_forbidden_path(path, false) {
        return Err(format!("refusing to bind protected path {}", path.display()));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to bind symbolic link {}", path.display()));
    }
    let canonical = fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if is_forbidden_path(&canonical, false) {
        return Err(format!("refusing to bind protected path {}", canonical.display()));
    }
    match expected_kind {
        AssetKind::Dir => {
            if !meta.file_type().is_dir() {
                return Err(format!("{} is not a directory", canonical.display()));
            }
        }
        AssetKind::File => {
            if !meta.file_type().is_file() {
                return Err(format!("{} is not a regular file", canonical.display()));
            }
            if meta.len() == 0 {
                return Err(format!("{} is empty", canonical.display()));
            }
        }
    }
    Ok(canonical)
}

// ── Manual Scanning & Index Rebuild ──────────────────────────────────────────

/// Summary returned to CLI / UI after a manual scan completes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanSummary {
    pub scanned_roots: Vec<String>,
    pub volumes_updated: usize,
    pub rule_count: usize,
    pub files_visited: usize,
    pub dirs_visited: usize,
    pub zips_inspected: usize,
    pub matches_found: usize,
    #[serde(default)]
    pub matched_games: usize,
    #[serde(default)]
    pub matched_installed_games: usize,
    #[serde(default)]
    pub matched_installable_games: usize,
    pub auto_bindings_updated: usize,
    pub protected_bindings_preserved: usize,
    pub compile_ms: u64,
    #[serde(default)]
    pub index_ms: u64,
    #[serde(default)]
    pub match_ms: u64,
    pub scan_ms: u64,
    #[serde(default)]
    pub scan_mode: ScanMode,
}

/// Persists `volume_key` in `asset-index.json`'s `ignored_volumes` list so inserting
/// that card will no longer trigger the first-insert index prompt.
pub fn ignore_volume(prefix: &Path, volume_key: &str) -> Result<bool, String> {
    update_index(prefix, |index| {
        let added = index.ignored_volumes.insert(volume_key.to_string());
        Ok((added, added))
    })
}

/// Removes `volume_key` from `asset-index.json`'s `ignored_volumes` list.
pub fn unignore_volume(prefix: &Path, volume_key: &str) -> Result<bool, String> {
    update_index(prefix, |index| {
        let removed = index.ignored_volumes.remove(volume_key);
        Ok((removed, removed))
    })
}

/// Flattens `rules_file` into [`RuleSource`] entries (`installed` entries take precedence
/// over `external` entries for the same `(id, asset)`).
pub fn collect_rule_sources(rules_file: &AssetRulesFile) -> Vec<RuleSource> {
    collect_rule_sources_and_hints(rules_file).0
}

/// Collects flattened [`RuleSource`] entries together with per-app multilingual filename tokens
/// for fast filename-first `.zip` candidate selection directly from `rules_file.entries`.
/// `Installed` entries take precedence over `External` entries for the same `(id, asset)`.
pub fn collect_rule_sources_and_hints(
    rules_file: &AssetRulesFile,
) -> (Vec<RuleSource>, HashMap<String, Vec<String>>) {
    let (sources, hints, _) = collect_rule_sources_and_match_hints(rules_file);
    (sources, hints)
}

fn collect_rule_sources_and_match_hints(
    rules_file: &AssetRulesFile,
) -> (
    Vec<RuleSource>,
    HashMap<String, Vec<String>>,
    HashMap<String, Vec<String>>,
) {
    let mut seen_slots: BTreeSet<(String, String)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut hint_sets: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut exact_sets: HashMap<String, BTreeSet<String>> = HashMap::new();

    let ordered = rules_file
        .entries
        .iter()
        .filter(|e| e.source == AssetRuleSource::Installed)
        .chain(
            rules_file
                .entries
                .iter()
                .filter(|e| e.source == AssetRuleSource::External),
        );

    for entry in ordered {
        let tokens = extract_name_tokens(&entry.id, &entry.name, &entry.names);
        if !tokens.is_empty() {
            hint_sets
                .entry(entry.id.clone())
                .or_default()
                .extend(tokens);
        } else {
            let stems = extract_exact_title_stems(&entry.id, &entry.name, &entry.names);
            if !stems.is_empty() {
                exact_sets
                    .entry(entry.id.clone())
                    .or_default()
                    .extend(stems);
            }
        }
        if entry.detect.is_empty() || !seen_slots.insert((entry.id.clone(), entry.asset.clone())) {
            continue;
        }
        for (idx, rule) in entry.detect.iter().enumerate() {
            out.push(RuleSource {
                app_id: entry.id.clone(),
                asset_name: entry.asset.clone(),
                kind: entry.kind,
                rule_index: idx,
                rule: rule.clone(),
                mount: entry.mount.clone(),
            });
        }
    }
    let name_hints = hint_sets
        .into_iter()
        .map(|(id, set)| (id, set.into_iter().collect()))
        .collect();
    let exact_hints = exact_sets
        .into_iter()
        .map(|(id, set)| (id, set.into_iter().collect()))
        .collect();
    (out, name_hints, exact_hints)
}

fn merge_rules_for_scan(mut synced: AssetRulesFile, extra: &AssetRulesFile) -> AssetRulesFile {
    if extra.entries.is_empty() || extra.entries == synced.entries {
        return synced;
    }
    for entry in &extra.entries {
        if !synced.entries.contains(entry) {
            synced.entries.push(entry.clone());
        }
    }
    synced
}

/// Runs a manual fast scan over `roots` (building/updating per-UUID file indices, then
/// matching games filename-first), updates `asset-index.json`, and reconciles `auto` bindings
/// while NEVER touching `manual` or `unpacked` bindings.
pub fn scan_roots(
    library: &Library,
    rules_file: &AssetRulesFile,
    roots: &[PathBuf],
    mounted: &MountedVolumes,
) -> Result<ScanSummary, String> {
    let cancel = AtomicBool::new(false);
    scan_roots_with_options(
        library,
        rules_file,
        roots,
        mounted,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .map_err(|e| e.to_string())
}

/// Like [`scan_roots`], with cooperative cancellation and live progress reporting ([`ScanMode::Fast`]).
/// If cancelled before completion, leaves `asset-index.json`, file indices, and `asset-bindings.json` untouched.
pub fn scan_roots_with_control<F>(
    library: &Library,
    rules_file: &AssetRulesFile,
    roots: &[PathBuf],
    mounted: &MountedVolumes,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<ScanSummary, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    scan_roots_with_options(
        library,
        rules_file,
        roots,
        mounted,
        ScanMode::Fast,
        cancel,
        on_progress,
    )
}

/// Runs a scan or cache-only rematch over `roots` with explicit [`ScanMode`], cooperative
/// cancellation, and two-phase progress reporting (`IndexingFiles` -> `Matching`).
///
/// Reconciles local `asset-rules.json` from `library` first and merges any additional entries
/// passed in `rules_file`.
pub fn scan_roots_with_options<F>(
    library: &Library,
    rules_file: &AssetRulesFile,
    roots: &[PathBuf],
    mounted: &MountedVolumes,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<ScanSummary, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if roots.is_empty() {
        return Err(ScanRunError::Message("no storage roots available to scan".into()));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let synced = sync_local_rules(library).unwrap_or_else(|_| load_rules(library.prefix()));
    let effective = merge_rules_for_scan(synced, rules_file);
    scan_roots_with_synced_rules(library, &effective, roots, mounted, mode, cancel, on_progress)
}

/// Like [`scan_roots_with_options`], assuming the caller already ran [`sync_local_rules`].
pub fn scan_roots_with_synced_rules<F>(
    library: &Library,
    rules_file: &AssetRulesFile,
    roots: &[PathBuf],
    mounted: &MountedVolumes,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<ScanSummary, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if roots.is_empty() {
        return Err(ScanRunError::Message("no storage roots available to scan".into()));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let (sources, name_hints, exact_hints) = collect_rule_sources_and_match_hints(rules_file);
    let t_compile = Instant::now();
    let tree = CompiledRuleTree::compile_with_match_hints(sources, &name_hints, &exact_hints);
    let compile_ms = t_compile.elapsed().as_millis() as u64;

    let mut summary = ScanSummary {
        rule_count: tree.rule_count(),
        compile_ms,
        scan_mode: mode,
        ..ScanSummary::default()
    };

    // Group canonicalized roots by volume identity so multiple subdirectories on the same
    // volume merge into one consistent per-UUID `VolumeFileIndex`.
    let mut grouped_roots: BTreeMap<String, (VolumeInfo, Vec<PathBuf>)> = BTreeMap::new();
    for root in roots {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let canonical = fs::canonicalize(root)
            .map_err(|e| ScanRunError::Message(format!("{}: {e}", root.display())))?;
        let vol = mounted.volume_for_path(&canonical);
        summary
            .scanned_roots
            .push(canonical.to_string_lossy().into_owned());
        grouped_roots
            .entry(vol.key.clone())
            .or_insert_with(|| (vol, Vec::new()))
            .1
            .push(canonical);
    }

    let usb_mounts = mounted.usb_for_roots(
        &grouped_roots.values().map(|(vol, _)| vol.mount_root.clone()).collect::<Vec<_>>(),
    );
    struct PendingVolumeResult {
        vol: VolumeInfo,
        file_index: VolumeFileIndex,
        resolve_root: PathBuf,
        known_zip_rel_paths: HashSet<String>,
        save_file_index: bool,
        matches: rule_tree::MatchMap,
    }

    let t_total = Instant::now();
    let existing_index = load_index(library.prefix());
    let existing_bindings = load_bindings(library.prefix());
    let mut scanned_volumes: BTreeSet<String> = BTreeSet::new();
    let mut matched_game_ids: BTreeSet<String> = BTreeSet::new();
    let mut pending: BTreeMap<String, PendingVolumeResult> = BTreeMap::new();

    for (vol_key, (vol, vol_roots)) in grouped_roots {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let base_dirs = summary.dirs_visited;
        let base_files = summary.files_visited;
        let base_zips = summary.zips_inspected;
        let base_matches = summary.matches_found;

        // Phase 1: Build (or load for `Rematch`) the per-UUID pure filename index.
        let t_index = Instant::now();
        let (file_idx, save_file_index) = if mode == ScanMode::Rematch {
            let cached = file_index::load_volume_file_index(library.prefix(), &vol_key)
                .ok_or_else(|| {
                    ScanRunError::Message(format!(
                        "no cached file index for {}; run a scan first",
                        if vol.label.is_empty() { &vol_key } else { &vol.label }
                    ))
                })?;
            (cached, false)
        } else {
            let mut built = file_index::build_volume_file_index_with_control(
                &vol_roots,
                &vol,
                cancel,
                &mut |p| {
                    on_progress(&ScanProgress {
                        phase: ScanPhase::IndexingFiles,
                        current_dir: p.current_dir.clone(),
                        dirs_visited: base_dirs + p.dirs_visited,
                        files_visited: base_files + p.files_visited,
                        files_checked: 0,
                        files_total: 0,
                        zips_inspected: base_zips,
                        matches_found: base_matches,
                    });
                },
            )?;
            built.scan_mode = mode;
            (built, true)
        };
        summary.index_ms += t_index.elapsed().as_millis() as u64;

        // Phase 2: Match games against the in-memory filename index (filename-first in Fast/Rematch).
        // Relocate to `vol.mount_root` ONLY when the file index was rooted at the volume's
        // non-protected mount root (e.g. `/media/tf2`), preserving subtree roots on `/`.
        let resolve_root = resolve_file_index_root(&vol, &file_idx);

        // Preserve & revalidate previously matched file entries (`.zip` or bare ROMs found by
        // an earlier Deep Scan or L1-only post-install binding, including inside mega directories)
        // so Fast Scan / Rematch never drops valid bindings.
        let known_zip_rel_paths = collect_known_file_rel_paths(
            existing_index.volumes.get(&vol_key),
            &existing_bindings,
            &vol_key,
            &file_idx,
            &resolve_root,
        );

        let t_match = Instant::now();
        let (mut matches, stats): (_, RootScanStats) = tree.match_file_index_with_control(
            &file_idx,
            &resolve_root,
            mode,
            &known_zip_rel_paths,
            cancel,
            &mut |p| {
                on_progress(&ScanProgress {
                    phase: ScanPhase::Matching,
                    current_dir: p.current_dir.clone(),
                    dirs_visited: base_dirs + p.dirs_visited,
                    files_visited: base_files + p.files_visited,
                    files_checked: base_files + p.files_checked,
                    files_total: base_files + p.files_total,
                    zips_inspected: base_zips + p.zips_inspected,
                    matches_found: base_matches + p.matches_found,
                });
            },
        )?;
        summary.match_ms += t_match.elapsed().as_millis() as u64;

        for (app_id, slots) in &mut matches {
            let mut has_any = false;
            for list in slots.values_mut() {
                sort_index_matches(list);
                if !list.is_empty() {
                    has_any = true;
                }
            }
            if has_any {
                matched_game_ids.insert(app_id.clone());
            }
        }

        summary.dirs_visited += file_idx.dirs_count;
        summary.files_visited += file_idx.files.len();
        summary.zips_inspected += stats.zips_inspected;
        summary.matches_found += stats.matches_found;
        scanned_volumes.insert(vol_key.clone());

        pending.insert(
            vol_key,
            PendingVolumeResult {
                vol,
                file_index: file_idx,
                resolve_root,
                known_zip_rel_paths,
                save_file_index,
                matches,
            },
        );
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    // Collect installed apps and services before acquiring the store locks so the locks
    // wrap strictly the read-modify-write transaction on file index + `asset-index.json` + `asset-bindings.json`.
    let installed_packages: Vec<App> = library
        .scan_without_rules_sync()
        .into_iter()
        .chain(library.service_packages())
        .collect();
    let installed_ids: HashSet<&str> = installed_packages.iter().map(App::id).collect();
    let installable_ids: HashSet<&str> = rules_file
        .entries
        .iter()
        .filter(|e| !e.repo.is_empty())
        .map(|e| e.id.as_str())
        .collect();
    summary.matched_games = matched_game_ids.len();
    summary.matched_installed_games = matched_game_ids
        .iter()
        .filter(|id| installed_ids.contains(id.as_str()))
        .count();
    summary.matched_installable_games = matched_game_ids
        .iter()
        .filter(|id| !installed_ids.contains(id.as_str()) && installable_ids.contains(id.as_str()))
        .count();
    summary.scan_ms = t_total.elapsed().as_millis() as u64;

    let scanned_at = now_iso8601();
    // An unplug can look like a successful walk of an empty directory. Do
    // not replace a working index with incomplete results or another drive.
    if !usb_mounts.is_empty() {
        MountedVolumes::detect().check_usb(&usb_mounts)?;
    }
    let changed_services = update_index_and_bindings(library.prefix(), |index, bindings| {
        let mut updated = 0usize;
        for (vol_key, mut res) in pending {
            // If another scan (e.g. a concurrent Deep scan or install-time cache match)
            // committed newly discovered single-file matches (`.zip` or bare ROM) for this
            // volume while our Fast/Rematch scan was running, preserve those entries as long as
            // the file still exists in `res.file_index` and was not already revalidated.
            if mode != ScanMode::Deep {
                if let Some(prev_vol) = index.volumes.get(&vol_key) {
                    let indexed_files: HashSet<&str> =
                        res.file_index.files.iter().map(|e| e.p.as_str()).collect();
                    let prefixes = volume_rel_prefixes(&res.resolve_root, &res.file_index, prev_vol);
                    for (app_id, slots) in &prev_vol.matches {
                        for (slot_name, list) in slots {
                            for m in list {
                                if !m.root.is_empty() {
                                    continue;
                                }
                                let Some(rel) = match_rel_posix(&m.path, &prefixes) else {
                                    continue;
                                };
                                if res.known_zip_rel_paths.contains(&rel)
                                    || !indexed_files.contains(rel.as_str())
                                {
                                    continue;
                                }
                                let dst = res
                                    .matches
                                    .entry(app_id.clone())
                                    .or_default()
                                    .entry(slot_name.clone())
                                    .or_default();
                                let mut retained = m.clone();
                                retained.path = res.resolve_root.join(&rel).to_string_lossy().into_owned();
                                if !dst.iter().any(|e| {
                                    e.path == retained.path
                                        && e.root == retained.root
                                        && e.zip_entry == retained.zip_entry
                                }) {
                                    dst.push(retained);
                                    sort_index_matches(dst);
                                }
                            }
                        }
                    }
                }
            }

            let file_index_bytes = if res.save_file_index {
                file_index::save_volume_file_index(library.prefix(), &res.file_index)?
            } else {
                fs::metadata(file_index::file_index_path(library.prefix(), &vol_key))
                    .map(|m| m.len())
                    .unwrap_or_else(|_| {
                        index
                            .volumes
                            .get(&vol_key)
                            .map_or(0, |v| v.file_index_bytes)
                    })
            };
            // Explicitly scanning/indexing a volume clears any prior "Ignore this card" flag.
            index.ignored_volumes.remove(&vol_key);
            index.volumes.insert(
                vol_key,
                VolumeIndex {
                    label: res.vol.label,
                    root: res.vol.mount_root.to_string_lossy().into_owned(),
                    scanned_at: scanned_at.clone(),
                    indexed_files: res.file_index.files.len(),
                    indexed_zips: res.file_index.zips_count,
                    indexed_dirs: res.file_index.dirs_count,
                    file_index_bytes,
                    scan_mode: mode,
                    matches: res.matches,
                },
            );
            updated += 1;
        }
        summary.volumes_updated = updated;

        // Reconcile `auto` bindings for installed apps & services inside the same atomic
        // index+bindings transaction without touching any `manual` or `unpacked` binding.
        let mut bindings_changed = false;
        let mut changed_services: BTreeSet<String> = BTreeSet::new();

        for slots in bindings.apps.values() {
            for b in slots.values() {
                if b.mode.is_protected() {
                    summary.protected_bindings_preserved += 1;
                }
            }
        }

        for pkg in &installed_packages {
            if pkg.manifest.schema() < 5 || pkg.manifest.is_generic_rom_descriptor() {
                continue;
            }
            let app_id = pkg.id();
            let is_service = pkg.manifest.kind() == crate::apps::Kind::Service;
            for asset in &pkg.manifest.assets {
                if !asset.is_local_capable() {
                    continue;
                }
                let existing = bindings
                    .apps
                    .get(app_id)
                    .and_then(|s| s.get(&asset.name))
                    .cloned();
                if existing.as_ref().is_some_and(|b| b.mode.is_protected()) {
                    continue;
                }
                if let Some(new_binding) = pick_best_index_binding(
                    index,
                    app_id,
                    &asset.name,
                    asset.kind,
                    mounted,
                    Some(&scanned_volumes),
                    Some((&pkg.manifest.name, &pkg.manifest.names)),
                ) {
                    if existing.as_ref() != Some(&new_binding) {
                        bindings
                            .apps
                            .entry(app_id.to_string())
                            .or_default()
                            .insert(asset.name.clone(), new_binding);
                        bindings_changed = true;
                        summary.auto_bindings_updated += 1;
                        if is_service {
                            changed_services.insert(app_id.to_string());
                        }
                    }
                } else if let Some(old) = existing {
                    // Only prune a stale Auto binding if its volume was just rescanned and no longer has a hit.
                    if old.mode == BindingMode::Auto
                        && old
                            .volume
                            .as_deref()
                            .is_some_and(|vk| scanned_volumes.contains(vk))
                    {
                        if let Some(slots) = bindings.apps.get_mut(app_id) {
                            slots.remove(&asset.name);
                            if slots.is_empty() {
                                bindings.apps.remove(app_id);
                            }
                            bindings_changed = true;
                            if is_service {
                                changed_services.insert(app_id.to_string());
                            }
                        }
                    }
                }
            }
        }

        Ok((true, bindings_changed, changed_services))
    })
    .map_err(ScanRunError::Message)?;

    for svc_id in changed_services {
        library.refresh_service_unit_if_available(&svc_id);
    }

    Ok(summary)
}

/// Returns `true` when `volume_key` identifies a persistent filesystem UUID (`"uuid:<UUID>"`).
/// Path-based fallbacks (`"path:..."`) and ephemeral attachment keys (`"usb:..."`) are never
/// treated as persistent storage cards.
pub fn is_uuid_volume_key(volume_key: &str) -> bool {
    volume_key
        .strip_prefix("uuid:")
        .is_some_and(|rest| !rest.trim().is_empty())
}

/// Returns the physical slot badge (`TF1` / `TF2` / `eMMC` / `USB`) for a mounted storage root.
pub fn slot_tag_for_root(prefix: &Path, root: &Path) -> Option<&'static str> {
    let s = root.to_string_lossy();
    if crate::storage_v2::is_tf1_volume_root(root) || s == "/media/tf1" {
        return Some("TF1");
    }
    if let Some((tf2_root, emmc_root)) = crate::storage_v2::configured_disk_mounts(prefix) {
        let tf2_str = tf2_root.to_string_lossy();
        let emmc_prefix = format!("{}/p", emmc_root.to_string_lossy().trim_end_matches('/'));
        if root == tf2_root || s == tf2_str {
            return Some("TF2");
        }
        if root == emmc_root || s.starts_with(&emmc_prefix) {
            return Some("eMMC");
        }
    }
    if s == "/media/tf2" {
        return Some("TF2");
    }
    if s.starts_with("/media/emmc/p") {
        return Some("eMMC");
    }
    if usb::is_usb_root(root) || s.starts_with("/media/usb") {
        return Some("USB");
    }
    None
}

/// Removes all cached index data for one volume (`asset-index.json` entry if present,
/// L1 `asset-file-index/<hash>.json.gz` + `.meta.json`, and My ROMs
/// `rom-matches/<hash>.json`) and prunes `auto` bindings pointing exclusively to that
/// volume (replacing them from another indexed volume if available). NEVER deletes any
/// file on disk and NEVER modifies `manual` or `unpacked` bindings.
pub fn remove_volume_index(
    library: &Library,
    volume_key: &str,
    mounted: &MountedVolumes,
) -> Result<usize, String> {
    let service_ids: BTreeSet<String> = library
        .service_packages()
        .into_iter()
        .map(|p| p.id().to_string())
        .collect();
    let (pruned, changed_services) =
        update_index_and_bindings(library.prefix(), |index, bindings| {
            let index_changed = index.volumes.remove(volume_key).is_some();
            file_index::delete_volume_file_index(library.prefix(), volume_key);
            crate::rom_catalog::delete_volume_match_cache(library.prefix(), volume_key);
            let mut bindings_changed = false;
            let mut pruned = 0usize;
            let mut changed_services: BTreeSet<String> = BTreeSet::new();

            let app_ids: Vec<String> = bindings.apps.keys().cloned().collect();
            for app_id in app_ids {
                let Some(slots) = bindings.apps.get_mut(&app_id) else { continue };
                let slot_names: Vec<String> = slots.keys().cloned().collect();
                for slot_name in slot_names {
                    let is_target_auto = slots.get(&slot_name).is_some_and(|b| {
                        b.mode == BindingMode::Auto && b.volume.as_deref() == Some(volume_key)
                    });
                    if !is_target_auto {
                        continue;
                    }
                    let kind = slots[&slot_name].kind;
                    if let Some(replacement) = pick_best_index_binding(
                        index,
                        &app_id,
                        &slot_name,
                        kind,
                        mounted,
                        None,
                        None,
                    ) {
                        slots.insert(slot_name, replacement);
                    } else {
                        slots.remove(&slot_name);
                        pruned += 1;
                    }
                    bindings_changed = true;
                    if service_ids.contains(&app_id) {
                        changed_services.insert(app_id.clone());
                    }
                }
                if slots.is_empty() {
                    bindings.apps.remove(&app_id);
                }
            }
            Ok((index_changed, bindings_changed, (pruned, changed_services)))
        })?;
    for svc_id in changed_services {
        library.refresh_service_unit_if_available(&svc_id);
    }
    Ok(pruned)
}

// Use the same eligible, mounted volumes for the Store preview and install. A cached
// path may refer to an old mountpoint, so resolve by volume key whenever possible.
fn indexed_volume_root(mounted: &MountedVolumes, key: &str, volume: &VolumeIndex) -> Option<PathBuf> {
    let root = if let Some(current) = mounted.find_volume_including_rootfs(key) {
        current.mount_root.as_path()
    } else if key.starts_with("path:") && mounted.is_volume_mounted(key) && !is_forbidden_path(Path::new(&volume.root), true) {
        Path::new(&volume.root)
    } else {
        return None;
    };
    is_existing_dir(root).then(|| root.to_owned())
}

type SlotMatches = BTreeMap<String, Vec<IndexMatch>>;

/// Match the offered rules against already indexed cards. Prior automatic hits are
/// filename hints only, since a slot can require a different ROM after an update.
/// An empty slot list on a checked volume means its old matches no longer qualify.
#[allow(clippy::too_many_arguments)]
fn match_indexed_package<'a>(
    prefix: &Path,
    id: &str,
    name: &str,
    names: &BTreeMap<String, String>,
    slots: impl Iterator<Item = (&'a str, AssetKind, &'a str, &'a [DetectRule])>,
    index: &AssetIndex,
    mounted: &MountedVolumes,
    cancel: &AtomicBool,
) -> Option<BTreeMap<String, SlotMatches>> {
    let mut checked = BTreeMap::new();
    let mut sources = Vec::new();
    let mut to_check = Vec::new();
    for (slot, kind, mount, rules) in slots {
        if rules.is_empty() {
            continue;
        }
        to_check.push(slot);
        for (rule_index, rule) in rules.iter().enumerate() {
            sources.push(RuleSource {
                app_id: id.to_owned(),
                asset_name: slot.to_owned(),
                kind,
                rule_index,
                rule: rule.clone(),
                mount: mount.to_owned(),
            });
        }
    }
    if sources.is_empty() || index.volumes.is_empty() {
        return Some(checked);
    }
    let mut tokens: BTreeSet<_> = extract_name_tokens(id, name, names).into_iter().collect();
    let mut exact: BTreeSet<_> = BTreeSet::new();
    if tokens.is_empty() {
        exact.extend(extract_exact_title_stems(id, name, names));
    }
    for entry in load_rules(prefix).entries.iter().filter(|e| e.id == id) {
        let et = extract_name_tokens(id, &entry.name, &entry.names);
        if !et.is_empty() {
            tokens.extend(et);
        } else {
            exact.extend(extract_exact_title_stems(id, &entry.name, &entry.names));
        }
    }
    let hints = if tokens.is_empty() {
        HashMap::new()
    } else {
        HashMap::from([(id.to_owned(), tokens.into_iter().collect())])
    };
    let exact_hints = if exact.is_empty() {
        HashMap::new()
    } else {
        HashMap::from([(id.to_owned(), exact.into_iter().collect())])
    };
    let tree = CompiledRuleTree::compile_with_match_hints(sources, &hints, &exact_hints);
    for (key, volume) in &index.volumes {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let Some(mount_root) = indexed_volume_root(mounted, key, volume) else { continue };
        let Some(files) = file_index::load_volume_file_index(prefix, key) else { continue };
        let info = VolumeInfo { key: key.clone(), label: volume.label.clone(), mount_root };
        let root = resolve_file_index_root(&info, &files);
        // Keep numeric ZIPs and loose ROMs from earlier deep scans (both legacy
        // `asset-index.json` and My ROMs `rom-matches/*.json`) eligible for
        // verification without opening unrelated archives on the same card.
        let prefixes = volume_rel_prefixes(&root, &files, volume);
        let mut known: HashSet<String> = volume
            .matches
            .get(id)
            .into_iter()
            .flat_map(|slots| slots.values())
            .flatten()
            .filter_map(|m| match_rel_posix(&m.path, &prefixes))
            .collect();
        if let Some(cache) = crate::rom_catalog::load_volume_match_cache(prefix, key) {
            for r in cache.results.iter().filter(|r| r.id == id) {
                for m in &r.matches {
                    if file_index::is_safe_relative_path(&m.display_path) {
                        known.insert(m.display_path.clone());
                    }
                }
            }
        }
        let mut matches =
            match tree.match_file_index_with_control(&files, &root, ScanMode::Fast, &known, cancel, &mut |_| {}) {
                Ok((mut hits, _)) => hits.remove(id).unwrap_or_default(),
                Err(ScanRunError::Cancelled) => return None,
                Err(ScanRunError::Message(_)) => continue,
            };
        // Store preview and install both use the recorded volume root for
        // bindings. Matching just read files at the *current* USB port. Rebase
        // the hits before merging so further port changes still follow the UUID.
        let recorded = Path::new(&volume.root);
        for slot in &to_check {
            let hits = matches.entry((*slot).to_owned()).or_default();
            if key.starts_with("uuid:") && !volume.root.is_empty() && info.mount_root != recorded {
                hits.retain_mut(|hit| {
                    let Ok(rel) = Path::new(&hit.path).strip_prefix(&info.mount_root) else {
                        return false;
                    };
                    hit.path = recorded.join(rel).to_string_lossy().into_owned();
                    true
                });
            }
            sort_index_matches(hits);
        }
        checked.insert(key.clone(), matches);
    }
    Some(checked)
}

/// Apply just this package's results. Ignore a volume removed or updated during the probe.
fn merge_package_matches(
    index: &mut AssetIndex,
    before: Option<&AssetIndex>,
    id: &str,
    checked: BTreeMap<String, SlotMatches>,
) -> bool {
    let mut changed = false;
    for (key, slots) in checked {
        let Some(volume) = index.volumes.get_mut(&key) else { continue };
        if let Some(before) = before {
            let Some(old) = before.volumes.get(&key) else { continue };
            if old.scanned_at != volume.scanned_at
                || old.root != volume.root
                || old.matches.get(id) != volume.matches.get(id)
            {
                continue;
            }
        }
        for (slot, hits) in slots {
            if hits.is_empty() {
                if let Some(previous) = volume.matches.get_mut(id) {
                    changed |= previous.remove(&slot).is_some();
                    if previous.is_empty() {
                        volume.matches.remove(id);
                    }
                }
            } else if volume.matches.get(id).and_then(|old| old.get(&slot)) != Some(&hits) {
                volume.matches.entry(id.to_owned()).or_default().insert(slot, hits);
                changed = true;
            }
        }
    }
    changed
}

/// Bind after installation without walking storage. File and ZIP checks run outside
/// the store locks. Recheck protected bindings under the locks before changing anything.
pub fn bind_installed_app_from_cache(
    prefix: &Path,
    manifest: &Manifest,
    mounted: &MountedVolumes,
) -> Result<usize, String> {
    if manifest.schema() < 5 || manifest.is_generic_rom_descriptor() {
        return Ok(0);
    }
    let id = &manifest.id;
    let title_meta = Some((manifest.name.as_str(), &manifest.names));
    let before = load_index(prefix);
    if before.volumes.is_empty() {
        return bind_single_app_from_file_index(prefix, manifest, mounted);
    }
    let projected_primary = crate::rom_catalog::projected_primary_binding_for_app_id(prefix, id, mounted);
    let bindings = load_bindings(prefix);
    let slots = manifest
        .assets
        .iter()
        .filter(|a| {
            if a.detect.is_empty()
                || bindings.apps.get(id).and_then(|m| m.get(&a.name)).is_some_and(|b| b.mode.is_protected())
            {
                return false;
            }
            // Recheck required local files. Preserve the existing fast path for optional
            // and hosted assets already selected during download planning.
            (a.required && !a.download)
                || pick_best_index_binding(&before, id, &a.name, a.kind, mounted, None, title_meta).is_none()
        })
        .map(|a| (a.name.as_str(), a.kind, a.mount.as_str(), a.detect.as_slice()));
    let checked = match_indexed_package(
        prefix,
        id,
        &manifest.name,
        &manifest.names,
        slots,
        &before,
        mounted,
        &AtomicBool::new(false),
    )
    .unwrap_or_default();
    let checked_keys: BTreeSet<_> = checked.keys().cloned().collect();
    let before_bindings = bindings;
    let (count, needs_l1_fallback) = update_index_and_bindings(prefix, |index, bindings| {
        let index_changed = merge_package_matches(index, Some(&before), id, checked);
        let mut changed = false;
        let mut count = 0;
        let mut needs_l1_fallback = false;
        for asset in manifest.assets.iter().filter(|a| a.is_local_capable()) {
            let existing = bindings.apps.get(id).and_then(|m| m.get(&asset.name));
            if existing.is_some_and(|b| b.mode.is_protected()) {
                continue;
            }
            let chosen = projected_primary
                .as_ref()
                .filter(|(slot_name, _)| slot_name == &asset.name && asset.kind == AssetKind::File)
                .map(|(_, b)| b.clone())
                .or_else(|| {
                    pick_best_index_binding(
                        index,
                        id,
                        &asset.name,
                        asset.kind,
                        mounted,
                        None,
                        title_meta,
                    )
                });
            if let Some(binding) = chosen {
                // Sticky Auto affinity: keep an already-valid Auto binding ONLY when it still
                // satisfies the current index rules and exists on disk, so adding a ROM hack
                // never switches an already-played game's ROM while rule updates still clear
                // or replace bindings that no longer match.
                let keep_existing_auto = existing.is_some_and(|prev| {
                    prev.mode == BindingMode::Auto
                        && prev.volume.as_deref().is_some_and(|vk| {
                            index
                                .volumes
                                .get(vk)
                                .and_then(|vi| vi.matches.get(id))
                                .and_then(|s| s.get(&asset.name))
                                .is_some_and(|ms| {
                                    ms.iter().any(|m| {
                                        m.effective_path() == prev.path
                                            && m.zip_entry == prev.zip_entry
                                            && m.zip_entry_b64 == prev.zip_entry_b64
                                    })
                                })
                        })
                        && mounted
                            .resolve_bound_path(
                                prev.volume.as_deref(),
                                prev.volume_root.as_deref(),
                                &prev.path,
                            )
                            .is_some_and(|p| matches_path_kind(&p, prev.kind))
                });
                let mounted_hit = if keep_existing_auto {
                    existing
                        .and_then(|b| b.volume.as_deref())
                        .is_some_and(|vk| mounted.is_volume_mounted(vk))
                } else {
                    binding
                        .volume
                        .as_deref()
                        .is_some_and(|vk| mounted.is_volume_mounted(vk))
                };
                if !keep_existing_auto && existing != Some(&binding) {
                    bindings.apps.entry(id.clone()).or_default().insert(asset.name.clone(), binding.clone());
                    changed = true;
                }
                count += 1;
                if !mounted_hit && !asset.detect.is_empty() {
                    needs_l1_fallback = true;
                }
            } else {
                if asset.required
                    && !asset.download
                    && !asset.detect.is_empty()
                    && existing == before_bindings.apps.get(id).and_then(|slots| slots.get(&asset.name))
                    && existing.and_then(|b| b.volume.as_ref()).is_some_and(|key| checked_keys.contains(key))
                {
                    if let Some(slots) = bindings.apps.get_mut(id) {
                        changed |= slots.remove(&asset.name).is_some();
                        if slots.is_empty() {
                            bindings.apps.remove(id);
                        }
                    }
                }
                if !asset.detect.is_empty() {
                    needs_l1_fallback = true;
                }
            }
        }
        Ok((index_changed, changed, (count, needs_l1_fallback)))
    })?;
    if needs_l1_fallback {
        let extra = bind_single_app_from_file_index(prefix, manifest, mounted)?;
        return Ok(count.max(extra));
    }
    Ok(count)
}

// ── Stateless L1 Index Status, Refresh, Matching & Single-App Binding ────────

/// L1 filename-index status for one currently mounted removable/user volume.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatelessVolumeStatus {
    pub key: String,
    pub label: String,
    pub indexed: bool,
    pub indexed_at: Option<String>,
    pub indexed_files: usize,
    pub indexed_zips: usize,
    pub scan_mode: Option<ScanMode>,
}

/// Summary returned by [`refresh_volume_file_index`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshIndexSummary {
    pub volumes_refreshed: usize,
    pub indexed_files: usize,
    pub indexed_zips: usize,
    pub volumes: Vec<StatelessVolumeStatus>,
}

/// Mounted volume lacking an L1 `VolumeFileIndex` snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatelessVolumeRef {
    pub key: String,
    pub label: String,
}

/// One volume-relative match returned by [`match_rules_against_file_index`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatelessMatch {
    pub volume: String,
    pub label: String,
    /// Strictly relative POSIX path under the volume root (never exposes host mount prefixes).
    pub display_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_entry_b64: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hash_verified: bool,
}

/// Per-entry matches returned by [`match_rules_against_file_index`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatelessRuleResult {
    pub id: String,
    pub asset: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    pub matches: Vec<StatelessMatch>,
}

/// Result of stateless in-memory matching against cached L1 `VolumeFileIndex` files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatelessScanResult {
    pub unindexed_volumes: Vec<StatelessVolumeRef>,
    pub results: Vec<StatelessRuleResult>,
}

fn volume_display_label(vol: &VolumeInfo, file_idx: Option<&VolumeFileIndex>) -> String {
    if !vol.label.is_empty() {
        vol.label.clone()
    } else if let Some(idx) = file_idx.filter(|i| !i.label.is_empty()) {
        idx.label.clone()
    } else {
        vol.key.clone()
    }
}

fn volume_status_from_index(vol: &VolumeInfo, file_idx: Option<&VolumeFileIndex>) -> StatelessVolumeStatus {
    let label = volume_display_label(vol, file_idx);
    match file_idx {
        Some(idx) => StatelessVolumeStatus {
            key: vol.key.clone(),
            label,
            indexed: true,
            indexed_at: (!idx.indexed_at.is_empty()).then(|| idx.indexed_at.clone()),
            indexed_files: idx.files.len(),
            indexed_zips: idx.zips_count,
            scan_mode: Some(idx.scan_mode),
        },
        None => StatelessVolumeStatus {
            key: vol.key.clone(),
            label,
            indexed: false,
            indexed_at: None,
            indexed_files: 0,
            indexed_zips: 0,
            scan_mode: None,
        },
    }
}

/// Returns L1 index status for each mounted volume in `volumes` without touching L2/L3.
pub fn volume_statuses(prefix: &Path, volumes: &[VolumeInfo]) -> Vec<StatelessVolumeStatus> {
    volumes
        .iter()
        .filter(|v| !is_forbidden_path(&v.mount_root, true))
        .map(|vol| {
            let file_idx = file_index::load_volume_file_index(prefix, &vol.key);
            volume_status_from_index(vol, file_idx.as_ref())
        })
        .collect()
}

/// Rebuilds L1 `VolumeFileIndex` (`asset-file-index/*.json.gz`) for currently mounted
/// `volumes` (or a single `volume_key`) WITHOUT touching `asset-rules.json`,
/// `asset-index.json`, or `asset-bindings.json`.
pub fn refresh_volume_file_index<F>(
    prefix: &Path,
    volumes: &[VolumeInfo],
    mounted: &MountedVolumes,
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<RefreshIndexSummary, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    refresh_volume_file_index_with_indices(
        prefix,
        volumes,
        mounted,
        volume_key,
        mode,
        cancel,
        on_progress,
    )
    .map(|(summary, _)| summary)
}

/// Like [`refresh_volume_file_index`], also returning the freshly built in-memory
/// `(VolumeInfo, VolumeFileIndex)` pairs so callers can run Phase 2 matching immediately
/// without gunzipping and re-parsing the just-written `.json.gz` files.
pub fn refresh_volume_file_index_with_indices<F>(
    prefix: &Path,
    volumes: &[VolumeInfo],
    mounted: &MountedVolumes,
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<(RefreshIndexSummary, Vec<(VolumeInfo, VolumeFileIndex)>), ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let effective_mode = match mode {
        ScanMode::Deep => ScanMode::Deep,
        ScanMode::Fast | ScanMode::Rematch => ScanMode::Fast,
    };
    let targets: Vec<&VolumeInfo> = match volume_key {
        Some(key) => {
            let found = volumes
                .iter()
                .find(|v| v.key == key && !is_forbidden_path(&v.mount_root, true))
                .ok_or_else(|| ScanRunError::Message(format!("volume {key:?} is not mounted")))?;
            vec![found]
        }
        None => volumes
            .iter()
            .filter(|v| !is_forbidden_path(&v.mount_root, true) && is_existing_dir(&v.mount_root))
            .collect(),
    };
    if targets.is_empty() {
        return Ok((RefreshIndexSummary::default(), Vec::new()));
    }

    let usb_mounts = mounted.usb_for_roots(
        &targets.iter().map(|v| v.mount_root.clone()).collect::<Vec<_>>(),
    );
    let mut built_indices: Vec<(VolumeInfo, VolumeFileIndex)> = Vec::with_capacity(targets.len());
    let mut base_dirs = 0usize;
    let mut base_files = 0usize;

    for vol in targets {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let mut idx = file_index::build_volume_file_index_with_control(
            std::slice::from_ref(&vol.mount_root),
            vol,
            cancel,
            &mut |p| {
                on_progress(&ScanProgress {
                    phase: ScanPhase::IndexingFiles,
                    current_dir: p.current_dir.clone(),
                    dirs_visited: base_dirs + p.dirs_visited,
                    files_visited: base_files + p.files_visited,
                    files_checked: 0,
                    files_total: 0,
                    zips_inspected: 0,
                    matches_found: 0,
                });
            },
        )?;
        idx.scan_mode = effective_mode;
        base_dirs += idx.dirs_count;
        base_files += idx.files.len();
        built_indices.push((vol.clone(), idx));
    }

    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    if !usb_mounts.is_empty() {
        MountedVolumes::detect().check_usb(&usb_mounts)?;
    }

    let mut summary = RefreshIndexSummary::default();
    for (vol, idx) in &built_indices {
        file_index::save_volume_file_index(prefix, idx).map_err(ScanRunError::Message)?;
        summary.volumes_refreshed += 1;
        summary.indexed_files += idx.files.len();
        summary.indexed_zips += idx.zips_count;
        summary.volumes.push(volume_status_from_index(vol, Some(idx)));
    }
    Ok((summary, built_indices))
}

fn sanitize_display_path(
    effective_path: &str,
    vol: &VolumeInfo,
    resolve_root: &Path,
    file_idx: &VolumeFileIndex,
) -> Option<String> {
    let mut prefixes: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !prefixes.contains(&p) {
            prefixes.push(p);
        }
    };
    if !is_forbidden_path(&vol.mount_root, true) {
        push(vol.mount_root.clone());
        if let Ok(canon) = fs::canonicalize(&vol.mount_root) {
            push(canon);
        }
    }
    push(resolve_root.to_path_buf());
    if let Ok(canon) = fs::canonicalize(resolve_root) {
        push(canon);
    }
    if !file_idx.root.is_empty() {
        push(PathBuf::from(&file_idx.root));
    }
    let p = Path::new(effective_path);
    for base in &prefixes {
        if let Ok(rel) = p.strip_prefix(base) {
            if rel.as_os_str().is_empty() {
                return Some(".".to_string());
            }
            let mut rel_str = String::new();
            let mut ok = true;
            for (i, c) in rel.components().enumerate() {
                match c {
                    Component::Normal(seg) => {
                        if i > 0 {
                            rel_str.push('/');
                        }
                        rel_str.push_str(&seg.to_string_lossy());
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok && !rel_str.is_empty() && !rel_str.starts_with('/') && !rel_str.contains('\\') {
                return Some(rel_str);
            }
        }
    }
    None
}

struct StatelessSlotMeta {
    rule_key: String,
    id: String,
    asset: String,
    repo: String,
}

/// Reusable compiled matcher for stateless rule matching across one or more volumes,
/// avoiding redundant rule-tree compilation and `.json.gz` reloads.
pub struct CompiledStatelessMatcher {
    tree: Option<CompiledRuleTree>,
    slots: Vec<StatelessSlotMeta>,
}

impl CompiledStatelessMatcher {
    pub fn compile(entries: &[AssetRuleEntry]) -> Self {
        let mut sources: Vec<RuleSource> = Vec::new();
        let mut hint_sets: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut exact_sets: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut seen_keys: HashSet<(String, String)> = HashSet::new();
        let mut slots: Vec<StatelessSlotMeta> = Vec::new();

        let make_rule_key = |entry: &AssetRuleEntry| {
            format!("{}\0{}", entry.repo.to_ascii_lowercase(), entry.id)
        };

        for entry in entries {
            let key = make_rule_key(entry);
            if seen_keys.insert((key.clone(), entry.asset.clone())) {
                slots.push(StatelessSlotMeta {
                    rule_key: key.clone(),
                    id: entry.id.clone(),
                    asset: entry.asset.clone(),
                    repo: entry.repo.clone(),
                });
            }
            if entry.detect.is_empty() {
                continue;
            }
            let tokens = extract_name_tokens(&entry.id, &entry.name, &entry.names);
            if !tokens.is_empty() {
                hint_sets.entry(key.clone()).or_default().extend(tokens);
            } else {
                let stems = extract_exact_title_stems(&entry.id, &entry.name, &entry.names);
                if !stems.is_empty() {
                    exact_sets.entry(key.clone()).or_default().extend(stems);
                }
            }
            for (rule_index, rule) in entry.detect.iter().enumerate() {
                sources.push(RuleSource {
                    app_id: key.clone(),
                    asset_name: entry.asset.clone(),
                    kind: entry.kind,
                    rule_index,
                    rule: rule.clone(),
                    mount: entry.mount.clone(),
                });
            }
        }
        let tree = if sources.is_empty() {
            None
        } else {
            let name_hints: HashMap<String, Vec<String>> = hint_sets
                .into_iter()
                .map(|(k, set)| (k, set.into_iter().collect()))
                .collect();
            let exact_hints: HashMap<String, Vec<String>> = exact_sets
                .into_iter()
                .map(|(k, set)| (k, set.into_iter().collect()))
                .collect();
            Some(CompiledRuleTree::compile_with_match_hints(
                sources,
                &name_hints,
                &exact_hints,
            ))
        };
        Self { tree, slots }
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_none()
    }

    /// Matches a single already-loaded [`VolumeFileIndex`] and streams live [`ScanProgress`].
    pub fn match_volume<F>(
        &self,
        vol: &VolumeInfo,
        file_idx: &VolumeFileIndex,
        mode: ScanMode,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<Vec<StatelessRuleResult>, ScanRunError>
    where
        F: FnMut(&ScanProgress),
    {
        let empty_known: HashSet<String> = HashSet::new();
        self.match_volume_with_known(vol, file_idx, mode, &empty_known, cancel, on_progress)
    }

    /// Like [`Self::match_volume`], also revalidating previously matched relative paths
    /// (`known_rel_paths`) so Deep-Scan-discovered hash-only or numeric-named ROM variants
    /// survive subsequent Fast Scan / Rematch passes.
    pub fn match_volume_with_known<F>(
        &self,
        vol: &VolumeInfo,
        file_idx: &VolumeFileIndex,
        mode: ScanMode,
        known_rel_paths: &HashSet<String>,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<Vec<StatelessRuleResult>, ScanRunError>
    where
        F: FnMut(&ScanProgress),
    {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let Some(tree) = &self.tree else {
            return Ok(Vec::new());
        };
        let match_mode = match mode {
            ScanMode::Deep => ScanMode::Deep,
            ScanMode::Fast | ScanMode::Rematch => ScanMode::Fast,
        };
        let resolve_root = resolve_file_index_root(vol, file_idx);
        if !is_existing_dir(&resolve_root) {
            return Ok(Vec::new());
        }
        let (mut matches, _) = tree.match_file_index_with_control(
            file_idx,
            &resolve_root,
            match_mode,
            known_rel_paths,
            cancel,
            on_progress,
        )?;
        let label = volume_display_label(vol, Some(file_idx));
        let mut per_slot: BTreeMap<(String, String), Vec<StatelessMatch>> = BTreeMap::new();
        for (app_id, slots) in &mut matches {
            for (asset_name, hits) in slots {
                sort_index_matches(hits);
                let out = per_slot
                    .entry((app_id.clone(), asset_name.clone()))
                    .or_default();
                for hit in hits.iter() {
                    let eff = hit.effective_path();
                    let Some(display_path) =
                        sanitize_display_path(&eff, vol, &resolve_root, file_idx)
                    else {
                        continue;
                    };
                    let item = StatelessMatch {
                        volume: vol.key.clone(),
                        label: label.clone(),
                        display_path,
                        zip_entry: hit.zip_entry.clone(),
                        zip_entry_b64: hit.zip_entry_b64.clone(),
                        hash_verified: hit.hash_verified,
                    };
                    if let Some(existing) = out.iter_mut().find(|e| {
                        e.volume == item.volume
                            && e.display_path == item.display_path
                            && e.zip_entry == item.zip_entry
                    }) {
                        existing.hash_verified |= item.hash_verified;
                        if existing.zip_entry_b64.is_none() && item.zip_entry_b64.is_some() {
                            existing.zip_entry_b64 = item.zip_entry_b64;
                        }
                    } else {
                        out.push(item);
                    }
                }
            }
        }
        let mut results = Vec::new();
        for slot in &self.slots {
            let key = (slot.rule_key.clone(), slot.asset.clone());
            if let Some(hits) = per_slot.remove(&key) {
                if !hits.is_empty() {
                    results.push(StatelessRuleResult {
                        id: slot.id.clone(),
                        asset: slot.asset.clone(),
                        repo: slot.repo.clone(),
                        matches: hits,
                    });
                }
            }
        }
        Ok(results)
    }
}

/// Pure, stateless in-memory matcher for temporary rule entries (e.g. from an installer's
/// `rules/asset-rules.json`) against cached L1 `VolumeFileIndex` files on `volumes`.
///
/// NEVER reads or mutates `asset-rules.json`, `asset-index.json`, or `asset-bindings.json`.
pub fn match_rules_against_file_index(
    prefix: &Path,
    entries: &[AssetRuleEntry],
    volumes: &[VolumeInfo],
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
) -> Result<StatelessScanResult, ScanRunError> {
    match_rules_against_file_index_with_progress(
        prefix,
        entries,
        volumes,
        volume_key,
        mode,
        cancel,
        &mut |_| {},
    )
}

/// Like [`match_rules_against_file_index`], forwarding live matching progress callbacks.
pub fn match_rules_against_file_index_with_progress<F>(
    prefix: &Path,
    entries: &[AssetRuleEntry],
    volumes: &[VolumeInfo],
    volume_key: Option<&str>,
    mode: ScanMode,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<StatelessScanResult, ScanRunError>
where
    F: FnMut(&ScanProgress),
{
    if cancel.load(Ordering::Acquire) {
        return Err(ScanRunError::Cancelled);
    }
    let targets: Vec<&VolumeInfo> = match volume_key {
        Some(key) => {
            let found = volumes
                .iter()
                .find(|v| v.key == key && !is_forbidden_path(&v.mount_root, true))
                .ok_or_else(|| ScanRunError::Message(format!("volume {key:?} is not mounted")))?;
            vec![found]
        }
        None => volumes
            .iter()
            .filter(|v| !is_forbidden_path(&v.mount_root, true))
            .collect(),
    };

    let mut indexed: Vec<(&VolumeInfo, VolumeFileIndex)> = Vec::new();
    let mut unindexed_volumes: Vec<StatelessVolumeRef> = Vec::new();
    for vol in targets {
        if let Some(file_idx) = file_index::load_volume_file_index(prefix, &vol.key) {
            indexed.push((vol, file_idx));
        } else {
            unindexed_volumes.push(StatelessVolumeRef {
                key: vol.key.clone(),
                label: volume_display_label(vol, None),
            });
        }
    }

    if entries.is_empty() || indexed.is_empty() {
        return Ok(StatelessScanResult {
            unindexed_volumes,
            results: Vec::new(),
        });
    }

    let matcher = CompiledStatelessMatcher::compile(entries);
    if matcher.is_empty() {
        return Ok(StatelessScanResult {
            unindexed_volumes,
            results: Vec::new(),
        });
    }

    let grand_total_files: usize = indexed.iter().map(|(_, fi)| fi.files.len()).sum();
    let mut per_slot: BTreeMap<(String, String), Vec<StatelessMatch>> = BTreeMap::new();
    let mut base_dirs = 0usize;
    let mut base_checked = 0usize;
    let mut base_zips = 0usize;
    let mut base_matches = 0usize;

    for (vol, file_idx) in &indexed {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanRunError::Cancelled);
        }
        let mut vol_zips = 0usize;
        let mut vol_matches = 0usize;
        let vol_results = matcher.match_volume(vol, file_idx, mode, cancel, &mut |p| {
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
        })?;
        base_dirs += file_idx.dirs_count;
        base_checked += file_idx.files.len();
        base_zips += vol_zips;
        base_matches += vol_matches;

        for res in vol_results {
            let key = (
                format!("{}\0{}", res.repo.to_ascii_lowercase(), res.id),
                res.asset,
            );
            let out = per_slot.entry(key).or_default();
            for item in res.matches {
                if !out.contains(&item) {
                    out.push(item);
                }
            }
        }
    }

    let mut results = Vec::new();
    for slot in &matcher.slots {
        let key = (slot.rule_key.clone(), slot.asset.clone());
        if let Some(matches) = per_slot.remove(&key) {
            if !matches.is_empty() {
                results.push(StatelessRuleResult {
                    id: slot.id.clone(),
                    asset: slot.asset.clone(),
                    repo: slot.repo.clone(),
                    matches,
                });
            }
        }
    }

    Ok(StatelessScanResult {
        unindexed_volumes,
        results,
    })
}

/// Fast single-app post-install matcher: evaluates ONLY `manifest`'s own `[[assets.detect]]`
/// rules against cached L1 `VolumeFileIndex` files for currently mounted volumes and writes
/// `BindingMode::Auto` entries into L3 `asset-bindings.json` (never overwriting `Manual` or
/// `Unpacked` bindings and never touching `asset-rules.json` or `asset-index.json`).
pub fn bind_single_app_from_file_index(
    prefix: &Path,
    manifest: &Manifest,
    mounted: &MountedVolumes,
) -> Result<usize, String> {
    if manifest.schema() < 5 || manifest.is_generic_rom_descriptor() {
        return Ok(0);
    }
    let id = &manifest.id;
    let current_bindings = load_bindings(prefix);
    let projected_primary =
        crate::rom_catalog::projected_primary_binding_for_app_id(prefix, id, mounted);
    let mut projected_slots: BTreeMap<String, SlotBinding> = BTreeMap::new();
    let mut sources: Vec<RuleSource> = Vec::new();
    let mut candidate_slots: Vec<&ManifestAsset> = Vec::new();
    for asset in &manifest.assets {
        if !asset.is_local_capable() {
            continue;
        }
        if current_bindings
            .apps
            .get(id)
            .and_then(|s| s.get(&asset.name))
            .is_some_and(|b| b.mode.is_protected())
        {
            continue;
        }
        if let Some((ref proj_slot, ref proj_binding)) = projected_primary {
            if proj_slot == &asset.name && asset.kind == AssetKind::File {
                projected_slots.insert(asset.name.clone(), proj_binding.clone());
                continue;
            }
        }
        if asset.detect.is_empty() {
            continue;
        }
        candidate_slots.push(asset);
        for (rule_index, rule) in asset.detect.iter().enumerate() {
            sources.push(RuleSource {
                app_id: id.clone(),
                asset_name: asset.name.clone(),
                kind: asset.kind,
                rule_index,
                rule: rule.clone(),
                mount: asset.mount.clone(),
            });
        }
    }
    if sources.is_empty() && projected_slots.is_empty() {
        return Ok(0);
    }

    // Collect currently mounted volumes that have a cached L1 VolumeFileIndex.
    let mut candidate_volumes: Vec<VolumeInfo> = Vec::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    for vol in mounted.scannable_volumes(prefix) {
        if !is_forbidden_path(&vol.mount_root, true)
            && file_index::file_index_path(prefix, &vol.key).is_file()
            && seen_keys.insert(vol.key.clone())
        {
            candidate_volumes.push(vol);
        }
    }
    for vol in &mounted.volumes {
        if !is_forbidden_path(&vol.mount_root, true)
            && is_existing_dir(&vol.mount_root)
            && file_index::file_index_path(prefix, &vol.key).is_file()
            && seen_keys.insert(vol.key.clone())
        {
            candidate_volumes.push(vol.clone());
        }
    }
    if candidate_volumes.is_empty() && projected_slots.is_empty() {
        return Ok(0);
    }

    let tokens = extract_name_tokens(id, &manifest.name, &manifest.names);
    let hints = if tokens.is_empty() {
        HashMap::new()
    } else {
        HashMap::from([(id.clone(), tokens)])
    };
    let exact_hints = if hints.is_empty() {
        let stems = extract_exact_title_stems(id, &manifest.name, &manifest.names);
        if stems.is_empty() {
            HashMap::new()
        } else {
            HashMap::from([(id.clone(), stems)])
        }
    } else {
        HashMap::new()
    };
    let tree = CompiledRuleTree::compile_with_match_hints(sources, &hints, &exact_hints);
    let cancel = AtomicBool::new(false);
    let empty_known: HashSet<String> = HashSet::new();

    // Ranked best binding per slot name matching `gizlet_rom::matcher` Defense A/B/C:
    // (!hash_verified, hack_penalty, !title_affinity, rule_index, path, SlotBinding).
    let mut best_by_slot: BTreeMap<String, (bool, u8, bool, usize, String, SlotBinding)> =
        BTreeMap::new();
    for (slot_name, binding) in projected_slots {
        best_by_slot.insert(
            slot_name,
            (false, 0, false, 0, binding.path.clone(), binding),
        );
    }
    let slot_kind: HashMap<&str, AssetKind> = candidate_slots
        .iter()
        .map(|a| (a.name.as_str(), a.kind))
        .collect();

    let record_hits = |best_by_slot: &mut BTreeMap<String, (bool, u8, bool, usize, String, SlotBinding)>,
                       vol: &VolumeInfo,
                       resolve_root: &Path,
                       hits: BTreeMap<String, Vec<IndexMatch>>| {
        let vol_root = if !is_forbidden_path(&vol.mount_root, true) {
            vol.mount_root.to_string_lossy().into_owned()
        } else {
            resolve_root.to_string_lossy().into_owned()
        };
        for (slot_name, mut slot_hits) in hits {
            let Some(&kind) = slot_kind.get(slot_name.as_str()) else {
                continue;
            };
            sort_index_matches(&mut slot_hits);
            for m in slot_hits {
                let eff = m.effective_path();
                if !matches_path_kind(Path::new(&eff), kind) {
                    continue;
                }
                let penalty = match_hack_penalty(&m);
                let title_affinity = rule_tree::filename_matches_game_title(
                    &eff,
                    m.zip_entry.as_deref(),
                    id,
                    &manifest.name,
                    &manifest.names,
                );
                let binding = SlotBinding {
                    mode: BindingMode::Auto,
                    kind,
                    volume: Some(vol.key.clone()),
                    volume_root: Some(vol_root.clone()),
                    path: eff,
                    zip_entry: m.zip_entry.clone(),
                    zip_entry_b64: m.zip_entry_b64.clone(),
                };
                let take = match best_by_slot.get(&slot_name) {
                    None => true,
                    Some((best_unverified, best_penalty, best_no_title, best_rule, best_path, _)) => {
                        (!m.hash_verified, penalty, !title_affinity, m.rule_index, m.path.as_str())
                            < (
                                *best_unverified,
                                *best_penalty,
                                *best_no_title,
                                *best_rule,
                                best_path.as_str(),
                            )
                    }
                };
                if take {
                    best_by_slot.insert(
                        slot_name.clone(),
                        (
                            !m.hash_verified,
                            penalty,
                            !title_affinity,
                            m.rule_index,
                            m.path.clone(),
                            binding,
                        ),
                    );
                }
            }
        }
    };

    let mut checked_volumes: HashSet<String> = HashSet::new();

    // Pass 1: Fast match across all mounted volumes with a cached L1 VolumeFileIndex.
    for vol in &candidate_volumes {
        let Some(file_idx) = file_index::load_volume_file_index(prefix, &vol.key) else {
            continue;
        };
        let resolve_root = resolve_file_index_root(vol, &file_idx);
        if !is_existing_dir(&resolve_root) {
            continue;
        }
        if let Ok((mut map, _)) = tree.match_file_index_with_control(
            &file_idx,
            &resolve_root,
            ScanMode::Fast,
            &empty_known,
            &cancel,
            &mut |_| {},
        ) {
            checked_volumes.insert(vol.key.clone());
            if let Some(hits) = map.remove(id) {
                record_hits(&mut best_by_slot, vol, &resolve_root, hits);
            }
        }
    }

    // Pass 2: If any local-only slot still has no hit after Fast matching across all mounted
    // volumes, fall back to a scoped single-app Deep pass regardless of `file_idx.scan_mode`.
    // This preserves discoveries made by `assets.refresh_index(fast)` + `assets.scan(deep)`
    // (such as numerically named `.zip` ROMs like `000001.zip`) without mutating L2 files.
    let missing_sources: Vec<RuleSource> = candidate_slots
        .iter()
        .filter(|a| !a.download && !best_by_slot.contains_key(&a.name))
        .flat_map(|asset| {
            asset.detect.iter().enumerate().map(|(rule_index, rule)| RuleSource {
                app_id: id.clone(),
                asset_name: asset.name.clone(),
                kind: asset.kind,
                rule_index,
                rule: rule.clone(),
                mount: asset.mount.clone(),
            })
        })
        .collect();
    if !missing_sources.is_empty() {
        let deep_tree =
            CompiledRuleTree::compile_with_match_hints(missing_sources, &hints, &exact_hints);
        for vol in &candidate_volumes {
            let Some(file_idx) = file_index::load_volume_file_index(prefix, &vol.key) else {
                continue;
            };
            let resolve_root = resolve_file_index_root(vol, &file_idx);
            if !is_existing_dir(&resolve_root) {
                continue;
            }
            if let Ok((mut deep_map, _)) = deep_tree.match_file_index_with_control(
                &file_idx,
                &resolve_root,
                ScanMode::Deep,
                &empty_known,
                &cancel,
                &mut |_| {},
            ) {
                checked_volumes.insert(vol.key.clone());
                if let Some(hits) = deep_map.remove(id) {
                    record_hits(&mut best_by_slot, vol, &resolve_root, hits);
                }
            }
        }
    }

    // Pure positive Additional Binding fallback: if a primary file slot had no automatic match,
    // honor an explicit user `additional_bindings` entry targeting `manifest.id` (only when it
    // resolves to an absolute path so an offline relative path is never persisted as Manual).
    let overrides = crate::rom_overrides::load(prefix);
    if let Some((_, add_binding)) = overrides.additional_binding_for_game(id) {
        if let Some(slot_binding) = resolve_additional_slot_binding(prefix, add_binding, mounted)
            .filter(|b| Path::new(&b.path).is_absolute())
        {
            for asset in &candidate_slots {
                if asset.kind == AssetKind::File
                    && !asset.name.eq_ignore_ascii_case("bios")
                    && !asset.mount.to_ascii_lowercase().starts_with("bios/")
                    && !best_by_slot.contains_key(&asset.name)
                {
                    best_by_slot.insert(
                        asset.name.clone(),
                        (false, 0, false, 0, slot_binding.path.clone(), slot_binding.clone()),
                    );
                    break;
                }
            }
        }
    }

    let stale_slots: Vec<&str> = candidate_slots
        .iter()
        .filter(|a| !best_by_slot.contains_key(&a.name))
        .filter(|a| {
            current_bindings
                .apps
                .get(id)
                .and_then(|s| s.get(&a.name))
                .is_some_and(|b| {
                    !b.mode.is_protected()
                        && b.volume.as_deref().is_some_and(|vk| checked_volumes.contains(vk))
                })
        })
        .map(|a| a.name.as_str())
        .collect();

    if best_by_slot.is_empty() && stale_slots.is_empty() {
        return Ok(0);
    }

    update_bindings(prefix, |bindings| {
        let mut changed = false;
        let mut bound = 0usize;
        for (slot_name, (_, _, _, _, _, binding)) in best_by_slot {
            let existing = bindings.apps.get(id).and_then(|s| s.get(&slot_name));
            if existing.is_some_and(|b| b.mode.is_protected()) {
                continue;
            }
            // Sticky Auto affinity: if an existing Auto binding still resolves to a valid file on
            // disk, keep it so adding a new ROM hack with the same header never silently switches
            // an already-played game's ROM out from under its existing save.
            if let Some(prev) = existing {
                if prev.mode == BindingMode::Auto
                    && mounted
                        .resolve_bound_path(
                            prev.volume.as_deref(),
                            prev.volume_root.as_deref(),
                            &prev.path,
                        )
                        .is_some_and(|p| matches_path_kind(&p, prev.kind))
                {
                    bound += 1;
                    continue;
                }
            }
            if existing != Some(&binding) {
                bindings
                    .apps
                    .entry(id.clone())
                    .or_default()
                    .insert(slot_name, binding);
                changed = true;
            }
            bound += 1;
        }
        for slot_name in stale_slots {
            let before = current_bindings.apps.get(id).and_then(|s| s.get(slot_name));
            let existing = bindings.apps.get(id).and_then(|s| s.get(slot_name));
            if existing == before && existing.is_some_and(|b| !b.mode.is_protected()) {
                if let Some(slots) = bindings.apps.get_mut(id) {
                    changed |= slots.remove(slot_name).is_some();
                    if slots.is_empty() {
                        bindings.apps.remove(id);
                    }
                }
            }
        }
        Ok((changed, bound))
    })
}

/// Picks the on-disk root directory corresponding to `file_idx.files[].p`:
/// - For a removable/UUID volume whose file index was rooted at the volume's non-protected
///   mount root (e.g. `/media/tf2`), resolves against the CURRENT `vol.mount_root` so
///   mountpoint shifts across replugs relocate seamlessly.
/// - For subtree scans (e.g. `--root /home/user/roms` on a filesystem mounted at `/`),
///   keeps the validated `file_idx.root` instead of escalating to `/`.
pub fn resolve_file_index_root(vol: &VolumeInfo, file_idx: &VolumeFileIndex) -> PathBuf {
    let idx_root = Path::new(&file_idx.root);
    let idx_is_subtree_of_mount = !is_forbidden_path(idx_root, true)
        && (is_forbidden_path(&vol.mount_root, true)
            || (idx_root != vol.mount_root && idx_root.starts_with(&vol.mount_root)));
    if idx_is_subtree_of_mount && is_existing_dir(idx_root) {
        return idx_root.to_path_buf();
    }
    if vol.key.starts_with("uuid:")
        && !is_forbidden_path(&vol.mount_root, true)
        && is_existing_dir(&vol.mount_root)
    {
        return vol.mount_root.clone();
    }
    if is_existing_dir(idx_root) {
        return idx_root.to_path_buf();
    }
    vol.mount_root.clone()
}

fn volume_rel_prefixes(
    resolve_root: &Path,
    file_idx: &VolumeFileIndex,
    vidx: &VolumeIndex,
) -> Vec<PathBuf> {
    let mut prefixes: Vec<PathBuf> = vec![resolve_root.to_path_buf()];
    if let Ok(canon) = fs::canonicalize(resolve_root) {
        if canon != resolve_root {
            prefixes.push(canon);
        }
    }
    let idx_root = PathBuf::from(&file_idx.root);
    if !prefixes.contains(&idx_root) {
        prefixes.push(idx_root);
    }
    if !vidx.root.is_empty() {
        let old_root = PathBuf::from(&vidx.root);
        if !prefixes.contains(&old_root) {
            prefixes.push(old_root);
        }
    }
    prefixes
}

fn match_rel_posix(match_path: &str, prefixes: &[PathBuf]) -> Option<String> {
    let p = Path::new(match_path);
    for base in prefixes {
        if let Ok(rel) = p.strip_prefix(base) {
            let mut rel_str = String::new();
            let mut ok = true;
            for (i, c) in rel.components().enumerate() {
                match c {
                    Component::Normal(seg) => {
                        if i > 0 {
                            rel_str.push('/');
                        }
                        rel_str.push_str(&seg.to_string_lossy());
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok && !rel_str.is_empty() {
                return Some(rel_str);
            }
        }
    }
    None
}

/// Extracts relative POSIX paths of previously matched single-file ROMs (`.zip` or bare ROM
/// files present in `file_idx.files`) from both L2 `asset-index.json` and L3 `Auto` bindings
/// so subsequent Fast / Rematch passes revalidate them instead of dropping Deep-Scan or
/// L1-only post-install discoveries (including unnamed files in mega directories).
fn collect_known_file_rel_paths(
    existing_vol: Option<&VolumeIndex>,
    existing_bindings: &AssetBindings,
    vol_key: &str,
    file_idx: &VolumeFileIndex,
    resolve_root: &Path,
) -> HashSet<String> {
    let mut out = HashSet::new();
    let indexed_files: HashSet<&str> = file_idx.files.iter().map(|e| e.p.as_str()).collect();
    let mut base_prefixes: Vec<PathBuf> = vec![resolve_root.to_path_buf()];
    if !file_idx.root.is_empty() {
        let p = PathBuf::from(&file_idx.root);
        if !base_prefixes.contains(&p) {
            base_prefixes.push(p);
        }
    }
    if let Some(vidx) = existing_vol {
        let prefixes = volume_rel_prefixes(resolve_root, file_idx, vidx);
        for p in &prefixes {
            if !base_prefixes.contains(p) {
                base_prefixes.push(p.clone());
            }
        }
        for slots in vidx.matches.values() {
            for list in slots.values() {
                for m in list {
                    if !m.root.is_empty() {
                        continue;
                    }
                    if let Some(rel_str) = match_rel_posix(&m.path, &prefixes) {
                        if indexed_files.contains(rel_str.as_str()) {
                            out.insert(rel_str);
                        }
                    }
                }
            }
        }
    }
    for slots in existing_bindings.apps.values() {
        for b in slots.values() {
            if b.mode != BindingMode::Auto || b.kind != AssetKind::File {
                continue;
            }
            if b.volume.as_deref() != Some(vol_key) {
                continue;
            }
            let mut binding_prefixes = base_prefixes.clone();
            if let Some(ref vr) = b.volume_root {
                let p = PathBuf::from(vr);
                if !binding_prefixes.contains(&p) {
                    binding_prefixes.push(p);
                }
            }
            if let Some(rel_str) = match_rel_posix(&b.path, &binding_prefixes) {
                if indexed_files.contains(rel_str.as_str()) {
                    out.insert(rel_str);
                }
            }
        }
    }
    out
}

/// Ranks index matches so clean original / standard localized ROMs beat modified/hack/cheat
/// variants (such as stock-card `11-修改版/` or `[HACK版]` copies) deterministically regardless
/// of filesystem `read_dir` order.
fn match_hack_penalty(m: &IndexMatch) -> u8 {
    gizlet_rom::matcher::hack_penalty(&m.path, m.zip_entry.as_deref())
}

fn match_rank_key(m: &IndexMatch) -> (bool, usize, u8, &str, &str, &str) {
    (
        !m.hash_verified,
        m.rule_index,
        match_hack_penalty(m),
        m.path.as_str(),
        m.root.as_str(),
        m.zip_entry.as_deref().unwrap_or(""),
    )
}

fn sort_index_matches(list: &mut [IndexMatch]) {
    list.sort_by(|a, b| match_rank_key(a).cmp(&match_rank_key(b)));
}

fn pick_best_index_binding(
    index: &AssetIndex,
    app_id: &str,
    slot_name: &str,
    kind: AssetKind,
    mounted: &MountedVolumes,
    preferred_volumes: Option<&BTreeSet<String>>,
    title_meta: Option<(&str, &BTreeMap<String, String>)>,
) -> Option<SlotBinding> {
    let mut best: Option<(u8, bool, u8, bool, usize, String, SlotBinding)> = None;
    for (vol_key, vol_idx) in &index.volumes {
        let Some(matches) = vol_idx.matches.get(app_id).and_then(|s| s.get(slot_name)) else {
            continue;
        };
        let is_preferred = preferred_volumes.is_some_and(|s| s.contains(vol_key));
        let is_mounted = mounted.is_volume_mounted(vol_key);
        let tier = match (is_preferred, is_mounted) {
            (true, true) => 0,
            (false, true) => 1,
            (true, false) => 2,
            (false, false) => 3,
        };
        let vol_root = (!vol_idx.root.is_empty()).then_some(vol_idx.root.as_str());
        for m in matches {
            // On inserted storage a cached match whose file was since deleted or replaced is
            // skipped, so a surviving copy wins instead of a binding that cannot launch.
            let eff = m.effective_path();
            if is_mounted
                && !mounted
                    .resolve_bound_path(Some(vol_key), vol_root, &eff)
                    .is_some_and(|p| matches_path_kind(&p, kind))
            {
                continue;
            }
            let penalty = match_hack_penalty(m);
            let title_affinity = title_meta.is_some_and(|(name, names)| {
                rule_tree::filename_matches_game_title(
                    &eff,
                    m.zip_entry.as_deref(),
                    app_id,
                    name,
                    names,
                )
            });
            let candidate = SlotBinding {
                mode: BindingMode::Auto,
                kind,
                volume: Some(vol_key.clone()),
                volume_root: vol_root.map(str::to_owned),
                path: eff,
                zip_entry: m.zip_entry.clone(),
                zip_entry_b64: m.zip_entry_b64.clone(),
            };
            let take = match &best {
                None => true,
                Some((
                    best_tier,
                    best_unverified,
                    best_penalty,
                    best_no_title,
                    best_rule,
                    best_path,
                    _,
                )) => {
                    (tier, !m.hash_verified, penalty, !title_affinity, m.rule_index, m.path.as_str())
                        < (
                            *best_tier,
                            *best_unverified,
                            *best_penalty,
                            *best_no_title,
                            *best_rule,
                            best_path.as_str(),
                        )
                }
            };
            if take {
                best = Some((
                    tier,
                    !m.hash_verified,
                    penalty,
                    !title_affinity,
                    m.rule_index,
                    m.path.clone(),
                    candidate,
                ));
            }
        }
    }
    best.map(|(_, _, _, _, _, _, b)| b)
}

/// Resolves an [`crate::rom_overrides::AdditionalBinding`] into a concrete [`SlotBinding`]
/// when its source volume and relative path are known.
pub fn resolve_additional_slot_binding(
    prefix: &Path,
    add: &crate::rom_overrides::AdditionalBinding,
    mounted: &MountedVolumes,
) -> Option<SlotBinding> {
    let vol_key = add.volume_key.as_deref()?;
    let rel_path = add.display_path.as_deref()?;
    if !file_index::is_safe_relative_path(rel_path) {
        return None;
    }
    if let Some(vol) = mounted.find_volume(vol_key) {
        let resolve_root = file_index::load_volume_file_index(prefix, &vol.key)
            .map(|fi| resolve_file_index_root(vol, &fi))
            .unwrap_or_else(|| vol.mount_root.clone());
        let vol_root = if !is_forbidden_path(&vol.mount_root, true) {
            vol.mount_root.to_string_lossy().into_owned()
        } else {
            resolve_root.to_string_lossy().into_owned()
        };
        let full = resolve_root.join(rel_path);
        return Some(SlotBinding {
            mode: BindingMode::Manual,
            kind: AssetKind::File,
            volume: Some(vol.key.clone()),
            volume_root: Some(vol_root),
            path: full.to_string_lossy().into_owned(),
            zip_entry: add.zip_entry.clone(),
            zip_entry_b64: add.zip_entry_b64.clone(),
        });
    }
    if let Some(fi) = file_index::load_volume_file_index(prefix, vol_key) {
        if !fi.root.is_empty() && Path::new(&fi.root).is_absolute() {
            let full = PathBuf::from(&fi.root).join(rel_path);
            return Some(SlotBinding {
                mode: BindingMode::Manual,
                kind: AssetKind::File,
                volume: Some(vol_key.to_string()),
                volume_root: Some(fi.root),
                path: full.to_string_lossy().into_owned(),
                zip_entry: add.zip_entry.clone(),
                zip_entry_b64: add.zip_entry_b64.clone(),
            });
        }
    }
    // Volume currently offline without cached root: return non-persisted metadata for readiness checks.
    Some(SlotBinding {
        mode: BindingMode::Manual,
        kind: AssetKind::File,
        volume: Some(vol_key.to_string()),
        volume_root: None,
        path: rel_path.to_string(),
        zip_entry: add.zip_entry.clone(),
        zip_entry_b64: add.zip_entry_b64.clone(),
    })
}

/// Persists a manual file binding for one ROM slot (`asset-bindings.json`),
/// used by `AdditionalBinding` and the orthogonal Manual Add tab.
#[allow(clippy::too_many_arguments)]
pub fn bind_rom_source_manual(
    prefix: &Path,
    app_id: &str,
    slot_name: &str,
    volume_key: &str,
    display_path: &str,
    zip_entry: Option<&str>,
    zip_entry_b64: Option<&str>,
    mounted: &MountedVolumes,
) -> Result<SlotBinding, String> {
    if !file_index::is_safe_relative_path(display_path) {
        return Err(format!("unsafe ROM relative path: {display_path:?}"));
    }
    let Some(vol) = mounted.find_volume(volume_key) else {
        return Err("storage card containing this ROM is not mounted".into());
    };
    let resolve_root = file_index::load_volume_file_index(prefix, &vol.key)
        .map(|fi| resolve_file_index_root(vol, &fi))
        .unwrap_or_else(|| vol.mount_root.clone());
    let vol_root = if !is_forbidden_path(&vol.mount_root, true) {
        vol.mount_root.to_string_lossy().into_owned()
    } else {
        resolve_root.to_string_lossy().into_owned()
    };
    let full = resolve_root.join(display_path);
    if !full.is_file() {
        return Err(format!("ROM file not found: {display_path}"));
    }
    let binding = SlotBinding {
        mode: BindingMode::Manual,
        kind: AssetKind::File,
        volume: Some(vol.key.clone()),
        volume_root: Some(vol_root),
        path: full.to_string_lossy().into_owned(),
        zip_entry: zip_entry.map(str::to_string),
        zip_entry_b64: zip_entry_b64.map(str::to_string),
    };
    update_bindings(prefix, |bindings| {
        bindings
            .apps
            .entry(app_id.to_string())
            .or_default()
            .insert(slot_name.to_string(), binding.clone());
        Ok((true, ()))
    })?;
    Ok(binding)
}

/// Checks (with ZERO disk traversal) whether a `download = true && required = true`
/// slot already has a ready local source in `asset-bindings.json` or `asset-index.json`
/// so store installation can reuse it with 0 B download.
pub fn has_ready_local_source(
    prefix: &Path,
    app_id: &str,
    asset: &ManifestAsset,
    mounted: &MountedVolumes,
) -> bool {
    has_ready_local_slot(prefix, app_id, &asset.name, asset.kind, asset.is_local_capable(), mounted)
}

/// Like [`has_ready_local_source`], callable from Store [`AssetSpec`] before unpacking `.gzl`.
pub fn has_ready_local_slot(
    prefix: &Path,
    app_id: &str,
    slot_name: &str,
    kind: AssetKind,
    local_capable: bool,
    mounted: &MountedVolumes,
) -> bool {
    if !local_capable {
        return false;
    }
    let bindings = load_bindings(prefix);
    if let Some(binding) = bindings.apps.get(app_id).and_then(|s| s.get(slot_name)) {
        if let Some(path) = mounted.resolve_bound_path(
            binding.volume.as_deref(),
            binding.volume_root.as_deref(),
            &binding.path,
        ) {
            if matches_path_kind(&path, kind) {
                return true;
            }
        }
    }
    let index = load_index(prefix);
    for (vol_key, vol_idx) in &index.volumes {
        if !mounted.is_volume_mounted(vol_key) {
            continue;
        }
        if let Some(matches) = vol_idx.matches.get(app_id).and_then(|s| s.get(slot_name)) {
            for m in matches {
                let eff = m.effective_path();
                if let Some(path) = mounted.resolve_bound_path(
                    Some(vol_key.as_str()),
                    (!vol_idx.root.is_empty()).then_some(vol_idx.root.as_str()),
                    &eff,
                ) {
                    if matches_path_kind(&path, kind) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn matches_path_kind(path: &Path, kind: AssetKind) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    match kind {
        AssetKind::Dir => meta.file_type().is_dir(),
        AssetKind::File => meta.file_type().is_file() && meta.len() > 0,
    }
}

// ── Manual Bind / Archive Import / Unbind ────────────────────────────────────

/// Manually binds `path` to `(app_id, slot_name)` with `BindingMode::Manual`.
///
/// For `kind = "file"` slots pointing to a `.zip` file (unless the slot explicitly
/// lists `.zip` in its `detect[].extensions`), inspects the central directory to
/// verify it contains a single ROM file and records `zip_entry` so the launcher
/// caches and mounts that ROM read-only at launch time.
pub fn manual_bind(
    library: &Library,
    app_id: &str,
    slot_name: &str,
    path: &Path,
    mounted: &MountedVolumes,
) -> Result<SlotBinding, String> {
    let pkg = library.get(app_id)?;
    let asset = pkg
        .manifest
        .assets
        .iter()
        .find(|a| a.name == slot_name)
        .ok_or_else(|| format!("app {app_id:?} has no asset slot {slot_name:?}"))?;

    let canonical = validate_manual_path(path, asset.kind)?;
    let (zip_entry, zip_entry_b64) =
        resolve_manual_zip_entry(&canonical, &pkg.manifest, asset)?;

    let vol = mounted.volume_for_path(&canonical);
    let binding = SlotBinding {
        mode: BindingMode::Manual,
        kind: asset.kind,
        volume: Some(vol.key),
        volume_root: Some(vol.mount_root.to_string_lossy().into_owned()),
        path: canonical.to_string_lossy().into_owned(),
        zip_entry,
        zip_entry_b64,
    };

    update_bindings(library.prefix(), |bindings| {
        bindings
            .apps
            .entry(app_id.to_string())
            .or_default()
            .insert(slot_name.to_string(), binding.clone());
        Ok((true, ()))
    })?;
    if pkg.manifest.kind() == crate::apps::Kind::Service {
        library.refresh_service_unit_if_available(app_id);
    }
    Ok(binding)
}

fn resolve_manual_zip_entry(
    canonical: &Path,
    manifest: &Manifest,
    asset: &ManifestAsset,
) -> Result<(Option<String>, Option<String>), String> {
    if asset.kind != AssetKind::File {
        return Ok((None, None));
    }
    let is_zip = canonical
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if !is_zip {
        return Ok((None, None));
    }
    let allowed_exts: BTreeSet<String> = asset
        .detect
        .iter()
        .flat_map(|r| r.extensions.iter())
        .map(|e| e.to_ascii_lowercase())
        .collect();
    // If the slot explicitly expects `.zip` archives directly, bind the archive as-is.
    // When `detect` omits extensions, fall back to the declared mount extension or
    // (for the entry ROM slot only) arcade ROMset platforms where `.zip` is a native
    // multi-file ROMset rather than a single-ROM wrapper.
    let is_entry_rom_slot = manifest.runner.is_some() && asset.mount == manifest.entry;
    let keeps_zip_intact = allowed_exts.contains(".zip")
        || (allowed_exts.is_empty()
            && (asset.mount.to_ascii_lowercase().ends_with(".zip")
                || (is_entry_rom_slot
                    && manifest
                        .platform
                        .as_deref()
                        .is_some_and(|p| gizlet_base::platforms::current().preserves_rom_stem(p)))));
    inspect_single_rom_zip(canonical, &allowed_exts, keeps_zip_intact)
}

/// Inspects a local `.zip` archive (using `open_nofollow`) and resolves the single ROM
/// entry inside it when `keeps_zip_intact == false` (console/handheld ROMs); returns
/// `(None, None)` for non-ZIP files or arcade ROMset archives (`keeps_zip_intact == true`).
pub fn inspect_single_rom_zip(
    canonical: &Path,
    allowed_exts: &BTreeSet<String>,
    keeps_zip_intact: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let is_zip = canonical
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if !is_zip || keeps_zip_intact {
        return Ok((None, None));
    }
    let mut file = crate::apps::open_nofollow(canonical)
        .map_err(|e| format!("{}: {e}", canonical.display()))?;
    let single = zip_inspect::find_single_rom_in_zip(&mut file, |ext| {
        allowed_exts.is_empty() || allowed_exts.contains(ext)
    })?;
    let Some(single) = single else {
        return Err("zip archive must contain exactly one matching ROM file".into());
    };
    let b64 = single.entry.raw_name_b64();
    Ok((Some(single.entry.display_name), b64))
}

/// Imports a local `.zip` or `.gzla` archive into `/data/device/user-assets/<id>/<name>/`
/// with `root 0755/0644` permissions and binds the slot with `BindingMode::Unpacked`.
pub fn import_archive(
    library: &Library,
    app_id: &str,
    slot_name: &str,
    archive_path: &Path,
) -> Result<(SlotBinding, usize, u64), String> {
    let pkg = library.get(app_id)?;
    let asset = pkg
        .manifest
        .assets
        .iter()
        .find(|a| a.name == slot_name)
        .ok_or_else(|| format!("app {app_id:?} has no asset slot {slot_name:?}"))?;
    if asset.kind != AssetKind::Dir {
        return Err(format!("archive import is only supported for dir slots ({slot_name:?} is file)"));
    }

    let canonical = validate_manual_path(archive_path, AssetKind::File)?;
    let dest_dir_pub = library.user_asset_dir(app_id, slot_name);
    let dest_dir_rw = library.user_asset_dir_rw(app_id, slot_name);
    if pkg.manifest.kind() == crate::apps::Kind::App && library.tf1().is_some() {
        if let Some(app_parent) = dest_dir_rw.parent() {
            fs::create_dir_all(app_parent).map_err(|e| format!("{}: {e}", app_parent.display()))?;
        }
    } else {
        #[cfg(unix)]
        {
            zip_inspect::open_verified_dir_chain(
                &library.device_dir(),
                &[("user-assets", 0o711), (app_id, 0o711)],
                true,
            )?;
        }
        #[cfg(not(unix))]
        if let Some(app_parent) = dest_dir_rw.parent() {
            fs::create_dir_all(app_parent).map_err(|e| format!("{}: {e}", app_parent.display()))?;
        }
    }
    let (files, bytes) = zip_inspect::unpack_user_archive(&canonical, &dest_dir_rw)?;

    let binding = SlotBinding {
        mode: BindingMode::Unpacked,
        kind: AssetKind::Dir,
        volume: None,
        volume_root: None,
        path: dest_dir_pub.to_string_lossy().into_owned(),
        zip_entry: None,
        zip_entry_b64: None,
    };
    update_bindings(library.prefix(), |bindings| {
        bindings
            .apps
            .entry(app_id.to_string())
            .or_default()
            .insert(slot_name.to_string(), binding.clone());
        Ok((true, ()))
    })?;
    if pkg.manifest.kind() == crate::apps::Kind::Service {
        library.refresh_service_unit_if_available(app_id);
    }
    Ok((binding, files, bytes))
}

/// Unbinds a local slot.
///
/// **Safety**: NEVER deletes files on TF2 or user disk! Only removes the internal
/// unpacked copy under `/data/device/user-assets/<id>/<name>/` when `mode == Unpacked`.
pub fn unbind(library: &Library, app_id: &str, slot_name: &str) -> Result<bool, String> {
    let removed = update_bindings(library.prefix(), |bindings| {
        let removed = bindings
            .apps
            .get_mut(app_id)
            .and_then(|slots| slots.remove(slot_name));
        if let Some(slots) = bindings.apps.get(app_id) {
            if slots.is_empty() {
                bindings.apps.remove(app_id);
            }
        }
        Ok((removed.is_some(), removed))
    })?;
    let Some(old) = removed else {
        return Ok(false);
    };

    if old.mode == BindingMode::Unpacked {
        for user_dir in [
            library.user_asset_dir_rw(app_id, slot_name),
            library.user_assets_dir().join(app_id).join(slot_name),
        ] {
            if user_dir.exists() {
                let _ = fs::remove_dir_all(&user_dir);
                if let Some(app_dir) = user_dir.parent() {
                    let _ = fs::remove_dir(app_dir);
                }
            }
        }
    }
    // Also clean any `.zip` ROM cache files for this slot.
    prune_slot_rom_cache(library, app_id, slot_name, None);
    library.refresh_service_unit_if_available(app_id);
    Ok(true)
}

/// Removes a local binding entry (without touching `user-assets/` unless unpacked) when
/// a hosted DLC pack is installed for that slot so the hosted pack takes effect cleanly.
pub fn clear_local_binding_for_hosted(library: &Library, app_id: &str, slot_name: &str) {
    let _ = unbind(library, app_id, slot_name);
}

// ── Slot Status Resolution ───────────────────────────────────────────────────

/// Resolved runtime state of one slot on an installed app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SlotStatus {
    Hosted {
        path: String,
    },
    Bound {
        mode: BindingMode,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zip_entry: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume: Option<String>,
    },
    Offline {
        mode: BindingMode,
        volume: String,
        volume_label: String,
        path: String,
    },
    Missing,
    OptionalUninstalled,
}

impl SlotStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Hosted { .. } | Self::Bound { .. })
    }
}

/// Full resolved description of one asset slot on an installed app.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolvedSlot {
    pub name: String,
    pub kind: AssetKind,
    pub mount: String,
    pub download: bool,
    pub required: bool,
    pub size: Option<u64>,
    pub title: Option<String>,
    pub titles: BTreeMap<String, String>,
    pub status: SlotStatus,
}

impl ResolvedSlot {
    pub fn title_for<'a>(&'a self, lang: &str) -> &'a str {
        if let Some(t) = self.titles.get(lang).filter(|s| !s.is_empty()) {
            return t;
        }
        if let Some(prefix) = lang.split('-').next() {
            if let Some(t) = self.titles.get(prefix).filter(|s| !s.is_empty()) {
                return t;
            }
        }
        self.title.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.name)
    }
}

/// High-level playability state for an installed app card in Home / Library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppPlayability {
    /// All required assets are ready (or the app declares no asset slots).
    Ready,
    /// At least one required asset is bound to a removable volume (e.g. TF2 card)
    /// that is currently unplugged.
    Offline { slot_title: String, volume_label: String },
    /// At least one required asset is missing / unbound.
    Missing { slot_title: String },
}

impl AppPlayability {
    /// Sort tier for Library ordering: Ready (0) < Offline (1) < Missing (2).
    pub fn sort_tier(&self) -> u8 {
        match self {
            Self::Ready => 0,
            Self::Offline { .. } => 1,
            Self::Missing { .. } => 2,
        }
    }
}

/// Resolves every asset slot declared in `pkg`'s manifest against `asset-bindings.json`,
/// `asset-index.json` (for volume labels), `mounted`, and installed hosted `.CHECKSUMS`.
/// Performs ZERO disk scanning.
pub fn resolve_app_slots(
    library: &Library,
    pkg: &App,
    mounted: &MountedVolumes,
) -> Vec<ResolvedSlot> {
    let bindings = load_bindings(library.prefix());
    let index = load_index(library.prefix());
    resolve_app_slots_with(library, pkg, mounted, &bindings, &index)
}

/// Like [`resolve_app_slots`], reusing preloaded `bindings` and `index` snapshots
/// so computing status across an entire app library avoids repeated JSON reads.
pub fn resolve_app_slots_with(
    library: &Library,
    pkg: &App,
    mounted: &MountedVolumes,
    bindings: &AssetBindings,
    index: &AssetIndex,
) -> Vec<ResolvedSlot> {
    let app_bindings = bindings.apps.get(pkg.id());
    let mut out = Vec::with_capacity(pkg.manifest.assets.len());

    for asset in &pkg.manifest.assets {
        let hosted_installed = asset.download && library.is_hosted_asset_installed(pkg, &asset.name);
        let status = if let Some(b) = app_bindings.and_then(|s| s.get(&asset.name)) {
            resolve_binding_status(pkg, asset, b, hosted_installed, mounted, index)
        } else if hosted_installed {
            SlotStatus::Hosted { path: hosted_slot_path(pkg, asset).to_string_lossy().into_owned() }
        } else if asset.required {
            SlotStatus::Missing
        } else {
            SlotStatus::OptionalUninstalled
        };

        out.push(ResolvedSlot {
            name: asset.name.clone(),
            kind: asset.kind,
            mount: asset.mount.clone(),
            download: asset.download,
            required: asset.required,
            size: asset.size,
            title: asset.title.clone(),
            titles: asset.titles.clone(),
            status,
        });
    }
    out
}

/// Computes [`AppPlayability`] for `pkg` using preloaded `bindings` and `index` snapshots.
/// Apps without declared asset slots immediately return [`AppPlayability::Ready`] with zero I/O.
pub fn app_playability_with(
    library: &Library,
    pkg: &App,
    mounted: &MountedVolumes,
    bindings: &AssetBindings,
    index: &AssetIndex,
    lang: &str,
) -> AppPlayability {
    if pkg.manifest.assets.is_empty() {
        return AppPlayability::Ready;
    }
    let mut first_offline: Option<(String, String)> = None;
    for slot in resolve_app_slots_with(library, pkg, mounted, bindings, index) {
        if !slot.required {
            continue;
        }
        let slot_title = slot.title_for(lang).to_string();
        match slot.status {
            SlotStatus::Hosted { .. } | SlotStatus::Bound { .. } => {}
            SlotStatus::Missing | SlotStatus::OptionalUninstalled => {
                return AppPlayability::Missing { slot_title };
            }
            SlotStatus::Offline { volume_label, .. } => {
                if first_offline.is_none() {
                    first_offline = Some((slot_title, volume_label));
                }
            }
        }
    }
    match first_offline {
        Some((slot_title, volume_label)) => AppPlayability::Offline { slot_title, volume_label },
        None => AppPlayability::Ready,
    }
}

/// Pre-download local asset readiness for a Store package whose manifest requires
/// at least one local-only (`download == false && required == true`) asset slot.
///
/// Evaluated strictly read-only against persisted `asset-bindings.json`, `asset-index.json`,
/// and per-volume filename indices (`asset-file-index/*.json.gz`) without scanning storage
/// roots or mutating store files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreAssetReadiness {
    /// Package does not require any local-only (`download == false && required == true`) assets.
    NotRequired,
    /// All required local-only slots matched on currently mounted storage.
    Ready {
        /// Human-readable label of the first matched mounted volume, or empty if bound to a plain path.
        volume_label: String,
    },
    /// A binding or previous scan points to an unplugged card. Its cached match may
    /// belong to an older release. Ask for the card to check the selected version.
    Offline {
        slot_title: String,
        volume_label: String,
    },
    /// A required local slot is missing or its saved manual binding needs repair.
    Missing {
        slot_title: String,
        /// The slot has no detection rules or needs a manual binding repaired.
        manual_only: bool,
    },
    /// No currently mounted volume has a persisted file index (e.g. TF2 card not yet scanned),
    /// so pre-download auto-detection could not inspect storage for the required slot.
    Unindexed {
        slot_title: String,
    },
}

/// Evaluates [`StoreAssetReadiness`] for a Store package before download without writing
/// bindings/index files or walking storage directories.
///
/// Returns `None` if `cancel` is signalled while matching candidate files.
#[allow(clippy::too_many_arguments)]
pub fn probe_store_package_readiness(
    prefix: &Path,
    app_id: &str,
    app_name: &str,
    app_names: &BTreeMap<String, String>,
    assets: &[crate::store::AssetSpec],
    mounted: &MountedVolumes,
    lang: &str,
    cancel: &AtomicBool,
) -> Option<StoreAssetReadiness> {
    let required_local: Vec<&crate::store::AssetSpec> = assets.iter().filter(|a| a.requires_local()).collect();
    if required_local.is_empty() {
        return Some(StoreAssetReadiness::NotRequired);
    }
    if cancel.load(Ordering::Acquire) {
        return None;
    }

    let bindings = load_bindings(prefix);
    let saved = bindings.apps.get(app_id);
    let mut index = load_index(prefix);
    // Include currently mounted volumes indexed only via L1 (`asset-file-index/*.json.gz`,
    // e.g. scanned in My ROMs without writing legacy `asset-index.json`) in this private
    // read-only snapshot so Store pre-download readiness checks reuse the same L1 index.
    for vol in mounted
        .scannable_volumes(prefix)
        .into_iter()
        .chain(mounted.volumes.iter().cloned())
    {
        if !is_forbidden_path(&vol.mount_root, true)
            && is_existing_dir(&vol.mount_root)
            && !index.volumes.contains_key(&vol.key)
            && file_index::file_index_path(prefix, &vol.key).is_file()
        {
            index.volumes.insert(
                vol.key.clone(),
                VolumeIndex {
                    label: vol.label,
                    root: vol.mount_root.to_string_lossy().into_owned(),
                    ..VolumeIndex::default()
                },
            );
        }
    }
    let slots = required_local
        .iter()
        .filter(|a| !saved.and_then(|m| m.get(&a.name)).is_some_and(|b| b.mode.is_protected()))
        .map(|a| (a.name.as_str(), a.kind, a.mount.as_str(), a.detect.as_slice()));
    let checked = match_indexed_package(prefix, app_id, app_name, app_names, slots, &index, mounted, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let checked_any = !checked.is_empty();
    // The preview only changes its private snapshot. Do not use automatic matches
    // on a mounted card whose filename index could not be read or verified.
    for (key, volume) in &mut index.volumes {
        if mounted.is_volume_mounted(key) && !checked.contains_key(key) {
            if let Some(slots) = volume.matches.get_mut(app_id) {
                for slot in &required_local {
                    if !slot.detect.is_empty() {
                        slots.remove(&slot.name);
                    }
                }
            }
        }
    }
    merge_package_matches(&mut index, None, app_id, checked);
    let label_for = |key: &str| {
        mounted
            .find_volume(key)
            .map(|v| &v.label)
            .filter(|l| !l.is_empty())
            .or_else(|| index.volumes.get(key).map(|v| &v.label).filter(|l| !l.is_empty()))
            .cloned()
            .unwrap_or_else(|| key.to_owned())
    };
    let overrides = crate::rom_overrides::load(prefix);
    let additional_binding = overrides
        .additional_binding_for_game(app_id)
        .and_then(|(_, b)| resolve_additional_slot_binding(prefix, b, mounted));
    let mut first_offline = None;
    let mut first_mounted_label = String::new();
    for slot in required_local {
        let slot_title = slot.title_for(lang).to_owned();
        let previous = saved.and_then(|m| m.get(&slot.name));
        let protected = previous.filter(|b| b.mode.is_protected());
        let is_primary_file = slot.kind == AssetKind::File
            && !slot.name.eq_ignore_ascii_case("bios")
            && !slot.mount.to_ascii_lowercase().starts_with("bios/");
        let selected = protected
            .cloned()
            .or_else(|| {
                pick_best_index_binding(
                    &index,
                    app_id,
                    &slot.name,
                    slot.kind,
                    mounted,
                    None,
                    Some((app_name, app_names)),
                )
            })
            .or_else(|| is_primary_file.then(|| additional_binding.clone()).flatten());
        if let Some(binding) = selected {
            if let Some(key) = binding.volume.as_deref() {
                if !mounted.is_volume_mounted(key) {
                    first_offline.get_or_insert_with(|| (slot_title.clone(), label_for(key)));
                    continue;
                }
                if first_mounted_label.is_empty() {
                    first_mounted_label = label_for(key);
                }
            }
            if mounted
                .resolve_bound_path(binding.volume.as_deref(), binding.volume_root.as_deref(), &binding.path)
                .is_some_and(|p| matches_path_kind(&p, slot.kind))
            {
                continue;
            }
        }
        let manual_only = protected.is_some() || slot.detect.is_empty();
        if !manual_only && !checked_any {
            return Some(StoreAssetReadiness::Unindexed { slot_title });
        }
        return Some(StoreAssetReadiness::Missing { slot_title, manual_only });
    }

    match first_offline {
        Some((slot_title, volume_label)) => Some(StoreAssetReadiness::Offline { slot_title, volume_label }),
        None => Some(StoreAssetReadiness::Ready { volume_label: first_mounted_label }),
    }
}

fn resolve_binding_status(
    pkg: &App,
    asset: &ManifestAsset,
    binding: &SlotBinding,
    hosted_installed: bool,
    mounted: &MountedVolumes,
    index: &AssetIndex,
) -> SlotStatus {
    if let Some(vol_key) = binding.volume.as_deref() {
        if !mounted.is_volume_mounted(vol_key) {
            if hosted_installed {
                return SlotStatus::Hosted {
                    path: hosted_slot_path(pkg, asset).to_string_lossy().into_owned(),
                };
            }
            let label = index
                .volumes
                .get(vol_key)
                .map(|v| v.label.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| vol_key.to_string());
            return SlotStatus::Offline {
                mode: binding.mode,
                volume: vol_key.to_string(),
                volume_label: label,
                path: binding.path.clone(),
            };
        }
    }
    if let Some(resolved) = mounted.resolve_bound_path(
        binding.volume.as_deref(),
        binding.volume_root.as_deref(),
        &binding.path,
    ) {
        if matches_path_kind(&resolved, asset.kind) {
            return SlotStatus::Bound {
                mode: binding.mode,
                path: resolved.to_string_lossy().into_owned(),
                zip_entry: binding.zip_entry.clone(),
                volume: binding.volume.clone(),
            };
        }
    }
    if hosted_installed {
        return SlotStatus::Hosted { path: hosted_slot_path(pkg, asset).to_string_lossy().into_owned() };
    }
    if asset.required {
        SlotStatus::Missing
    } else {
        SlotStatus::OptionalUninstalled
    }
}

fn hosted_slot_path(pkg: &App, asset: &ManifestAsset) -> PathBuf {
    if asset.mount.is_empty() {
        pkg.dir.clone()
    } else {
        pkg.dir.join(&asset.mount)
    }
}

// ── Launch Readiness, `.zip` ROM Cache, Env & Mount Preparation ──────────────

/// Structured error returned before launching an app when a required asset slot is unavailable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchAssetError {
    /// A required slot is bound to a volume (e.g. TF2 SD card) that is currently unplugged.
    VolumeOffline {
        slot: String,
        title: String,
        volume: String,
        volume_label: String,
    },
    /// A required slot has no hosted copy and no valid local binding.
    MissingRequired {
        slot: String,
        title: String,
        download: bool,
    },
    /// Extracting a `.zip` ROM cache file or validating a path failed.
    PrepareFailed(String),
}

impl fmt::Display for LaunchAssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VolumeOffline { slot, volume_label, .. } => {
                write!(f, "required asset '{slot}' is offline (insert storage '{volume_label}')")
            }
            Self::MissingRequired { slot, download, .. } => {
                if *download {
                    write!(f, "required asset '{slot}' is not installed")
                } else {
                    write!(f, "required local asset '{slot}' is not bound (scan TF2 or pick a local path)")
                }
            }
            Self::PrepareFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LaunchAssetError {}

/// Checks whether all required slots of `pkg` are ready for launch without
/// mutating disk or scanning storage.
pub fn check_launch_readiness(
    library: &Library,
    pkg: &App,
    mounted: &MountedVolumes,
) -> Result<(), LaunchAssetError> {
    if pkg.manifest.assets.is_empty() {
        return Ok(());
    }
    check_required_slots(&resolve_app_slots(library, pkg, mounted))
}

fn check_required_slots(slots: &[ResolvedSlot]) -> Result<(), LaunchAssetError> {
    for slot in slots {
        if !slot.required {
            continue;
        }
        let title = slot.title_for("en").to_string();
        match &slot.status {
            SlotStatus::Hosted { .. } | SlotStatus::Bound { .. } => {}
            SlotStatus::Offline { volume, volume_label, .. } => {
                return Err(LaunchAssetError::VolumeOffline {
                    title,
                    slot: slot.name.clone(),
                    volume: volume.clone(),
                    volume_label: volume_label.clone(),
                });
            }
            SlotStatus::Missing | SlotStatus::OptionalUninstalled => {
                return Err(LaunchAssetError::MissingRequired {
                    title,
                    slot: slot.name.clone(),
                    download: slot.download,
                });
            }
        }
    }
    Ok(())
}

/// Computes the deterministic `.zip` single-ROM cache filename and full path under
/// `/data/device/rom-cache/<app_id>/` without modifying disk.
pub fn rom_cache_entry_path(
    library: &Library,
    app_id: &str,
    slot_name: &str,
    zip_path: &Path,
    zip_entry: &str,
    zip_entry_b64: Option<&str>,
) -> Result<(PathBuf, String), String> {
    if !gizlet_base::names::is_valid_id(app_id) {
        return Err(format!("invalid app id {app_id:?}"));
    }
    if slot_name.is_empty()
        || slot_name == "."
        || slot_name == ".."
        || slot_name.contains('/')
        || slot_name.contains('\\')
        || slot_name.contains('\0')
    {
        return Err(format!("invalid asset slot name {slot_name:?}"));
    }
    let meta = fs::symlink_metadata(zip_path).map_err(|e| format!("{}: {e}", zip_path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!("refusing non-regular zip ROM {}", zip_path.display()));
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();

    let raw_key = zip_entry_b64.unwrap_or(zip_entry);
    let mut hasher = Sha256::new();
    hasher.update(zip_path.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    hasher.update(raw_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(meta.len().to_le_bytes());
    hasher.update(mtime.as_secs().to_le_bytes());
    hasher.update(mtime.subsec_nanos().to_le_bytes());
    let key_hex = crate::apps::hex(&hasher.finalize());

    let ext = extract_file_ext_lower(zip_entry).unwrap_or_else(|| ".rom".to_string());
    let file_name = format!("{slot_name}--{key_hex}{ext}");
    let dest = library.rom_cache_dir(app_id).join(&file_name);
    Ok((dest, file_name))
}

fn find_bound_zip_entry(
    mut entries: Vec<zip_inspect::ZipEntryInfo>,
    zip_entry: &str,
    zip_entry_b64: Option<&str>,
    zip_path: &Path,
) -> Result<zip_inspect::ZipEntryInfo, String> {
    if let Some(b64) = zip_entry_b64 {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("invalid zip_entry_b64: {e}"))?;
        return entries
            .into_iter()
            .find(|e| e.raw_name == raw)
            .ok_or_else(|| format!("entry {zip_entry:?} not found in {}", zip_path.display()));
    }
    if let Some(idx) = entries.iter().position(|e| e.display_name == zip_entry) {
        return Ok(entries.swap_remove(idx));
    }
    // Pre-fix generic direct-launch bindings omitted `zip_entry_b64` and persisted
    // `String::from_utf8_lossy(&raw_name)`. Fall back to the exact lossy match so
    // already-provisioned shells keep launching cleanly after OTA.
    entries
        .into_iter()
        .find(|e| String::from_utf8_lossy(&e.raw_name) == zip_entry)
        .ok_or_else(|| format!("entry {zip_entry:?} not found in {}", zip_path.display()))
}

/// Extracts a `.zip` single-ROM entry into `/data/device/rom-cache/<id>/`
/// (`root 0711` / `0755` / `0644`, strictly under root-owned ancestors),
/// using verified no-follow directory descriptors and exclusive temp files.
/// Keeps only the latest 1 cache file per slot and reuses it when the source
/// `.zip` path, entry name, size, and mtime are unchanged.
pub fn ensure_zip_rom_cached(
    library: &Library,
    app_id: &str,
    slot_name: &str,
    zip_path: &Path,
    zip_entry: &str,
    zip_entry_b64: Option<&str>,
) -> Result<PathBuf, String> {
    let (dest, file_name) =
        rom_cache_entry_path(library, app_id, slot_name, zip_path, zip_entry, zip_entry_b64)?;
    let prefix = format!("{slot_name}--");

    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let dir_fd = zip_inspect::open_verified_dir_chain(
            &library.device_dir(),
            &[("rom-cache", 0o711), (app_id, 0o755)],
            true,
        )?
        .ok_or_else(|| format!("cannot open ROM cache directory for {app_id}"))?;

        if zip_inspect::stat_cached_file_in_dir(dir_fd.as_raw_fd(), &file_name)?.is_some() {
            zip_inspect::prune_dir_fd_by_prefix(dir_fd.as_raw_fd(), &prefix, Some(&file_name));
            return Ok(dest);
        }

        let mut file = crate::apps::open_nofollow(zip_path)
            .map_err(|e| format!("{}: {e}", zip_path.display()))?;
        let entries = zip_inspect::read_central_directory(&mut file)?;
        let entry = find_bound_zip_entry(entries, zip_entry, zip_entry_b64, zip_path)?;

        zip_inspect::extract_zip_entry_into_dir_fd(zip_path, &entry, dir_fd.as_raw_fd(), &file_name)?;
        zip_inspect::prune_dir_fd_by_prefix(dir_fd.as_raw_fd(), &prefix, Some(&file_name));
        Ok(dest)
    }

    #[cfg(not(unix))]
    {
        if let Ok(cm) = fs::symlink_metadata(&dest) {
            if cm.file_type().is_file() && cm.len() > 0 {
                prune_slot_rom_cache(library, app_id, slot_name, Some(&file_name));
                return Ok(dest);
            }
        }
        let mut file = crate::apps::open_nofollow(zip_path)
            .map_err(|e| format!("{}: {e}", zip_path.display()))?;
        let entries = zip_inspect::read_central_directory(&mut file)?;
        let entry = find_bound_zip_entry(entries, zip_entry, zip_entry_b64, zip_path)?;
        zip_inspect::extract_zip_entry_to_file(zip_path, &entry, &dest)?;
        prune_slot_rom_cache(library, app_id, slot_name, Some(&file_name));
        Ok(dest)
    }
}

fn prune_slot_rom_cache(library: &Library, app_id: &str, slot_name: &str, keep: Option<&str>) {
    let prefix = format!("{slot_name}--");
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if let Ok(Some(dir_fd)) = zip_inspect::open_verified_dir_chain(
            &library.device_dir(),
            &[("rom-cache", 0o711), (app_id, 0o755)],
            false,
        ) {
            zip_inspect::prune_dir_fd_by_prefix(dir_fd.as_raw_fd(), &prefix, keep);
        }
    }
    #[cfg(not(unix))]
    {
        let dir = library.rom_cache_dir(app_id);
        let Ok(entries) = fs::read_dir(&dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && keep != Some(name.as_str()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Extracts a normalized lowercase ASCII extension from a filename or path,
/// recognizing PICO-8's compound `.p8.png` extension before single-dot fallback.
/// Requires a non-empty stem (`dot > 0`) so hidden dotfiles are never treated as extensions.
fn extract_file_ext_lower(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let lower = base.to_ascii_lowercase();
    if lower == ".p8.png" {
        return None;
    }
    if lower.ends_with(".p8.png") && base.len() > ".p8.png".len() {
        return Some(".p8.png".to_string());
    }
    let dot = base.rfind('.')?;
    if dot == 0 {
        return None;
    }
    let ext = &base[dot..];
    if ext.len() >= 2
        && ext.len() <= 16
        && ext[1..].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Some(ext.to_ascii_lowercase())
    } else {
        None
    }
}

/// Extracts a safe relative filename stem from `source_name` (after stripping `source_ext`)
/// for platforms whose cores look up arcade ROMset drivers by archive basename (`sfiii3.zip`,
/// `kof97.7z`). Normalizes ASCII letters to lowercase so FAT32/exFAT uppercase dumps match
/// case-sensitive Linux driver tables, and returns `None` if the stem contains unsafe path
/// characters or exceeds safe length bounds.
fn extract_safe_rom_stem(source_name: &str, source_ext: &str) -> Option<String> {
    let base = source_name.rsplit(['/', '\\']).next().unwrap_or(source_name);
    let stem_len = base.len().checked_sub(source_ext.len())?;
    if stem_len == 0 || stem_len > 128 || !base.is_char_boundary(stem_len) {
        return None;
    }
    let stem = &base[..stem_len];
    if stem.starts_with('.') || stem == "." || stem == ".." {
        return None;
    }
    if stem
        .bytes()
        .any(|b| matches!(b, b'/' | b'\\' | b':' | 0 | 0x7f) || b < 0x20)
    {
        return None;
    }
    Some(stem.to_ascii_lowercase())
}

/// Derives the effective relative mount path for an entry-backing `AssetKind::File` slot
/// from its static `declared_mount` and bound `source_name`:
/// - Always preserves the bound source's normalized lowercase extension (including `.p8.png`),
///   keeping `declared_mount`'s directory prefix and stem intact by default.
/// - When `preserve_stem` is `true` (arcade ROMset platforms whose cores look up drivers by
///   archive basename) and `declared_mount` uses a generic placeholder stem (`game`, `rom`,
///   etc.), also preserves the bound source's safe lowercase-ASCII stem (`rom/game.zip` +
///   `SFIII3.7Z` -> `rom/sfiii3.7z`), while keeping non-generic exact-match stems intact
///   (`rom/kof98.zip` + `拳皇98.7z` -> `rom/kof98.7z`).
pub fn resolve_file_mount_for_source(
    declared_mount: &str,
    source_name: &str,
    preserve_stem: bool,
) -> String {
    if declared_mount.is_empty() {
        return String::new();
    }
    let Some(source_ext) = extract_file_ext_lower(source_name) else {
        return declared_mount.to_string();
    };
    let (dir_prefix, base) = match declared_mount.rfind('/') {
        Some(pos) => (&declared_mount[..=pos], &declared_mount[pos + 1..]),
        None => ("", declared_mount),
    };
    let Some(declared_ext) = extract_file_ext_lower(base) else {
        return declared_mount.to_string();
    };
    let declared_stem = &base[..base.len() - declared_ext.len()];
    let resolved_stem: std::borrow::Cow<'_, str> = if preserve_stem
        && rule_tree::is_generic_mount_stem(&declared_stem.to_ascii_lowercase())
    {
        match extract_safe_rom_stem(source_name, &source_ext) {
            Some(src_stem) => std::borrow::Cow::Owned(src_stem),
            None => std::borrow::Cow::Borrowed(declared_stem),
        }
    } else {
        std::borrow::Cow::Borrowed(declared_stem)
    };
    if declared_ext == source_ext && resolved_stem.as_ref() == declared_stem {
        return declared_mount.to_string();
    }
    let candidate = format!("{dir_prefix}{resolved_stem}{source_ext}");
    let hits_package_meta = dir_prefix.is_empty()
        && matches!(
            candidate.to_ascii_lowercase().as_str(),
            "manifest.json" | "checksums" | "icon.png"
        );
    if !hits_package_meta && crate::apps::is_valid_asset_mount(&candidate) {
        candidate
    } else {
        declared_mount.to_string()
    }
}

/// Converts a slot name (e.g. `zh-audio`, `rom.1`) into `GIZLET_ASSET_ZH_AUDIO_PATH`.
pub fn asset_env_var_name(slot_name: &str) -> String {
    let mut upper = String::with_capacity(slot_name.len());
    for ch in slot_name.chars() {
        if ch.is_ascii_alphanumeric() {
            upper.push(ch.to_ascii_uppercase());
        } else {
            upper.push('_');
        }
    }
    format!("GIZLET_ASSET_{upper}_PATH")
}

/// Entry serialized into `GIZLET_ASSETS_JSON` for all apps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeAssetEnvEntry {
    pub name: String,
    pub kind: AssetKind,
    pub mount: String,
    pub path: String,
    pub mode: String,
    pub required: bool,
    pub download: bool,
}

/// Entry serialized into `GIZLET_LOCAL_ASSETS_JSON` for `runtime-pm` (matches PR #9 contract).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePmLocalAssetEntry {
    pub name: String,
    pub kind: AssetKind,
    pub mount: String,
    pub path: String,
    pub mode: String,
}

/// One read-only kernel bind mount executed inside the child's private mount namespace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindMountSpec {
    pub source: PathBuf,
    pub target: PathBuf,
    pub kind: AssetKind,
}

/// Complete mount specification handed from launcher to `gizlet --drop-privileges`
/// for non-`runtime-pm` apps with local asset slots or native `payload.sqfs` views.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountPlan {
    pub app_id: String,
    pub pkg_dir: PathBuf,
    /// Optional mounted SquashFS payload (`payload.sqfs`) for native apps on exFAT TF1.
    /// Highest-precedence read-only layer in the unified view at `overlay_view_dir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_lower: Option<PathBuf>,
    /// When a non-`runtime-pm` app has a local dir slot with `mount == ""`,
    /// OverlayFS/union merges `pkg_dir` + `root_overlay_lower` read-only at `overlay_view_dir`.
    pub root_overlay_lower: Option<PathBuf>,
    pub overlay_view_dir: Option<PathBuf>,
    pub binds: Vec<BindMountSpec>,
}

impl MountPlan {
    pub fn is_empty(&self) -> bool {
        self.payload_lower.is_none()
            && self.root_overlay_lower.is_none()
            && self.binds.is_empty()
    }
}

/// Attaches a mounted native `payload.sqfs` layer to `prepared` so the child process sees
/// a unified read-only `GIZLET_APP_DIR` merging `payload_mount` (highest priority) +
/// `pkg_dir` (manifest, icon, hosted `.gzla` `assets/`) + any local asset overlays/binds.
pub fn merge_native_payload_into_plan(
    app_id: &str,
    pkg_dir: &Path,
    payload_mount: &Path,
    prepared: &mut PreparedLaunch,
) {
    let view_dir = PathBuf::from(APP_VIEW_ROOT).join(app_id);
    let mut plan = prepared.mount_plan.take().unwrap_or_else(|| MountPlan {
        app_id: app_id.to_string(),
        pkg_dir: pkg_dir.to_path_buf(),
        payload_lower: None,
        root_overlay_lower: None,
        overlay_view_dir: None,
        binds: Vec::new(),
    });
    plan.payload_lower = Some(payload_mount.to_path_buf());
    plan.overlay_view_dir = Some(view_dir.clone());
    for bind in &mut plan.binds {
        if let Ok(rel) = bind.target.strip_prefix(pkg_dir) {
            bind.target = view_dir.join(rel);
        }
    }
    if cfg!(target_os = "linux") {
        prepared.effective_app_dir = view_dir;
    }
    prepared.mount_plan = Some(plan);
}

/// Everything the launcher needs to launch a Schema 4/5 app with its resolved slots.
#[derive(Clone, Debug)]
pub struct PreparedLaunch {
    pub envs: Vec<(String, String)>,
    pub mount_plan: Option<MountPlan>,
    pub effective_app_dir: PathBuf,
    /// Optional launch-time `--entry` override when a runner app's entry-backing
    /// `AssetKind::File` slot resolves to a different mount filename than the static
    /// `manifest.entry` (e.g. `rom/game.chd` -> `rom/game.pbp`, or arcade
    /// `rom/game.zip` -> `rom/sfiii3.zip`).
    pub effective_entry: Option<String>,
}

impl PreparedLaunch {
    /// Zero-overhead launch result for packages that declare no `[[assets]]` slots.
    pub fn noop(app_dir: &Path) -> Self {
        Self {
            envs: Vec::new(),
            mount_plan: None,
            effective_app_dir: app_dir.to_path_buf(),
            effective_entry: None,
        }
    }
}

/// Returns true if `pkg` runs via `runtime-pm` (either `github.com/gizlet/runtime-pm`,
/// `io.gizlet.runtime-pm`, or any runner ending with `/runtime-pm` / `.runtime-pm`).
pub fn is_runtime_pm(pkg: &App, runner_id: Option<&str>) -> bool {
    if let Some(rid) = runner_id {
        if rid == "runtime-pm" || rid.ends_with(".runtime-pm") || rid.ends_with("/runtime-pm") {
            return true;
        }
    }
    let Some(runner) = pkg.manifest.runner.as_deref() else {
        return false;
    };
    runner == "runtime-pm" || runner.ends_with("/runtime-pm") || runner.ends_with(".runtime-pm")
}

/// Validates required slots, extracts any bound `.zip` ROM into `rom-cache/`,
/// computes `GIZLET_ASSETS_JSON`, `GIZLET_ASSET_<NAME>_PATH`, `GIZLET_LOCAL_ASSETS_JSON`
/// (for `runtime-pm`), and Linux [`MountPlan`] (for non-`runtime-pm`).
pub fn prepare_launch(
    library: &Library,
    pkg: &App,
    mounted: &MountedVolumes,
    runtime_pm: bool,
) -> Result<PreparedLaunch, LaunchAssetError> {
    prepare_with_media(library, pkg, mounted, runtime_pm, true)
}

/// Apply the session's media policy to a private copy of the bindings. Resolve
/// readiness, exported paths and mounts from that same snapshot. A hidden
/// binding may fall back to installed assets, but never to an external path.
pub fn prepare_with_media(
    library: &Library,
    pkg: &App,
    mounted: &MountedVolumes,
    runtime_pm: bool,
    external: bool,
) -> Result<PreparedLaunch, LaunchAssetError> {
    if pkg.manifest.assets.is_empty() {
        return Ok(PreparedLaunch::noop(&pkg.dir));
    }

    let mut bindings = load_bindings(library.prefix());
    if !external {
        if let Some(slots) = bindings.apps.get_mut(pkg.id()) {
            slots.retain(|_, b| b.mode == BindingMode::Unpacked && b.volume.is_none());
        }
    }
    let app_bindings = bindings.apps.get(pkg.id());
    let resolved_slots = resolve_app_slots_with(library, pkg, mounted, &bindings, &load_index(library.prefix()));
    check_required_slots(&resolved_slots)?;

    let mut all_assets_env: Vec<RuntimeAssetEnvEntry> = Vec::new();
    let mut pm_local_env: Vec<RuntimePmLocalAssetEntry> = Vec::new();
    let mut envs: Vec<(String, String)> = Vec::new();
    let mut mount_plan = MountPlan {
        app_id: pkg.id().to_string(),
        pkg_dir: pkg.dir.clone(),
        payload_lower: None,
        root_overlay_lower: None,
        overlay_view_dir: None,
        binds: Vec::new(),
    };
    let mut effective_app_dir = pkg.dir.clone();
    let mut effective_entry: Option<String> = None;
    let mut dynamic_mount_remap = false;
    let pkg_on_ro_tf1 = library
        .tf1()
        .is_some_and(|tf1| pkg.dir.starts_with(&tf1.public_root))
        || pkg.dir.starts_with(crate::storage_v2::TF1_PUBLIC_ROOT);
    let runner_entry_file_eligible = !runtime_pm
        && pkg.manifest.runner.is_some()
        && pkg.manifest.payload.is_none()
        && !pkg.manifest.entry.is_empty();
    let preserve_rom_stem = runner_entry_file_eligible
        && pkg
            .manifest
            .platform
            .as_deref()
            .is_some_and(|p| gizlet_base::platforms::current().preserves_rom_stem(p));

    for slot in &resolved_slots {
        match &slot.status {
            SlotStatus::Hosted { path } => {
                envs.push((asset_env_var_name(&slot.name), path.clone()));
                all_assets_env.push(RuntimeAssetEnvEntry {
                    name: slot.name.clone(),
                    kind: slot.kind,
                    mount: slot.mount.clone(),
                    path: path.clone(),
                    mode: "hosted".into(),
                    required: slot.required,
                    download: slot.download,
                });
            }
            SlotStatus::Bound { mode, path, zip_entry, .. } => {
                let mut source_path = PathBuf::from(path);
                if let Some(entry_name) = zip_entry.as_deref() {
                    let b64 = app_bindings
                        .and_then(|s| s.get(&slot.name))
                        .and_then(|b| b.zip_entry_b64.as_deref());
                    source_path = ensure_zip_rom_cached(
                        library,
                        pkg.id(),
                        &slot.name,
                        &source_path,
                        entry_name,
                        b64,
                    )
                    .map_err(LaunchAssetError::PrepareFailed)?;
                }
                let source_str = source_path.to_string_lossy().into_owned();

                if runtime_pm {
                    pm_local_env.push(RuntimePmLocalAssetEntry {
                        name: slot.name.clone(),
                        kind: slot.kind,
                        mount: slot.mount.clone(),
                        path: source_str.clone(),
                        mode: mode.as_str().into(),
                    });
                    envs.push((asset_env_var_name(&slot.name), source_str.clone()));
                    all_assets_env.push(RuntimeAssetEnvEntry {
                        name: slot.name.clone(),
                        kind: slot.kind,
                        mount: slot.mount.clone(),
                        path: source_str,
                        mode: mode.as_str().into(),
                        required: slot.required,
                        download: slot.download,
                    });
                } else {
                    // Non-`runtime-pm`: on Linux, kernel mounts it read-only in child's namespace.
                    let is_runner_entry_slot = runner_entry_file_eligible
                        && slot.kind == AssetKind::File
                        && slot.mount == pkg.manifest.entry;
                    let effective_mount = if is_runner_entry_slot {
                        let source_name = zip_entry.as_deref().unwrap_or(path.as_str());
                        let candidate = resolve_file_mount_for_source(
                            &slot.mount,
                            source_name,
                            preserve_rom_stem,
                        );
                        let collides = candidate != slot.mount
                            && pkg.manifest.assets.iter().any(|other| {
                                other.name != slot.name
                                    && !other.mount.is_empty()
                                    && crate::apps::mounts_overlap(&other.mount, &candidate)
                            });
                        if collides {
                            slot.mount.clone()
                        } else {
                            candidate
                        }
                    } else {
                        slot.mount.clone()
                    };
                    if is_runner_entry_slot && effective_mount != slot.mount {
                        effective_entry = Some(effective_mount.clone());
                        dynamic_mount_remap = true;
                    }
                    let visible_path = if effective_mount.is_empty() {
                        let view_dir = PathBuf::from(APP_VIEW_ROOT).join(pkg.id());
                        mount_plan.root_overlay_lower = Some(source_path.clone());
                        mount_plan.overlay_view_dir = Some(view_dir.clone());
                        if cfg!(target_os = "linux") {
                            effective_app_dir = view_dir.clone();
                            view_dir
                        } else {
                            source_path.clone()
                        }
                    } else {
                        let target = pkg.dir.join(&effective_mount);
                        mount_plan.binds.push(BindMountSpec {
                            source: source_path.clone(),
                            target: target.clone(),
                            kind: slot.kind,
                        });
                        if cfg!(target_os = "linux") && pkg_on_ro_tf1 && pkg.manifest.desktop_session.is_some() {
                            // A local TF1 slot is bound into the mounted view, never the
                            // raw package. Both exported asset variables must agree.
                            PathBuf::from(APP_VIEW_ROOT).join(pkg.id()).join(&effective_mount)
                        } else if cfg!(target_os = "linux") {
                            target
                        } else {
                            source_path.clone()
                        }
                    };
                    let visible_str = visible_path.to_string_lossy().into_owned();
                    envs.push((asset_env_var_name(&slot.name), visible_str.clone()));
                    all_assets_env.push(RuntimeAssetEnvEntry {
                        name: slot.name.clone(),
                        kind: slot.kind,
                        mount: effective_mount,
                        path: visible_str,
                        mode: mode.as_str().into(),
                        required: slot.required,
                        download: slot.download,
                    });
                }
            }
            SlotStatus::Offline { .. } | SlotStatus::Missing | SlotStatus::OptionalUninstalled => {}
        }
    }

    // On read-only `/media/tf1/apps/<id>/`, whenever a root overlay view is already used,
    // or when an entry-backing file slot resolved to a dynamic mount path, remap bind targets
    // into `/run/gizlet-app-view/<id>` so mounting never creates stray placeholder stubs in
    // `pkg.dir` (read-only exFAT or writable ext4 alike).
    if !runtime_pm
        && !mount_plan.binds.is_empty()
        && (pkg_on_ro_tf1 || mount_plan.overlay_view_dir.is_some() || dynamic_mount_remap)
    {
        let view_dir = mount_plan
            .overlay_view_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(APP_VIEW_ROOT).join(pkg.id()));
        mount_plan.overlay_view_dir = Some(view_dir.clone());
        for bind in &mut mount_plan.binds {
            if let Ok(rel) = bind.target.strip_prefix(&pkg.dir) {
                bind.target = view_dir.join(rel);
            }
        }
        if cfg!(target_os = "linux") {
            if dynamic_mount_remap {
                for (_, val) in &mut envs {
                    if let Ok(rel) = Path::new(val.as_str()).strip_prefix(&pkg.dir) {
                        *val = view_dir.join(rel).to_string_lossy().into_owned();
                    }
                }
                for entry in &mut all_assets_env {
                    if let Ok(rel) = Path::new(entry.path.as_str()).strip_prefix(&pkg.dir) {
                        entry.path = view_dir.join(rel).to_string_lossy().into_owned();
                    }
                }
            }
            effective_app_dir = view_dir;
        }
    }

    if !all_assets_env.is_empty() {
        let json = serde_json::to_string(&all_assets_env)
            .map_err(|e| LaunchAssetError::PrepareFailed(e.to_string()))?;
        envs.push((ENV_ASSETS_JSON.into(), json));
    }
    if runtime_pm && !pm_local_env.is_empty() {
        let json = serde_json::to_string(&pm_local_env)
            .map_err(|e| LaunchAssetError::PrepareFailed(e.to_string()))?;
        envs.push((ENV_LOCAL_ASSETS_JSON.into(), json));
    }

    let final_plan = if !runtime_pm && !mount_plan.is_empty() {
        Some(mount_plan)
    } else {
        None
    };

    Ok(PreparedLaunch {
        envs,
        mount_plan: final_plan,
        effective_app_dir,
        effective_entry,
    })
}

// ── Linux Private Mount Namespace & Read-Only Kernel Mounts ──────────────────

/// Applies a [`MountPlan`] inside the child process (as root, right before
/// dropping privileges to the app UID `20000..59999`), entering a fresh private
/// mount namespace first.
#[cfg(target_os = "linux")]
pub fn apply_mount_plan(plan: &MountPlan) -> Result<(), String> {
    apply_mount_plan_in_ns(plan, false)
}

/// Applies a [`MountPlan`] inside the child process (as root, right before
/// dropping privileges). When `already_in_ns` is true, skips calling `unshare(CLONE_NEWNS)`
/// again because the caller already isolated the mount namespace (e.g. for TF1 `shared/<id>`).
#[cfg(target_os = "linux")]
pub fn apply_mount_plan_in_ns(plan: &MountPlan, already_in_ns: bool) -> Result<(), String> {
    if plan.is_empty() {
        return Ok(());
    }

    if !already_in_ns {
        gizlet_base::users::enter_private_mount_ns()?;
    }

    let mut handled_binds_in_view = false;
    if let Some(view_dir) = &plan.overlay_view_dir {
        let view_binds: Vec<&BindMountSpec> = plan
            .binds
            .iter()
            .filter(|b| b.target.starts_with(view_dir))
            .collect();
        if plan.payload_lower.is_none() && view_binds.is_empty() {
            if let Some(lower) = &plan.root_overlay_lower {
                if let Err(err) = mount_overlay_ro(&plan.pkg_dir, lower, view_dir) {
                    // OverlayFS rejects case-insensitive exFAT/vfat lowers with EINVAL;
                    // fall back transparently to a private read-only tmpfs + RO-bind union.
                    let _ = err;
                    mount_union_ro(plan, &view_binds, view_dir)?;
                }
            }
        } else {
            mount_union_ro(plan, &view_binds, view_dir)?;
            handled_binds_in_view = true;
        }
    }

    // Read-only bind mounts outside `overlay_view_dir` (classic ext4 package targets).
    for bind in &plan.binds {
        if handled_binds_in_view
            && plan
                .overlay_view_dir
                .as_ref()
                .is_some_and(|v| bind.target.starts_with(v))
        {
            continue;
        }
        mount_single_bind_ro(bind)?;
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn mount_single_bind_ro(bind: &BindMountSpec) -> Result<(), String> {
    validate_mount_source(&bind.source, bind.kind)?;
    ensure_bind_target(&bind.target, bind.kind)?;
    bind_mount_ro(&bind.source, &bind.target, bind.kind == AssetKind::Dir, false)
}

#[cfg(target_os = "linux")]
fn bind_mount_ro(
    source: &Path,
    target: &Path,
    recursive_dir: bool,
    allow_exec: bool,
) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;

    const MS_NOSYMFOLLOW: libc::c_ulong = 256;

    let src_c = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| "invalid bind source path".to_string())?;
    let tgt_c = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| "invalid bind target path".to_string())?;

    let bind_flags = if recursive_dir {
        libc::MS_BIND | libc::MS_REC
    } else {
        libc::MS_BIND
    };
    if unsafe { libc::mount(src_c.as_ptr(), tgt_c.as_ptr(), ptr::null(), bind_flags, ptr::null()) }
        != 0
    {
        return Err(format!(
            "bind mount {} -> {}: {}",
            source.display(),
            target.display(),
            std::io::Error::last_os_error()
        ));
    }

    // Preserve existing mount flags (e.g. ST_NOEXEC / ST_NOATIME) required by strict kernels.
    let preserved = gizlet_base::users::preserved_mount_flags(&tgt_c);
    let remount_flags = if allow_exec {
        (preserved & !libc::MS_NOEXEC)
            | libc::MS_BIND
            | libc::MS_REMOUNT
            | libc::MS_RDONLY
            | libc::MS_NOSUID
            | libc::MS_NODEV
    } else {
        preserved
            | libc::MS_BIND
            | libc::MS_REMOUNT
            | libc::MS_RDONLY
            | MS_NOSYMFOLLOW
            | libc::MS_NOSUID
            | libc::MS_NODEV
    };
    let rc = unsafe { libc::mount(ptr::null(), tgt_c.as_ptr(), ptr::null(), remount_flags, ptr::null()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINVAL) && (remount_flags & MS_NOSYMFOLLOW) != 0 {
            let fallback = remount_flags & !MS_NOSYMFOLLOW;
            if unsafe { libc::mount(ptr::null(), tgt_c.as_ptr(), ptr::null(), fallback, ptr::null()) }
                != 0
            {
                return Err(format!(
                    "remount ro {}: {}",
                    target.display(),
                    std::io::Error::last_os_error()
                ));
            }
        } else {
            return Err(format!("remount ro {}: {err}", target.display()));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
struct UnionLayer<'a> {
    root: &'a Path,
    allow_exec: bool,
    allow_symlinks: bool,
    skip_top_names: &'a [&'a str],
}

/// Opens a direct child directory `name` inside already-validated directory descriptors without
/// ever following symlinks (`O_DIRECTORY | O_NOFOLLOW`), returning only the layers where `name`
/// is genuinely a directory.
#[cfg(all(unix, any(target_os = "linux", test)))]
fn open_union_child_dirs(
    layer_fds: &[(usize, std::os::fd::RawFd)],
    name: &std::ffi::OsStr,
) -> Vec<(usize, std::os::fd::OwnedFd)> {
    let mut out = Vec::new();
    for &(idx, dir_fd) in layer_fds {
        if let Ok(child_fd) =
            crate::files::open_at(dir_fd, name, libc::O_DIRECTORY | libc::O_NOFOLLOW)
        {
            out.push((idx, child_fd));
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn readlink_at(dir: std::os::fd::RawFd, name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    use std::ffi::CString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let c_name = CString::new(name.as_bytes()).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = unsafe { libc::readlinkat(dir, c_name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n <= 0 || (n as usize) >= buf.len() {
        return None;
    }
    buf.truncate(n as usize);
    Some(std::ffi::OsString::from_vec(buf))
}

/// Builds a unified read-only directory view at `view_dir` using a private `tmpfs` skeleton +
/// recursive read-only bind mounts. Unlike kernel `overlayfs`, this works seamlessly across
/// `exfat`, `vfat`, `squashfs`, and `ext4` layers without `EINVAL` on case-insensitive lowers,
/// and never writes placeholder stubs onto read-only `/media/tf1`.
///
/// Every layer directory is traversed strictly via descriptor-relative `O_DIRECTORY | O_NOFOLLOW`
/// opens so a symlink in any lower layer can never redirect privileged traversal or bind-mount
/// paths outside that layer.
#[cfg(target_os = "linux")]
fn mount_union_ro(
    plan: &MountPlan,
    view_binds: &[&BindMountSpec],
    view_dir: &Path,
) -> Result<(), String> {
    use crate::files as rfs;
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;

    if let Some(lower) = &plan.root_overlay_lower {
        validate_mount_source(lower, AssetKind::Dir)?;
    }
    prepare_overlay_view_dir(view_dir)?;

    let fstype = CString::new("tmpfs").unwrap();
    let src = CString::new("gizlet-app-view").unwrap();
    let tgt = CString::new(view_dir.as_os_str().as_bytes())
        .map_err(|_| "invalid union view path".to_string())?;
    let opts = CString::new("mode=0755,size=8M").unwrap();
    if unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            fstype.as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            opts.as_ptr().cast(),
        )
    } != 0
    {
        return Err(format!(
            "mount(tmpfs, {}): {}",
            view_dir.display(),
            std::io::Error::last_os_error()
        ));
    }

    let mut layers: Vec<UnionLayer<'_>> = Vec::new();
    let skip_payload = [crate::storage_v2::NATIVE_PAYLOAD_SQFS];
    if let Some(payload) = &plan.payload_lower {
        layers.push(UnionLayer {
            root: payload.as_path(),
            allow_exec: true,
            allow_symlinks: true,
            skip_top_names: &[],
        });
    }
    layers.push(UnionLayer {
        root: plan.pkg_dir.as_path(),
        allow_exec: plan.payload_lower.is_none(),
        allow_symlinks: plan.payload_lower.is_none(),
        skip_top_names: if plan.payload_lower.is_some() { &skip_payload } else { &[] },
    });
    if let Some(lower) = &plan.root_overlay_lower {
        layers.push(UnionLayer {
            root: lower.as_path(),
            allow_exec: false,
            allow_symlinks: false,
            skip_top_names: &[],
        });
    }

    let mut bind_exact: BTreeSet<PathBuf> = BTreeSet::new();
    let mut split_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for bind in view_binds {
        if let Ok(rel) = bind.target.strip_prefix(view_dir) {
            bind_exact.insert(rel.to_path_buf());
            let mut cur = rel.parent();
            while let Some(p) = cur {
                if p.as_os_str().is_empty() {
                    break;
                }
                split_dirs.insert(p.to_path_buf());
                cur = p.parent();
            }
        }
    }

    fn populate(
        layers: &[UnionLayer<'_>],
        active: &[(usize, RawFd)],
        view_dir: &Path,
        rel: &Path,
        bind_exact: &BTreeSet<PathBuf>,
        split_dirs: &BTreeSet<PathBuf>,
        depth: usize,
    ) -> Result<(), String> {
        if depth > 64 {
            return Ok(());
        }
        let mut by_name: BTreeMap<std::ffi::OsString, Vec<(usize, RawFd)>> = BTreeMap::new();
        for &(idx, dir_fd) in active {
            let Ok(names) = rfs::names_raw(dir_fd) else {
                continue;
            };
            let layer = &layers[idx];
            for name in names {
                if rel.as_os_str().is_empty() {
                    let s = name.to_string_lossy();
                    if layer.skip_top_names.iter().any(|skip| s.eq_ignore_ascii_case(skip)) {
                        continue;
                    }
                }
                by_name.entry(name).or_default().push((idx, dir_fd));
            }
        }

        for (name, entries) in by_name {
            let child_rel = if rel.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel.join(&name)
            };
            if bind_exact.contains(&child_rel) {
                continue;
            }
            let child_view = view_dir.join(&child_rel);
            let (first, first_fd) = entries[0];
            let Ok(stat) = rfs::stat_at(first_fd, &name) else {
                continue;
            };
            if stat.link {
                if layers[first].allow_symlinks {
                    if let Some(link_target) = readlink_at(first_fd, &name) {
                        std::os::unix::fs::symlink(&link_target, &child_view)
                            .map_err(|e| format!("symlink {}: {e}", child_view.display()))?;
                    }
                }
                continue;
            }
            if stat.dir {
                let child_owned: Vec<(usize, OwnedFd)> = open_union_child_dirs(&entries, &name);
                if child_owned.first().is_none_or(|(idx, _)| *idx != first) {
                    // Top entry was swapped away or turned into a symlink concurrently.
                    continue;
                }
                fs::create_dir(&child_view)
                    .map_err(|e| format!("mkdir {}: {e}", child_view.display()))?;
                gizlet_base::users::set_mode(&child_view, 0o755)
                    .map_err(|e| format!("chmod {}: {e}", child_view.display()))?;
                let child_raw: Vec<(usize, RawFd)> =
                    child_owned.iter().map(|(i, fd)| (*i, fd.as_raw_fd())).collect();
                if child_raw.len() > 1 || split_dirs.contains(&child_rel) {
                    populate(layers, &child_raw, view_dir, &child_rel, bind_exact, split_dirs, depth + 1)?;
                } else {
                    let proc_src = PathBuf::from(format!("/proc/self/fd/{}", child_raw[0].1));
                    bind_mount_ro(&proc_src, &child_view, true, layers[first].allow_exec)?;
                }
            } else if stat.file {
                let Ok(file_fd) =
                    rfs::open_at(first_fd, &name, libc::O_NOFOLLOW | libc::O_NONBLOCK)
                else {
                    continue;
                };
                if !rfs::fstat(file_fd.as_raw_fd()).is_ok_and(|st| st.file) {
                    continue;
                }
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&child_view)
                    .map_err(|e| format!("create stub {}: {e}", child_view.display()))?;
                gizlet_base::users::set_mode(&child_view, 0o644)
                    .map_err(|e| format!("chmod {}: {e}", child_view.display()))?;
                let proc_src = PathBuf::from(format!("/proc/self/fd/{}", file_fd.as_raw_fd()));
                bind_mount_ro(&proc_src, &child_view, false, layers[first].allow_exec)?;
            }
        }
        Ok(())
    }

    let mut root_owned: Vec<(usize, OwnedFd)> = Vec::new();
    for (idx, layer) in layers.iter().enumerate() {
        let flags = if layer.allow_symlinks {
            libc::O_DIRECTORY
        } else {
            libc::O_DIRECTORY | libc::O_NOFOLLOW
        };
        if let Ok(fd) = rfs::open_at(libc::AT_FDCWD, layer.root.as_os_str(), flags) {
            root_owned.push((idx, fd));
        }
    }
    let root_raw: Vec<(usize, RawFd)> =
        root_owned.iter().map(|(i, fd)| (*i, fd.as_raw_fd())).collect();
    populate(&layers, &root_raw, view_dir, Path::new(""), &bind_exact, &split_dirs, 0)?;

    for bind in view_binds {
        mount_single_bind_ro(bind)?;
    }

    // Freeze the tmpfs skeleton itself read-only once all layers and binds are attached.
    if unsafe {
        libc::mount(
            ptr::null(),
            tgt.as_ptr(),
            ptr::null(),
            libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
            ptr::null(),
        )
    } != 0
    {
        return Err(format!(
            "remount ro {}: {}",
            view_dir.display(),
            std::io::Error::last_os_error()
        ));
    }

    Ok(())
}

/// Privileged pre-start mount preparation for systemd services (`ExecStartPre=+`).
///
/// Unlike [`apply_mount_plan`] (which runs in an app's private mount namespace),
/// services drop `CAP_SYS_ADMIN` via systemd's `CapabilityBoundingSet`:
/// - Non-empty mounts are bind-mounted read-only by systemd PID 1 via `BindReadOnlyPaths=`;
///   this helper validates sources and pre-creates root-owned mount target placeholders.
/// - Root `mount == ""` overlays are mounted read-only at `/run/gizlet-app-view/<id>` here
///   with full root privileges and torn down by [`cleanup_service_overlay_view`] on stop.
#[cfg(target_os = "linux")]
pub fn prepare_service_mount_plan(plan: &MountPlan) -> Result<(), String> {
    if plan.is_empty() {
        return Ok(());
    }
    for bind in &plan.binds {
        validate_mount_source(&bind.source, bind.kind)?;
        ensure_bind_target(&bind.target, bind.kind)?;
    }
    if let (Some(lower), Some(view_dir)) = (&plan.root_overlay_lower, &plan.overlay_view_dir) {
        let _ = cleanup_service_overlay_view(&plan.app_id);
        mount_overlay_ro(&plan.pkg_dir, lower, view_dir)?;
    }
    Ok(())
}

/// Unmounts `/run/gizlet-app-view/<app_id>` (`MNT_DETACH`) and removes the empty mountpoint.
/// Called from systemd's privileged `ExecStopPost=+` helper after a service stops.
#[cfg(target_os = "linux")]
pub fn cleanup_service_overlay_view(app_id: &str) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !gizlet_base::names::is_valid_id(app_id) {
        return Err(format!("invalid service id {app_id:?}"));
    }
    let view_dir = PathBuf::from(APP_VIEW_ROOT).join(app_id);
    let tgt = CString::new(view_dir.as_os_str().as_bytes())
        .map_err(|_| "invalid overlay target path".to_string())?;
    if unsafe { libc::umount2(tgt.as_ptr(), libc::MNT_DETACH) } != 0 {
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) {
            return Err(format!("umount {}: {err}", view_dir.display()));
        }
    }
    match fs::remove_dir(&view_dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", view_dir.display())),
    }
}

/// Creates `view_dir` (e.g. `/run/gizlet-app-view/<id>`) and every missing ancestor directory
/// with explicit `0755` permissions so unprivileged app UIDs can traverse them even when root's
/// CLI runs under `umask 077`.
pub fn prepare_overlay_view_dir(view_dir: &Path) -> Result<(), String> {
    gizlet_base::users::create_traversable_parents(view_dir)
        .map_err(|e| format!("{}: {e}", view_dir.display()))?;
    match fs::symlink_metadata(view_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("overlay view {} is a symlink", view_dir.display()));
            }
            if !meta.file_type().is_dir() {
                return Err(format!("overlay view {} is not a directory", view_dir.display()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match fs::create_dir(view_dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("{}: {e}", view_dir.display())),
            }
        }
        Err(e) => return Err(format!("{}: {e}", view_dir.display())),
    }
    #[cfg(unix)]
    if gizlet_base::users::is_root() {
        let _ = std::os::unix::fs::lchown(view_dir, Some(0), Some(0));
    }
    gizlet_base::users::set_mode(view_dir, 0o755).map_err(|e| format!("{}: {e}", view_dir.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn mount_overlay_ro(pkg_dir: &Path, lower: &Path, view_dir: &Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    validate_mount_source(lower, AssetKind::Dir)?;
    prepare_overlay_view_dir(view_dir)?;
    let opts = format!(
        "lowerdir={}:{}",
        escape_overlay_path(pkg_dir),
        escape_overlay_path(lower),
    );
    let fstype = CString::new("overlay").unwrap();
    let src = CString::new("overlay").unwrap();
    let tgt = CString::new(view_dir.as_os_str().as_bytes())
        .map_err(|_| "invalid overlay target path".to_string())?;
    let data = CString::new(opts).map_err(|_| "invalid overlay options".to_string())?;
    if unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            fstype.as_ptr(),
            libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
            data.as_ptr().cast(),
        )
    } != 0
    {
        return Err(format!(
            "mount(overlay, {}): {}",
            view_dir.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub(crate) fn validate_mount_source(path: &Path, kind: AssetKind) -> Result<(), String> {
    if is_forbidden_path(path, false) {
        return Err(format!("refusing to mount forbidden path {}", path.display()));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to mount symlink {}", path.display()));
    }
    match kind {
        AssetKind::Dir if !meta.file_type().is_dir() => {
            Err(format!("mount source {} is not a directory", path.display()))
        }
        AssetKind::File if !meta.file_type().is_file() => {
            Err(format!("mount source {} is not a regular file", path.display()))
        }
        _ => Ok(()),
    }
}

/// Ensures bind-mount target `target` (and every missing ancestor directory) exists with
/// explicit traversable/readable modes (`0755` for directories, `0644` for placeholder files)
/// even when invoked as root under `umask 077`.
pub fn ensure_bind_target(target: &Path, kind: AssetKind) -> Result<(), String> {
    gizlet_base::users::create_traversable_parents(target)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    if let Ok(meta) = fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() {
            return Err(format!("mount target {} is a symlink", target.display()));
        }
        match kind {
            AssetKind::Dir if meta.file_type().is_dir() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o055 != 0o055 {
                        gizlet_base::users::set_mode(target, 0o755)
                            .map_err(|e| format!("{}: {e}", target.display()))?;
                    }
                }
                return Ok(());
            }
            AssetKind::File if meta.file_type().is_file() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o044 != 0o044 {
                        gizlet_base::users::set_mode(target, 0o644)
                            .map_err(|e| format!("{}: {e}", target.display()))?;
                    }
                }
                return Ok(());
            }
            _ => {
                return Err(format!(
                    "mount target {} exists with incompatible file type",
                    target.display()
                ));
            }
        }
    }
    match kind {
        AssetKind::Dir => {
            match fs::create_dir(target) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("{}: {e}", target.display())),
            }
            #[cfg(unix)]
            if gizlet_base::users::is_root() {
                let _ = std::os::unix::fs::lchown(target, Some(0), Some(0));
            }
            gizlet_base::users::set_mode(target, 0o755)
                .map_err(|e| format!("{}: {e}", target.display()))?;
        }
        AssetKind::File => {
            fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(target)
                .map_err(|e| format!("{}: {e}", target.display()))?;
            #[cfg(unix)]
            if gizlet_base::users::is_root() {
                let _ = std::os::unix::fs::lchown(target, Some(0), Some(0));
            }
            gizlet_base::users::set_mode(target, 0o644)
                .map_err(|e| format!("{}: {e}", target.display()))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn escape_overlay_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, ':' | ',' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

// ── Linux Volume UUID / Mountinfo Detection ──────────────────────────────────

/// Parses Linux `/proc/self/mountinfo` contents into [`VolumeInfo`] entries.
///
/// Accounts for field 4 (`fs_root`, the root of the mount within its filesystem) so bind mounts
/// sharing a single block-device UUID (such as `/data` at `/`, `/run/gizlet/profile` at
/// `/profiles/<p>`, and `/home` at `/profiles/<p>/home`) receive distinct keys:
/// - Full filesystem mounts (`fs_root == "/"`): `"uuid:<UUID>"`
/// - Subtree bind mounts (`fs_root != "/"`): `"uuid:<UUID>:<fs_root>"`
pub fn parse_linux_mountinfo(
    text: &str,
    mut uuid_for_source: impl FnMut(&str) -> Option<String>,
    mut label_for_source: impl FnMut(&str) -> Option<String>,
) -> Vec<VolumeInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else { continue };
        let lfields: Vec<&str> = left.split_whitespace().collect();
        let rfields: Vec<&str> = right.split_whitespace().collect();
        if lfields.len() < 5 || rfields.len() < 2 {
            continue;
        }
        let fs_root = normalize_mountinfo_fs_root(&unescape_mountinfo_path(lfields[3]));
        let mount_point = PathBuf::from(unescape_mountinfo_path(lfields[4]));
        let fs_type = rfields[0];
        let source = rfields[1];
        if !source.starts_with("/dev/") && !mount_point.starts_with("/media/") {
            continue;
        }
        if crate::storage_v2::is_tf1_private_rw_path(&mount_point) {
            continue;
        }
        if matches!(
            fs_type,
            "proc"
                | "sysfs"
                | "devtmpfs"
                | "tmpfs"
                | "cgroup"
                | "cgroup2"
                | "overlay"
                | "squashfs"
                | "erofs"
                | "ramfs"
                | "devpts"
                | "securityfs"
                | "debugfs"
                | "tracefs"
                | "pstore"
                | "bpf"
                | "autofs"
                | "mqueue"
                | "hugetlbfs"
                | "fusectl"
                | "configfs"
                | "efivarfs"
        ) {
            continue;
        }
        let uuid = uuid_for_source(source);
        let label = label_for_source(source).unwrap_or_else(|| {
            mount_point
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| mount_point.to_string_lossy().into_owned())
        });
        let key = match uuid {
            Some(u) if !u.is_empty() => {
                if fs_root == "/" {
                    format!("uuid:{u}")
                } else {
                    format!("uuid:{u}:{fs_root}")
                }
            }
            _ => format!("path:{}", mount_point.to_string_lossy()),
        };
        out.push(VolumeInfo { key, label, mount_root: mount_point });
    }
    out
}

fn normalize_mountinfo_fs_root(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

#[cfg(target_os = "linux")]
fn detect_linux_volumes() -> MountedVolumes {
    let Ok(text) = fs::read_to_string("/proc/self/mountinfo") else {
        return MountedVolumes::default();
    };
    let uuid_by_dev = read_dev_by_link_map(Path::new("/dev/disk/by-uuid"));
    let label_by_dev = read_dev_by_link_map(Path::new("/dev/disk/by-label"));
    // Cache resolved (uuid, label) per canonical block device so multiple bind mounts
    // sharing one partition never re-query udev/blkid, and only fall back to a single
    // `blkid -o export` probe when `/dev/disk/by-uuid` has no symlink for a real block device.
    let cache = std::cell::RefCell::new(BTreeMap::<PathBuf, (Option<String>, Option<String>)>::new());
    let resolve = |source: &str| -> (Option<String>, Option<String>) {
        let canon_dev = fs::canonicalize(source).unwrap_or_else(|_| PathBuf::from(source));
        if let Some(hit) = cache.borrow().get(&canon_dev) {
            return hit.clone();
        }
        let mut uuid = uuid_by_dev.get(&canon_dev).cloned();
        let mut label = label_by_dev.get(&canon_dev).cloned();
        if uuid.is_none() && should_probe_blkid(&canon_dev) {
            let (probed_uuid, probed_label) = blkid_export_query(source);
            uuid = probed_uuid;
            if label.is_none() {
                label = probed_label;
            }
        }
        let val = (uuid, label);
        cache.borrow_mut().insert(canon_dev, val.clone());
        val
    };

    let mut mounted = MountedVolumes::from_volumes(parse_linux_mountinfo(
        &text,
        |source| resolve(source).0,
        |source| resolve(source).1,
    ));
    if text.contains(" /media/usb-") {
        let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        mounted.track_usb(
            &text,
            |disk| fs::read_to_string(format!("/sys/class/block/{disk}/diskseq")).ok()?.trim().parse().ok(),
            boot_id.trim(),
            Some(Path::new("/run/gizlet-usb")),
        );
    }
    mounted
}

#[cfg(target_os = "linux")]
fn should_probe_blkid(canon_dev: &Path) -> bool {
    let Some(s) = canon_dev.to_str() else {
        return false;
    };
    s.starts_with("/dev/") && !s.starts_with("/dev/loop")
}

#[cfg(target_os = "linux")]
fn read_dev_by_link_map(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else { return map };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Ok(canon) = fs::canonicalize(entry.path()) {
            map.insert(canon, name);
        }
    }
    map
}

#[cfg(target_os = "linux")]
fn blkid_export_query(source: &str) -> (Option<String>, Option<String>) {
    if !source.starts_with("/dev/") || source.starts_with("/dev/loop") {
        return (None, None);
    }
    let mut cmd = std::process::Command::new("blkid");
    cmd.args(["-o", "export", source]);
    let Ok(output) = gizlet_base::process::isolate_child(&mut cmd)
        .output()
    else {
        return (None, None);
    };
    if !output.status.success() {
        return (None, None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_blkid_export(&text)
}

/// Parses `blkid -o export <dev>` stdout into `(UUID, LABEL)`.
pub fn parse_blkid_export(text: &str) -> (Option<String>, Option<String>) {
    let mut uuid = None;
    let mut label = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("UUID=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                uuid = Some(trimmed.to_string());
            }
        } else if let Some(v) = line.strip_prefix("LABEL=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                label = Some(trimmed.to_string());
            }
        }
    }
    (uuid, label)
}

fn unescape_mountinfo_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let oct = &bytes[i + 1..i + 4];
            if oct.iter().all(|b| matches!(b, b'0'..=b'7')) {
                let val = ((oct[0] - b'0') << 6) | ((oct[1] - b'0') << 3) | (oct[2] - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Format as UTC ISO-8601 (civil date from days since 1970-01-01, Howard Hinnant algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(all(test, unix))]
mod union_tests {
    use super::open_union_child_dirs;
    use crate::files as rfs;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::symlink;

    #[test]
    fn open_union_child_dirs_excludes_lower_layer_symlinks() {
        let root = std::env::temp_dir().join(format!("gizlet-union-symlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let payload = root.join("payload");
        let pkg = root.join("pkg");
        let lower = root.join("lower");
        let secret = root.join("other-profile-home");
        fs::create_dir_all(payload.join("merged")).unwrap();
        fs::create_dir_all(pkg.join("merged")).unwrap();
        fs::create_dir_all(&lower).unwrap();
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("private.txt"), b"SECRET").unwrap();
        // Lower untrusted layer plants a symlink `merged -> other-profile-home`.
        symlink(&secret, lower.join("merged")).unwrap();

        let fd0 = rfs::open_at(libc::AT_FDCWD, payload.as_os_str(), libc::O_DIRECTORY).unwrap();
        let fd1 = rfs::open_at(libc::AT_FDCWD, pkg.as_os_str(), libc::O_DIRECTORY).unwrap();
        let fd2 = rfs::open_at(libc::AT_FDCWD, lower.as_os_str(), libc::O_DIRECTORY | libc::O_NOFOLLOW).unwrap();
        let active = [(0, fd0.as_raw_fd()), (1, fd1.as_raw_fd()), (2, fd2.as_raw_fd())];

        let children = open_union_child_dirs(&active, OsStr::new("merged"));
        let kept_layers: Vec<usize> = children.iter().map(|(i, _)| *i).collect();
        assert_eq!(kept_layers, vec![0, 1], "lower symlink layer must be excluded from recursive merge");

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod rules_v2_tests {
    use super::*;
    use crate::apps::{self, DetectCheck, StringOrVec};
    use std::sync::atomic::AtomicU64;

    struct TempPrefix(PathBuf);
    impl TempPrefix {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gizlet-rules-v2-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempPrefix {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tf2_empty_directory_after_eject_is_not_a_handheld_scan_root() {
        let dir = TempPrefix::new("tf2-eject");
        let root = dir.path().join("games");
        fs::create_dir(&root).unwrap();
        let mut mounted = MountedVolumes::default();
        assert!(mounted.media_root_present(dir.path(), &root));
        assert!(!mounted.media_root_present(Path::new("/data"), &root));
        mounted.volumes.push(VolumeInfo { key: "uuid:TF2".into(), label: "Games".into(), mount_root: root.clone() });
        assert!(mounted.media_root_present(Path::new("/var/lib/gizlet"), &root));
        mounted.volumes.clear();
        assert!(!mounted.media_root_present(Path::new("/var/lib/gizlet"), &root));
    }

    #[test]
    fn default_browse_root_covers_single_card_tf1_and_custom_tf2_before_home() {
        let dir = TempPrefix::new("browse-root");
        let tf1 = dir.path().join("tf1");
        fs::create_dir_all(&tf1).unwrap();

        // Single-card storage-v2 user (no TF2 mounted): must land directly on TF1, never skip to /home.
        let mounted_tf1_only = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: "uuid:TF1-1".into(),
            label: "GIZLETDATA".into(),
            mount_root: tf1.clone(),
        }]);
        assert_eq!(
            mounted_tf1_only.default_browse_root_with_tf1(dir.path(), Some(&tf1)),
            tf1
        );

        // Handheld system prefix with /media/tf1 mounted and no TF2: lands on /media/tf1.
        let mounted_sys_tf1 = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: "uuid:TF1-SYS".into(),
            label: "GIZLETDATA".into(),
            mount_root: PathBuf::from("/media/tf1"),
        }]);
        assert_eq!(
            mounted_sys_tf1.default_browse_root_with_tf1(Path::new("/var/lib/gizlet"), None),
            PathBuf::from("/media/tf1")
        );

        // Dual-card user with both TF1 and TF2 mounted: prefers TF2 (pressing .. reaches /media).
        let mounted_dual = MountedVolumes::from_volumes(vec![
            VolumeInfo {
                key: "uuid:TF1-SYS".into(),
                label: "GIZLETDATA".into(),
                mount_root: PathBuf::from("/media/tf1"),
            },
            VolumeInfo {
                key: "uuid:TF2-SYS".into(),
                label: "Games".into(),
                mount_root: PathBuf::from("/media/tf2"),
            },
        ]);
        assert_eq!(
            mounted_dual.default_browse_root_with_tf1(Path::new("/var/lib/gizlet"), Some(&tf1)),
            PathBuf::from("/media/tf2")
        );

        // Custom TF2 mountpoint via sunxi-disks.conf on an Allwinner handheld: prefers the custom path.
        let settings = dir.path().join("device/settings");
        fs::create_dir_all(&settings).unwrap();
        fs::write(settings.join("sunxi-disks.conf"), "tf2=/media/custom_roms\n").unwrap();
        assert_eq!(
            slot_tag_for_root(dir.path(), Path::new("/media/custom_roms")),
            Some("TF2")
        );
    }

    fn write_app_manifest(lib: &Library, id: &str, name: &str, assets: serde_json::Value) -> Manifest {
        let dir = lib.apps_dir().join(id);
        fs::create_dir_all(&dir).unwrap();
        let json = serde_json::json!({
            "schema": 5,
            "kind": "app",
            "id": id,
            "name": name,
            "version": "1.0.0",
            "runtime": 1,
            "target": apps::device_target(),
            "tier": "lite",
            "entry": "bin/run",
            "assets": assets,
        });
        let text = serde_json::to_string_pretty(&json).unwrap();
        fs::write(dir.join("manifest.json"), &text).unwrap();
        Manifest::parse(&text).unwrap()
    }

    #[test]
    fn restricted_desktop_skips_optional_external_slots_without_losing_bindings() {
        let tmp = TempPrefix::new("desktop-media");
        let library = Library::new(tmp.path().to_owned());
        let id = "dev.example.desktop";
        write_app_manifest(&library, id, "Desktop", serde_json::json!([
            {"name":"note", "kind":"file", "mount":"note.txt", "download":false, "required":false}
        ]));
        let mounted = MountedVolumes::default();
        let note = tmp.path().join("external.txt");
        fs::write(&note, "external").unwrap();
        manual_bind(&library, id, "note", &note, &mounted).unwrap();
        let mut app = library.get(id).unwrap();
        let hidden = prepare_with_media(&library, &app, &mounted, false, false).unwrap();
        assert!(hidden.envs.is_empty() && hidden.mount_plan.is_none());
        app.manifest.assets[0].required = true;
        assert!(matches!(prepare_with_media(&library, &app, &mounted, false, false),
            Err(LaunchAssetError::MissingRequired { .. })));
        let visible = prepare_launch(&library, &app, &mounted, false).unwrap();
        assert_eq!(visible.mount_plan.unwrap().binds.len(), 1);
        assert!(visible.envs.iter().any(|(key, _)| key == "GIZLET_ASSET_NOTE_PATH"));
    }

    fn make_index_with_apps(apps: &[(&str, &str)]) -> AssetIndex {
        let mut idx = AssetIndex::default();
        let mut matches: BTreeMap<String, BTreeMap<String, Vec<IndexMatch>>> = BTreeMap::new();
        for (app_id, slot) in apps {
            matches
                .entry((*app_id).to_string())
                .or_default()
                .insert(
                    (*slot).to_string(),
                    vec![IndexMatch {
                        path: format!("/media/tf2/{app_id}.bin"),
                        root: String::new(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        rule_index: 0,
                        hash_verified: false,
                    }],
                );
        }
        idx.volumes.insert(
            "uuid:CARD-1".into(),
            VolumeIndex {
                label: "CARD".into(),
                root: "/media/tf2".into(),
                scanned_at: "2026-12-19T00:00:00Z".into(),
                matches,
                ..VolumeIndex::default()
            },
        );
        idx
    }

    #[test]
    fn clean_prefix_returns_empty_and_sync_writes_schema_2() {
        let tmp = TempPrefix::new("clean");
        let lib = Library::new(tmp.path().to_path_buf());

        let loaded = load_rules(tmp.path());
        assert_eq!(loaded.schema, RULES_SCHEMA_VERSION);
        assert_eq!(loaded.schema, 2);
        assert!(loaded.updated_at.is_empty());
        assert!(loaded.entries.is_empty(), "must never fall back to hardcoded offline rules");
        assert!(!rules_path(tmp.path()).exists());

        let synced = sync_local_rules(&lib).unwrap();
        assert_eq!(synced.schema, 2);
        assert!(!synced.updated_at.is_empty());
        assert!(synced.entries.is_empty());

        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(rules_path(tmp.path())).unwrap()).unwrap();
        assert_eq!(raw["schema"], 2);
        assert!(raw.get("updated_at").is_some());
        assert!(raw.get("generated_at").is_none());
        assert_eq!(raw["entries"], serde_json::json!([]));
    }

    #[test]
    fn missing_schema_defaults_to_zero_and_is_rejected_and_rebuilt() {
        let parsed: AssetRulesFile = serde_json::from_str(
            r#"{
                "generated_at": "2026-01-01T00:00:00Z",
                "entries": [{
                    "id": "io.gizlet.legacy",
                    "asset": "rom",
                    "detect": [{ "files": ["a.bin"] }]
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(parsed.schema, 0, "missing schema must deserialize to 0, not 2");
        assert_eq!(parsed.updated_at, "2026-01-01T00:00:00Z");

        let def = AssetRulesFile::default();
        assert_eq!(def.schema, 2);
        assert!(def.updated_at.is_empty());
        assert!(def.entries.is_empty());

        let tmp = TempPrefix::new("missing-schema");
        let lib = Library::new(tmp.path().to_path_buf());
        fs::create_dir_all(store_dir(tmp.path())).unwrap();
        fs::write(
            rules_path(tmp.path()),
            r#"{"entries":[{"id":"io.gizlet.stale","asset":"rom","detect":[{"files":["x.bin"]}]}]}"#,
        )
        .unwrap();
        save_index(tmp.path(), &make_index_with_apps(&[("io.gizlet.stale", "rom")])).unwrap();

        assert!(load_rules(tmp.path()).entries.is_empty());

        let synced = sync_local_rules(&lib).unwrap();
        assert_eq!(synced.schema, 2);
        assert!(synced.entries.is_empty());
        let idx = load_index(tmp.path());
        assert!(!idx.volumes["uuid:CARD-1"].matches.contains_key("io.gizlet.stale"));
    }

    #[test]
    fn migrates_legacy_schema_1_removes_etag_and_prunes_orphaned_index() {
        let tmp = TempPrefix::new("migrate-v1");
        let lib = Library::new(tmp.path().to_path_buf());
        write_app_manifest(
            &lib,
            "io.gizlet.installed-store",
            "Store Game",
            serde_json::json!([
                {
                    "name": "rom",
                    "kind": "file",
                    "mount": "rom.gba",
                    "download": false,
                    "required": true,
                    "detect": [{ "extensions": [".gba"] }]
                },
                {
                    "name": "nodetect",
                    "kind": "dir",
                    "mount": "data",
                    "download": false,
                    "required": false
                }
            ]),
        );
        write_app_manifest(
            &lib,
            "io.gizlet.installed-local",
            "Local Game",
            serde_json::json!([{
                "name": "data",
                "kind": "dir",
                "mount": "",
                "download": false,
                "required": true,
                "detect": [{ "files": ["anchor.dat"] }]
            }]),
        );

        let sdir = store_dir(tmp.path());
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            sdir.join("origins.json"),
            serde_json::json!({
                "io.gizlet.installed-store": {
                    "repo": "gizlet.io/gizlet/store-game",
                    "version": "1.0.0",
                    "tag": "v1.0.0",
                    "sha256": "0".repeat(64)
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            rules_path(tmp.path()),
            serde_json::json!({
                "schema": 1,
                "generated_at": "2026-12-17T00:00:00Z",
                "entries": [{
                    "repo": "gizlet.io/gizlet/old",
                    "id": "io.gizlet.old-uninstalled",
                    "name": "Old",
                    "asset": "rom",
                    "detect": [{ "files": ["old.rom"] }]
                }]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(rules_etag_path(tmp.path()), "\"v1-etag\"").unwrap();
        save_index(
            tmp.path(),
            &make_index_with_apps(&[
                ("io.gizlet.old-uninstalled", "rom"),
                ("io.gizlet.installed-store", "rom"),
            ]),
        )
        .unwrap();

        // `load_rules` must reject legacy schema 1.
        assert!(load_rules(tmp.path()).entries.is_empty());

        let synced = sync_local_rules(&lib).unwrap();
        assert_eq!(synced.schema, 2);
        assert!(!rules_etag_path(tmp.path()).exists(), "legacy .etag must be deleted");
        assert_eq!(synced.entries.len(), 2);
        assert_eq!(synced.entries[0].id, "io.gizlet.installed-local");
        assert_eq!(synced.entries[0].repo, "");
        assert_eq!(synced.entries[0].source, AssetRuleSource::Installed);
        assert_eq!(synced.entries[1].id, "io.gizlet.installed-store");
        assert_eq!(synced.entries[1].repo, "gizlet.io/gizlet/store-game");
        assert_eq!(synced.entries[1].source, AssetRuleSource::Installed);

        let idx = load_index(tmp.path());
        assert!(!idx.volumes["uuid:CARD-1"].matches.contains_key("io.gizlet.old-uninstalled"));
        assert!(idx.volumes["uuid:CARD-1"].matches.contains_key("io.gizlet.installed-store"));
    }

    #[test]
    fn upsert_update_and_remove_preserve_external_including_omitted_source() {
        let tmp = TempPrefix::new("upsert-remove");
        let lib = Library::new(tmp.path().to_path_buf());
        let sdir = store_dir(tmp.path());
        fs::create_dir_all(&sdir).unwrap();

        // Hand-written schema 2 JSON omitting `source` -> defaults to `external`.
        fs::write(
            rules_path(tmp.path()),
            serde_json::json!({
                "schema": 2,
                "updated_at": "2026-12-18T00:00:00Z",
                "entries": [
                    {
                        "repo": "gizlet.io/ext/custom",
                        "id": "io.gizlet.ext-only",
                        "name": "External Only",
                        "asset": "rom",
                        "kind": "file",
                        "detect": [{ "files": ["ext.gb"] }]
                    },
                    {
                        "repo": "gizlet.io/ext/shared",
                        "id": "io.gizlet.shared",
                        "name": "Shared External",
                        "asset": "rom",
                        "kind": "file",
                        "detect": [{ "files": ["ext-shared.gb"] }]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let loaded = load_rules(tmp.path());
        assert!(loaded.entries.iter().all(|e| e.source == AssetRuleSource::External));

        // Install `io.gizlet.shared` with two slots and `io.gizlet.other` with one slot.
        let shared_v1 = write_app_manifest(
            &lib,
            "io.gizlet.shared",
            "Shared Installed",
            serde_json::json!([
                { "name": "rom", "kind": "file", "mount": "rom.gb", "download": false, "required": true, "detect": [{ "extensions": [".gb"], "checks": [{ "offset": 0, "equals": "INST" }] }] },
                { "name": "dlc", "kind": "dir", "mount": "dlc", "download": false, "required": false, "detect": [{ "files": ["dlc.pak"] }] }
            ]),
        );
        let other = write_app_manifest(
            &lib,
            "io.gizlet.other",
            "Other",
            serde_json::json!([
                { "name": "rom", "kind": "file", "mount": "rom.gb", "download": false, "required": true, "detect": [{ "extensions": [".gb"], "checks": [{ "offset": 0, "equals": "OTHER" }] }] }
            ]),
        );
        upsert_installed_rules_for_package(&lib, &shared_v1, "gizlet.io/store/shared").unwrap();
        upsert_installed_rules_for_package(&lib, &other, "").unwrap();

        save_index(
            tmp.path(),
            &make_index_with_apps(&[
                ("io.gizlet.ext-only", "rom"),
                ("io.gizlet.shared", "rom"),
                ("io.gizlet.other", "rom"),
            ]),
        )
        .unwrap();

        // Update `io.gizlet.shared`: drop `detect` on `rom`, remove `dlc` slot entirely.
        let shared_v2 = write_app_manifest(
            &lib,
            "io.gizlet.shared",
            "Shared Installed v2",
            serde_json::json!([
                { "name": "rom", "kind": "file", "mount": "rom.gb", "download": false, "required": false }
            ]),
        );
        let after_update =
            upsert_installed_rules_for_package(&lib, &shared_v2, "gizlet.io/store/shared").unwrap();
        assert!(!after_update
            .entries
            .iter()
            .any(|e| e.id == "io.gizlet.shared" && e.source == AssetRuleSource::Installed));
        assert!(after_update
            .entries
            .iter()
            .any(|e| e.id == "io.gizlet.shared" && e.source == AssetRuleSource::External));
        assert!(after_update
            .entries
            .iter()
            .any(|e| e.id == "io.gizlet.ext-only" && e.source == AssetRuleSource::External));
        assert!(after_update
            .entries
            .iter()
            .any(|e| e.id == "io.gizlet.other" && e.source == AssetRuleSource::Installed));

        // Uninstall `io.gizlet.shared` -> external entry & its index match remain!
        remove_installed_rules_for_package(tmp.path(), "io.gizlet.shared").unwrap();
        let rules = load_rules(tmp.path());
        assert!(rules
            .entries
            .iter()
            .any(|e| e.id == "io.gizlet.shared" && e.source == AssetRuleSource::External));
        let idx = load_index(tmp.path());
        assert!(idx.volumes["uuid:CARD-1"].matches.contains_key("io.gizlet.shared"));
        assert!(idx.volumes["uuid:CARD-1"].matches.contains_key("io.gizlet.ext-only"));

        // Uninstall `io.gizlet.other` (no external entry) -> installed entry & index match pruned!
        remove_installed_rules_for_package(tmp.path(), "io.gizlet.other").unwrap();
        let rules = load_rules(tmp.path());
        assert!(!rules.entries.iter().any(|e| e.id == "io.gizlet.other"));
        let idx = load_index(tmp.path());
        assert!(!idx.volumes["uuid:CARD-1"].matches.contains_key("io.gizlet.other"));
    }

    #[test]
    fn upsert_falls_back_to_full_sync_when_rules_missing_or_legacy() {
        let tmp = TempPrefix::new("upsert-fallback");
        let lib = Library::new(tmp.path().to_path_buf());
        let _existing = write_app_manifest(
            &lib,
            "io.gizlet.existing",
            "Existing",
            serde_json::json!([{ "name": "rom", "kind": "file", "mount": "a.gb", "download": false, "required": true, "detect": [{ "extensions": [".gb"] }] }]),
        );
        let added = write_app_manifest(
            &lib,
            "io.gizlet.added",
            "Added",
            serde_json::json!([{ "name": "rom", "kind": "file", "mount": "b.gb", "download": false, "required": true, "detect": [{ "extensions": [".gb"] }] }]),
        );

        let rules = upsert_installed_rules_for_package(&lib, &added, "gizlet.io/o/added").unwrap();
        assert_eq!(rules.schema, 2);
        assert_eq!(rules.entries.len(), 2);
        assert_eq!(rules.entries[0].id, "io.gizlet.added");
        assert_eq!(rules.entries[0].repo, "gizlet.io/o/added");
        assert_eq!(rules.entries[1].id, "io.gizlet.existing");
    }

    #[test]
    fn installed_takes_precedence_over_external_for_same_slot() {
        let rules = AssetRulesFile {
            schema: 2,
            updated_at: "2026-12-19T00:00:00Z".into(),
            entries: vec![
                // Deliberately put External first to verify precedence does not depend on input order.
                AssetRuleEntry {
                    source: AssetRuleSource::External,
                    repo: "gizlet.io/ext/dup".into(),
                    id: "io.gizlet.dup".into(),
                    name: "Dup Ext".into(),
                    names: BTreeMap::new(),
                    asset: "rom".into(),
                    kind: AssetKind::File,
                    mount: "rom.gb".into(),
                    required: true,
                    download: false,
                    detect: vec![DetectRule {
                        checks: vec![DetectCheck {
                            equals: Some(StringOrVec(vec!["EXTERNAL".into()])),
                            ..DetectCheck::default()
                        }],
                        ..DetectRule::default()
                    }],
                },
                AssetRuleEntry {
                    source: AssetRuleSource::Installed,
                    repo: "gizlet.io/store/dup".into(),
                    id: "io.gizlet.dup".into(),
                    name: "Dup Inst".into(),
                    names: BTreeMap::new(),
                    asset: "rom".into(),
                    kind: AssetKind::File,
                    mount: "rom.gb".into(),
                    required: true,
                    download: false,
                    detect: vec![DetectRule {
                        checks: vec![DetectCheck {
                            equals: Some(StringOrVec(vec!["INSTALLED".into()])),
                            ..DetectCheck::default()
                        }],
                        ..DetectRule::default()
                    }],
                },
            ],
        };
        let (sources, hints) = collect_rule_sources_and_hints(&rules);
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources[0].rule.checks[0].equals,
            Some(StringOrVec(vec!["INSTALLED".into()]))
        );
        assert!(hints.contains_key("io.gizlet.dup"));
    }

    #[test]
    fn sync_local_rules_does_not_rewrite_when_unchanged() {
        let tmp = TempPrefix::new("no-rewrite");
        let lib = Library::new(tmp.path().to_path_buf());
        write_app_manifest(
            &lib,
            "io.gizlet.steady",
            "Steady",
            serde_json::json!([{ "name": "rom", "kind": "file", "mount": "s.gb", "download": false, "required": true, "detect": [{ "extensions": [".gb"] }] }]),
        );

        let first = sync_local_rules(&lib).unwrap();
        let path = rules_path(tmp.path());
        let first_bytes = fs::read(&path).unwrap();
        let first_meta = fs::metadata(&path).unwrap();
        let first_mtime = first_meta.modified().unwrap();
        #[cfg(unix)]
        let first_ino = std::os::unix::fs::MetadataExt::ino(&first_meta);

        // Sleep slightly so any accidental rewrite would produce a different mtime/inode.
        std::thread::sleep(std::time::Duration::from_millis(25));
        let second = sync_local_rules(&lib).unwrap();
        let second_bytes = fs::read(&path).unwrap();
        let second_meta = fs::metadata(&path).unwrap();
        assert_eq!(first, second);
        assert_eq!(first_bytes, second_bytes);
        assert_eq!(first_mtime, second_meta.modified().unwrap());
        #[cfg(unix)]
        assert_eq!(first_ino, std::os::unix::fs::MetadataExt::ino(&second_meta));
    }

    #[test]
    fn scan_summary_distinguishes_installed_and_installable_games() {
        let tmp = TempPrefix::new("summary-counts");
        let lib = Library::new(tmp.path().to_path_buf());
        write_app_manifest(
            &lib,
            "io.gizlet.inst",
            "Inst Game",
            serde_json::json!([{ "name": "data", "kind": "dir", "mount": "data", "download": false, "required": true, "detect": [{ "files": ["inst-marker.dat"] }] }]),
        );
        let sdir = store_dir(tmp.path());
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            rules_path(tmp.path()),
            serde_json::json!({
                "schema": 2,
                "updated_at": "2026-12-19T00:00:00Z",
                "entries": [
                    {
                        "source": "external",
                        "repo": "gizlet.io/o/ext-repo",
                        "id": "io.gizlet.ext-repo",
                        "name": "Ext Repo",
                        "asset": "data",
                        "kind": "dir",
                        "detect": [{ "files": ["ext-repo.dat"] }]
                    },
                    {
                        "source": "external",
                        "repo": "",
                        "id": "io.gizlet.ext-norepo",
                        "name": "Ext NoRepo",
                        "asset": "data",
                        "kind": "dir",
                        "detect": [{ "files": ["ext-norepo.dat"] }]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let root = tmp.path().join("tf2");
        fs::create_dir_all(root.join("g1")).unwrap();
        fs::write(root.join("g1/inst-marker.dat"), b"1").unwrap();
        fs::create_dir_all(root.join("g2")).unwrap();
        fs::write(root.join("g2/ext-repo.dat"), b"2").unwrap();
        fs::create_dir_all(root.join("g3")).unwrap();
        fs::write(root.join("g3/ext-norepo.dat"), b"3").unwrap();

        let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: "uuid:CNT".into(),
            label: "CNT".into(),
            mount_root: fs::canonicalize(&root).unwrap(),
        }]);
        let summary = scan_roots(&lib, &AssetRulesFile::default(), &[root], &mounted).unwrap();
        assert_eq!(summary.matched_games, 3);
        assert_eq!(summary.matched_installed_games, 1);
        assert_eq!(summary.matched_installable_games, 1);
    }

    #[test]
    fn library_scan_self_heals_external_app_deletion() {
        let tmp = TempPrefix::new("scan-self-heal");
        let lib = Library::new(tmp.path().to_path_buf());
        write_app_manifest(
            &lib,
            "io.gizlet.removed-ext",
            "Removed",
            serde_json::json!([{ "name": "rom", "kind": "file", "mount": "r.gb", "download": false, "required": true, "detect": [{ "extensions": [".gb"] }] }]),
        );
        save_index(tmp.path(), &make_index_with_apps(&[("io.gizlet.removed-ext", "rom")])).unwrap();
        assert_eq!(lib.scan().len(), 1);
        assert_eq!(load_rules(tmp.path()).entries.len(), 1);

        // Simulate user deleting the app folder from a computer.
        fs::remove_dir_all(lib.apps_dir().join("io.gizlet.removed-ext")).unwrap();
        assert_eq!(lib.scan().len(), 0);
        assert!(load_rules(tmp.path()).entries.is_empty());
        assert!(!load_index(tmp.path()).volumes["uuid:CARD-1"]
            .matches
            .contains_key("io.gizlet.removed-ext"));
    }

    #[test]
    fn stateless_refresh_and_scan_do_not_mutate_l2_or_l3_and_hide_host_prefix() {
        let tmp = TempPrefix::new("stateless-l1-scan");
        let card1 = tmp.path().join("card1");
        let card2 = tmp.path().join("card2");
        fs::create_dir_all(card1.join("nes")).unwrap();
        fs::create_dir_all(card1.join("ports/GTA San Andreas/texdb")).unwrap();
        fs::create_dir_all(&card2).unwrap();

        // 1. Write a `.zip` ROM containing a single `.nes` file with a known header/marker.
        let rom_bytes = b"NES\x1a\x02\x01CONTRA_ROM_PAYLOAD_0001";
        let zip_path = card1.join("nes/Contra (U).zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut zw = crate::zip::ZipWriter::new(file);
            zw.add_file(
                "Contra.nes",
                SystemTime::UNIX_EPOCH,
                rom_bytes.len() as u64,
                &mut &rom_bytes[..],
                &mut |_| {},
            )
            .unwrap();
            zw.finish().unwrap();
        }
        // 2. Write a port directory asset.
        fs::write(card1.join("ports/GTA San Andreas/texdb/gta3.img"), b"IMG2DATA").unwrap();

        // Seed existing L2 files so we can prove zero mutation (both content and mtime).
        let rules_p = rules_path(tmp.path());
        let index_p = index_path(tmp.path());
        let bindings_p = bindings_path(tmp.path());
        fs::create_dir_all(rules_p.parent().unwrap()).unwrap();
        fs::write(&rules_p, r#"{"schema":2,"updated_at":"2026-01-01T00:00:00Z","entries":[]}"#).unwrap();
        fs::write(&index_p, r#"{"schema":1,"volumes":{}}"#).unwrap();
        fs::write(&bindings_p, r#"{"schema":1,"apps":{}}"#).unwrap();
        let rules_before = (fs::read(&rules_p).unwrap(), fs::metadata(&rules_p).unwrap().modified().unwrap());
        let index_before = (fs::read(&index_p).unwrap(), fs::metadata(&index_p).unwrap().modified().unwrap());
        let bindings_before = (fs::read(&bindings_p).unwrap(), fs::metadata(&bindings_p).unwrap().modified().unwrap());

        let vol1 = VolumeInfo {
            key: "uuid:CARD-1".into(),
            label: "EASYROMS".into(),
            mount_root: fs::canonicalize(&card1).unwrap(),
        };
        let vol2 = VolumeInfo {
            key: "uuid:CARD-2".into(),
            label: "USB-DISK".into(),
            mount_root: fs::canonicalize(&card2).unwrap(),
        };
        let volumes = vec![vol1.clone(), vol2.clone()];
        let mounted = MountedVolumes::from_volumes(volumes.clone());

        // Initially neither volume is indexed.
        let statuses = volume_statuses(tmp.path(), &volumes);
        assert_eq!(statuses.len(), 2);
        assert!(!statuses[0].indexed && statuses[0].scan_mode.is_none());
        assert!(!statuses[1].indexed);

        // Refresh L1 ONLY for card1.
        let cancel = AtomicBool::new(false);
        let refreshed = refresh_volume_file_index(
            tmp.path(),
            &volumes,
            &mounted,
            Some("uuid:CARD-1"),
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(refreshed.volumes_refreshed, 1);
        assert_eq!(refreshed.indexed_files, 2);
        assert_eq!(refreshed.indexed_zips, 1);

        let statuses = volume_statuses(tmp.path(), &volumes);
        assert!(statuses[0].indexed);
        assert_eq!(statuses[0].indexed_files, 2);
        assert_eq!(statuses[0].indexed_zips, 1);
        assert_eq!(statuses[0].scan_mode, Some(ScanMode::Fast));
        assert!(!statuses[1].indexed);

        // Run stateless matching with temporary installer rules (both .zip ROM and port dir).
        let entries = vec![
            AssetRuleEntry {
                source: AssetRuleSource::External,
                repo: "gizlet.io/idy/contra".into(),
                id: "io.gizlet.s.contra".into(),
                name: "Contra".into(),
                names: BTreeMap::new(),
                asset: "rom".into(),
                kind: AssetKind::File,
                mount: "contra.nes".into(),
                required: true,
                download: false,
                detect: vec![DetectRule {
                    extensions: vec![".nes".into()],
                    checks: vec![serde_json::from_value(serde_json::json!({
                        "contains": "CONTRA_ROM_PAYLOAD_0001"
                    }))
                    .unwrap()],
                    ..Default::default()
                }],
            },
            AssetRuleEntry {
                source: AssetRuleSource::External,
                repo: "gizlet.io/idy/gta-sa".into(),
                id: "io.gizlet.gta-sa".into(),
                name: "Grand Theft Auto: San Andreas".into(),
                names: BTreeMap::new(),
                asset: "gamedata".into(),
                kind: AssetKind::Dir,
                mount: "gamedata".into(),
                required: true,
                download: false,
                detect: vec![DetectRule {
                    dirs: vec!["GTA San Andreas".into()],
                    files: vec!["texdb/gta3.img".into()],
                    ..Default::default()
                }],
            },
        ];

        let scan = match_rules_against_file_index(
            tmp.path(),
            &entries,
            &volumes,
            None,
            ScanMode::Fast,
            &cancel,
        )
        .unwrap();

        assert_eq!(scan.unindexed_volumes.len(), 1);
        assert_eq!(scan.unindexed_volumes[0].key, "uuid:CARD-2");
        assert_eq!(scan.unindexed_volumes[0].label, "USB-DISK");
        assert_eq!(scan.results.len(), 2);

        let contra = &scan.results[0];
        assert_eq!(contra.id, "io.gizlet.s.contra");
        assert_eq!(contra.repo, "gizlet.io/idy/contra");
        assert_eq!(contra.matches.len(), 1);
        assert_eq!(contra.matches[0].volume, "uuid:CARD-1");
        assert_eq!(contra.matches[0].label, "EASYROMS");
        assert_eq!(contra.matches[0].display_path, "nes/Contra (U).zip");
        assert_eq!(contra.matches[0].zip_entry.as_deref(), Some("Contra.nes"));
        assert!(!contra.matches[0].display_path.starts_with('/'));

        let gta = &scan.results[1];
        assert_eq!(gta.id, "io.gizlet.gta-sa");
        assert_eq!(gta.matches.len(), 1);
        assert_eq!(gta.matches[0].display_path, "ports/GTA San Andreas");
        assert_eq!(gta.matches[0].zip_entry, None);

        // Verify ZERO mutation to L2 (`asset-rules.json`, `asset-index.json`) and L3 (`asset-bindings.json`).
        assert_eq!((fs::read(&rules_p).unwrap(), fs::metadata(&rules_p).unwrap().modified().unwrap()), rules_before);
        assert_eq!((fs::read(&index_p).unwrap(), fs::metadata(&index_p).unwrap().modified().unwrap()), index_before);
        assert_eq!((fs::read(&bindings_p).unwrap(), fs::metadata(&bindings_p).unwrap().modified().unwrap()), bindings_before);
    }

    #[test]
    fn bind_single_app_from_file_index_binds_l1_to_l3_and_respects_manual_and_unpacked() {
        let tmp = TempPrefix::new("single-app-l1-bind");
        let lib = Library::new(tmp.path().to_path_buf());
        let card = tmp.path().join("tf2");
        fs::create_dir_all(card.join("nes")).unwrap();
        let rom_bytes = b"NES\x1a\x02\x01SINGLE_APP_BIND_TEST";
        let rom_path = card.join("nes/SingleTest.nes");
        fs::write(&rom_path, rom_bytes).unwrap();

        let vol = VolumeInfo {
            key: "uuid:TF2-FRESH".into(),
            label: "TF2".into(),
            mount_root: fs::canonicalize(&card).unwrap(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);

        // Refresh L1 ONLY (asset-index.json does NOT exist).
        refresh_volume_file_index(
            tmp.path(),
            &[vol],
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert!(!index_path(tmp.path()).exists());

        // Install a Schema 5 app whose manifest detects SingleTest.nes.
        write_app_manifest(
            &lib,
            "io.gizlet.s.singletest",
            "SingleTest",
            serde_json::json!([
                {
                    "name": "rom",
                    "kind": "file",
                    "mount": "game.nes",
                    "download": false,
                    "required": true,
                    "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "SINGLE_APP_BIND_TEST" }] }]
                }
            ]),
        );
        let app = lib.get("io.gizlet.s.singletest").unwrap();
        assert!(matches!(
            app_playability_with(&lib, &app, &mounted, &load_bindings(tmp.path()), &load_index(tmp.path()), "en"),
            AppPlayability::Missing { .. }
        ));

        // Post-install binding binds immediately from L1 -> L3 without touching asset-index.json.
        let bound = bind_installed_app_from_cache(tmp.path(), &app.manifest, &mounted).unwrap();
        assert_eq!(bound, 1);
        assert!(!index_path(tmp.path()).exists(), "L1->L3 post-install binding must not create L2 index");
        assert_eq!(
            app_playability_with(&lib, &app, &mounted, &load_bindings(tmp.path()), &load_index(tmp.path()), "en"),
            AppPlayability::Ready
        );

        // Verify Manual binding is NEVER overwritten.
        let alt_rom = card.join("nes/ManualPick.nes");
        fs::write(&alt_rom, b"NES\x1aMANUAL").unwrap();
        manual_bind(&lib, "io.gizlet.s.singletest", "rom", &alt_rom, &mounted).unwrap();
        let bound_again = bind_single_app_from_file_index(tmp.path(), &app.manifest, &mounted).unwrap();
        assert_eq!(bound_again, 0);
        let b = load_bindings(tmp.path());
        let slot = &b.apps["io.gizlet.s.singletest"]["rom"];
        assert_eq!(slot.mode, BindingMode::Manual);
        assert!(slot.path.ends_with("ManualPick.nes"));

        // Verify Unpacked binding is NEVER overwritten.
        let dir_app_data = card.join("MyPortData");
        fs::create_dir_all(&dir_app_data).unwrap();
        fs::write(dir_app_data.join("pak0.dat"), b"PAK").unwrap();
        refresh_volume_file_index(
            tmp.path(),
            &mounted.volumes,
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        write_app_manifest(
            &lib,
            "io.gizlet.port.unpacked",
            "MyPort",
            serde_json::json!([
                {
                    "name": "gamedata",
                    "kind": "dir",
                    "mount": "gamedata",
                    "download": false,
                    "required": true,
                    "detect": [{ "dirs": ["MyPortData"], "files": ["pak0.dat"] }]
                }
            ]),
        );
        update_bindings(tmp.path(), |bindings| {
            bindings.apps.entry("io.gizlet.port.unpacked".into()).or_default().insert(
                "gamedata".into(),
                SlotBinding {
                    mode: BindingMode::Unpacked,
                    kind: AssetKind::Dir,
                    volume: None,
                    volume_root: None,
                    path: "/data/device/user-assets/io.gizlet.port.unpacked/gamedata".into(),
                    zip_entry: None,
                    zip_entry_b64: None,
                },
            );
            Ok((true, ()))
        })
        .unwrap();
        let dir_app = lib.get("io.gizlet.port.unpacked").unwrap();
        let bound_dir = bind_single_app_from_file_index(tmp.path(), &dir_app.manifest, &mounted).unwrap();
        assert_eq!(bound_dir, 0);
        assert_eq!(
            load_bindings(tmp.path()).apps["io.gizlet.port.unpacked"]["gamedata"].mode,
            BindingMode::Unpacked
        );
    }

    #[test]
    fn bind_single_app_from_file_index_recovers_deep_scan_matches_after_fast_refresh() {
        let tmp = TempPrefix::new("single-app-deep-after-fast");
        let lib = Library::new(tmp.path().to_path_buf());
        let card = tmp.path().join("tf2");
        fs::create_dir_all(card.join("nes")).unwrap();

        // Numerically named `.zip` archive whose filename shares no title token with "Contra".
        let rom_bytes = b"NES\x1a\x08\x00CONTRA_DEEP_NUMERIC_ZIP_TEST";
        let zip_path = card.join("nes/000001.zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut zw = crate::zip::ZipWriter::new(file);
            let mut cursor = std::io::Cursor::new(rom_bytes.as_slice());
            zw.add_file(
                "Contra.nes",
                std::time::SystemTime::UNIX_EPOCH,
                rom_bytes.len() as u64,
                &mut cursor,
                &mut |_| {},
            )
            .unwrap();
            zw.finish().unwrap();
        }

        let vol = VolumeInfo {
            key: "uuid:TF2-FAST-DEEP".into(),
            label: "TF2".into(),
            mount_root: fs::canonicalize(&card).unwrap(),
        };
        let volumes = vec![vol.clone()];
        let mounted = MountedVolumes::from_volumes(volumes.clone());
        let cancel = AtomicBool::new(false);

        // 1. Installer refreshes L1 with default Fast mode.
        refresh_volume_file_index(
            tmp.path(),
            &volumes,
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            file_index::load_volume_file_index(tmp.path(), "uuid:TF2-FAST-DEEP")
                .unwrap()
                .scan_mode,
            ScanMode::Fast
        );

        let detect_json = serde_json::json!([
            {
                "extensions": [".nes"],
                "checks": [{ "contains": "CONTRA_DEEP_NUMERIC_ZIP_TEST" }]
            }
        ]);
        let detect: Vec<DetectRule> = serde_json::from_value(detect_json.clone()).unwrap();
        let entry = AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: "github.com/gizlet/nes-contra".into(),
            id: "io.gizlet.s.contra".into(),
            name: "Contra".into(),
            names: BTreeMap::new(),
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "game.nes".into(),
            required: true,
            download: false,
            detect,
        };

        // 2. Stateless Fast scan skips `000001.zip`, while Deep scan discovers it without changing L1 scan_mode.
        let fast_scan = match_rules_against_file_index(
            tmp.path(),
            std::slice::from_ref(&entry),
            &volumes,
            None,
            ScanMode::Fast,
            &cancel,
        )
        .unwrap();
        assert!(fast_scan.results.is_empty(), "Fast mode should skip numerically named 000001.zip");

        let deep_scan = match_rules_against_file_index(
            tmp.path(),
            &[entry],
            &volumes,
            None,
            ScanMode::Deep,
            &cancel,
        )
        .unwrap();
        assert_eq!(deep_scan.results[0].matches.len(), 1);
        assert_eq!(deep_scan.results[0].matches[0].display_path, "nes/000001.zip");
        assert_eq!(
            deep_scan.results[0].matches[0].zip_entry.as_deref(),
            Some("Contra.nes")
        );
        assert_eq!(
            file_index::load_volume_file_index(tmp.path(), "uuid:TF2-FAST-DEEP")
                .unwrap()
                .scan_mode,
            ScanMode::Fast,
            "stateless deep scan must leave L1 scan_mode untouched"
        );

        // 3. Installing the app binds `000001.zip` -> L3 Ready immediately even though L1 scan_mode is Fast.
        write_app_manifest(
            &lib,
            "io.gizlet.s.contra",
            "Contra",
            serde_json::json!([
                {
                    "name": "rom",
                    "kind": "file",
                    "mount": "game.nes",
                    "download": false,
                    "required": true,
                    "detect": detect_json
                }
            ]),
        );
        let app = lib.get("io.gizlet.s.contra").unwrap();
        let bound = bind_installed_app_from_cache(tmp.path(), &app.manifest, &mounted).unwrap();
        assert_eq!(bound, 1);
        assert!(!index_path(tmp.path()).exists());
        assert_eq!(
            app_playability_with(&lib, &app, &mounted, &load_bindings(tmp.path()), &load_index(tmp.path()), "en"),
            AppPlayability::Ready
        );
        let slot = &load_bindings(tmp.path()).apps["io.gizlet.s.contra"]["rom"];
        assert_eq!(slot.mode, BindingMode::Auto);
        assert!(slot.path.ends_with("000001.zip"));
        assert_eq!(slot.zip_entry.as_deref(), Some("Contra.nes"));

        // 4. A subsequent normal Fast Scan revalidates the L3 Auto binding instead of dropping it.
        let rules_file = sync_local_rules(&lib).unwrap();
        scan_roots_with_options(
            &lib,
            &rules_file,
            &[vol.mount_root.clone()],
            &mounted,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            app_playability_with(&lib, &app, &mounted, &load_bindings(tmp.path()), &load_index(tmp.path()), "en"),
            AppPlayability::Ready,
            "subsequent Fast Scan must preserve L1-only post-install Deep binding"
        );
        let after_fast = &load_bindings(tmp.path()).apps["io.gizlet.s.contra"]["rom"];
        assert_eq!(after_fast.mode, BindingMode::Auto);
        assert!(after_fast.path.ends_with("000001.zip"));
        assert_eq!(after_fast.zip_entry.as_deref(), Some("Contra.nes"));
        let l2 = load_index(tmp.path());
        assert!(
            !l2.volumes["uuid:TF2-FAST-DEEP"].matches["io.gizlet.s.contra"]["rom"].is_empty(),
            "Fast Scan should promote the revalidated Auto binding into L2 index"
        );
    }

    #[test]
    fn bind_single_app_from_file_index_clears_stale_auto_binding_on_rule_update() {
        let tmp = TempPrefix::new("single-app-clear-stale");
        let lib = Library::new(tmp.path().to_path_buf());
        let card = tmp.path().join("tf2");
        fs::create_dir_all(card.join("nes")).unwrap();
        fs::write(card.join("nes/OldRom.nes"), b"NES\x1a\x02\x01OLD_ROM_V1").unwrap();

        let vol = VolumeInfo {
            key: "uuid:TF2-STALE".into(),
            label: "TF2".into(),
            mount_root: fs::canonicalize(&card).unwrap(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);
        refresh_volume_file_index(tmp.path(), &[vol], &mounted, None, ScanMode::Fast, &cancel, &mut |_| {}).unwrap();

        // v1 matches OldRom.nes and binds Auto in L3.
        write_app_manifest(
            &lib,
            "io.gizlet.s.stale",
            "OldRom",
            serde_json::json!([
                {
                    "name": "rom",
                    "kind": "file",
                    "mount": "game.nes",
                    "download": false,
                    "required": true,
                    "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "OLD_ROM_V1" }] }]
                }
            ]),
        );
        let v1 = lib.get("io.gizlet.s.stale").unwrap();
        assert_eq!(bind_single_app_from_file_index(tmp.path(), &v1.manifest, &mounted).unwrap(), 1);
        assert_eq!(
            app_playability_with(&lib, &v1, &mounted, &load_bindings(tmp.path()), &load_index(tmp.path()), "en"),
            AppPlayability::Ready
        );

        // v2 tightens detection rules so OldRom.nes no longer matches: stale Auto binding is cleared.
        write_app_manifest(
            &lib,
            "io.gizlet.s.stale",
            "OldRom",
            serde_json::json!([
                {
                    "name": "rom",
                    "kind": "file",
                    "mount": "game.nes",
                    "download": false,
                    "required": true,
                    "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "NEW_ROM_V2_ONLY" }] }]
                }
            ]),
        );
        let v2 = lib.get("io.gizlet.s.stale").unwrap();
        assert_eq!(bind_single_app_from_file_index(tmp.path(), &v2.manifest, &mounted).unwrap(), 0);
        assert!(
            load_bindings(tmp.path()).apps.get("io.gizlet.s.stale").is_none(),
            "stale Auto binding on checked mounted volume must be removed"
        );
        assert!(matches!(
            app_playability_with(&lib, &v2, &mounted, &load_bindings(tmp.path()), &load_index(tmp.path()), "en"),
            AppPlayability::Missing { .. }
        ));

        // An Auto binding on an offline (unmounted) volume must NOT be cleared.
        update_bindings(tmp.path(), |b| {
            b.apps.entry("io.gizlet.s.stale".into()).or_default().insert(
                "rom".into(),
                SlotBinding {
                    mode: BindingMode::Auto,
                    kind: AssetKind::File,
                    volume: Some("uuid:OFFLINE-USB".into()),
                    volume_root: Some("/media/usb".into()),
                    path: "/media/usb/nes/NewRomV2.nes".into(),
                    zip_entry: None,
                    zip_entry_b64: None,
                },
            );
            Ok((true, ()))
        })
        .unwrap();
        assert_eq!(bind_single_app_from_file_index(tmp.path(), &v2.manifest, &mounted).unwrap(), 0);
        assert_eq!(
            load_bindings(tmp.path()).apps["io.gizlet.s.stale"]["rom"].volume.as_deref(),
            Some("uuid:OFFLINE-USB"),
            "offline Auto binding must be preserved"
        );
    }

    #[test]
    fn probe_store_package_readiness_reads_l1_file_index_without_asset_index_json() {
        let tmp = TempPrefix::new("store-readiness-l1-only");
        let tf2 = tmp.path().join("tf2");
        fs::create_dir_all(tf2.join("nes")).unwrap();
        fs::write(tf2.join("nes/SuperDemo.nes"), b"NES\x1aDEMO_ROM_BYTES").unwrap();

        let vol = VolumeInfo {
            key: "uuid:MY-ROMS-L1-ONLY".into(),
            label: "ROMS_64G".into(),
            mount_root: fs::canonicalize(&tf2).unwrap(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);

        let matching_assets: Vec<crate::store::AssetSpec> = serde_json::from_value(serde_json::json!([
            {
                "name": "rom",
                "title": "ROM",
                "kind": "file",
                "mount": "game.nes",
                "download": false,
                "required": true,
                "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "DEMO_ROM_BYTES" }] }]
            }
        ]))
        .unwrap();
        let missing_assets: Vec<crate::store::AssetSpec> = serde_json::from_value(serde_json::json!([
            {
                "name": "rom",
                "title": "ROM",
                "kind": "file",
                "mount": "game.nes",
                "download": false,
                "required": true,
                "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "NOT_PRESENT_ANYWHERE" }] }]
            }
        ]))
        .unwrap();

        // Before L1 indexing, Store readiness reports Unindexed.
        assert_eq!(
            probe_store_package_readiness(
                tmp.path(),
                "io.gizlet.s.demo",
                "SuperDemo",
                &BTreeMap::new(),
                &matching_assets,
                &mounted,
                "en",
                &cancel,
            ),
            Some(StoreAssetReadiness::Unindexed { slot_title: "ROM".into() })
        );

        // Index L1 only (same path as My ROMs) — `asset-index.json` stays absent.
        refresh_volume_file_index(tmp.path(), &[vol.clone()], &mounted, None, ScanMode::Fast, &cancel, &mut |_| {}).unwrap();
        assert!(load_index(tmp.path()).volumes.is_empty(), "L1 refresh must not populate asset-index.json");

        assert_eq!(
            probe_store_package_readiness(
                tmp.path(),
                "io.gizlet.s.demo",
                "SuperDemo",
                &BTreeMap::new(),
                &matching_assets,
                &mounted,
                "en",
                &cancel,
            ),
            Some(StoreAssetReadiness::Ready { volume_label: "ROMS_64G".into() }),
            "Store readiness must find ROMs from L1 file index alone"
        );
        assert_eq!(
            probe_store_package_readiness(
                tmp.path(),
                "io.gizlet.s.other",
                "OtherGame",
                &BTreeMap::new(),
                &missing_assets,
                &mounted,
                "en",
                &cancel,
            ),
            Some(StoreAssetReadiness::Missing { slot_title: "ROM".into(), manual_only: false }),
            "L1-indexed card without the ROM must report Missing rather than Unindexed"
        );

        // Numeric ZIP discovered by My ROMs Deep Scan (`rom-matches/*.json`, no `asset-index.json`):
        // Store readiness uses the cached relative path as a Fast-mode candidate hint and
        // revalidates it against the offered release's rules.
        let numeric_zip = tf2.join("nes/000001.zip");
        {
            let rom_bytes = b"NES\x1aCONTRA_DEEP_ROM_BYTES";
            let file = fs::File::create(&numeric_zip).unwrap();
            let mut zw = crate::zip::ZipWriter::new(file);
            let mut cursor = std::io::Cursor::new(rom_bytes.as_slice());
            zw.add_file(
                "Contra.nes",
                std::time::SystemTime::UNIX_EPOCH,
                rom_bytes.len() as u64,
                &mut cursor,
                &mut |_| {},
            )
            .unwrap();
            zw.finish().unwrap();
        }
        let contra_assets: Vec<crate::store::AssetSpec> = serde_json::from_value(serde_json::json!([
            {
                "name": "rom",
                "title": "ROM",
                "kind": "file",
                "mount": "game.nes",
                "download": false,
                "required": true,
                "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "CONTRA_DEEP_ROM_BYTES" }] }]
            }
        ]))
        .unwrap();
        let contra_rules = crate::rom_catalog::RomRulesCache {
            entries: vec![crate::rom_catalog::RomRuleEntry {
                id: "io.gizlet.s.contra".into(),
                repo: "gizlet.io/idy/contra".into(),
                platform: Some("nes".into()),
                name: "Contra".into(),
                names: BTreeMap::new(),
                tags: Vec::new(),
                color: None,
                device_icon_url: None,
                runner: None,
                runner_id: None,
                runtimes: Vec::new(),
                args: Vec::new(),
                entry: None,
                can_direct_launch: false,
                asset: "rom".into(),
                kind: AssetKind::File,
                mount: "game.nes".into(),
                required: true,
                download: false,
                generic: false,
                downloads: 0,
                fame: 0,
                detect: contra_assets[0].detect.clone(),
            }],
            ..Default::default()
        };
        refresh_volume_file_index(tmp.path(), &[vol.clone()], &mounted, None, ScanMode::Deep, &cancel, &mut |_| {}).unwrap();
        let deep_cache = crate::rom_catalog::match_mounted_volume_and_save(
            tmp.path(),
            &contra_rules,
            &vol,
            ScanMode::Deep,
            &cancel,
        )
        .unwrap()
        .expect("My ROMs deep scan should produce rom-matches cache");
        assert!(
            deep_cache.matched_game_ids().contains("io.gizlet.s.contra"),
            "My ROMs deep scan should match numeric ZIP"
        );
        assert!(load_index(tmp.path()).volumes.is_empty(), "My ROMs deep scan must not populate asset-index.json");
        assert_eq!(
            probe_store_package_readiness(
                tmp.path(),
                "io.gizlet.s.contra",
                "Contra",
                &BTreeMap::new(),
                &contra_assets,
                &mounted,
                "en",
                &cancel,
            ),
            Some(StoreAssetReadiness::Ready { volume_label: "ROMS_64G".into() }),
            "Store readiness must preserve My ROMs deep-scan numeric ZIP discoveries"
        );
        // Changing the offered release's rules still revalidates rather than trusting cached rom-matches blindly.
        let stricter_contra_assets: Vec<crate::store::AssetSpec> = serde_json::from_value(serde_json::json!([
            {
                "name": "rom",
                "title": "ROM",
                "kind": "file",
                "mount": "game.nes",
                "download": false,
                "required": true,
                "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "DIFFERENT_REV_ONLY" }] }]
            }
        ]))
        .unwrap();
        assert_eq!(
            probe_store_package_readiness(
                tmp.path(),
                "io.gizlet.s.contra",
                "Contra",
                &BTreeMap::new(),
                &stricter_contra_assets,
                &mounted,
                "en",
                &cancel,
            ),
            Some(StoreAssetReadiness::Missing { slot_title: "ROM".into(), manual_only: false }),
            "Store readiness must revalidate hinted numeric ZIP against the offered release's rules"
        );
    }

    #[test]
    fn deep_then_fast_and_rematch_preserve_redundant_sha_binding() {
        let tmp = TempPrefix::new("deep-fast-rematch-sha");
        let library = Library::new(tmp.path().to_path_buf());
        let card = tmp.path().join("card");
        fs::create_dir_all(card.join("roms/n64")).unwrap();

        let v64_bytes = vec![0x33u8; 4096];
        let v64_sha = apps::hex(&Sha256::digest(&v64_bytes));
        let v64_path = card.join("roms/n64/dezaemon_alt.v64");
        fs::write(&v64_path, &v64_bytes).unwrap();

        write_app_manifest(
            &library,
            "io.gizlet.n64.dezaemon",
            "Dezaemon 3D",
            serde_json::json!([{
                "name": "rom",
                "title": "ROM",
                "kind": "file",
                "mount": "rom/game.z64",
                "download": false,
                "required": true,
                "detect": [
                    {
                        "extensions": [".z64", ".v64"],
                        "checks": [{ "offset": 59, "equals": "CDZJ" }]
                    },
                    {
                        "extensions": [".z64", ".v64"],
                        "sha256": [v64_sha]
                    }
                ]
            }]),
        );

        let card_canon = fs::canonicalize(&card).unwrap();
        let vol = VolumeInfo {
            key: "uuid:N64-DEEP".into(),
            label: "N64_DEEP".into(),
            mount_root: card_canon.clone(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);

        // 1) Deep scan finds the byte-swapped `.v64` and creates an Auto binding.
        let empty_rules = AssetRulesFile::default();
        scan_roots_with_options(
            &library,
            &empty_rules,
            std::slice::from_ref(&card_canon),
            &mounted,
            ScanMode::Deep,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        let deep_bindings = load_bindings(tmp.path());
        assert!(
            deep_bindings
                .apps
                .get("io.gizlet.n64.dezaemon")
                .and_then(|s| s.get("rom"))
                .is_some_and(|b| b.mode == BindingMode::Auto && b.path.ends_with("dezaemon_alt.v64")),
            "Deep scan must auto-bind the byte-swapped .v64 variant"
        );

        // 2) Subsequent Fast scan and Rematch MUST preserve both the match and Auto binding.
        for mode in [ScanMode::Fast, ScanMode::Rematch] {
            scan_roots_with_options(
                &library,
                &empty_rules,
                std::slice::from_ref(&card_canon),
                &mounted,
                mode,
                &cancel,
                &mut |_| {},
            )
            .unwrap();
            let b = load_bindings(tmp.path());
            assert!(
                b.apps
                    .get("io.gizlet.n64.dezaemon")
                    .and_then(|s| s.get("rom"))
                    .is_some_and(|slot| slot.mode == BindingMode::Auto && slot.path.ends_with("dezaemon_alt.v64")),
                "{mode:?} must preserve Deep-discovered hash-only ROM Auto binding"
            );
            let idx = load_index(tmp.path());
            assert_eq!(
                idx.volumes["uuid:N64-DEEP"].matches["io.gizlet.n64.dezaemon"]["rom"].len(),
                1,
                "{mode:?} must preserve Deep-discovered hash-only ROM match in asset-index.json"
            );
        }
    }

    #[test]
    fn resolve_file_mount_for_source_handles_multi_ext_double_ext_and_arcade_stems() {
        // Console/handheld platforms: replace extension only, preserve ASCII stem.
        assert_eq!(
            resolve_file_mount_for_source("rom/game.chd", "Roms/PS/放浪冒险谭.PBP", false),
            "rom/game.pbp"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.chd", "Roms/PS/FF7.CHD", false),
            "rom/game.chd"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.cso", "Roms/psp/CrisisCore.ISO", false),
            "rom/game.iso"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.pce", "Roms/pcecd/DraculaX.CHD", false),
            "rom/game.chd"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.nes", "Zelda.FDS", false),
            "rom/game.fds"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.p8.png", "Roms/pico8/celeste.p8", false),
            "rom/game.p8"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.p8.png", "Roms/pico8/CELESTE.P8.PNG", false),
            "rom/game.p8.png"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.p8", "celeste.P8.PNG", false),
            "rom/game.p8.png"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.rom", "Roms/msx/MetalGear.DSK", false),
            "rom/game.dsk"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.dosz", "Roms/dos/doom.ZIP", false),
            "rom/game.zip"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.jar", "Roms/j2me/bounce.JAD", false),
            "rom/game.jad"
        );

        // Arcade platforms (`preserve_stem = true`): preserve safe lowercase stem for
        // generic placeholder mounts, but keep explicit exact-match stems intact.
        assert_eq!(
            resolve_file_mount_for_source("rom/game.zip", "Roms/fbneo/SFIII3.ZIP", true),
            "rom/sfiii3.zip"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.zip", "Roms/neogeo/kof97.7z", true),
            "rom/kof97.7z"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.zip", "Roms/naomi/mvsc2.zip", true),
            "rom/mvsc2.zip"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/kof98.zip", "Roms/fbneo/拳皇98.7Z", true),
            "rom/kof98.7z"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/kof98.zip", "Roms/fbneo/拳皇98.zip", true),
            "rom/kof98.zip"
        );
        // Unsafe source stem falls back to placeholder stem while still preserving extension.
        assert_eq!(
            resolve_file_mount_for_source("rom/game.zip", "Roms/fbneo/bad:name.7z", true),
            "rom/game.7z"
        );
        assert_eq!(
            resolve_file_mount_for_source("rom/game.zip", "Roms/fbneo/.hidden.7z", true),
            "rom/game.7z"
        );

        // Fallbacks & safety guards.
        assert_eq!(resolve_file_mount_for_source("rom/game.chd", "noext", false), "rom/game.chd");
        assert_eq!(resolve_file_mount_for_source("rom/game.chd", ".pbp", false), "rom/game.chd");
        assert_eq!(resolve_file_mount_for_source("rom/game", "foo.pbp", false), "rom/game");
        assert_eq!(resolve_file_mount_for_source("", "foo.pbp", false), "");
        assert_eq!(
            resolve_file_mount_for_source("game.json", "manifest.json", true),
            "game.json"
        );

        // Compound `.p8.png` extension preserved in rom-cache filename generation.
        assert_eq!(extract_file_ext_lower("cart/Celeste.P8.PNG").as_deref(), Some(".p8.png"));
        assert_eq!(extract_file_ext_lower(".p8.png"), None);
    }

    #[test]
    fn store_online_install_binding_matches_catalog_title_affinity() {
        let tmp = TempPrefix::new("store-bind-title-affinity");
        let card = tmp.path().join("tf2");
        fs::create_dir_all(card.join("roms/gba")).unwrap();

        // Two GBA ROMs sharing the same BPRE header without sha256:
        // lexicographically `0001.gba` comes first, while `Pokemon FireRed.gba` has title affinity.
        let mut rom = vec![0u8; 256];
        rom[172..176].copy_from_slice(b"BPRE");
        fs::write(card.join("roms/gba/0001.gba"), &rom).unwrap();
        fs::write(card.join("roms/gba/Pokemon FireRed.gba"), &rom).unwrap();

        let vol = VolumeInfo {
            key: "uuid:TF2-AFFINITY".into(),
            label: "TF2".into(),
            mount_root: fs::canonicalize(&card).unwrap(),
        };
        let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
        let cancel = AtomicBool::new(false);
        refresh_volume_file_index(
            tmp.path(),
            &[vol.clone()],
            &mounted,
            None,
            ScanMode::Fast,
            &cancel,
            &mut |_| {},
        )
        .unwrap();

        let manifest = Manifest::parse(
            r#"{
                "schema": 5,
                "kind": "app",
                "runtime": 1,
                "id": "io.gizlet.gba.pokemon-firered",
                "name": "Pokemon FireRed",
                "version": "1.0.0",
                "tier": "lite",
                "target": "aarch64-unknown-linux-gnu",
                "category": "game",
                "platform": "gba",
                "runner": "github.com/gizlet/runtime-rag",
                "entry": "rom/game.gba",
                "assets": [{
                    "name": "rom",
                    "kind": "file",
                    "mount": "rom/game.gba",
                    "download": false,
                    "required": true,
                    "detect": [{
                        "extensions": [".gba"],
                        "checks": [{"offset": 172, "equals": "BPRE"}]
                    }]
                }]
            }"#,
        )
        .unwrap();

        // Path 1: `bind_single_app_from_file_index` (no L2 cache) must pick title-affine ROM.
        let bound = bind_single_app_from_file_index(tmp.path(), &manifest, &mounted).unwrap();
        assert_eq!(bound, 1);
        let b1 = &load_bindings(tmp.path()).apps["io.gizlet.gba.pokemon-firered"]["rom"];
        assert!(
            b1.path.ends_with("Pokemon FireRed.gba"),
            "bind_single_app_from_file_index must prefer title-affine ROM over 0001.gba, got {}",
            b1.path
        );

        // Path 2: `bind_installed_app_from_cache` (with populated L2 cache) must also pick title-affine ROM.
        let _ = update_bindings(tmp.path(), |b| {
            b.apps.clear();
            Ok((true, ()))
        });
        let _ = update_index_and_bindings(tmp.path(), |idx, _| {
            idx.volumes.insert(
                vol.key.clone(),
                VolumeIndex {
                    label: vol.label.clone(),
                    root: vol.mount_root.to_string_lossy().into_owned(),
                    ..VolumeIndex::default()
                },
            );
            Ok((true, false, ()))
        });
        let bound2 = bind_installed_app_from_cache(tmp.path(), &manifest, &mounted).unwrap();
        assert_eq!(bound2, 1);
        let b2 = &load_bindings(tmp.path()).apps["io.gizlet.gba.pokemon-firered"]["rom"];
        assert!(
            b2.path.ends_with("Pokemon FireRed.gba"),
            "bind_installed_app_from_cache must prefer title-affine ROM over 0001.gba, got {}",
            b2.path
        );
    }

    #[test]
    fn try_sync_local_rules_preserves_install_completed_after_earlier_scan() {
        let tmp = TempPrefix::new("try-sync-after-install");
        let library = Library::new(tmp.path().to_path_buf());
        // Simulate App::new() scanning before a concurrent install finishes.
        let earlier_scan = library.scan();
        assert!(earlier_scan.is_empty());

        // Now an install writes a new app with local assets, its rules, and a cached index match.
        let app_id = "io.gizlet.gba.fresh-install";
        let app_dir = library.apps_dir().join(app_id);
        fs::create_dir_all(&app_dir).unwrap();
        let target = crate::apps::device_target();
        let manifest_json = format!(
            r#"{{
                "schema": 5,
                "kind": "app",
                "runtime": 1,
                "id": "{app_id}",
                "name": "Fresh Install",
                "version": "1.0.0",
                "tier": "lite",
                "target": "{target}",
                "entry": "rom/game.gba",
                "assets": [{{
                    "name": "rom",
                    "kind": "file",
                    "mount": "rom/game.gba",
                    "download": false,
                    "required": true,
                    "detect": [{{ "extensions": [".gba"] }}]
                }}]
            }}"#
        );
        fs::write(app_dir.join(crate::apps::MANIFEST), &manifest_json).unwrap();
        let manifest = Manifest::parse(&manifest_json).unwrap();
        upsert_installed_rules_for_package(&library, &manifest, "gizlet.io/test/fresh").unwrap();
        let _ = update_index_and_bindings(tmp.path(), |idx, _| {
            let mut vol = VolumeIndex::default();
            vol.matches.insert(
                app_id.to_string(),
                BTreeMap::from([(
                    "rom".to_string(),
                    vec![IndexMatch {
                        path: "gba/fresh.gba".into(),
                        root: String::new(),
                        zip_entry: None,
                        zip_entry_b64: None,
                        rule_index: 0,
                        hash_verified: false,
                    }],
                )]),
            );
            idx.volumes.insert("uuid:CARD".into(), vol);
            Ok((true, false, ()))
        });

        // Background reconciliation rescans strictly under the locks so the fresh
        // install's rules and cached asset matches are never overwritten or pruned.
        assert!(try_sync_local_rules(&library));
        let rules = load_rules(tmp.path());
        assert!(
            rules.entries.iter().any(|e| e.source == AssetRuleSource::Installed && e.id == app_id),
            "freshly installed app rules must survive try_sync_local_rules"
        );
        let index = load_index(tmp.path());
        assert!(
            index.volumes.get("uuid:CARD").and_then(|v| v.matches.get(app_id)).is_some(),
            "freshly installed app cached matches must not be pruned"
        );
    }
}
