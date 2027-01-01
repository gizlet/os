//! TF1 4-partition Storage V2 layout (`/var/lib/gizlet` ext4 p3 + `/media/tf1` exFAT p4),
//! partition sizing formulas, native `payload.sqfs` packing, and 3→4 in-place migration.

use crate::apps::{self, Kind, Library, Manifest, CHECKSUMS, MANIFEST};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Marker created by `gizlet-mount-data` once TF1 p4 exFAT is dual-mounted.
pub const TF1_READY_MARKER: &str = "/run/gizlet-tf1.ready";
/// Root-private read-write mountpoint for TF1 p4 (inside `0700 root:root` `/run/gizlet/tf1-rw`).
pub const TF1_RW_ROOT: &str = "/run/gizlet/tf1-rw/mnt";
/// Globally visible read-only bind mountpoint for TF1 p4.
pub const TF1_PUBLIC_ROOT: &str = "/media/tf1";
/// Canonical lowercase top-level directories inside TF1 p4 (`GIZLETDATA`).
pub const TF1_APPS_DIR: &str = "apps";

/// Marker written by `gizlet-mount-data` after Stage 4 succeeds so Stage 5 runs once.
pub const STAGE5_MARKER: &str = "/run/gizlet-migrate-v2.stage5";
/// Request file written to FAT16 `GIZLETBOOT` (`p1`) via `gizlet-mount-boot`.
pub const MIGRATE_REQ_FILE: &str = "gizlet-migrate-v2.req";
/// Log file written to FAT16 `GIZLETBOOT` (`p1`) via `gizlet-mount-boot`.
pub const MIGRATE_LOG_FILE: &str = "gizlet-migrate-v2.log";
/// One-time completion summary marker under `<prefix>/device/cache/launcher/` for Launcher toast.
pub const MIGRATE_DONE_FILE: &str = "migrate-v2-done.json";

/// Fixed ext4 UUID of TF1 `p3` preserved across v1 (3-part) and v2 (4-part) cards.
pub const P3_UUID: &str = "cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f";
pub const P3_LABEL_V2: &str = "GIZLETVAR";
pub const P4_LABEL_V2: &str = "GIZLETDATA";

/// Fixed pre-p3 card footprint: 16 MiB raw + 64 MiB p1 + 256 MiB p2.
pub const FIXED_HEAD_MIB: u64 = 336;
/// Minimum required size for the newly created exFAT `p4` user volume.
pub const MIN_P4_MIB: u64 = 512;
/// Minimum battery percentage required when not connected to external power.
pub const MIN_BATTERY_PERCENT: u8 = 50;

/// Canonical top-level directories on TF1 exFAT `GIZLETDATA`.
pub const TF1_APPS_DIR_NAME: &str = "apps";
/// Default user ROM directory seeded once on a fresh TF1 exFAT `GIZLETDATA` partition.
pub const TF1_ROMS_DIR_NAME: &str = "roms";
/// One-time sentinel recorded on `p3` once TF1 `roms/` initial seeding has been evaluated.
pub const TF1_ROMS_SEEDED_REL: &str = "device/settings/tf1-roms-seeded";
/// Guide file seeded inside TF1 `apps/README.md` explaining manual `.gzl` & ROM placement.
pub const TF1_APPS_README_NAME: &str = "README.md";
pub const TF1_APPS_README_CONTENT: &str = include_str!("../assets/tf1-apps-README.md");

/// Returns `true` for system-managed or OS-metadata top-level entries on TF1 exFAT
/// that do not indicate the user has already organized files on the card.
fn is_tf1_system_or_metadata_entry(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case(TF1_APPS_DIR_NAME)
        || name.eq_ignore_ascii_case(gizlet_base::paths::TF1_SHARED_DIR)
        || name.eq_ignore_ascii_case("system volume information")
        || name.eq_ignore_ascii_case("$recycle.bin")
}

/// Seeds `<tf1_rw>/roms` at most once when TF1 Storage V2 is active and has no
/// user-created top-level entries yet. Errors are silently ignored so unprivileged
/// or read-only callers never fail.
pub fn ensure_tf1_roms_dir_once(library: &Library) {
    let Some(tf1) = library.tf1() else { return };
    let sentinel = library.prefix().join(TF1_ROMS_SEEDED_REL);
    let _ = seed_tf1_roms_dir_once(&tf1.rw_root, &sentinel);
}

/// Seeds `<tf1_rw>/roms` at most once for `prefix` when TF1 Storage V2 is active.
///
/// Records `<prefix>/device/settings/tf1-roms-seeded` so a user who deletes or
/// renames `roms/` (or already uses a custom layout like `Games/`) never has an
/// empty `roms/` recreated on future boots or OTA updates.
pub fn ensure_tf1_roms_dir_once_for_prefix(prefix: &Path) -> io::Result<bool> {
    let Some(tf1) = detect_tf1(prefix) else {
        return Ok(false);
    };
    let sentinel = prefix.join(TF1_ROMS_SEEDED_REL);
    seed_tf1_roms_dir_once(&tf1.rw_root, &sentinel)
}

/// Pure implementation of one-time TF1 `roms/` seeding.
/// Returns `Ok(true)` when `roms/` was created, `Ok(false)` when already evaluated
/// or when user-created entries already exist on `tf1_rw_root`.
pub fn seed_tf1_roms_dir_once(tf1_rw_root: &Path, sentinel: &Path) -> io::Result<bool> {
    if sentinel.exists() {
        return Ok(false);
    }
    let mut has_user_entry = false;
    for entry in fs::read_dir(tf1_rw_root)? {
        let entry = entry?;
        let name = entry.file_name();
        if !is_tf1_system_or_metadata_entry(&name.to_string_lossy()) {
            has_user_entry = true;
            break;
        }
    }
    let created = if has_user_entry {
        false
    } else {
        let roms = tf1_rw_root.join(TF1_ROMS_DIR_NAME);
        match fs::create_dir(&roms) {
            Ok(()) => {
                let _ = gizlet_base::sync_dir(tf1_rw_root);
                true
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => false,
            Err(err) => return Err(err),
        }
    };
    if let Some(parent) = sentinel.parent() {
        fs::create_dir_all(parent)?;
    }
    gizlet_base::write_atomic(sentinel, b"")?;
    Ok(created)
}

/// Seeds or refreshes `<tf1_rw>/apps/README.md` if TF1 Storage V2 is active.
/// Other files in `apps/` are never touched; errors are silently ignored so
/// unprivileged or read-only callers never fail.
pub fn ensure_tf1_apps_readme(library: &Library) {
    let Some(tf1) = library.tf1() else { return };
    let _ = sync_tf1_apps_readme_in(&tf1.apps_rw_dir());
}

/// Ensures `GIZLETDATA/apps/` exists and creates or refreshes `apps/README.md`
/// when missing or outdated. Never modifies or removes any other file in `apps/`.
pub fn sync_tf1_apps_readme_for_prefix(prefix: &Path) -> io::Result<bool> {
    let Some(tf1) = detect_tf1(prefix) else {
        return Ok(false);
    };
    sync_tf1_apps_readme_in(&tf1.apps_rw_dir())
}

/// Creates `dir` and writes/updates `dir/README.md` if missing or different from
/// [`TF1_APPS_README_CONTENT`], leaving all other files in `dir` untouched.
/// Returns `Ok(true)` when `README.md` was written, `Ok(false)` when already up to date.
pub fn sync_tf1_apps_readme_in(dir: &Path) -> io::Result<bool> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fs::create_dir_all(dir)?;
    let target = dir.join(TF1_APPS_README_NAME);
    if fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{} is a directory", target.display()),
        ));
    }
    let expected = TF1_APPS_README_CONTENT.as_bytes();
    if fs::read(&target).ok().as_deref() == Some(expected) {
        return Ok(false);
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{TF1_APPS_README_NAME}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(expected)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let _ = gizlet_base::sync_dir(dir);
    Ok(true)
}

/// SquashFS payload image packed for native (non-runner) apps on exFAT TF1.
pub const NATIVE_PAYLOAD_SQFS: &str = "payload.sqfs";

/// Feature token in `p1/features` (or `/usr/lib/gizlet/features/storage-v2`).
pub const STORAGE_V2_FEATURE: &str = "storage-v2";
const STORAGE_V2_FEATURE_FILE: &str = "/usr/lib/gizlet/features/storage-v2";

/// Test/dev env overrides for TF1 mount roots.
pub const ENV_TF1_PUBLIC_ROOT: &str = "GIZLET_TF1_PUBLIC_ROOT";
pub const ENV_TF1_RW_ROOT: &str = "GIZLET_TF1_RW_ROOT";
pub const ENV_TF1_VOLUME_KEY: &str = "GIZLET_TF1_VOLUME_KEY";
pub const ENV_MKSQUASHFS: &str = "GIZLET_MKSQUASHFS";

/// Active TF1 p4 exFAT user volume paths and identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tf1Volume {
    /// Publicly visible mountpoint (`/media/tf1`), mounted read-only globally on Gizlet OS.
    pub public_root: PathBuf,
    /// Root-private read-write mountpoint (`/run/gizlet/tf1-rw/mnt`) used by Launcher/Store/CLI.
    /// In non-split tests this may equal `public_root`.
    pub rw_root: PathBuf,
    /// Stable volume identity (`"uuid:<UUID>"` or `"tf1"`).
    pub volume_key: String,
    /// Human-readable label (`"GIZLETDATA"`).
    pub volume_label: String,
}

impl Tf1Volume {
    /// Creates a [`Tf1Volume`] for tests or explicit wiring where `rw_root` and `public_root`
    /// are provided directly.
    pub fn new(
        public_root: PathBuf,
        rw_root: PathBuf,
        volume_key: impl Into<String>,
        volume_label: impl Into<String>,
    ) -> Self {
        let public_root = std::path::absolute(&public_root).unwrap_or(public_root);
        let rw_root = std::path::absolute(&rw_root).unwrap_or(rw_root);
        Self {
            public_root,
            rw_root,
            volume_key: volume_key.into(),
            volume_label: volume_label.into(),
        }
    }

    pub fn apps_public_dir(&self) -> PathBuf {
        self.public_root.join(TF1_APPS_DIR_NAME)
    }

    pub fn apps_rw_dir(&self) -> PathBuf {
        self.rw_root.join(TF1_APPS_DIR_NAME)
    }

    pub fn shared_public_dir(&self) -> PathBuf {
        self.public_root.join(gizlet_base::paths::TF1_SHARED_DIR)
    }

    pub fn shared_rw_dir(&self) -> PathBuf {
        self.rw_root.join(gizlet_base::paths::TF1_SHARED_DIR)
    }

    /// Protected, root-only writable staging root on TF1 `p4` (`apps/.gizlet-staging/`).
    /// Sits inside the `apps/` subtree (blocked from `fs.external` mutations and skipped by
    /// `local_assets` indexing) while remaining hidden from `Library::scan()` and `recover()`.
    pub fn staging_root(&self) -> PathBuf {
        self.apps_rw_dir().join(".gizlet-staging")
    }

    /// Translates a path under `public_root` into the equivalent path under `rw_root`.
    pub fn to_rw_path(&self, public_path: &Path) -> Option<PathBuf> {
        let rel = public_path.strip_prefix(&self.public_root).ok()?;
        Some(self.rw_root.join(rel))
    }

    /// Translates a path under `rw_root` into the equivalent path under `public_root`.
    pub fn to_public_path(&self, rw_path: &Path) -> Option<PathBuf> {
        let rel = rw_path.strip_prefix(&self.rw_root).ok()?;
        Some(self.public_root.join(rel))
    }
}

/// Returns the deterministic 16-hex-char SHA-256 prefix for `volume_key`, used in
/// `library-vol-<hash>.json` and `icons/<hash>/<app_id>.png`.
pub fn volume_hash_16(volume_key: &str) -> String {
    let digest = Sha256::digest(volume_key.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Detects whether 4-partition TF1 user storage is active for `prefix`.
///
/// Resolution order:
/// 1. Explicit `GIZLET_TF1_PUBLIC_ROOT` env override (with optional `GIZLET_TF1_RW_ROOT`),
///    when set and pointing to an existing directory (used in tests/dev).
/// 2. On Gizlet OS (`feature = "gizlet-os"`), when `prefix` is the system data root
///    (`/var/lib/gizlet` or `/data`) AND `/run/gizlet-tf1.ready` exists AND `/media/tf1`
///    is a directory: returns `/media/tf1` backed by `/run/gizlet/tf1-rw/mnt` (if present).
/// 3. Otherwise returns `None` (3-partition legacy card or isolated desktop/test prefix).
pub fn detect_tf1(prefix: &Path) -> Option<Tf1Volume> {
    if let Some(pub_env) = std::env::var_os(ENV_TF1_PUBLIC_ROOT).filter(|v| !v.is_empty()) {
        let public_root = PathBuf::from(pub_env);
        if public_root.is_dir() {
            let rw_root = std::env::var_os(ENV_TF1_RW_ROOT)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| public_root.clone());
            let volume_key = std::env::var(ENV_TF1_VOLUME_KEY)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("tf1:{}", public_root.display()));
            return Some(Tf1Volume::new(public_root, rw_root, volume_key, P4_LABEL_V2));
        }
    }

    if !gizlet_base::paths::is_system_data_root(prefix) {
        return None;
    }

    let ready = Path::new(TF1_READY_MARKER).exists();
    let public_root = Path::new(TF1_PUBLIC_ROOT);
    if !ready || !public_root.is_dir() {
        return None;
    }

    let rw_root = if Path::new(TF1_RW_ROOT).is_dir() {
        PathBuf::from(TF1_RW_ROOT)
    } else {
        public_root.to_path_buf()
    };

    let (volume_key, volume_label) = probe_tf1_volume_identity(public_root);
    Some(Tf1Volume::new(public_root.to_path_buf(), rw_root, volume_key, volume_label))
}

fn probe_tf1_volume_identity(public_root: &Path) -> (String, String) {
    let mounted = crate::local_assets::MountedVolumes::detect();
    let vol = mounted.volume_for_path(public_root);
    let key = if vol.key.starts_with("uuid:") {
        vol.key
    } else {
        "tf1".to_string()
    };
    let label = if !vol.label.is_empty() && vol.label != "tf1" {
        vol.label
    } else {
        P4_LABEL_V2.to_string()
    };
    (key, label)
}

/// Returns true if `path` is inside the root-private TF1 RW mount tree
/// (`/run/gizlet/tf1-rw` / `/run/gizlet/tf1-rw/mnt`), which must never be exposed
/// as a user-visible volume or asset scan root.
pub(crate) fn is_tf1_private_rw_path(path: &Path) -> bool {
    Path::new(TF1_RW_ROOT)
        .parent()
        .is_some_and(|guard| path.starts_with(guard))
}

/// Returns true if `path` is the internal TF1 exFAT volume root (`/media/tf1` or
/// the configured `GIZLET_TF1_PUBLIC_ROOT`).
pub fn is_tf1_volume_root(path: &Path) -> bool {
    if path == Path::new(TF1_PUBLIC_ROOT) {
        return true;
    }
    if let Some(pub_env) = std::env::var_os(ENV_TF1_PUBLIC_ROOT).filter(|v| !v.is_empty()) {
        let configured = PathBuf::from(pub_env);
        if path == configured {
            return true;
        }
        if let (Ok(a), Ok(b)) = (fs::canonicalize(path), fs::canonicalize(&configured)) {
            if a == b {
                return true;
            }
        }
    }
    false
}

/// Returns true if `top_dir_lower` (lowercase basename at depth 0 of `vol_root`) must be
/// skipped by `local_assets` full-volume file indexing because it is a canonical TF1
/// system-managed directory (`apps/` or `shared/`).
pub fn is_tf1_excluded_asset_dir(vol_root: &Path, vol_label: &str, top_dir_lower: &str) -> bool {
    if !matches!(top_dir_lower, TF1_APPS_DIR_NAME | gizlet_base::paths::TF1_SHARED_DIR) {
        return false;
    }
    is_tf1_volume_root(vol_root) || vol_label.eq_ignore_ascii_case(P4_LABEL_V2)
}

// ── Partition Sizing Formulas ────────────────────────────────────────────────

/// Aligns `mib` upward to the nearest multiple of 256 MiB.
pub fn align_up_256m(mib: u64) -> u64 {
    if mib == 0 {
        return 0;
    }
    mib.div_ceil(256) * 256
}

/// Computes the target `p3` ext4 size in MiB from total TF1 disk capacity in bytes:
/// - `< 10 GiB` → `1536` MiB (1.5 GiB)
/// - `< 24 GiB` → `2048` MiB (2.0 GiB)
/// - `>= 24 GiB` → `4096` MiB (4.0 GiB)
pub fn target_p3_mib(disk_bytes: u64) -> u64 {
    const GIB_10: u64 = 10u64 << 30;
    const GIB_24: u64 = 24u64 << 30;
    if disk_bytes < GIB_10 {
        1536
    } else if disk_bytes < GIB_24 {
        2048
    } else {
        4096
    }
}

/// Calculated partition plan sizes (in MiB) for an in-place 3→4 migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationPlanSizes {
    pub disk_mib: u64,
    pub target_p3_mib: u64,
    pub min_safe_mib: u64,
    pub final_p3_mib: u64,
    pub p4_mib: u64,
}

/// Computes `final_p3_mib` and resulting `p4_mib` for in-place 3→4 migration:
/// ```text
/// min_safe_mib = align_up_256m(max(ext4_used_mib + 1024, resize2fs_P_mib + 512))
/// final_p3_mib = max(target_p3_mib(disk_bytes), min_safe_mib)
/// require(disk_mib - 336 - final_p3_mib >= 512)
/// ```
pub fn calculate_migration_p3_mib(
    disk_bytes: u64,
    ext4_used_mib: u64,
    resize2fs_min_mib: u64,
) -> Result<MigrationPlanSizes, String> {
    let disk_mib = disk_bytes / (1024 * 1024);
    let target = target_p3_mib(disk_bytes);
    let by_used = ext4_used_mib.saturating_add(1024);
    let by_resize = resize2fs_min_mib.saturating_add(512);
    let min_safe_mib = align_up_256m(by_used.max(by_resize));
    let final_p3_mib = target.max(min_safe_mib);
    let needed = FIXED_HEAD_MIB.saturating_add(final_p3_mib);
    if disk_mib < needed || disk_mib - needed < MIN_P4_MIB {
        let remaining = disk_mib.saturating_sub(needed);
        return Err(format!(
            "insufficient space for user partition: need at least {MIN_P4_MIB} MiB free after {final_p3_mib} MiB system partition (only {remaining} MiB left on {disk_mib} MiB card)"
        ));
    }
    let p4_mib = disk_mib - needed;
    Ok(MigrationPlanSizes {
        disk_mib,
        target_p3_mib: target,
        min_safe_mib,
        final_p3_mib,
        p4_mib,
    })
}

/// Formats `gizlet-migrate-v2.req` written to `GIZLETBOOT` (`p1`).
pub fn format_migrate_req(target_p3_mib: u64) -> String {
    format!("version=1\ntarget_p3_mib={target_p3_mib}\nuuid={P3_UUID}\n")
}

// ── Native `payload.sqfs` Packing ────────────────────────────────────────────

/// Returns true when an app package needs native `payload.sqfs` packing on exFAT TF1:
/// any foreground `Kind::App` without a `runner` (Schema 1/2/3-native/4/5-native).
pub fn should_pack_native_payload(manifest: &Manifest) -> bool {
    manifest.kind() == Kind::App && manifest.runner.is_none()
}

/// Resolves the `mksquashfs` binary path (respecting `GIZLET_MKSQUASHFS` override in tests).
fn mksquashfs_bin() -> PathBuf {
    if let Some(custom) = std::env::var_os(ENV_MKSQUASHFS).filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    for candidate in ["/usr/bin/mksquashfs", "/sbin/mksquashfs", "/usr/sbin/mksquashfs"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    PathBuf::from("mksquashfs")
}

/// Packs `src_dir` into a read-only zstd SquashFS image at `dst_sqfs`, preserving
/// executable bits (`0755`) and symlinks while normalizing ownership to root (`-all-root`).
/// Packs `src_dir` into a zstd-compressed, root-owned SquashFS image at `dst_sqfs`.
pub fn pack_native_payload_sqfs(src_dir: &Path, dst_sqfs: &Path) -> Result<(), String> {
    pack_native_payload_sqfs_excluding(src_dir, dst_sqfs, None, None)
}

/// Formats a relative SquashFS pathname for `mksquashfs -pf`, rejecting control characters
/// and quoting so whitespace or backslashes are parsed literally.
fn format_mksquashfs_pseudo_path(rel: &str) -> Result<String, String> {
    if rel.is_empty() || rel.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(format!("invalid path for mksquashfs pseudo-file: {rel:?}"));
    }
    let escaped = rel.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

/// On-device `mksquashfs` tuning for TF1 exFAT native `payload.sqfs` packing:
/// `squashfs-tools` defaults `-comp zstd` to compression level 15 and 25% of physical RAM
/// across all CPU cores, which takes minutes and causes severe memory pressure on 1 GiB
/// ARM64 handhelds during remote and local installs. Level 3 with a 64 MiB cache and 2
/// compressor threads is >15x faster while preserving strong zstd compression and headroom.
const NATIVE_PAYLOAD_ZSTD_LEVEL: &str = "3";
const NATIVE_PAYLOAD_MKSQUASHFS_MEM: &str = "64M";
const NATIVE_PAYLOAD_MKSQUASHFS_PROCESSORS: &str = "2";

/// Builds the argument list passed to `mksquashfs` when packing a native app's `payload.sqfs`.
fn native_payload_mksquashfs_args(
    src_dir: &Path,
    dst_sqfs: &Path,
    exclude_file: Option<&Path>,
    explicit_modes: Option<Option<&Path>>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        src_dir.as_os_str().to_os_string(),
        dst_sqfs.as_os_str().to_os_string(),
        "-comp".into(),
        "zstd".into(),
        "-Xcompression-level".into(),
        NATIVE_PAYLOAD_ZSTD_LEVEL.into(),
        "-mem".into(),
        NATIVE_PAYLOAD_MKSQUASHFS_MEM.into(),
        "-processors".into(),
        NATIVE_PAYLOAD_MKSQUASHFS_PROCESSORS.into(),
        "-noappend".into(),
        "-no-xattrs".into(),
        "-all-root".into(),
        "-no-progress".into(),
    ];
    if let Some(pseudo_file) = explicit_modes {
        args.extend([
            "-root-mode".into(),
            "0755".into(),
            "-action".into(),
            "chmod(0755)@type(d)".into(),
            "-action".into(),
            "chmod(0644)@type(f)".into(),
        ]);
        if let Some(pf) = pseudo_file {
            args.push("-pf".into());
            args.push(pf.as_os_str().to_os_string());
        }
    }
    if let Some(ef) = exclude_file {
        args.push("-ef".into());
        args.push(ef.as_os_str().to_os_string());
    }
    args
}

/// Packs `src_dir` directly into `dst_sqfs` (without copying `src_dir` into a scratch directory),
/// optionally passing an `mksquashfs -ef <exclude_file>` file listing exact relative paths to skip.
/// When `explicit_modes` is `Some(pseudo_file_opt)`, normalizes every directory to `0755` and
/// every regular file to `0644` before applying `pseudo_file_opt` (for files staged directly on
/// exFAT where Unix permission bits are not preserved).
fn pack_native_payload_sqfs_excluding(
    src_dir: &Path,
    dst_sqfs: &Path,
    exclude_file: Option<&Path>,
    explicit_modes: Option<Option<&Path>>,
) -> Result<(), String> {
    if !src_dir.is_dir() {
        return Err(format!("{} is not a directory", src_dir.display()));
    }
    if let Some(parent) = dst_sqfs.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let _ = fs::remove_file(dst_sqfs);
    // Ensure root of SquashFS image is world-readable & traversable (`0755`) for unprivileged apps.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::symlink_metadata(src_dir).is_ok_and(|m| m.permissions().mode() & 0o777 != 0o755) {
            let _ = gizlet_base::users::set_mode(src_dir, 0o755);
        }
    }
    let bin = mksquashfs_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(native_payload_mksquashfs_args(
        src_dir,
        dst_sqfs,
        exclude_file,
        explicit_modes,
    ));
    cmd.stdin(Stdio::null());
    let output = gizlet_base::process::isolate_child(&mut cmd)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "mksquashfs failed ({}){}",
            output.status,
            if stderr.is_empty() { String::new() } else { format!(": {stderr}") }
        ));
    }
    let meta = fs::symlink_metadata(dst_sqfs).map_err(|e| format!("{}: {e}", dst_sqfs.display()))?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(format!("{} is empty after mksquashfs", dst_sqfs.display()));
    }
    let _ = gizlet_base::sync_file(dst_sqfs);
    Ok(())
}

/// Collects the set of lowercase relative paths owned by hosted `.gzla` asset packs
/// (from `<src_dir>/.gizlet/assets/<name>.CHECKSUMS` + `manifest.assets`).
fn collect_hosted_asset_rel_paths(src_dir: &Path, manifest: &Manifest) -> BTreeSet<String> {
    let mut hosted = BTreeSet::new();
    let meta_dir = src_dir.join(".gizlet/assets");
    for asset in &manifest.assets {
        if !asset.download {
            continue;
        }
        let sums_path = meta_dir.join(format!("{}.{CHECKSUMS}", asset.name));
        let Ok(text) = fs::read_to_string(&sums_path) else { continue };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let Some((_, rel)) = line.split_once("  ") else { continue };
            if rel == apps::ASSET_META {
                continue;
            }
            let mounted = if asset.mount.is_empty() {
                rel.to_string()
            } else {
                format!("{}/{rel}", asset.mount)
            };
            hosted.insert(mounted.to_ascii_lowercase());
        }
    }
    hosted
}

/// Walks `cur_src` and collects exact on-disk relative paths matching `skip_top_dirs` or
/// `skip_files_lower` so `mksquashfs -ef` can exclude them directly in place on case-sensitive
/// filesystems without copying the app tree into ext4 scratch space.
fn collect_exclude_paths(
    cur_src: &Path,
    rel_prefix: &str,
    skip_top_dirs: &[&str],
    skip_files_lower: &BTreeSet<String>,
    out: &mut Vec<String>,
) -> io::Result<()> {
    for entry in fs::read_dir(cur_src)? {
        let entry = entry?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else { continue };
        let rel = if rel_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{rel_prefix}/{name}")
        };
        if rel_prefix.is_empty() && skip_top_dirs.iter().any(|&s| s.eq_ignore_ascii_case(name)) {
            if rel.contains('\n') {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "newline in excluded path"));
            }
            out.push(rel);
            continue;
        }
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_dir() {
            collect_exclude_paths(&src_path, &rel, skip_top_dirs, skip_files_lower, out)?;
        } else if meta.file_type().is_file() && skip_files_lower.contains(&rel.to_ascii_lowercase()) {
            if rel.contains('\n') {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "newline in excluded path"));
            }
            out.push(rel);
        }
    }
    Ok(())
}

/// Minimum extra headroom (MiB) required on `p4` beyond the total size of apps, shared data,
/// and user-assets being moved during Stage 5 (for exFAT cluster overhead and SquashFS metadata).
pub const MIGRATE_P4_HEADROOM_MIB: u64 = 128;

/// Estimates total bytes under legacy `p3` that Stage 5 must move onto `p4`
/// (`device/packages/apps/`, `device/shared/`, and `device/user-assets/`).
pub fn estimate_migration_data_bytes(library: &Library) -> u64 {
    apps::disk_size(&library.legacy_apps_dir())
        .saturating_add(apps::disk_size(&library.device_dir().join("shared")))
        .saturating_add(apps::disk_size(&library.user_assets_dir()))
}

/// Verifies that the planned `p4` exFAT volume (`p4_mib`) has enough capacity to hold both the
/// `MIN_P4_MIB` floor and all `migrate_data_bytes` moved during Stage 5 plus headroom.
pub fn check_p4_migration_capacity(p4_mib: u64, migrate_data_bytes: u64) -> Result<(), String> {
    let data_mib = migrate_data_bytes.div_ceil(1024 * 1024);
    let required_mib = MIN_P4_MIB.max(data_mib.saturating_add(MIGRATE_P4_HEADROOM_MIB));
    if p4_mib < required_mib {
        return Err(format!(
            "TF1 user partition would only be {p4_mib} MiB, but migrating {data_mib} MiB of apps and shared data requires at least {required_mib} MiB (free space or back up before upgrading)"
        ));
    }
    Ok(())
}

/// Opens an exclusively created (`O_CREAT | O_EXCL`), collision-free sibling temporary file
/// inside `parent` without ever removing or truncating a pre-existing file (such as a user's
/// `.foo.migtmp`). Uses a compact name so long destination filenames still fit within `NAME_MAX`.
fn create_unique_migtmp(parent: &Path) -> io::Result<(PathBuf, File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    for _ in 0..128 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".gizlet-migtmp-{pid}-{seq}-{nanos:x}"));
        match File::options().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("cannot allocate unique temporary file in {}", parent.display()),
    ))
}

/// Copies a regular file `src` to `dst` atomically via an exclusively created, synced sibling
/// temporary file and rename, verifying copied byte length (no symlink following).
fn copy_regular_verified(src: &Path, dst: &Path) -> io::Result<u64> {
    let mut reader = apps::open_nofollow(src)?;
    let meta = reader.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a regular file", src.display())));
    }
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    fs::create_dir_all(parent)?;
    let (tmp, mut writer) = create_unique_migtmp(parent)?;
    let copy_res = (|| -> io::Result<u64> {
        let written = io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        drop(writer);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                0o755
            } else {
                0o644
            };
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
        }
        let tmp_meta = fs::symlink_metadata(&tmp)?;
        if written != meta.len() || tmp_meta.len() != meta.len() {
            return Err(io::Error::other(format!(
                "size mismatch copying {} -> {} ({} / {} != {})",
                src.display(),
                dst.display(),
                written,
                tmp_meta.len(),
                meta.len()
            )));
        }
        fs::rename(&tmp, dst)?;
        let _ = gizlet_base::sync_dir(parent);
        Ok(meta.len())
    })();
    if copy_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copy_res
}

/// Compares two regular files byte-for-byte without following symlinks.
fn files_equal_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let ma = fs::symlink_metadata(a)?;
    let mb = fs::symlink_metadata(b)?;
    if !ma.file_type().is_file() || !mb.file_type().is_file() || ma.len() != mb.len() {
        return Ok(false);
    }
    let mut fa = File::open(a)?;
    let mut fb = File::open(b)?;
    let mut buf_a = vec![0u8; 64 * 1024];
    let mut buf_b = vec![0u8; 64 * 1024];
    loop {
        let na = fa.read(&mut buf_a)?;
        if na == 0 {
            let nb = fb.read(&mut buf_b[..1])?;
            return Ok(nb == 0);
        }
        let mut read_b = 0;
        while read_b < na {
            let n = fb.read(&mut buf_b[read_b..na])?;
            if n == 0 {
                return Ok(false);
            }
            read_b += n;
        }
        if buf_a[..na] != buf_b[..na] {
            return Ok(false);
        }
    }
}

/// Checks a collection of sibling entry names for case-insensitive collisions (e.g. `Foo.dat`
/// and `foo.dat`) that would silently overwrite each other on exFAT.
pub fn find_case_collision<I, S>(names: I) -> Option<(String, String)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = std::collections::BTreeMap::<String, String>::new();
    for raw in names {
        let name = raw.as_ref();
        let folded = name.to_lowercase();
        if let Some(prev) = seen.insert(folded, name.to_string()) {
            return Some((prev, name.to_string()));
        }
    }
    None
}

/// Recursively copies `src` directory to `dst` for exFAT destinations, verifying every copied
/// regular file's byte length. In-tree symlinks (e.g. `current -> versions/v1`) are dereferenced
/// and materialized onto exFAT; dangling symlinks, escaping symlinks, symlink cycles,
/// case-insensitive filename collisions, and special files are rejected with an error instead of
/// being silently dropped or overwritten.
#[doc(hidden)]
pub fn copy_dir_verified(src: &Path, dst: &Path) -> io::Result<(usize, u64)> {
    let canonical_root = fs::canonicalize(src)?;
    let mut active_dirs = BTreeSet::new();
    active_dirs.insert(canonical_root.clone());
    copy_dir_verified_inner(&canonical_root, src, dst, false, &mut active_dirs)
}

fn copy_dir_verified_inner(
    canonical_root: &Path,
    src: &Path,
    dst: &Path,
    merge_existing: bool,
    active_dirs: &mut BTreeSet<PathBuf>,
) -> io::Result<(usize, u64)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        entries.push((entry.file_name(), entry.path()));
    }
    if let Some((first, second)) = find_case_collision(entries.iter().map(|(n, _)| n.to_string_lossy())) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "case-insensitive filename collision in {} for exFAT: {:?} conflicts with {:?}",
                src.display(),
                second,
                first
            ),
        ));
    }

    fs::create_dir_all(dst)?;
    let mut files = 0usize;
    let mut bytes = 0u64;
    for (name, src_path) in entries {
        let dst_path = dst.join(&name);
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            let target = fs::canonicalize(&src_path).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("cannot migrate dangling symlink {} to exFAT: {e}", src_path.display()),
                )
            })?;
            if !target.starts_with(canonical_root) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "cannot migrate symlink {} -> {} escaping {} to exFAT",
                        src_path.display(),
                        target.display(),
                        canonical_root.display()
                    ),
                ));
            }
            let target_meta = fs::metadata(&target)?;
            if target_meta.file_type().is_dir() {
                if !active_dirs.insert(target.clone()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "cannot migrate symlink cycle {} -> {} to exFAT",
                            src_path.display(),
                            target.display()
                        ),
                    ));
                }
                let res = copy_dir_verified_inner(
                    canonical_root,
                    &target,
                    &dst_path,
                    merge_existing,
                    active_dirs,
                );
                active_dirs.remove(&target);
                let (f, b) = res?;
                files += f;
                bytes = bytes.saturating_add(b);
            } else if target_meta.file_type().is_file() {
                let already_same =
                    merge_existing && files_equal_contents(&target, &dst_path).unwrap_or(false);
                if !already_same {
                    let len = copy_regular_verified(&target, &dst_path)?;
                    files += 1;
                    bytes = bytes.saturating_add(len);
                }
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "unsupported symlink target file type {} -> {} for exFAT",
                        src_path.display(),
                        target.display()
                    ),
                ));
            }
            continue;
        }
        if meta.file_type().is_dir() {
            let canonical_sub = fs::canonicalize(&src_path)?;
            active_dirs.insert(canonical_sub.clone());
            let res = copy_dir_verified_inner(
                canonical_root,
                &src_path,
                &dst_path,
                merge_existing,
                active_dirs,
            );
            active_dirs.remove(&canonical_sub);
            let (f, b) = res?;
            files += f;
            bytes = bytes.saturating_add(b);
        } else if meta.file_type().is_file() {
            let already_same =
                merge_existing && files_equal_contents(&src_path, &dst_path).unwrap_or(false);
            if !already_same {
                let len = copy_regular_verified(&src_path, &dst_path)?;
                files += 1;
                bytes = bytes.saturating_add(len);
            }
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported file type {} for exFAT migration", src_path.display()),
            ));
        }
    }
    let _ = gizlet_base::sync_dir(dst);
    Ok((files, bytes))
}

/// Converts an unpacked native app directory (`src_unpacked`, on ext4 with real Unix modes)
/// into the TF1 exFAT layout inside `dst_tf1_staging`:
/// - `payload.sqfs`: all base executables, libraries, and base data files (zstd, 0755/symlinks preserved)
/// - Root plain files: `manifest.json`, `CHECKSUMS` (if present), `manifest.icon` (if present),
///   optional offline `cover.png`, `screenshots/`, `about/`
/// - `.gizlet/` (hosted `.gzla` `CHECKSUMS`/`DIRS` and any `user-assets/`)
/// - Unpacked hosted `.gzla` files at their declared mount paths (for zero-copy reuse & DLC removal)
fn move_or_copy_regular(src: &Path, dst: &Path, move_in_place: bool) -> io::Result<()> {
    if move_in_place {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::rename(src, dst).is_ok() {
            if let Some(parent) = dst.parent() {
                let _ = gizlet_base::sync_dir(parent);
            }
            return Ok(());
        }
    }
    copy_regular_verified(src, dst).map(|_| ())
}

fn move_or_copy_dir(src: &Path, dst: &Path, move_in_place: bool) -> io::Result<()> {
    if move_in_place && fs::rename(src, dst).is_ok() {
        if let Some(parent) = dst.parent() {
            let _ = gizlet_base::sync_dir(parent);
        }
        return Ok(());
    }
    copy_dir_verified(src, dst).map(|_| ())
}

pub fn stage_native_app_for_tf1(
    src_unpacked: &Path,
    manifest: &Manifest,
    dst_tf1_staging: &Path,
    _work_ext4_parent: &Path,
) -> Result<(), String> {
    stage_native_app_for_tf1_with_modes(src_unpacked, manifest, dst_tf1_staging, None, false)
}

/// Variant of [`stage_native_app_for_tf1`] for packages staged directly on TF1 exFAT:
/// - `explicit_executables`: when `Some`, sets every directory inside `payload.sqfs` to `0755`,
///   every non-listed regular file to `0644`, and every listed (non-excluded) file to `0755`.
/// - `move_plain`: when `true`, renames plain root files, `rootfs`, `.gizlet/`, and hosted `.gzla`
///   files out of the disposable `src_unpacked` directory into `dst_tf1_staging` after
///   `payload.sqfs` is packed (falling back to verified copy across filesystems).
pub fn stage_native_app_for_tf1_with_modes(
    src_unpacked: &Path,
    manifest: &Manifest,
    dst_tf1_staging: &Path,
    explicit_executables: Option<&BTreeSet<String>>,
    move_plain: bool,
) -> Result<(), String> {
    fs::create_dir_all(dst_tf1_staging)
        .map_err(|e| format!("{}: {e}", dst_tf1_staging.display()))?;

    let hosted_files = collect_hosted_asset_rel_paths(src_unpacked, manifest);
    let mut excluded_from_sqfs = hosted_files.clone();
    // Keep declared `rootfs` (a SquashFS image) outside `payload.sqfs` so `rootfs_problem()`
    // and loop-mounting can access `<app_dir>/<rootfs>` directly on TF1 before payload mount.
    let rootfs_rel = manifest
        .rootfs
        .as_deref()
        .map(|r| r.trim_start_matches("./"))
        .filter(|r| !r.is_empty());
    if let Some(rel) = rootfs_rel {
        excluded_from_sqfs.insert(rel.to_ascii_lowercase());
    }

    // 1. Pack `payload.sqfs` directly from `src_unpacked` via `mksquashfs -ef` (excluding
    //    `.gizlet/`, hosted `.gzla` files, and `rootfs`) so Stage 5 needs zero extra ext4
    //    scratch space on `p3` even for multi-gigabyte native apps.
    let mut excludes = Vec::new();
    collect_exclude_paths(src_unpacked, "", &[".gizlet"], &excluded_from_sqfs, &mut excludes)
        .map_err(|e| format!("cannot collect payload exclusions for {}: {e}", manifest.id))?;
    excludes.sort();

    // Ensure entry executable has 0755 inside the SquashFS image.
    #[cfg(unix)]
    if !manifest.entry.is_empty() {
        use std::os::unix::fs::PermissionsExt;
        let entry = src_unpacked.join(&manifest.entry);
        if fs::symlink_metadata(&entry)
            .is_ok_and(|m| m.file_type().is_file() && m.permissions().mode() & 0o111 == 0)
        {
            let _ = gizlet_base::users::set_mode(&entry, 0o755);
        }
    }

    let exclude_file = dst_tf1_staging.join(format!(".sqfs-exclude-{}", std::process::id()));
    let pseudo_file = dst_tf1_staging.join(format!(".sqfs-pseudo-{}", std::process::id()));
    let _ = fs::remove_file(&exclude_file);
    let _ = fs::remove_file(&pseudo_file);
    let pack_res = (|| -> Result<(), String> {
        let ef_arg = if excludes.is_empty() {
            None
        } else {
            let body = format!("{}\n", excludes.join("\n"));
            fs::write(&exclude_file, body.as_bytes())
                .map_err(|e| format!("{}: {e}", exclude_file.display()))?;
            Some(exclude_file.as_path())
        };
        let explicit_modes = match explicit_executables {
            None => None,
            Some(execs) => {
                let mut lines = Vec::new();
                for rel in execs {
                    let trimmed = rel.trim_start_matches("./");
                    if trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case(".gizlet")
                        || trimmed.to_ascii_lowercase().starts_with(".gizlet/")
                        || excluded_from_sqfs.contains(&trimmed.to_ascii_lowercase())
                    {
                        continue;
                    }
                    if fs::symlink_metadata(src_unpacked.join(trimmed))
                        .is_ok_and(|m| m.file_type().is_file())
                    {
                        let quoted = format_mksquashfs_pseudo_path(trimmed)?;
                        lines.push(format!("{quoted} m 0755 0 0"));
                    }
                }
                if lines.is_empty() {
                    Some(None)
                } else {
                    let body = format!("{}\n", lines.join("\n"));
                    fs::write(&pseudo_file, body.as_bytes())
                        .map_err(|e| format!("{}: {e}", pseudo_file.display()))?;
                    Some(Some(pseudo_file.as_path()))
                }
            }
        };
        pack_native_payload_sqfs_excluding(
            src_unpacked,
            &dst_tf1_staging.join(NATIVE_PAYLOAD_SQFS),
            ef_arg,
            explicit_modes,
        )
    })();
    let _ = fs::remove_file(&exclude_file);
    let _ = fs::remove_file(&pseudo_file);
    pack_res?;

    // 2. Copy (or move from disposable TF1 staging) root metadata & offline presentation files.
    move_or_copy_regular(
        &src_unpacked.join(MANIFEST),
        &dst_tf1_staging.join(MANIFEST),
        move_plain,
    )
    .map_err(|e| format!("cannot copy {MANIFEST}: {e}"))?;

    let checksums_src = src_unpacked.join(CHECKSUMS);
    if fs::symlink_metadata(&checksums_src).is_ok_and(|m| m.file_type().is_file()) {
        move_or_copy_regular(&checksums_src, &dst_tf1_staging.join(CHECKSUMS), move_plain)
            .map_err(|e| format!("cannot copy {CHECKSUMS}: {e}"))?;
    }

    if let Some(icon_rel) = manifest.icon.as_deref() {
        let icon_src = src_unpacked.join(icon_rel);
        if fs::symlink_metadata(&icon_src).is_ok_and(|m| m.file_type().is_file()) {
            move_or_copy_regular(&icon_src, &dst_tf1_staging.join(icon_rel), move_plain)
                .map_err(|e| format!("cannot copy icon {icon_rel}: {e}"))?;
        }
    }

    if let Some(rel) = rootfs_rel {
        let rootfs_src = src_unpacked.join(rel);
        if fs::symlink_metadata(&rootfs_src).is_ok_and(|m| m.file_type().is_file()) {
            let rootfs_dst = dst_tf1_staging.join(rel);
            move_or_copy_regular(&rootfs_src, &rootfs_dst, move_plain)
                .map_err(|e| format!("cannot copy rootfs {rel}: {e}"))?;
        }
    }

    // Optional offline detail assets (`cover.png`, `screenshots/`, `about/`).
    let cover_src = src_unpacked.join("cover.png");
    if fs::symlink_metadata(&cover_src).is_ok_and(|m| m.file_type().is_file()) {
        let _ = move_or_copy_regular(&cover_src, &dst_tf1_staging.join("cover.png"), move_plain);
    }
    for opt_dir in ["screenshots", "about"] {
        let dir_src = src_unpacked.join(opt_dir);
        if fs::symlink_metadata(&dir_src).is_ok_and(|m| m.file_type().is_dir()) {
            let _ = move_or_copy_dir(&dir_src, &dst_tf1_staging.join(opt_dir), move_plain);
        }
    }

    // 3. Copy/move `.gizlet/` metadata and unpacked hosted `.gzla` files so asset reuse & DLC removal work identically.
    let hosted_sums_dir = if !hosted_files.is_empty() {
        Some(dst_tf1_staging.join(".gizlet/assets"))
    } else {
        None
    };
    let gizlet_src = src_unpacked.join(".gizlet");
    if fs::symlink_metadata(&gizlet_src).is_ok_and(|m| m.file_type().is_dir()) {
        move_or_copy_dir(&gizlet_src, &dst_tf1_staging.join(".gizlet"), move_plain)
            .map_err(|e| format!("cannot copy .gizlet metadata: {e}"))?;
    }

    if let Some(meta_dir) = hosted_sums_dir {
        for asset in &manifest.assets {
            if !asset.download {
                continue;
            }
            let sums_path = meta_dir.join(format!("{}.{CHECKSUMS}", asset.name));
            let Ok(text) = fs::read_to_string(&sums_path) else { continue };
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let Some((_, rel)) = line.split_once("  ") else { continue };
                if rel == apps::ASSET_META {
                    continue;
                }
                let mounted = if asset.mount.is_empty() {
                    rel.to_string()
                } else {
                    format!("{}/{rel}", asset.mount)
                };
                let src_file = src_unpacked.join(&mounted);
                if fs::symlink_metadata(&src_file).is_ok_and(|m| m.file_type().is_file()) {
                    move_or_copy_regular(&src_file, &dst_tf1_staging.join(&mounted), move_plain)
                        .map_err(|e| format!("cannot copy hosted asset {mounted}: {e}"))?;
                }
            }
            let dirs_path = meta_dir.join(format!("{}.DIRS", asset.name));
            if let Ok(dirs_text) = fs::read_to_string(&dirs_path) {
                for dir_rel in dirs_text.lines().filter(|l| !l.trim().is_empty()) {
                    let mounted = if asset.mount.is_empty() {
                        dir_rel.to_string()
                    } else {
                        format!("{}/{dir_rel}", asset.mount)
                    };
                    let _ = fs::create_dir_all(dst_tf1_staging.join(&mounted));
                }
            }
        }
    }

    let _ = gizlet_base::sync_dir(dst_tf1_staging);
    Ok(())
}

/// Returns true if an installed native app on TF1 also carries unpacked hosted `.gzla`
/// assets or `.gizlet/user-assets/` alongside `payload.sqfs` and therefore needs a
/// unified read-only OverlayFS view (`payload.sqfs` + `app_dir`).
pub fn native_app_needs_overlay(app_dir: &Path) -> bool {
    let assets_meta = app_dir.join(".gizlet/assets");
    if let Ok(rd) = fs::read_dir(&assets_meta) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(&format!(".{CHECKSUMS}")) {
                return true;
            }
        }
    }
    let user_assets = app_dir.join(".gizlet/user-assets");
    if let Ok(mut rd) = fs::read_dir(&user_assets) {
        if rd.next().is_some() {
            return true;
        }
    }
    false
}

// ── Storage Status & 3→4 In-Place Migration ──────────────────────────────────

/// Detected TF1 partition layout version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageLayout {
    V1ThreePart,
    V2FourPart,
}

impl StorageLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1ThreePart => "v1_3part",
            Self::V2FourPart => "v2_4part",
        }
    }
}

/// Complete TF1 storage status reported by `gizlet system storage status` and Settings UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageStatus {
    pub layout: StorageLayout,
    pub storage_v2_base: bool,
    pub prefix: String,
    pub disk_bytes: Option<u64>,
    pub p3_total_bytes: Option<u64>,
    pub p3_used_bytes: Option<u64>,
    pub p3_free_bytes: Option<u64>,
    pub p4_mounted: bool,
    pub p4_mount: Option<String>,
    pub p4_total_bytes: Option<u64>,
    pub p4_used_bytes: Option<u64>,
    pub p4_free_bytes: Option<u64>,
    pub migration_pending: bool,
    pub stage5_pending: bool,
    pub eligible_for_migration: bool,
    pub ineligible_reason: Option<String>,
    pub estimated_p3_mib: Option<u64>,
    pub estimated_p4_mib: Option<u64>,
    pub battery_percent: Option<u8>,
    pub external_power: Option<bool>,
    pub power_ok: bool,
    pub apps_count: usize,
    pub shared_bytes: u64,
}

impl StorageStatus {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("layout: {}\n", self.layout.as_str()));
        out.push_str(&format!("storage-v2 base: {}\n", if self.storage_v2_base { "yes" } else { "no" }));
        out.push_str(&format!("system state (p3): {}\n", self.prefix));
        if let (Some(used), Some(total), Some(free)) = (self.p3_used_bytes, self.p3_total_bytes, self.p3_free_bytes) {
            out.push_str(&format!(
                "  p3 size: {} MiB total, {} MiB used, {} MiB free\n",
                total / (1024 * 1024),
                used / (1024 * 1024),
                free / (1024 * 1024)
            ));
        }
        if self.p4_mounted {
            out.push_str(&format!(
                "user volume (p4): {}\n",
                self.p4_mount.as_deref().unwrap_or(TF1_PUBLIC_ROOT)
            ));
            if let (Some(used), Some(total), Some(free)) = (self.p4_used_bytes, self.p4_total_bytes, self.p4_free_bytes) {
                out.push_str(&format!(
                    "  p4 size: {} MiB total, {} MiB used, {} MiB free\n",
                    total / (1024 * 1024),
                    used / (1024 * 1024),
                    free / (1024 * 1024)
                ));
            }
        } else {
            out.push_str("user volume (p4): not present (3-partition card)\n");
        }
        if let Some(disk) = self.disk_bytes {
            out.push_str(&format!("card total: {} MiB\n", disk / (1024 * 1024)));
        }
        out.push_str(&format!("installed apps: {}\n", self.apps_count));
        out.push_str(&format!("shared downloads: {} MiB\n", self.shared_bytes / (1024 * 1024)));
        if self.layout == StorageLayout::V1ThreePart {
            out.push_str(&format!(
                "migration eligible: {}\n",
                if self.eligible_for_migration { "yes" } else { "no" }
            ));
            if let (Some(p3), Some(p4)) = (self.estimated_p3_mib, self.estimated_p4_mib) {
                out.push_str(&format!("estimated after upgrade: p3 = {p3} MiB (ext4), p4 = {p4} MiB (exFAT)\n"));
            }
            if let Some(reason) = &self.ineligible_reason {
                out.push_str(&format!("migration note: {reason}\n"));
            }
            if let Some(pct) = self.battery_percent {
                let chg = if self.external_power.unwrap_or(false) { "charging" } else { "battery" };
                out.push_str(&format!("power: {pct}% ({chg}, gate {})\n", if self.power_ok { "ok" } else { "blocked" }));
            }
        }
        if self.migration_pending {
            out.push_str("migration request: pending reboot\n");
        }
        if self.stage5_pending {
            out.push_str("stage 5 data migration: pending\n");
        }
        out
    }
}

/// Checks whether the base OS image supports Storage V2 (`exfatprogs` + `storage-v2` feature).
pub fn has_storage_v2_base() -> bool {
    if Path::new(STORAGE_V2_FEATURE_FILE).is_file() {
        return true;
    }
    if Path::new(TF1_READY_MARKER).exists() {
        return true;
    }
    // Check `p1/features` if bootfs is accessible, or check `mkfs.exfat` + `/data` symlink to `/var/lib/gizlet`.
    let has_mkfs_exfat = Path::new("/usr/sbin/mkfs.exfat").is_file() || Path::new("/sbin/mkfs.exfat").is_file();
    let data_is_symlink = fs::read_link(gizlet_base::paths::LEGACY_DATA_ROOT)
        .ok()
        .is_some_and(|t| t == Path::new(gizlet_base::paths::DATA_ROOT));
    if has_mkfs_exfat && data_is_symlink {
        return true;
    }
    #[cfg(all(target_os = "linux", unix))]
    if gizlet_base::bootfs::should_mount_bootfs() {
        if let Ok(guard) = gizlet_base::bootfs::BootfsMountGuard::mount("ro") {
            if let Ok(text) = fs::read_to_string(guard.path().join("features")) {
                if text.split_whitespace().any(|tok| tok == STORAGE_V2_FEATURE) {
                    return true;
                }
            }
        }
    }
    false
}

/// Reads statvfs `(total, used, available)` in bytes for `path`.
#[cfg(unix)]
pub fn statvfs_bytes(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::fd::AsRawFd;
    let file = File::open(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(file.as_raw_fd(), &mut st) } != 0 {
        return None;
    }
    let frsize = st.f_frsize as u64;
    let total = (st.f_blocks as u64).checked_mul(frsize)?;
    let free = (st.f_bfree as u64).checked_mul(frsize)?;
    let avail = (st.f_bavail as u64).min(st.f_bfree as u64).checked_mul(frsize)?;
    Some((total, total.saturating_sub(free), avail))
}

#[cfg(not(unix))]
pub fn statvfs_bytes(_path: &Path) -> Option<(u64, u64, u64)> {
    None
}

/// Finds the Linux block device for TF1 `p3` (by UUID or mountinfo) and its parent whole disk.
#[cfg(target_os = "linux")]
pub fn detect_tf1_block_devices(prefix: &Path) -> Option<(PathBuf, PathBuf)> {
    // 1. Try canonical `/dev/disk/by-uuid/<P3_UUID>`.
    let by_uuid = Path::new("/dev/disk/by-uuid").join(P3_UUID);
    let p3_dev = fs::canonicalize(&by_uuid).ok().or_else(|| {
        // 2. Fallback: find mount source for `prefix` in `/proc/self/mountinfo`.
        let text = fs::read_to_string("/proc/self/mountinfo").ok()?;
        let target_str = prefix.to_string_lossy();
        for line in text.lines() {
            let (left, right) = line.split_once(" - ")?;
            let mp = left.split_whitespace().nth(4)?;
            let src = right.split_whitespace().nth(1)?;
            if (mp == target_str || mp == gizlet_base::paths::DATA_ROOT || mp == gizlet_base::paths::LEGACY_DATA_ROOT) && src.starts_with("/dev/") {
                return Some(fs::canonicalize(src).unwrap_or_else(|_| PathBuf::from(src)));
            }
        }
        None
    })?;
    let parent_dev = {
        let name = p3_dev.file_name()?.to_str()?;
        let parent_name = parent_block_name(name)?;
        PathBuf::from("/dev").join(parent_name)
    };
    Some((p3_dev, parent_dev))
}

#[cfg(not(target_os = "linux"))]
pub fn detect_tf1_block_devices(_prefix: &Path) -> Option<(PathBuf, PathBuf)> {
    None
}

/// Strips partition suffix (`mmcblk0p3` -> `mmcblk0`, `nvme0n1p3` -> `nvme0n1`, `sda3` -> `sda`, `vda3` -> `vda`).
pub fn parent_block_name(part_name: &str) -> Option<&str> {
    if let Some((base, suffix)) = part_name.rsplit_once('p') {
        if !base.is_empty()
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
            && base.as_bytes().last().is_some_and(u8::is_ascii_digit)
        {
            return Some(base);
        }
    }
    if part_name.starts_with("mmcblk")
        || part_name.starts_with("nvme")
        || part_name.starts_with("loop")
    {
        return None;
    }
    let trimmed = part_name.trim_end_matches(|c: char| c.is_ascii_digit());
    if !trimmed.is_empty() && trimmed.len() < part_name.len() {
        Some(trimmed)
    } else {
        None
    }
}

/// Reads total size in bytes of block device `disk_dev` from `/sys/block/<name>/size`.
#[cfg(target_os = "linux")]
pub fn block_device_bytes(disk_dev: &Path) -> Option<u64> {
    let name = disk_dev.file_name()?.to_str()?;
    let sectors: u64 = fs::read_to_string(format!("/sys/block/{name}/size"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    sectors.checked_mul(512)
}

#[cfg(not(target_os = "linux"))]
pub fn block_device_bytes(_disk_dev: &Path) -> Option<u64> {
    None
}

/// Queries `resize2fs -P <p3_dev>` and converts its minimum 4 KiB block count to MiB (rounded up).
#[cfg(target_os = "linux")]
pub fn query_resize2fs_min_mib(p3_dev: &Path) -> Option<u64> {
    let mut cmd = Command::new("resize2fs");
    cmd.args(["-P"]).arg(p3_dev).stdin(Stdio::null());
    let output = gizlet_base::process::isolate_child(&mut cmd).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let blocks = parse_resize2fs_p_blocks(&stdout)?;
    // Gizlet OS ext4 p3 uses 4096-byte blocks (256 blocks = 1 MiB).
    let block_size = query_ext4_block_size(p3_dev).unwrap_or(4096);
    let bytes = blocks.checked_mul(block_size)?;
    Some(bytes.div_ceil(1024 * 1024))
}

#[cfg(target_os = "linux")]
fn query_ext4_block_size(p3_dev: &Path) -> Option<u64> {
    let mut cmd = Command::new("dumpe2fs");
    cmd.args(["-h"]).arg(p3_dev).stdin(Stdio::null());
    let out = gizlet_base::process::isolate_child(&mut cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Block size:") {
            if let Ok(sz) = rest.trim().parse::<u64>() {
                if sz >= 1024 {
                    return Some(sz);
                }
            }
        }
    }
    None
}

/// Parses `Estimated minimum size of the filesystem: <blocks>` from `resize2fs -P` output.
pub fn parse_resize2fs_p_blocks(output: &str) -> Option<u64> {
    for line in output.lines() {
        if let Some((_, rhs)) = line.rsplit_once(':') {
            let trimmed = rhs.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = trimmed.parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Probes live TF1 storage status for `library`.
pub fn probe_storage_status(library: &Library) -> StorageStatus {
    let tf1 = library.tf1().cloned();
    let p3_space = statvfs_bytes(library.prefix());
    let p4_space = tf1.as_ref().and_then(|v| statvfs_bytes(&v.public_root));
    let blocks = detect_tf1_block_devices(library.prefix());
    let disk_bytes = blocks
        .as_ref()
        .and_then(|(_, disk)| block_device_bytes(disk))
        .or_else(|| {
            // Fallback estimate from mounted partition sizes when sysfs isn't present.
            match (p3_space, p4_space) {
                (Some((p3, _, _)), Some((p4, _, _))) => Some(p3 + p4 + FIXED_HEAD_MIB * 1024 * 1024),
                (Some((p3, _, _)), None) => Some(p3 + FIXED_HEAD_MIB * 1024 * 1024),
                _ => None,
            }
        });
    let battery = gizlet_base::machine::battery_level(Path::new("/sys/class/power_supply"));
    let storage_v2_base = has_storage_v2_base();
    let stage5_pending = Path::new(STAGE5_MARKER).exists();
    let migration_pending = if tf1.is_none() || stage5_pending {
        probe_bootfs_req_exists()
    } else {
        false
    };
    #[cfg(target_os = "linux")]
    let resize2fs_min_mib = if tf1.is_none() && storage_v2_base {
        blocks
            .as_ref()
            .and_then(|(p3, _)| query_resize2fs_min_mib(p3))
            .unwrap_or(0)
    } else {
        0
    };
    #[cfg(not(target_os = "linux"))]
    let resize2fs_min_mib = 0;
    let apps_count = library.scan().len();
    let shared_bytes = crate::apps::disk_size(&library.shared_root_rw());
    let migrate_data_bytes = if tf1.is_none() {
        estimate_migration_data_bytes(library)
    } else {
        0
    };

    build_storage_status(StorageProbeInputs {
        prefix: library.prefix().to_path_buf(),
        tf1,
        storage_v2_base,
        disk_bytes,
        p3_space,
        p4_space,
        resize2fs_min_mib,
        battery,
        migration_pending,
        stage5_pending,
        apps_count,
        shared_bytes,
        migrate_data_bytes,
    })
}

fn probe_bootfs_req_exists() -> bool {
    #[cfg(all(target_os = "linux", unix))]
    if gizlet_base::bootfs::should_mount_bootfs() {
        if let Ok(guard) = gizlet_base::bootfs::BootfsMountGuard::mount("ro") {
            return guard.path().join(MIGRATE_REQ_FILE).is_file();
        }
    }
    false
}

/// Inputs to [`build_storage_status`] so all eligibility and sizing logic is purely testable.
#[derive(Clone, Debug)]
pub struct StorageProbeInputs {
    pub prefix: PathBuf,
    pub tf1: Option<Tf1Volume>,
    pub storage_v2_base: bool,
    pub disk_bytes: Option<u64>,
    pub p3_space: Option<(u64, u64, u64)>,
    pub p4_space: Option<(u64, u64, u64)>,
    pub resize2fs_min_mib: u64,
    pub battery: Option<gizlet_base::machine::BatteryLevel>,
    pub migration_pending: bool,
    pub stage5_pending: bool,
    pub apps_count: usize,
    pub shared_bytes: u64,
    pub migrate_data_bytes: u64,
}

/// Computes a [`StorageStatus`] from probed or mocked [`StorageProbeInputs`].
pub fn build_storage_status(input: StorageProbeInputs) -> StorageStatus {
    let layout = if input.tf1.is_some() {
        StorageLayout::V2FourPart
    } else {
        StorageLayout::V1ThreePart
    };
    let (p3_total_bytes, p3_used_bytes, p3_free_bytes) = match input.p3_space {
        Some((t, u, f)) => (Some(t), Some(u), Some(f)),
        None => (None, None, None),
    };
    let (p4_total_bytes, p4_used_bytes, p4_free_bytes) = match input.p4_space {
        Some((t, u, f)) => (Some(t), Some(u), Some(f)),
        None => (None, None, None),
    };
    let battery_percent = input.battery.map(|b| b.percent);
    let external_power = input.battery.map(|b| b.charging);
    let power_ok = input
        .battery
        .map_or(true, |b| b.charging || b.percent >= MIN_BATTERY_PERCENT);

    let mut estimated_p3_mib = None;
    let mut estimated_p4_mib = None;
    let mut eligible_for_migration = false;
    let mut ineligible_reason = None;

    if layout == StorageLayout::V1ThreePart {
        if !input.storage_v2_base {
            ineligible_reason = Some("base OS image does not support storage-v2; update system first".into());
        } else if let (Some(disk_bytes), Some(used_bytes)) = (input.disk_bytes, p3_used_bytes) {
            let ext4_used_mib = used_bytes.div_ceil(1024 * 1024);
            match calculate_migration_p3_mib(disk_bytes, ext4_used_mib, input.resize2fs_min_mib) {
                Ok(plan) => {
                    estimated_p3_mib = Some(plan.final_p3_mib);
                    estimated_p4_mib = Some(plan.p4_mib);
                    if let Err(msg) = check_p4_migration_capacity(plan.p4_mib, input.migrate_data_bytes) {
                        ineligible_reason = Some(msg);
                    } else if !power_ok {
                        ineligible_reason = Some(format!(
                            "battery must be at least {MIN_BATTERY_PERCENT}% or connected to external power"
                        ));
                    } else {
                        eligible_for_migration = true;
                    }
                }
                Err(msg) => {
                    ineligible_reason = Some(msg);
                }
            }
        } else {
            ineligible_reason = Some("cannot determine TF1 disk or data partition capacity".into());
        }
    }

    StorageStatus {
        layout,
        storage_v2_base: input.storage_v2_base,
        prefix: input.prefix.to_string_lossy().into_owned(),
        disk_bytes: input.disk_bytes,
        p3_total_bytes,
        p3_used_bytes,
        p3_free_bytes,
        p4_mounted: input.tf1.is_some(),
        p4_mount: input.tf1.map(|v| v.public_root.to_string_lossy().into_owned()),
        p4_total_bytes,
        p4_used_bytes,
        p4_free_bytes,
        migration_pending: input.migration_pending,
        stage5_pending: input.stage5_pending,
        eligible_for_migration,
        ineligible_reason,
        estimated_p3_mib,
        estimated_p4_mib,
        battery_percent,
        external_power,
        power_ok,
        apps_count: input.apps_count,
        shared_bytes: input.shared_bytes,
    }
}

/// Removes rebuildable caches (`store/downloads/`, `rom-cache/`, `cache/apps/`)
/// before measuring ext4 used space for 3→4 migration. Returns bytes freed.
pub fn clean_rebuildable_caches(prefix: &Path) -> u64 {
    let device = prefix.join("device");
    let targets = [
        device.join("store/downloads"),
        device.join("rom-cache"),
        device.join("cache/apps"),
    ];
    let mut freed = 0u64;
    for dir in targets {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let size = match fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_dir() => apps::disk_size(&path),
                Ok(m) if m.file_type().is_file() => m.len(),
                _ => 0,
            };
            let removed = match fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path),
                Err(e) => Err(e),
            };
            if removed.is_ok() {
                freed = freed.saturating_add(size);
            }
        }
        let _ = gizlet_base::sync_dir(&dir);
    }
    freed
}

/// Options for [`request_migrate_v2`].
#[derive(Clone, Debug, Default)]
pub struct MigrateRequestOpts {
    pub yes: bool,
    pub no_reboot: bool,
    /// Optional explicit bootfs mount directory (tests).
    pub bootfs_dir_override: Option<PathBuf>,
    /// Optional explicit overrides for hardware probes (tests).
    pub disk_bytes_override: Option<u64>,
    pub ext4_used_mib_override: Option<u64>,
    pub resize2fs_min_mib_override: Option<u64>,
    pub battery_override: Option<Option<gizlet_base::machine::BatteryLevel>>,
    pub force_v2_base: Option<bool>,
    pub migrate_data_bytes_override: Option<u64>,
}

/// Outcome of [`request_migrate_v2`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateRequestResult {
    pub freed_cache_bytes: u64,
    pub plan: MigrationPlanSizes,
    pub req_path: String,
    pub reboot_triggered: bool,
}

/// Stage 2: cleans rebuildable caches, checks 3-partition layout + power + free space gates,
/// writes `gizlet-migrate-v2.req` to `p1` via `gizlet-mount-boot`, and triggers reboot
/// (unless `opts.no_reboot` is true).
pub fn request_migrate_v2(
    library: &Library,
    opts: MigrateRequestOpts,
) -> Result<MigrateRequestResult, String> {
    if library.tf1().is_some() {
        return Err("TF1 is already using the 4-partition storage-v2 layout".into());
    }
    let has_base = opts.force_v2_base.unwrap_or_else(has_storage_v2_base);
    if !has_base {
        return Err("this card's base OS does not support storage-v2; update the system first".into());
    }
    if !opts.yes {
        return Err("refusing to schedule partition migration without --yes".into());
    }

    // Power gate (mandatory whenever a battery gauge exists).
    let battery = opts
        .battery_override
        .unwrap_or_else(|| gizlet_base::machine::battery_level(Path::new("/sys/class/power_supply")));
    if let Some(level) = battery {
        if !level.charging && level.percent < MIN_BATTERY_PERCENT {
            return Err(format!(
                "battery is at {}% (discharging); connect external power or charge to at least {MIN_BATTERY_PERCENT}% before upgrading",
                level.percent
            ));
        }
    }

    // 1. Clean rebuildable caches BEFORE measuring ext4 usage.
    let freed_cache_bytes = clean_rebuildable_caches(library.prefix());

    // 2. Measure card total, ext4 used, and optional resize2fs -P minimum.
    let blocks = detect_tf1_block_devices(library.prefix());
    let disk_bytes = opts
        .disk_bytes_override
        .or_else(|| blocks.as_ref().and_then(|(_, d)| block_device_bytes(d)))
        .ok_or_else(|| "cannot determine TF1 card size".to_string())?;
    let ext4_used_mib = opts
        .ext4_used_mib_override
        .or_else(|| statvfs_bytes(library.prefix()).map(|(_, used, _)| used.div_ceil(1024 * 1024)))
        .ok_or_else(|| "cannot determine current system partition usage".to_string())?;
    let resize2fs_min_mib = opts.resize2fs_min_mib_override.unwrap_or_else(|| {
        #[cfg(target_os = "linux")]
        {
            blocks
                .as_ref()
                .and_then(|(p3, _)| query_resize2fs_min_mib(p3))
                .unwrap_or(0)
        }
        #[cfg(not(target_os = "linux"))]
        {
            0
        }
    });

    let plan = calculate_migration_p3_mib(disk_bytes, ext4_used_mib, resize2fs_min_mib)?;
    let migrate_data_bytes = opts
        .migrate_data_bytes_override
        .unwrap_or_else(|| estimate_migration_data_bytes(library));
    check_p4_migration_capacity(plan.p4_mib, migrate_data_bytes)?;
    let req_body = format_migrate_req(plan.final_p3_mib);

    // 3. Write `gizlet-migrate-v2.req` to `p1` via `BootfsMountGuard` (or test override dir).
    let req_path = if let Some(boot_dir) = &opts.bootfs_dir_override {
        let p = boot_dir.join(MIGRATE_REQ_FILE);
        gizlet_base::write_atomic(&p, req_body.as_bytes()).map_err(|e| format!("{}: {e}", p.display()))?;
        p.to_string_lossy().into_owned()
    } else {
        #[cfg(all(target_os = "linux", unix))]
        {
            if !gizlet_base::bootfs::should_mount_bootfs() {
                return Err("cannot mount GIZLETBOOT: requires root on Gizlet OS with gizlet-mount-boot".into());
            }
            let guard = gizlet_base::bootfs::BootfsMountGuard::mount("rw")
                .map_err(|e| format!("cannot mount GIZLETBOOT rw: {e}"))?;
            let p = guard.path().join(MIGRATE_REQ_FILE);
            gizlet_base::write_atomic(&p, req_body.as_bytes())
                .map_err(|e| format!("{}: {e}", p.display()))?;
            let shown = p.to_string_lossy().into_owned();
            // Dropping `guard` runs `sync -f` and immediately `umount`s p1.
            drop(guard);
            shown
        }
        #[cfg(not(all(target_os = "linux", unix)))]
        {
            return Err("cannot write boot partition migration request outside Gizlet OS".into());
        }
    };

    // 4. Trigger reboot unless `--no-reboot`.
    let reboot_triggered = if opts.no_reboot {
        false
    } else {
        gizlet_base::profiles::restart()?;
        true
    };

    Ok(MigrateRequestResult {
        freed_cache_bytes,
        plan,
        req_path,
        reboot_triggered,
    })
}

/// Options for [`finish_migrate_v2`] (Stage 5 & Stage 6).
#[derive(Clone, Debug, Default)]
pub struct FinishMigrateOpts {
    /// Optional explicit bootfs directory (tests).
    pub bootfs_dir_override: Option<PathBuf>,
    /// Optional explicit stage5 marker path (tests).
    pub stage5_marker_override: Option<PathBuf>,
}

/// Summary of Stage 5 & Stage 6 migration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateSummary {
    pub migrated_apps: usize,
    pub skipped_already_migrated_apps: usize,
    pub migrated_shared: usize,
    pub migrated_user_assets: usize,
    pub elapsed_ms: u64,
    pub completed_at: u64,
}

/// Stage 5 & Stage 6: idempotently migrates p3 `device/packages/apps/`, `device/shared/`,
/// and `device/user-assets/` to TF1 p4 (`apps/`, `shared/`, `apps/<id>/.gizlet/user-assets/`),
/// cleans up `gizlet-migrate-v2.req` and logs to `gizlet-migrate-v2.log` via `gizlet-mount-boot`,
/// removes `/run/gizlet-migrate-v2.stage5`, and rebuilds the per-volume Library index.
pub fn finish_migrate_v2(
    library: &Library,
    opts: FinishMigrateOpts,
) -> Result<MigrateSummary, String> {
    let started = Instant::now();
    let tf1 = library
        .tf1()
        .cloned()
        .ok_or_else(|| "TF1 4-partition volume is not mounted; cannot run Stage 5 migration".to_string())?;

    let _lock = library.lock_waiting()?;
    library.recover();

    let tf1_apps_rw = tf1.apps_rw_dir();
    let tf1_shared_rw = tf1.shared_rw_dir();
    fs::create_dir_all(&tf1_apps_rw).map_err(|e| format!("{}: {e}", tf1_apps_rw.display()))?;
    fs::create_dir_all(&tf1_shared_rw).map_err(|e| format!("{}: {e}", tf1_shared_rw.display()))?;

    // Clean any `.staging-*` directories left behind by a prior power cut.
    clean_staging_entries(&tf1_apps_rw);
    clean_staging_entries(&tf1_shared_rw);
    ensure_tf1_apps_readme(library);
    ensure_tf1_roms_dir_once(library);

    let mut summary = MigrateSummary::default();

    // 5a. Migrate apps from `<prefix>/device/packages/apps/<id>/` → `<tf1_rw>/apps/<id>/`.
    let legacy_apps_dir = library.legacy_apps_dir();
    if legacy_apps_dir.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&legacy_apps_dir)
            .map_err(|e| format!("{}: {e}", legacy_apps_dir.display()))?
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                !name.starts_with('.')
                    && gizlet_base::names::is_valid_id(&name)
                    && e.file_type().is_ok_and(|t| t.is_dir())
            })
            .map(|e| e.path())
            .collect();
        entries.sort();

        for old_app_dir in entries {
            let id = old_app_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let manifest_path = old_app_dir.join(MANIFEST);
            let Ok(text) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = Manifest::parse(&text) else {
                continue;
            };
            if manifest.id != id || manifest.kind() != Kind::App {
                continue;
            }

            let dst_final = tf1_apps_rw.join(&id);
            if dst_final.is_dir() && verify_migrated_app(&dst_final, &manifest) {
                // Already migrated completely before a previous power cut: finish deleting old p3 copy.
                fs::remove_dir_all(&old_app_dir)
                    .map_err(|e| format!("cannot remove already-migrated {}: {e}", old_app_dir.display()))?;
                let _ = gizlet_base::sync_dir(&legacy_apps_dir);
                summary.skipped_already_migrated_apps += 1;
                continue;
            }
            if dst_final.exists() {
                let _ = fs::remove_dir_all(&dst_final);
            }

            let staging = tf1_apps_rw.join(format!(".staging-{id}"));
            let _ = fs::remove_dir_all(&staging);
            let migrate_res = (|| -> Result<(), String> {
                if should_pack_native_payload(&manifest) {
                    stage_native_app_for_tf1(&old_app_dir, &manifest, &staging, &legacy_apps_dir)?;
                } else {
                    copy_dir_verified(&old_app_dir, &staging)
                        .map_err(|e| format!("cannot copy app {id} to TF1: {e}"))?;
                }
                if !verify_migrated_app(&staging, &manifest) {
                    return Err(format!("post-copy integrity verification failed for {id}"));
                }
                let _ = gizlet_base::sync_dir(&staging);
                fs::rename(&staging, &dst_final)
                    .map_err(|e| format!("cannot commit {}: {e}", dst_final.display()))?;
                let _ = gizlet_base::sync_dir(&tf1_apps_rw);
                Ok(())
            })();
            if let Err(err) = migrate_res {
                let _ = fs::remove_dir_all(&staging);
                return Err(err);
            }

            // ONLY remove p3 old copy after atomic commit + sync on TF1.
            fs::remove_dir_all(&old_app_dir)
                .map_err(|e| format!("cannot remove migrated p3 app {}: {e}", old_app_dir.display()))?;
            let _ = gizlet_base::sync_dir(&legacy_apps_dir);
            summary.migrated_apps += 1;
        }
    }

    // 5b. Migrate shared downloads from `<prefix>/device/shared/<id>/` → `<tf1_rw>/shared/<id>/`.
    let legacy_shared_dir = library.device_dir().join("shared");
    if legacy_shared_dir.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&legacy_shared_dir)
            .map_err(|e| format!("{}: {e}", legacy_shared_dir.display()))?
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                !name.starts_with('.')
                    && gizlet_base::names::is_valid_id(&name)
                    && e.file_type().is_ok_and(|t| t.is_dir())
            })
            .map(|e| e.path())
            .collect();
        entries.sort();

        for old_shared in entries {
            let id = old_shared
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let dst_final = tf1_shared_rw.join(&id);
            let staging = tf1_shared_rw.join(format!(".staging-{id}"));
            let _ = fs::remove_dir_all(&staging);

            if dst_final.is_dir() {
                // Destination already exists (e.g. partial retry or created dir): verify every source
                // file is present with matching length (copying any missing into place), then delete old.
                merge_shared_dir_verified(&old_shared, &dst_final)
                    .map_err(|e| format!("cannot merge shared data for {id}: {e}"))?;
                let _ = gizlet_base::sync_dir(&dst_final);
            } else {
                if let Err(e) = copy_dir_verified(&old_shared, &staging) {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(format!("cannot copy shared data for {id}: {e}"));
                }
                if let Err(e) = fs::rename(&staging, &dst_final) {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(format!("cannot commit shared data for {id}: {e}"));
                }
                let _ = gizlet_base::sync_dir(&tf1_shared_rw);
            }

            fs::remove_dir_all(&old_shared)
                .map_err(|e| format!("cannot remove migrated shared dir {}: {e}", old_shared.display()))?;
            let _ = gizlet_base::sync_dir(&legacy_shared_dir);
            summary.migrated_shared += 1;
        }
    }

    // 5c. Migrate `device/user-assets/<id>/<slot>/` → `tf1/apps/<id>/.gizlet/user-assets/<slot>/`
    // and update `asset-bindings.json` paths atomically.
    let legacy_user_assets = library.device_dir().join("user-assets");
    if legacy_user_assets.is_dir() {
        let mut moved_bindings: Vec<(String, String, PathBuf, PathBuf)> = Vec::new();
        let mut app_dirs: Vec<PathBuf> = fs::read_dir(&legacy_user_assets)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                !name.starts_with('.')
                    && gizlet_base::names::is_valid_id(&name)
                    && e.file_type().is_ok_and(|t| t.is_dir())
            })
            .map(|e| e.path())
            .collect();
        app_dirs.sort();

        for old_app_ua in app_dirs {
            let id = old_app_ua
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let target_app_rw = tf1_apps_rw.join(&id);
            if !target_app_rw.is_dir() {
                // Keep untouched if the owning app is a service or not on TF1.
                continue;
            }
            let target_ua_root = target_app_rw.join(".gizlet/user-assets");
            fs::create_dir_all(&target_ua_root)
                .map_err(|e| format!("{}: {e}", target_ua_root.display()))?;
            clean_staging_entries(&target_ua_root);

            let mut slots: Vec<PathBuf> = fs::read_dir(&old_app_ua)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    !name.starts_with('.') && e.file_type().is_ok_and(|t| t.is_dir())
                })
                .map(|e| e.path())
                .collect();
            slots.sort();

            for old_slot in slots {
                let slot_name = old_slot
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                let dst_slot = target_ua_root.join(&slot_name);
                if dst_slot.is_dir() {
                    merge_shared_dir_verified(&old_slot, &dst_slot)
                        .map_err(|e| format!("cannot merge user-assets {id}/{slot_name}: {e}"))?;
                    let _ = gizlet_base::sync_dir(&dst_slot);
                } else {
                    let staging = target_ua_root.join(format!(".staging-{slot_name}"));
                    let _ = fs::remove_dir_all(&staging);
                    if let Err(e) = copy_dir_verified(&old_slot, &staging) {
                        let _ = fs::remove_dir_all(&staging);
                        return Err(format!("cannot copy user-assets {id}/{slot_name}: {e}"));
                    }
                    if let Err(e) = fs::rename(&staging, &dst_slot) {
                        let _ = fs::remove_dir_all(&staging);
                        return Err(format!("cannot commit user-assets {id}/{slot_name}: {e}"));
                    }
                    let _ = gizlet_base::sync_dir(&target_ua_root);
                }
                let public_slot = tf1
                    .apps_public_dir()
                    .join(&id)
                    .join(".gizlet/user-assets")
                    .join(&slot_name);
                moved_bindings.push((id.clone(), slot_name, old_slot.clone(), public_slot));
                summary.migrated_user_assets += 1;
            }
        }

        // Update asset-bindings.json FIRST before deleting old p3 user-assets directories.
        // Propagate any persistence error so old directories and `.req` stay intact for retry.
        if !moved_bindings.is_empty() {
            crate::local_assets::update_bindings(library.prefix(), |bindings| {
                let mut changed = false;
                for (id, slot_name, _old_slot, new_public) in &moved_bindings {
                    if let Some(app_map) = bindings.apps.get_mut(id) {
                        if let Some(binding) = app_map.get_mut(slot_name) {
                            if binding.mode == crate::local_assets::BindingMode::Unpacked {
                                let new_str = new_public.to_string_lossy().into_owned();
                                if binding.path != new_str {
                                    binding.path = new_str;
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                Ok((changed, ()))
            })
            .map_err(|e| format!("cannot persist updated asset bindings after user-assets migration: {e}"))?;
            for (_, _, old_slot, _) in moved_bindings {
                let _ = fs::remove_dir_all(&old_slot);
                if let Some(parent) = old_slot.parent() {
                    let _ = fs::remove_dir(parent);
                }
            }
            let _ = gizlet_base::sync_dir(&legacy_user_assets);
        }
    }

    summary.elapsed_ms = started.elapsed().as_millis() as u64;
    summary.completed_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    // Stage 6a: Clear `gizlet-migrate-v2.req` and append result to `gizlet-migrate-v2.log` on `p1`.
    let log_line = format!(
        "stage5-6 status=ok apps={} skipped_apps={} shared={} user_assets={} elapsed_ms={} completed_at={}\n",
        summary.migrated_apps,
        summary.skipped_already_migrated_apps,
        summary.migrated_shared,
        summary.migrated_user_assets,
        summary.elapsed_ms,
        summary.completed_at
    );
    finalize_bootfs_migration_records(&opts.bootfs_dir_override, &log_line)?;

    // Stage 6b: Remove `/run/gizlet-migrate-v2.stage5`.
    let marker = opts
        .stage5_marker_override
        .unwrap_or_else(|| PathBuf::from(STAGE5_MARKER));
    let _ = fs::remove_file(&marker);

    // Stage 6c: Drop lock and rebuild per-volume Library index + persist completion summary for UI toast.
    drop(_lock);
    let _ = library.scan();
    let done_path = migrate_done_path(library.prefix());
    if let Ok(bytes) = serde_json::to_vec(&summary) {
        let _ = gizlet_base::write_atomic(&done_path, &bytes);
    }

    Ok(summary)
}

fn clean_staging_entries(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(".staging-") {
            let p = e.path();
            if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_dir()) {
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

fn verify_migrated_app(app_dir: &Path, expected: &Manifest) -> bool {
    let Ok(text) = fs::read_to_string(app_dir.join(MANIFEST)) else {
        return false;
    };
    let Ok(parsed) = Manifest::parse(&text) else {
        return false;
    };
    if parsed.id != expected.id || parsed.version != expected.version {
        return false;
    }
    if should_pack_native_payload(expected) {
        let sqfs = app_dir.join(NATIVE_PAYLOAD_SQFS);
        if !fs::symlink_metadata(&sqfs).is_ok_and(|m| m.file_type().is_file() && m.len() > 0) {
            return false;
        }
        if let Some(rootfs) = expected.rootfs.as_deref() {
            let r = app_dir.join(rootfs);
            if !fs::symlink_metadata(&r).is_ok_and(|m| m.file_type().is_file() && m.len() > 0) {
                return false;
            }
        }
        return true;
    }
    if let Some(payload) = expected.payload.as_deref() {
        let p = app_dir.join(payload);
        return fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file() && m.len() > 0);
    }
    true
}

fn merge_shared_dir_verified(src: &Path, dst: &Path) -> io::Result<()> {
    let canonical_root = fs::canonicalize(src)?;
    let mut active_dirs = BTreeSet::new();
    active_dirs.insert(canonical_root.clone());
    copy_dir_verified_inner(&canonical_root, src, dst, true, &mut active_dirs).map(|_| ())
}

fn finalize_bootfs_migration_records(
    bootfs_dir_override: &Option<PathBuf>,
    log_line: &str,
) -> Result<(), String> {
    let update_in = |boot_dir: &Path| -> Result<(), String> {
        let req = boot_dir.join(MIGRATE_REQ_FILE);
        match fs::remove_file(&req) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", req.display())),
        }
        let log_path = boot_dir.join(MIGRATE_LOG_FILE);
        let mut existing = String::new();
        if let Ok(mut f) = File::open(&log_path) {
            let _ = f.read_to_string(&mut existing);
        }
        existing.push_str(log_line);
        gizlet_base::write_atomic(&log_path, existing.as_bytes())
            .map_err(|e| format!("{}: {e}", log_path.display()))?;
        let _ = gizlet_base::sync_dir(boot_dir);
        Ok(())
    };

    if let Some(boot_dir) = bootfs_dir_override {
        return update_in(boot_dir);
    }

    #[cfg(all(target_os = "linux", unix))]
    if gizlet_base::bootfs::should_mount_bootfs() {
        let guard = gizlet_base::bootfs::BootfsMountGuard::mount("rw")
            .map_err(|e| format!("cannot mount GIZLETBOOT rw: {e}"))?;
        let res = update_in(guard.path());
        drop(guard);
        return res;
    }

    Ok(())
}

pub fn migrate_done_path(prefix: &Path) -> PathBuf {
    prefix.join("device/cache/launcher").join(MIGRATE_DONE_FILE)
}

/// Reads and consumes the one-time Stage 5→6 completion summary marker (if any) for Launcher UI notice.
pub fn take_migrate_done_summary(prefix: &Path) -> Option<MigrateSummary> {
    let path = migrate_done_path(prefix);
    let bytes = fs::read(&path).ok()?;
    let summary: MigrateSummary = serde_json::from_slice(&bytes).ok()?;
    let _ = fs::remove_file(&path);
    let _ = gizlet_base::sync_parent_dir(&path);
    Some(summary)
}

/// Where the TF2 card is mounted unless the disk settings say otherwise.
const TF2: &str = "/media/tf2";
/// Where internal eMMC partitions are mounted unless the disk settings say otherwise.
const EMMC: &str = "/media/emmc";

/// Disk mount configuration filenames under `<prefix>/device/settings/`, checked
/// in priority order (matching `gizlet-disk@.service` / `gizlet-mount-disk`).
pub const DISK_CONFIG_NAMES: &[&str] = &[
    "disks.conf",
    "r36-disks.conf",
    "r36s-disks.conf",
    "rk3566-disks.conf",
    "sunxi-disks.conf",
];

/// Configured `(tf2, emmc)` mount roots from `<prefix>/device/settings/`.
/// Returns the defaults `(/media/tf2, /media/emmc)` when no config file exists,
/// or `None` when the selected config file is invalid or maps both roles to the
/// same path (matching `gizlet-mount-disk`).
pub fn configured_disk_mounts(prefix: &Path) -> Option<(PathBuf, PathBuf)> {
    let settings = prefix.join("device/settings");
    let config = DISK_CONFIG_NAMES
        .iter()
        .map(|name| settings.join(name))
        .find(|path| path.is_file());
    let Some(config) = config else {
        return Some((PathBuf::from(TF2), PathBuf::from(EMMC)));
    };
    let Ok(text) = std::fs::read_to_string(&config) else {
        return Some((PathBuf::from(TF2), PathBuf::from(EMMC)));
    };
    let (mut tf2, mut emmc) = (TF2.to_string(), EMMC.to_string());
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        if key != "tf2" && key != "emmc" {
            continue;
        }
        let name = value.strip_prefix("/media/")?;
        if name.is_empty()
            || name.starts_with('.')
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        if key == "tf2" {
            tf2 = value.to_string();
        } else {
            emmc = value.to_string();
        }
    }
    (tf2 != emmc).then(|| (PathBuf::from(tf2), PathBuf::from(emmc)))
}

/// Where the TF2 card is mounted: `/media/tf2`, or where the disk settings
/// put it; None when the settings mount nothing there.
pub fn tf2_mount(prefix: &Path) -> Option<PathBuf> {
    configured_disk_mounts(prefix).map(|(tf2, _)| tf2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tf2_card_is_where_the_disk_settings_mount_it() {
        let prefix = gizlet_base::testing::temp("tf2");
        let settings = prefix.join("device/settings");
        std::fs::create_dir_all(&settings).unwrap();
        assert_eq!(configured_disk_mounts(&prefix), Some((PathBuf::from("/media/tf2"), PathBuf::from("/media/emmc"))));
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/tf2")));

        std::fs::write(settings.join("sunxi-disks.conf"), "tf2=/media/sunxi_games\nemmc=/media/sunxi_in\n").unwrap();
        assert_eq!(
            configured_disk_mounts(&prefix),
            Some((PathBuf::from("/media/sunxi_games"), PathBuf::from("/media/sunxi_in"))),
            "Allwinner H700/A133 legacy config"
        );
        std::fs::write(settings.join("rk3566-disks.conf"), "tf2=/media/rk3566_games\n").unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/rk3566_games")), "RK3566 legacy config");
        std::fs::write(settings.join("r36s-disks.conf"), "tf2=/media/games\n").unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/games")), "the older RK3326 name");
        std::fs::write(settings.join("r36-disks.conf"), "# cards\nemmc=/media/inside\ntf2=/media/roms_2\n").unwrap();
        assert_eq!(
            configured_disk_mounts(&prefix),
            Some((PathBuf::from("/media/roms_2"), PathBuf::from("/media/inside"))),
            "r36-disks.conf wins over older names"
        );
        std::fs::write(settings.join("disks.conf"), "emmc=/media/internal\ntf2=/media/unified\n").unwrap();
        assert_eq!(
            configured_disk_mounts(&prefix),
            Some((PathBuf::from("/media/unified"), PathBuf::from("/media/internal"))),
            "unified disks.conf wins over every legacy SoC config"
        );
        std::fs::write(settings.join("disks.conf"), "emmc=/media/tf2\n").unwrap();
        assert_eq!(tf2_mount(&prefix), None, "the internal card took its place");
        std::fs::write(settings.join("disks.conf"), "tf2=/etc\n").unwrap();
        assert_eq!(tf2_mount(&prefix), None);
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn target_p3_mib_matches_contract_thresholds() {
        // < 10 GiB -> 1536 MiB
        assert_eq!(target_p3_mib(8u64 << 30), 1536);
        assert_eq!(target_p3_mib((10u64 << 30) - 1), 1536);
        // [10 GiB, 24 GiB) -> 2048 MiB
        assert_eq!(target_p3_mib(10u64 << 30), 2048);
        assert_eq!(target_p3_mib(16u64 << 30), 2048);
        assert_eq!(target_p3_mib((24u64 << 30) - 1), 2048);
        // >= 24 GiB -> 4096 MiB
        assert_eq!(target_p3_mib(24u64 << 30), 4096);
        assert_eq!(target_p3_mib(32u64 << 30), 4096);
        assert_eq!(target_p3_mib(64u64 << 30), 4096);
        assert_eq!(target_p3_mib(128u64 << 30), 4096);
    }

    #[test]
    fn align_up_256m_rounds_correctly() {
        assert_eq!(align_up_256m(0), 0);
        assert_eq!(align_up_256m(1), 256);
        assert_eq!(align_up_256m(256), 256);
        assert_eq!(align_up_256m(257), 512);
        assert_eq!(align_up_256m(2867), 3072);
        assert_eq!(align_up_256m(7680), 7680);
    }

    #[test]
    fn calculate_migration_p3_mib_handles_light_heavy_and_full_cards() {
        // 64 GB card (~61035 MiB), light usage (1843 MiB used, 1900 MiB resize2fs -P)
        let light = calculate_migration_p3_mib(64_000_000_000, 1843, 1900).unwrap();
        assert_eq!(light.target_p3_mib, 4096);
        assert_eq!(light.min_safe_mib, 3072);
        assert_eq!(light.final_p3_mib, 4096);
        assert_eq!(light.p4_mib, light.disk_mib - FIXED_HEAD_MIB - 4096);

        // 64 GB card, heavy usage (6656 MiB used -> min_safe = 7680 MiB = 7.5 GiB)
        let heavy = calculate_migration_p3_mib(64_000_000_000, 6656, 6800).unwrap();
        assert_eq!(heavy.min_safe_mib, 7680);
        assert_eq!(heavy.final_p3_mib, 7680);
        assert!(heavy.p4_mib > 50_000);

        // resize2fs -P drives min_safe when fragmented ext4 requires more than used+1024
        let frag = calculate_migration_p3_mib(64_000_000_000, 2000, 4800).unwrap();
        assert_eq!(frag.min_safe_mib, align_up_256m(4800 + 512));
        assert_eq!(frag.final_p3_mib, 5376);

        // Nearly full 8 GB card fails the >= 512 MiB p4 gate
        let err = calculate_migration_p3_mib(8_000_000_000, 6200, 6200).unwrap_err();
        assert!(err.contains("512 MiB"), "{err}");
    }

    #[test]
    fn parses_parent_block_and_resize2fs_output() {
        assert_eq!(parent_block_name("mmcblk0p3"), Some("mmcblk0"));
        assert_eq!(parent_block_name("nvme0n1p3"), Some("nvme0n1"));
        assert_eq!(parent_block_name("sda3"), Some("sda"));
        assert_eq!(parent_block_name("vda3"), Some("vda"));
        assert_eq!(parent_block_name("mmcblk0"), None);

        let sample = "resize2fs 1.47.0 (5-Feb-2023)\nEstimated minimum size of the filesystem: 512345\n";
        assert_eq!(parse_resize2fs_p_blocks(sample), Some(512345));
    }

    #[test]
    fn format_migrate_req_matches_exact_contract() {
        assert_eq!(
            format_migrate_req(4096),
            "version=1\ntarget_p3_mib=4096\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n"
        );
    }

    #[test]
    fn mksquashfs_args_bound_zstd_level_memory_and_processors() {
        let src = Path::new("/tmp/src");
        let dst = Path::new("/tmp/payload.sqfs");
        let ef = Path::new("/tmp/exclude.txt");
        let pf = Path::new("/tmp/pseudo.txt");

        let args: Vec<String> = native_payload_mksquashfs_args(src, dst, Some(ef), Some(Some(pf)))
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();

        let comp_idx = args.iter().position(|a| a == "-comp").expect("-comp missing");
        assert_eq!(args.get(comp_idx + 1).map(String::as_str), Some("zstd"));
        let lvl_idx = args
            .iter()
            .position(|a| a == "-Xcompression-level")
            .expect("-Xcompression-level missing");
        assert!(lvl_idx > comp_idx, "-Xcompression-level must follow -comp zstd");
        assert_eq!(
            args.get(lvl_idx + 1).map(String::as_str),
            Some(NATIVE_PAYLOAD_ZSTD_LEVEL)
        );

        let mem_idx = args.iter().position(|a| a == "-mem").expect("-mem missing");
        assert_eq!(
            args.get(mem_idx + 1).map(String::as_str),
            Some(NATIVE_PAYLOAD_MKSQUASHFS_MEM)
        );

        let proc_idx = args
            .iter()
            .position(|a| a == "-processors")
            .expect("-processors missing");
        assert_eq!(
            args.get(proc_idx + 1).map(String::as_str),
            Some(NATIVE_PAYLOAD_MKSQUASHFS_PROCESSORS)
        );

        assert!(args.windows(2).any(|w| w == ["-pf", "/tmp/pseudo.txt"]));
        assert!(args.windows(2).any(|w| w == ["-ef", "/tmp/exclude.txt"]));
    }
}
