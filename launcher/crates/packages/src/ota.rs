//! Gizlet OS system updates: the Launcher with its CLI, runtime 1, and A/B base
//! system, from gizlet.io's signed releases. A device follows the system update
//! channel in `<prefix>/device/settings/system-channel`: `stable` (`vX.Y.Z`
//! releases, the default) or `dev` (`vX.Y.Z-dev.N` too). Switching channels
//! changes which release stream update checks fetch; the new release rolls into
//! the other A/B slot / OTA generation like any update. Only a card with
//! `/usr/lib/gizlet/features/system-channel` exposes the channel setting;
//! elsewhere the device follows stable.

use gizlet_base::sites;
pub use gizlet_base::version::Channel;
use gizlet_base::version::{factory_version, launcher_bundle_version, number, tag_from_version, version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

pub mod jobs;

fn store_dir() -> PathBuf {
    gizlet_base::paths::system_device_path("ota")
}
#[cfg(target_os = "linux")]
fn os_store_dir() -> PathBuf {
    gizlet_base::paths::system_device_path("os")
}
const SIGNERS: &str = "/usr/lib/gizlet/launcher/allowed_signers";
const KERNEL_LIMIT: u64 = 48 * 1024 * 1024;
const BOOT_SCRIPT_LIMIT: u64 = 256 * 1024;
const DTBS_LIMIT: u64 = 16 * 1024 * 1024;
const ROOTFS_LIMIT: u64 = 256 * 1024 * 1024;
const RUNTIME_LIMIT: u64 = 512 * 1024 * 1024;
const LAUNCHER_LIMIT: u64 = 64 * 1024 * 1024;
/// OTA protocol version required by this card's base system (rootfs).
/// Bumped whenever an incompatible rootfs change (such as the PipeWire audio
/// switch in v0.23.0) requires reflashing the SD card instead of online OTA.
pub const OTA_PROTOCOL: u32 = 3;
/// Runtime ABI version supported by this card's base system.
pub const RUNTIME_ABI: u32 = 1;
/// The error [`install`] returns when its download is cancelled.
pub const CANCELLED: &str = "Update download cancelled";
/// Present on a card whose boot scripts follow the system update channel.
const CHANNEL_FEATURE: &str = "/usr/lib/gizlet/features/system-channel";
/// Present on a rootfs whose boot scripts support A/B OS-base OTA.
#[cfg(target_os = "linux")]
const OS_AB_FEATURE: &str = "/usr/lib/gizlet/features/os-ota-ab";
const OS_BASE_ID_PATH: &str = "/usr/lib/gizlet/os-base-id";
const OS_SLOT_PATH: &str = "/run/gizlet-os-slot";

#[derive(Clone, Debug, Deserialize)]
struct Artifact {
    path: String,
    sha256: String,
    bytes: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct OsBaseSoc {
    os_base_id: String,
    kernel: Artifact,
    boot_script: Artifact,
    dtbs: Artifact,
    rootfs: Artifact,
    #[serde(default)]
    models: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OsBase {
    format: u32,
    #[serde(default)]
    socs: std::collections::BTreeMap<String, OsBaseSoc>,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    protocol: u32,
    arch: String,
    runtime_abi: u32,
    #[serde(default)]
    runtime: Option<Artifact>,
    #[serde(default)]
    launcher: Option<Artifact>,
    #[serde(default)]
    os_base: Option<OsBase>,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    schema_version: u32,
    tag: String,
    /// `dev` for a development release; stable ones omit this or say `stable`.
    #[serde(default)]
    channel: Option<String>,
    /// Kept as raw JSON so future `schema_version` / `ota.protocol` / `ota.runtime_abi`
    /// releases with altered artifact shapes still yield [`CheckOutcome::NeedsReflash`]
    /// instead of failing deserialization as `OtaCheckFailed`.
    ota: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct LatestRelease {
    tag: String,
    manifest_url: String,
    signature_url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Offer {
    pub tag: String,
    pub os_base_changed: bool,
    pub runtime_changed: bool,
    pub launcher_changed: bool,
    /// True when switching back from a running dev release to an older-numbered
    /// stable release on the stable channel.
    pub is_channel_switch: bool,
    #[cfg(target_os = "linux")]
    origin: String,
    #[cfg(target_os = "linux")]
    allow_http: bool,
    /// The release's folder on the device, laid out as on the site, instead of the site.
    #[cfg(target_os = "linux")]
    local: Option<PathBuf>,
    os_base: Option<OsBaseSoc>,
    runtime: Artifact,
    launcher: Artifact,
}

impl Offer {
    pub fn bytes(&self) -> u64 {
        let os_bytes = self.os_base.as_ref().map_or(0, |o| {
            o.kernel.bytes + o.boot_script.bytes + o.dtbs.bytes + o.rootfs.bytes
        });
        os_bytes + self.launcher.bytes + if self.runtime_changed { self.runtime.bytes } else { 0 }
    }

    #[doc(hidden)]
    pub fn for_test(tag: &str, runtime_changed: bool, launcher_changed: bool, runtime_bytes: u64, launcher_bytes: u64) -> Self {
        Self {
            tag: tag.into(),
            os_base_changed: false,
            runtime_changed,
            launcher_changed,
            is_channel_switch: false,
            #[cfg(target_os = "linux")]
            origin: sites::CANONICAL.into(),
            #[cfg(target_os = "linux")]
            allow_http: false,
            #[cfg(target_os = "linux")]
            local: None,
            os_base: None,
            runtime: Artifact { path: "runtime/gizlet-runtime-1.sqfs".into(), sha256: "a".repeat(64), bytes: runtime_bytes },
            launcher: Artifact { path: format!("launcher/gizlet-launcher-{}.gizlet", tag.trim_start_matches('v')), sha256: "b".repeat(64), bytes: launcher_bytes },
        }
    }
}

/// Outcome of checking the signed release manifest against the running system.
#[derive(Clone, Debug)]
pub enum CheckOutcome {
    /// Already running the latest release (or a newer one) on this channel.
    Current,
    /// A compatible OTA update is available to download and stage.
    Available(Offer),
    /// A newer signed release exists, but its `ota.protocol` or `ota.runtime_abi`
    /// exceeds what this card's base system supports — the user must reflash the
    /// SD card (keeping data) with Gizlet Desktop instead of updating over OTA.
    NeedsReflash {
        tag: String,
        required_protocol: u32,
    },
}

/// Which partition ran out of free space during an OTA update.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SpacePartition {
    Boot,
    System,
}

/// Which verification step rejected an OTA release or downloaded file.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum VerificationKind {
    Signature,
    Checksum,
    Package,
}

/// Structured OTA check or install failure, passed from `gizlet ota-worker` to
/// Launcher over `/run/gizlet-ota-jobs.sock` so the UI displays actionable causes
/// instead of collapsing every failure into a generic message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Error {
    /// Download cancelled by the user.
    Cancelled,
    /// Network, DNS, TLS, timeout, redirect, or HTTP download failure.
    Network { detail: String },
    /// Battery below 20% and unplugged before an OS-base update.
    LowBattery,
    /// Boot partition (`GIZLETBOOT`), system partition (`/data`), or file write ran out of space.
    NoSpace { partition: Option<SpacePartition>, detail: String },
    /// Release signature, SHA-256 checksum, archive, binary magic, or trial verification failed.
    Verification { kind: VerificationKind, detail: String },
    /// Another update is running, one is staged for restart, or storage migration is pending.
    Busy { detail: String },
    /// Release requires reflashing the card with Gizlet Desktop.
    NeedsReflash { tag: String, required_protocol: u32 },
    /// Manifest, compatibility, update service, or system I/O failure.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str(CANCELLED),
            Error::Network { detail } => {
                if detail.is_empty() || detail.eq_ignore_ascii_case("download failed") {
                    f.write_str("Download failed")
                } else {
                    write!(f, "Download failed: {detail}")
                }
            }
            Error::LowBattery => f.write_str("Charge battery to at least 20% or connect power before a system update"),
            Error::NoSpace { partition: Some(SpacePartition::Boot), detail } => {
                write!(f, "Not enough space on boot partition ({detail})")
            }
            Error::NoSpace { partition: Some(SpacePartition::System), detail } => {
                write!(f, "Not enough space on system partition ({detail})")
            }
            Error::NoSpace { partition: None, detail } => write!(f, "Not enough space ({detail})"),
            Error::Verification { detail, .. } => f.write_str(detail),
            Error::Busy { detail } => f.write_str(detail),
            Error::NeedsReflash { tag, required_protocol } => {
                write!(f, "{tag} requires reflashing the card (OTA protocol {required_protocol})")
            }
            Error::Other(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Debug)]
pub struct Installed {
    pub launcher: String,
    pub runtime: Option<String>,
    pub runtime_tag: Option<String>,
    pub os_base_id: Option<String>,
    pub os_slot: Option<String>,
    pub soc: Option<String>,
    pub model: Option<String>,
    pub pending: Option<String>,
    pub failed: Option<String>,
}

impl Installed {
    pub fn launcher_tag(&self) -> Option<String> {
        tag_from_version(&self.launcher)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Progress {
    System(u8),
    Runtime(u8),
    Launcher(u8),
    Verify,
}

fn valid_tag(tag: &str) -> bool {
    tag.strip_prefix('v').and_then(version).is_some()
}

/// Whether `tag` names a Gizlet OS release: `vMAJOR.MINOR.PATCH`, or `vMAJOR.MINOR.PATCH-dev.N`.
pub fn is_release_tag(tag: &str) -> bool {
    valid_tag(tag)
}

/// Whether this card's boot scripts choose the Launcher by the system update channel; only
/// then can the device follow dev.
pub fn channel_supported() -> bool {
    cfg!(feature = "gizlet-os") && Path::new(CHANNEL_FEATURE).is_file()
}

fn channel_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/system-channel")
}

/// The system update channel this device follows: stable unless set to dev on a card that supports it.
pub fn channel() -> Channel {
    channel_in(&gizlet_base::paths::prefix())
}

/// The system update channel of the data root `prefix`, as [`channel`] reads it.
pub fn channel_in(prefix: &Path) -> Channel {
    if !channel_supported() {
        return Channel::Stable;
    }
    read_channel(prefix)
}

fn read_channel(prefix: &Path) -> Channel {
    fs::read_to_string(channel_path(prefix)).ok().and_then(|text| Channel::parse(text.trim())).unwrap_or_default()
}

/// Makes the device follow `channel` for system updates. Update checks fetch the newest
/// release on `channel` and roll it into the other slot/generation when installed. Settings
/// and `gizlet system ota channel` both come here.
pub fn set_channel(channel: Channel) -> Result<(), String> {
    if !channel_supported() {
        return Err("This card does not support system update channels; update the card first".into());
    }
    follow_channel(&gizlet_base::paths::prefix(), channel)
}

/// Writes the system update channel of the data root `prefix`, then `device/info.json`, which
/// tells desktop Launchers the channel: a card taken out before the next boot says it too.
fn follow_channel(prefix: &Path, channel: Channel) -> Result<(), String> {
    write_channel(prefix, channel)?;
    crate::inbox::describe_device_on(prefix, channel);
    Ok(())
}

fn write_channel(prefix: &Path, channel: Channel) -> Result<(), String> {
    let path = channel_path(prefix);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(error)?;
    }
    gizlet_base::write_atomic(&path, format!("{channel}\n").as_bytes()).map_err(error)
}

fn valid_runtime_id(id: &str) -> bool {
    let Some((abi, digest)) = id.split_once('-') else { return false };
    let Some(abi) = abi.strip_prefix('r') else { return false };
    number(abi).is_some_and(|n| n >= 1)
        && digest.len() == 8
        && digest.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_os_base_id(id: &str) -> bool {
    let Some((format, digest)) = id.split_once('-') else { return false };
    let Some(format) = format.strip_prefix('b') else { return false };
    number(format).is_some_and(|n| n >= 1)
        && digest.len() == 8
        && digest.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn soc_from_kernel_and_cmdline(release: &str, cmdline: Option<&str>) -> Option<&'static str> {
    if release.ends_with("-gizlet-r36s") {
        Some("rockchip/rk3326")
    } else if release.ends_with("-gizlet-rk3566") {
        Some("rockchip/rk3566")
    } else if release.ends_with("-gizlet-h700") {
        // v0.35.1+ H700 LPDDR3 cards carry distinct MBR disk signature 0x48373033.
        if cmdline.is_some_and(|c| c.split_whitespace().any(|tok| tok.starts_with("root=PARTUUID=48373033-"))) {
            Some("allwinner/h700-lpddr3")
        } else {
            Some("allwinner/h700")
        }
    } else if release.ends_with("-gizlet-a133") {
        Some("allwinner/a133")
    } else {
        None
    }
}

fn running_os_base_id() -> Option<String> {
    std::env::var("GIZLET_RUNNING_OS_BASE_ID")
        .ok()
        .or_else(|| fs::read_to_string(OS_BASE_ID_PATH).ok())
        .map(|text| text.trim().to_owned())
        .filter(|id| valid_os_base_id(id))
}

pub fn running_os_slot() -> Option<String> {
    if let Ok(slot) = fs::read_to_string(OS_SLOT_PATH) {
        let slot = slot.trim();
        if matches!(slot, "a" | "b" | "factory") {
            return Some(slot.to_owned());
        }
    }
    cfg!(feature = "gizlet-os").then(|| "factory".into())
}

fn running_soc() -> Option<String> {
    if !cfg!(feature = "gizlet-os") {
        return None;
    }
    let kernel = gizlet_base::machine::kernel();
    let release = kernel.split_whitespace().nth(1).unwrap_or(kernel.as_str());
    let cmdline = fs::read_to_string("/proc/cmdline").ok();
    soc_from_kernel_and_cmdline(release, cmdline.as_deref()).map(str::to_owned)
}

fn runtime_release_tag(root: &Path) -> Option<String> {
    if let Ok(id) = fs::read_to_string(root.join("runtime-id")) {
        let id = id.trim();
        if valid_runtime_id(id) {
            return Some(id.to_owned());
        }
    }
    let tag = fs::read_to_string(root.join("release-tag")).ok()?;
    let tag = tag.trim();
    valid_tag(tag).then(|| tag.to_owned())
}

fn pointer_in(store: &Path, name: &str) -> Option<String> {
    let target = fs::read_link(store.join(name)).ok()?;
    let generation = target.to_str()?;
    valid_generation(generation).then(|| generation.to_owned())
}

fn pointer(name: &str) -> Option<String> {
    pointer_in(&store_dir(), name)
}

/// The release tag of any OTA update staged at `<prefix>/device/ota/pending`.
pub fn pending_in(prefix: &Path) -> Option<String> {
    pointer_in(&prefix.join("device/ota"), "pending")
        .and_then(|generation| generation.rsplit_once('.').map(|(tag, _)| tag.to_owned()))
}

fn valid_generation(generation: &str) -> bool {
    generation.rsplit_once('.').is_some_and(|(tag, id)| {
        valid_tag(tag) && id.len() == 6 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn hash(path: &Path) -> io::Result<String> {
    use std::fmt::Write;

    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut block = vec![0u8; 128 * 1024];
    loop {
        let size = file.read(&mut block)?;
        if size == 0 {
            break;
        }
        digest.update(&block[..size]);
    }
    let mut hex = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(hex, "{byte:02x}").unwrap();
    }
    Ok(hex)
}

fn runtime_root() -> PathBuf {
    if let Some(path) = std::env::var_os("GIZLET_RUNNING_RUNTIME") {
        return PathBuf::from(path);
    }
    let current = gizlet_base::paths::system_device_path("runtime/1-current");
    let base = gizlet_base::paths::system_device_path("runtime/1");
    [
        PathBuf::from("/run/gizlet-ota-runtime"),
        current,
        base.clone(),
    ]
        .into_iter()
        .find_map(|root| {
            root.join("bin/gizlet-run").is_file().then(|| fs::canonicalize(&root).ok()).flatten()
        })
        .unwrap_or(base)
}

/// The version of the Launcher this boot runs, or `factory` when the base system's says none.
fn running_launcher() -> String {
    let running = std::env::var("GIZLET_RUNNING_LAUNCHER").ok();
    let active = launcher_bundle_version(Path::new("/run/gizlet-ota-launcher"));
    let selected = fs::read_to_string("/run/gizlet-launcher-release").ok().map(|text| text.trim().to_owned());
    running.or(active).or(selected).filter(|text| version(text).is_some())
        .or_else(|| factory_version().map(str::to_owned))
        .unwrap_or_else(|| "factory".into())
}

/// The release tags of the Launcher and of the Runtime this boot runs, when they carry one,
/// without reading the Runtime's image as [`installed`] does.
pub fn running_tags() -> (Option<String>, Option<String>) {
    (tag_from_version(&running_launcher()), runtime_release_tag(&runtime_root()))
}

/// The release tag of the read-only base system: what its own CLI was built as.
pub fn base_tag() -> Option<String> {
    if !cfg!(feature = "gizlet-os") {
        return None;
    }
    let mut cmd = Command::new("/usr/lib/gizlet/launcher/bin/cli");
    cmd.args(["ota", "factory-version"]);
    let output = gizlet_base::process::isolate_child(&mut cmd).output().ok()?;
    let release = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| tag_from_version(release.trim())).flatten()
}

#[derive(Serialize, Deserialize)]
struct CachedRuntimeHash {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    sha256: String,
}

fn runtime_image_stat(path: &Path) -> Option<(u64, u64, u64, u64, u32)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let dur = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0u64, 0u64);
    Some((dev, ino, meta.len(), dur.as_secs(), dur.subsec_nanos()))
}

fn runtime_hash_cache_path(prefix: &Path) -> PathBuf {
    prefix.join("device/cache/launcher/runtime-hash-v1.json")
}

/// Computes the Runtime SquashFS SHA-256 once and caches it on disk keyed by
/// `(dev, ino, size, mtime)` so subsequent checks and restarts skip hashing 80-250 MiB.
pub(crate) fn runtime_hash_cached(prefix: &Path, image_path: &Path) -> Option<String> {
    let (dev, ino, size, mtime_secs, mtime_nanos) = runtime_image_stat(image_path)?;
    let cache_path = runtime_hash_cache_path(prefix);
    if let Ok(bytes) = fs::read(&cache_path) {
        if let Ok(cached) = serde_json::from_slice::<CachedRuntimeHash>(&bytes) {
            if (cached.dev, cached.ino, cached.size, cached.mtime_secs, cached.mtime_nanos)
                == (dev, ino, size, mtime_secs, mtime_nanos)
                && cached.sha256.len() == 64
                && cached.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Some(cached.sha256);
            }
        }
    }
    let sha256 = hash(image_path).ok()?;
    let entry = CachedRuntimeHash { dev, ino, size, mtime_secs, mtime_nanos, sha256: sha256.clone() };
    if let Ok(body) = serde_json::to_vec(&entry) {
        if let Some(parent) = cache_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = gizlet_base::write_atomic(&cache_path, &body);
    }
    Some(sha256)
}

/// Cached SHA-256 of the running Runtime SquashFS image, for desktop LAN updates.
pub fn running_runtime_sha256(prefix: &Path) -> Option<String> {
    let root = runtime_root();
    runtime_hash_cached(prefix, &runtime_image_path(&root))
}

/// Writes `ota_att.flg` in place (1 byte `"0"`, lowercase 8.3, never unlinked or
/// renamed) so Hardkernel U-Boot 2017.09 `fat_write.c` (which downcases lookup
/// keys and compares against `get_name()` / LFN) always finds and overwrites an
/// existing root entry without invoking `fill_dir_slot()` / `flush_dir_table()`.
#[cfg(target_os = "linux")]
fn write_ota_att_armed(boot: &Path) -> Result<(), Error> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(boot.join("ota_att.flg"))
        .map_err(io_error)?;
    f.write_all(b"0").map_err(io_error)?;
    f.sync_all().map_err(io_error)?;
    Ok(())
}

/// Reconciles an OS-base OTA rollback on pre-A/B factory cards (e.g. v0.35.0)
/// whose base `/usr/lib/gizlet/gizlet-ota-boot` predates `reconcile_os_boot`.
/// On all normal boots this exits after a single `stat` check.
#[cfg(target_os = "linux")]
fn reconcile_legacy_os_rollback() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    if Path::new(OS_AB_FEATURE).is_file() || Path::new("/run/gizlet-os-trial").is_file() {
        return;
    }
    let pending_tag_path = os_store_dir().join("pending-tag");
    if !pending_tag_path.is_file() || !gizlet_base::bootfs::should_mount_bootfs() {
        return;
    }
    let try_slot = {
        let Ok(ro) = gizlet_base::bootfs::BootfsMountGuard::mount("ro") else { return };
        let att_attempted = fs::metadata(ro.path().join("ota_att.flg"))
            .map_or(true, |m| m.len() != 1);
        if !att_attempted {
            return;
        }
        if ro.path().join("ota_tryb.flg").is_file() {
            Some("b")
        } else if ro.path().join("ota_trya.flg").is_file() {
            Some("a")
        } else {
            None
        }
    };
    if let Ok(rw) = gizlet_base::bootfs::BootfsMountGuard::mount("rw") {
        for name in ["ota_trya.flg", "ota_tryb.flg"] {
            let _ = fs::remove_file(rw.path().join(name));
        }
        let _ = write_ota_att_armed(rw.path());
    }
    if let Ok(tag) = fs::read_to_string(&pending_tag_path) {
        let tag = tag.trim();
        if valid_tag(tag) {
            let _ = gizlet_base::write_atomic(&store_dir().join("failed"), format!("{tag}\n").as_bytes());
        }
    }
    let _ = fs::remove_file(&pending_tag_path);
    if let Some(slot) = try_slot {
        let _ = fs::remove_dir_all(os_store_dir().join(format!("slot_{slot}")));
    }
}

#[cfg(not(target_os = "linux"))]
fn reconcile_legacy_os_rollback() {}

/// Fast startup version of [`installed`] that reads only release tags and OTA
/// state without hashing the 80-250 MiB Runtime SquashFS image.
pub fn installed_fast() -> Installed {
    reconcile_legacy_os_rollback();
    let launcher = running_launcher();
    let failed = fs::read_to_string(store_dir().join("failed")).ok()
        .map(|text| text.trim().to_owned()).filter(|tag| valid_tag(tag));
    let pending = pointer("pending").and_then(|generation| generation.rsplit_once('.').map(|(tag, _)| tag.to_owned()));
    let root = runtime_root();
    Installed {
        launcher,
        runtime: None,
        runtime_tag: runtime_release_tag(&root),
        os_base_id: running_os_base_id(),
        os_slot: running_os_slot(),
        soc: running_soc(),
        model: cfg!(feature = "gizlet-os").then(gizlet_base::machine::model).flatten(),
        pending,
        failed,
    }
}

pub fn installed() -> Installed {
    let mut info = installed_fast();
    let root = runtime_root();
    info.runtime = runtime_hash_cached(&gizlet_base::paths::prefix(), &runtime_image_path(&root));
    info
}

fn run(command: &mut Command, message: &str) -> Result<(), Error> {
    gizlet_base::process::isolate_child(command);
    if !command.status().map_err(|err| Error::Other(format!("{message}: {err}")))?.success() {
        return Err(Error::Other(message.into()));
    }
    Ok(())
}

struct Temp(PathBuf);

impl Temp {
    fn new(template: &Path) -> Result<Self, Error> {
        let mut cmd = Command::new("mktemp");
        cmd.arg("-d").arg(template);
        let output = gizlet_base::process::isolate_child(&mut cmd).output().map_err(io_error)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.to_ascii_lowercase().contains("no space left") {
                return Err(Error::NoSpace { partition: None, detail: "no space left for update staging directory".into() });
            }
            return Err(Error::Other("Cannot create update staging directory".into()));
        }
        let path = String::from_utf8(output.stdout).map_err(other_error)?;
        Ok(Self(PathBuf::from(path.trim_end_matches('\n'))))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn other_error(err: impl std::fmt::Display) -> Error {
    Error::Other(err.to_string())
}

fn io_error(err: io::Error) -> Error {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ENOSPC) {
        return Error::NoSpace { partition: None, detail: err.to_string() };
    }
    Error::Other(err.to_string())
}

#[cfg(any(target_os = "linux", test))]
fn format_mib_budget(needed: u64, available: u64) -> String {
    format!(
        "need {} MiB, {} MiB free",
        needed.div_ceil(1024 * 1024),
        available / (1024 * 1024),
    )
}

fn classify_curl_failure(code: Option<i32>, stderr: &str) -> Error {
    let redacted = redact_url_queries(stderr.trim());
    let lower = redacted.to_ascii_lowercase();
    if code == Some(23) && (lower.contains("no space left") || lower.contains("enospc")) {
        return Error::NoSpace {
            partition: None,
            detail: "write failed: no space left (curl 23)".into(),
        };
    }
    let detail = match code {
        Some(6) => "DNS lookup failed (curl 6)".into(),
        Some(7) => "connection failed (curl 7)".into(),
        Some(28) => "connection timed out (curl 28)".into(),
        Some(c @ (35 | 51 | 60)) => format!("TLS/clock error (curl {c})"),
        Some(c @ (18 | 52 | 55 | 56)) => format!("connection interrupted (curl {c})"),
        Some(22) => {
            let http_code = redacted
                .rsplit("error:")
                .next()
                .and_then(|tail| tail.split_whitespace().next())
                .filter(|tok| tok.len() == 3 && tok.bytes().all(|b| b.is_ascii_digit()));
            match http_code {
                Some(status) => format!("HTTP {status} (curl 22)"),
                None => "HTTP error (curl 22)".into(),
            }
        }
        Some(63) => "file exceeds size limit (curl 63)".into(),
        Some(c) if c > 0 => format!("transfer error (curl {c})"),
        _ => "download failed".into(),
    };
    Error::Network { detail }
}

// The release tag and artifact names are also checked against the signed manifest.
// Construct the only allowed next URL locally, never copying scheme, host, or path
// from the response header.
fn release_cdn_url(url: &str) -> Option<String> {
    let path = url.strip_prefix("https://gizlet.cc/assets/releases/")?;
    let (tag, file) = path.split_once('/')?;
    if !valid_tag(tag) || !file.split('/').all(|part| {
        !matches!(part, "" | "." | "..") && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }) {
        return None;
    }
    Some(format!("https://dl.gizway.com/assets/releases/{path}"))
}

// Accept the exact pinned CDN URL, optionally with a bounded, safe query string
// for signed CDN tokens (e.g. ?token=... or ?t=...&sign=...).
fn cdn_redirect_target(response: &[u8], expected_base: &str) -> Option<String> {
    let location = std::str::from_utf8(response.strip_prefix(b"307\n")?).ok()?;
    if location == expected_base {
        return Some(expected_base.to_string());
    }
    let query = location.strip_prefix(expected_base)?.strip_prefix('?')?;
    is_safe_cdn_query(query).then(|| format!("{expected_base}?{query}"))
}

fn is_safe_cdn_query(query: &str) -> bool {
    let bytes = query.as_bytes();
    if bytes.is_empty() || bytes.len() > 2048 {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() || !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                return false;
            }
            i += 3;
            continue;
        }
        if !(b.is_ascii_alphanumeric() || b"-_.~=&+/:,".contains(&b)) {
            return false;
        }
        i += 1;
    }
    true
}

fn redact_url_queries(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = [rest.find("https://"), rest.find("http://")].into_iter().flatten().min() {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let end = tail.find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>' | ')' | ']')).unwrap_or(tail.len());
        let url = &tail[..end];
        match url.find('?') {
            Some(q) => {
                out.push_str(&url[..q]);
                out.push_str("?<redacted>");
            }
            None => out.push_str(url),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn download_with_http(
    url: &str,
    destination: &Path,
    max_bytes: u64,
    mut progress: Option<(&mut dyn FnMut(u8), &AtomicBool)>,
    allow_http: bool,
    device_id: Option<&str>,
) -> Result<(), Error> {
    let cdn = release_cdn_url(url);
    let mut pending_fallback: Option<String> = None;
    // Unsigned OTA API metadata (cdn == None) uses DualSanVerifier via reqwest so both the IP
    // and logical mirror DNS SAN are verified, and 3xx/4xx/5xx/timeouts fall back cleanly to curl.
    if cdn.is_none() {
        if let Some(candidate) = gizlet_base::mirror_ip::candidate_ip_url(url, None) {
            if gizlet_base::mirror_ip::dual_san_fetch_to_file(&candidate, destination, max_bytes, device_id) {
                return Ok(());
            }
            let _ = fs::remove_file(destination);
            pending_fallback = Some(candidate.logical_host);
        }
    }
    let mut ip_candidate = cdn.as_ref().and_then(|_| gizlet_base::mirror_ip::candidate_ip_url(url, None));
    let mut endpoint = ip_candidate
        .as_ref()
        .map_or_else(|| url.to_string(), |candidate| candidate.url.clone());
    let mut redirected = false;
    let mut resigned = false;
    let mut fell_back_to_domain = false;
    loop {
        let mut curl = Command::new("curl");
        gizlet_base::process::isolate_scoped_child(&mut curl);
        let proto = if allow_http { "=http,https" } else { "=https" };
        curl.args(["-q", "-g", "-fsS", "--proto", proto, "--proto-redir", proto, "--connect-timeout", "15",
            "--max-time", if max_bytes <= 64 * 1024 { "30" } else { "1200" }, "--speed-limit", "1024", "--speed-time", "30",
            "--retry", "2", "--retry-all-errors", "--retry-max-time", "20",
            "--max-filesize", &max_bytes.to_string(),
            "-A", gizlet_base::http::user_agent()]);
        if !redirected {
            if let Some(id) = device_id {
                curl.args(["-H", &format!("X-Gizlet-Device: {id}")]);
            }
        }
        if cdn.is_some() && !redirected {
            curl.args(["-H", "X-Gizlet-Download-Redirect: 1"]);
        }
        // curl never follows redirects. Write status and raw Location beside the staged
        // download so a long header cannot block the progress loop on a full stdout pipe.
        let status = destination.with_extension("http");
        if cdn.is_some() {
            curl.args(["--write-out", "%{response_code}\n%header{location}"])
                .stdout(File::create(&status).map_err(io_error)?);
        }
        curl.arg("--output").arg(destination).arg("--").arg(&endpoint);
        if let Err(err) = run_download(&mut curl, destination, max_bytes, &mut progress) {
            if cdn.is_some() {
                let response = fs::read(&status).ok();
                let _ = fs::remove_file(&status);
                // A signed CDN URL may expire before a retry completes; ask gizlet.cc once
                // for a fresh redirect instead of looping on the expired token.
                if redirected && !resigned && err != Error::Cancelled
                    && response.as_deref().is_some_and(|r| r.starts_with(b"403\n"))
                {
                    let _ = fs::remove_file(destination);
                    resigned = true;
                    redirected = false;
                    ip_candidate = (!fell_back_to_domain)
                        .then(|| gizlet_base::mirror_ip::candidate_ip_url(url, None))
                        .flatten();
                    endpoint = ip_candidate
                        .as_ref()
                        .map_or_else(|| url.to_string(), |candidate| candidate.url.clone());
                    continue;
                }
            }
            if !redirected && !fell_back_to_domain && err != Error::Cancelled {
                if let Some(candidate) = ip_candidate.take() {
                    let _ = fs::remove_file(destination);
                    let _ = fs::remove_file(&status);
                    pending_fallback = Some(candidate.logical_host);
                    fell_back_to_domain = true;
                    endpoint = url.to_string();
                    continue;
                }
            }
            return Err(err);
        }
        let Some(target) = cdn.as_deref() else {
            if let Some(host) = pending_fallback.take() {
                gizlet_base::mirror_ip::confirm_fallback_succeeded(&host);
            }
            return Ok(());
        };
        let response = fs::read(&status).map_err(io_error)?;
        let _ = fs::remove_file(&status);
        if response.starts_with(b"200\n") {
            if let Some(host) = pending_fallback.take() {
                gizlet_base::mirror_ip::confirm_fallback_succeeded(&host);
            }
            return Ok(());
        }
        if redirected {
            return Err(Error::Network { detail: "Unexpected release redirect".into() });
        }
        if let Some(next) = cdn_redirect_target(&response, target) {
            if let Some(host) = pending_fallback.take() {
                gizlet_base::mirror_ip::confirm_fallback_succeeded(&host);
            }
            let _ = fs::remove_file(destination);
            ip_candidate = None;
            redirected = true;
            endpoint = next;
            continue;
        }
        // A legacy mirror node without an IP cert may 301 bare-IP traffic back to the domain.
        if !fell_back_to_domain && response.windows(url.len()).any(|w| w == url.as_bytes()) {
            if let Some(candidate) = ip_candidate.take() {
                let _ = fs::remove_file(destination);
                pending_fallback = Some(candidate.logical_host);
                fell_back_to_domain = true;
                endpoint = url.to_string();
                continue;
            }
        }
        return Err(Error::Network { detail: "Unexpected release redirect".into() });
    }
}

fn run_download(
    curl: &mut Command,
    destination: &Path,
    max_bytes: u64,
    progress: &mut Option<(&mut dyn FnMut(u8), &AtomicBool)>,
) -> Result<(), Error> {
    let output = if let Some((progress, cancel)) = progress {
        let mut child = curl.stderr(std::process::Stdio::piped()).spawn().map_err(io_error)?;
        let mut last = 0;
        while child.try_wait().map_err(io_error)?.is_none() {
            if cancel.load(Ordering::Acquire) {
                gizlet_base::process::kill_process_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Cancelled);
            }
            let bytes = fs::metadata(destination).map_or(0, |metadata| metadata.len());
            let percent = (bytes.min(max_bytes) * 100 / max_bytes) as u8;
            if percent != last {
                progress(percent);
                last = percent;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        child.wait_with_output().map_err(io_error)?
    } else {
        curl.output().map_err(io_error)?
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!("Gizlet OTA: {}", redact_url_queries(stderr.trim()));
        return Err(classify_curl_failure(output.status.code(), &stderr));
    }
    Ok(())
}

fn verify_manifest(manifest: &Path, signature: &Path) -> Result<(), Error> {
    run(
        Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f", SIGNERS, "-I", "launcher", "-n", "gizlet-launcher", "-s"])
            .arg(signature)
            .stdin(File::open(manifest).map_err(io_error)?)
            .stdout(std::process::Stdio::null()),
        "Release signature verification failed",
    )
    .map_err(|err| Error::Verification { kind: VerificationKind::Signature, detail: err.to_string() })
}

fn artifact_valid(artifact: &Artifact, path: &str, limit: u64) -> bool {
    artifact.path == path && (1..=limit).contains(&artifact.bytes) && artifact.sha256.len() == 64
        && artifact.sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn future_required_protocol(ota: Option<&serde_json::Value>) -> u32 {
    ota.and_then(|value| value.get("protocol"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(OTA_PROTOCOL + 1)
}

fn offer(manifest: Manifest, tag: &str, current: &Installed, channel: Channel) -> Result<CheckOutcome, Error> {
    if manifest.schema_version == 0 || manifest.tag != tag || !valid_tag(tag) {
        return Err(Error::Other("Unexpected release manifest".into()));
    }
    let installed_version = version(&current.launcher);
    let candidate_version = version(&tag[1..]);
    let dev = tag.contains('-');
    // Switching back from a dev release to the stable channel rolls directly to
    // the latest stable release via normal OTA / A/B slot update instead of
    // downgrading locally at boot.
    let switching_to_stable = channel == Channel::Stable
        && !dev
        && installed_version.is_some_and(|v| v.channel() == Channel::Dev);
    if manifest.schema_version > 1 {
        if !switching_to_stable && candidate_version < installed_version {
            return Ok(CheckOutcome::Current);
        }
        return Ok(CheckOutcome::NeedsReflash {
            tag: tag.into(),
            required_protocol: future_required_protocol(manifest.ota.as_ref()),
        });
    }
    // A development release says so, and only one does.
    if dev != (manifest.channel.as_deref() == Some("dev")) || manifest.channel.as_deref().is_some_and(|c| c != "dev" && c != "stable") {
        return Err(Error::Other("Unexpected release manifest".into()));
    }
    if dev && channel == Channel::Stable {
        return Err(Error::Other("Release does not match the active system update channel".into()));
    }
    let Some(ota_value) = manifest.ota else { return Ok(CheckOutcome::Current) };
    let launcher_version = &tag[1..];
    // Inspect protocol, runtime ABI, and arch before deserializing artifact entries so
    // future incompatible releases with changed artifact schemas or omitted arch still
    // produce NeedsReflash rather than a generic check failure.
    let protocol = ota_value.get("protocol").and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let runtime_abi = ota_value.get("runtime_abi").and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let arch = ota_value.get("arch").and_then(serde_json::Value::as_str);
    if let (Some(protocol), Some(runtime_abi)) = (protocol, runtime_abi) {
        if arch.is_some_and(|a| a != "aarch64") {
            return Err(Error::Other("Release does not support this device or OTA protocol".into()));
        }
        if protocol < OTA_PROTOCOL || runtime_abi < RUNTIME_ABI {
            if switching_to_stable && candidate_version < installed_version {
                return Ok(CheckOutcome::Current);
            }
            return Err(Error::Other("Release does not support this device or OTA protocol".into()));
        }
        if !switching_to_stable && candidate_version < installed_version {
            return Ok(CheckOutcome::Current);
        }
        if protocol > OTA_PROTOCOL || runtime_abi > RUNTIME_ABI {
            return Ok(CheckOutcome::NeedsReflash {
                tag: tag.into(),
                required_protocol: protocol,
            });
        }
    }
    let ota: Metadata = serde_json::from_value(ota_value).map_err(other_error)?;
    if ota.arch != "aarch64" {
        return Err(Error::Other("Release does not support this device or OTA protocol".into()));
    }
    if ota.protocol < OTA_PROTOCOL || ota.runtime_abi < RUNTIME_ABI {
        if switching_to_stable && candidate_version < installed_version {
            return Ok(CheckOutcome::Current);
        }
        return Err(Error::Other("Release does not support this device or OTA protocol".into()));
    }
    if !switching_to_stable && candidate_version < installed_version {
        return Ok(CheckOutcome::Current);
    }
    let (Some(runtime), Some(launcher)) = (ota.runtime, ota.launcher) else {
        return Err(Error::Other("Release does not support this device or OTA protocol".into()));
    };
    if !artifact_valid(&runtime, "runtime/gizlet-runtime-1.sqfs", RUNTIME_LIMIT) ||
        !artifact_valid(&launcher, &format!("launcher/gizlet-launcher-{launcher_version}.gizlet"), LAUNCHER_LIMIT)
    {
        return Err(Error::Other("Release does not support this device or OTA protocol".into()));
    }
    let mut os_base_changed = false;
    let mut selected_os_base = None;
    let mut has_matching_os_base = false;
    if let Some(os_base) = ota.os_base.filter(|ob| ob.format == 1) {
        if let Some(soc) = current.soc.as_deref() {
            if let Some(entry) = os_base.socs.get(soc) {
                let (kernel_path, boot_script_path, dtbs_path, rootfs_path) = if soc == "allwinner/h700-lpddr3" {
                    (
                        "soc/allwinner/h700/ota/Image".to_string(),
                        "soc/allwinner/h700/ota/boot-lpddr3.scr".to_string(),
                        "soc/allwinner/h700/ota/dtbs-lpddr3.tar".to_string(),
                        "soc/allwinner/h700/ota/rootfs.sqfs".to_string(),
                    )
                } else {
                    let prefix = format!("soc/{soc}/ota");
                    (
                        format!("{prefix}/Image"),
                        format!("{prefix}/boot.scr"),
                        format!("{prefix}/dtbs.tar"),
                        format!("{prefix}/rootfs.sqfs"),
                    )
                };
                if !valid_os_base_id(&entry.os_base_id)
                    || !artifact_valid(&entry.kernel, &kernel_path, KERNEL_LIMIT)
                    || !artifact_valid(&entry.boot_script, &boot_script_path, BOOT_SCRIPT_LIMIT)
                    || !artifact_valid(&entry.dtbs, &dtbs_path, DTBS_LIMIT)
                    || !artifact_valid(&entry.rootfs, &rootfs_path, ROOTFS_LIMIT)
                {
                    return Err(Error::Other("Release does not support this device or OTA protocol".into()));
                }
                let model_ok = entry.models.is_empty()
                    || current.model.as_deref().is_some_and(|m| entry.models.iter().any(|allowed| allowed == m));
                if model_ok {
                    has_matching_os_base = true;
                    if current.os_base_id.as_deref() != Some(entry.os_base_id.as_str()) {
                        os_base_changed = true;
                        selected_os_base = Some(entry.clone());
                    }
                }
            }
        }
    }
    let is_channel_switch = switching_to_stable && candidate_version < installed_version;
    // On an A/B OS slot, never roll back only the Launcher to a pre-A/B stable
    // release that lacks a matching OS base (it could not replace a dev base).
    let on_ab_slot = matches!(current.os_slot.as_deref(), Some("a" | "b"));
    if is_channel_switch && on_ab_slot && !has_matching_os_base {
        return Ok(CheckOutcome::Current);
    }
    let runtime_changed = current.runtime.as_ref() != Some(&runtime.sha256);
    let launcher_changed = candidate_version > installed_version || is_channel_switch;
    if os_base_changed || runtime_changed || launcher_changed {
        Ok(CheckOutcome::Available(Offer {
            tag: tag.into(),
            os_base_changed,
            runtime_changed,
            launcher_changed,
            is_channel_switch,
            #[cfg(target_os = "linux")]
            origin: sites::CANONICAL.into(),
            #[cfg(target_os = "linux")]
            allow_http: false,
            #[cfg(target_os = "linux")]
            local: None,
            os_base: selected_os_base,
            runtime,
            launcher,
        }))
    } else {
        Ok(CheckOutcome::Current)
    }
}

pub fn check(current: &Installed) -> Result<CheckOutcome, Error> {
    check_at(current, &sites::current(&gizlet_base::paths::prefix()).origin(), channel())
}

pub(crate) fn origin_for_target(target: &str) -> Result<String, Error> {
    origin_for_target_with_override(target, sites::env_override().as_deref())
}

pub(crate) fn origin_for_target_with_override(target: &str, mirror_override: Option<&str>) -> Result<String, Error> {
    if let Some(origin) = sites::parse_mirror_origin(target) {
        let effective = mirror_override
            .and_then(sites::parse_mirror_origin)
            .or_else(sites::env_override);
        if origin.starts_with("https://") || effective.as_deref() == Some(origin.as_str()) {
            return Ok(origin);
        }
        return Err(Error::Other("Invalid update mirror origin".into()));
    }
    if target.is_empty() || sites::mirror_domain(target).as_deref() != Some(target) {
        return Err(Error::Other("Invalid update mirror domain".into()));
    }
    Ok(format!("https://{target}"))
}

/// Checks the system update channel for a newer release, from `host`.
/// Lazily computes & caches the Runtime SquashFS SHA-256 if `current` was read via [`installed_fast`].
pub fn check_with_host(current: &Installed, host: &str) -> Result<CheckOutcome, Error> {
    let origin = origin_for_target(host)?;
    let mut resolved;
    let effective = if current.runtime.is_none() {
        resolved = current.clone();
        let root = runtime_root();
        resolved.runtime = runtime_hash_cached(&gizlet_base::paths::prefix(), &runtime_image_path(&root));
        &resolved
    } else {
        current
    };
    check_at(effective, &origin, channel())
}

/// Where the newest release on `channel` is described: stable as before channels.
fn latest_url(origin: &str, channel: Channel) -> String {
    match channel {
        Channel::Stable => format!("{origin}/api/v1/os/releases/latest"),
        Channel::Dev => format!("{origin}/api/v1/os/releases/latest?channel=dev"),
    }
}

fn check_at(current: &Installed, origin: &str, channel: Channel) -> Result<CheckOutcome, Error> {
    let work = Temp::new(Path::new("/tmp/gizlet-ota.XXXXXX"))?;
    let latest_file = work.0.join("latest.json");
    let prefix = gizlet_base::paths::prefix();
    let device_id = sites::current(&prefix)
        .is_official_origin(origin)
        .then(|| gizlet_account::Device::new(&prefix).id().ok())
        .flatten();
    let latest = latest_url(origin, channel);
    download_with_http(&latest, &latest_file, 4096, None, sites::allow_plain_http(&latest), device_id.as_deref())?;
    let release: LatestRelease = serde_json::from_reader(File::open(&latest_file).map_err(io_error)?).map_err(other_error)?;
    let tag = release.tag.as_str();
    let base = format!("/assets/releases/{tag}");
    let manifest_path = format!("{base}/manifest.json");
    let matches = |url: &str, path: &str| [origin, sites::CANONICAL].into_iter()
        .any(|host| url.strip_prefix(host) == Some(path));
    // Stable never offers a development release, whatever the server says.
    let on_channel = tag.strip_prefix('v').and_then(version).is_some_and(|v| channel == Channel::Dev || v.channel() == Channel::Stable);
    if !valid_tag(tag) || !on_channel || !matches(&release.manifest_url, &manifest_path) {
        return Err(Error::Other("Invalid release URL".into()));
    }
    let signature_path = format!("{manifest_path}.sig");
    let has_signature = release.signature_url.as_deref().is_some_and(|url| matches(url, &signature_path));
    read_offer_with_http(current, origin, tag, &work, has_signature, sites::allow_plain_http(origin), channel)
}

fn read_offer_with_http(
    current: &Installed,
    origin: &str,
    tag: &str,
    work: &Temp,
    has_signature: bool,
    allow_http: bool,
    channel: Channel,
) -> Result<CheckOutcome, Error> {
    let on_channel = tag.strip_prefix('v').and_then(version).is_some_and(|v| channel == Channel::Dev || v.channel() == Channel::Stable);
    if !on_channel {
        return Err(Error::Other("Release does not match the active system update channel".into()));
    }
    let manifest_path = format!("/assets/releases/{tag}/manifest.json");
    let manifest_file = work.0.join("manifest.json");
    download_with_http(&format!("{origin}{manifest_path}"), &manifest_file, 64 * 1024, None, allow_http, None)?;
    let manifest: Manifest = serde_json::from_reader(File::open(&manifest_file).map_err(io_error)?).map_err(other_error)?;
    if manifest.ota.is_some() || manifest.schema_version > 1 {
        if !has_signature {
            return Err(Error::Other("Invalid release signature URL".into()));
        }
        let signature = work.0.join("manifest.json.sig");
        download_with_http(&format!("{origin}{manifest_path}.sig"), &signature, 4096, None, allow_http, None)?;
        verify_manifest(&manifest_file, &signature)?;
    }
    let outcome = offer(manifest, tag, current, channel)?;
    #[cfg(target_os = "linux")]
    let outcome = match outcome {
        CheckOutcome::Available(mut offer) => {
            offer.origin = origin.into();
            offer.allow_http = allow_http;
            CheckOutcome::Available(offer)
        }
        other => other,
    };
    Ok(outcome)
}

#[cfg(any(target_os = "linux", test))]
fn verify_file(artifact: &Artifact, path: &Path) -> Result<(), Error> {
    if fs::metadata(path).map_err(io_error)?.len() != artifact.bytes || hash(path).map_err(io_error)? != artifact.sha256 {
        return Err(Error::Verification {
            kind: VerificationKind::Checksum,
            detail: "Update file checksum mismatch".into(),
        });
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn verify_os_base_binaries(kernel: &Path, boot_script: &Path, rootfs: &Path) -> Result<(), Error> {
    let pkg_err = |msg: &str| Error::Verification { kind: VerificationKind::Package, detail: msg.into() };
    let mut kbuf = [0u8; 64];
    File::open(kernel).map_err(io_error)?.read_exact(&mut kbuf).map_err(|_| pkg_err("Invalid kernel image"))?;
    if &kbuf[56..60] != b"ARM\x64" {
        return Err(pkg_err("Invalid AArch64 kernel image"));
    }
    let mut sbuf = [0u8; 64];
    File::open(boot_script).map_err(io_error)?.read_exact(&mut sbuf).map_err(|_| pkg_err("Invalid boot script"))?;
    if &sbuf[0..4] != &[0x27, 0x05, 0x19, 0x56] || sbuf[30] != 6 {
        return Err(pkg_err("Invalid U-Boot boot script"));
    }
    let mut rbuf = [0u8; 4];
    File::open(rootfs).map_err(io_error)?.read_exact(&mut rbuf).map_err(|_| pkg_err("Invalid system rootfs image"))?;
    if &rbuf != b"hsqs" {
        return Err(pkg_err("Invalid system SquashFS image"));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn safe_dtb_entry_path(raw: &str) -> Option<&str> {
    let rel = raw.strip_prefix("./").unwrap_or(raw);
    if rel == "features" || rel == "dtbs/boards.json" {
        return Some(rel);
    }
    let name = rel.strip_prefix("dtbs/")?;
    if name.ends_with(".dtb")
        && name.len() > 4
        && !name.contains('/')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Some(rel);
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn unpack_and_verify_dtbs_tar(tar_path: &Path, dest_dir: &Path) -> Result<u64, Error> {
    use std::io::Write;

    let pkg_err = |msg: String| Error::Verification { kind: VerificationKind::Package, detail: msg };
    let file = File::open(tar_path).map_err(io_error)?;
    let mut archive = tar::Archive::new(file);
    let mut total_bytes = 0u64;
    let mut count = 0usize;
    let mut dtb_count = 0usize;
    for entry in archive.entries().map_err(|_| pkg_err("Invalid device tree archive".into()))? {
        let mut entry = entry.map_err(|_| pkg_err("Invalid device tree archive entry".into()))?;
        if !entry.header().entry_type().is_file() {
            return Err(pkg_err("Unexpected non-file entry in device tree archive".into()));
        }
        let path = entry.path().map_err(|_| pkg_err("Invalid device tree archive path".into()))?;
        let path_str = path.to_str().ok_or_else(|| pkg_err("Non-UTF-8 path in device tree archive".into()))?;
        let Some(rel) = safe_dtb_entry_path(path_str) else {
            return Err(pkg_err(format!("Unexpected path in device tree archive: {path_str}")));
        };
        let size = entry.header().size().map_err(|_| pkg_err("Invalid device tree entry size".into()))?;
        count += 1;
        total_bytes = total_bytes.checked_add(size).ok_or_else(|| pkg_err("Device tree archive size overflow".into()))?;
        if count > 64 || total_bytes > DTBS_LIMIT {
            return Err(pkg_err("Device tree archive exceeds safety limits".into()));
        }
        if rel.ends_with(".dtb") {
            dtb_count += 1;
        }
        let target = dest_dir.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let mut out = File::create(&target).map_err(io_error)?;
        let written = io::copy(&mut entry, &mut out).map_err(io_error)?;
        if written != size {
            return Err(pkg_err("Truncated device tree archive entry".into()));
        }
        out.flush().map_err(io_error)?;
    }
    if dtb_count == 0 {
        return Err(pkg_err("Device tree archive contains no .dtb files".into()));
    }
    Ok(total_bytes)
}

#[cfg(target_os = "linux")]
fn available_bytes(path: &Path) -> Result<u64, Error> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(other_error)?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) } != 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    Ok(u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)))
}

#[cfg(target_os = "linux")]
fn path_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            total = total.saturating_add(path_size_bytes(&entry.path()));
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn copy_verified_atomic(src: &Path, dst: &Path, expected_sha256: &str) -> Result<(), Error> {
    let tmp = dst.with_file_name(format!("{}.new", dst.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(&tmp);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    {
        let mut reader = File::open(src).map_err(io_error)?;
        let mut writer = File::create(&tmp).map_err(io_error)?;
        io::copy(&mut reader, &mut writer).map_err(io_error)?;
        writer.sync_all().map_err(io_error)?;
    }
    if hash(&tmp).map_err(io_error)? != expected_sha256 {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Verification {
            kind: VerificationKind::Checksum,
            detail: "Boot partition write verification failed".into(),
        });
    }
    fs::rename(&tmp, dst).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        io_error(err)
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn copy_dir_files(src_dir: &Path, dst_dir: &Path) -> Result<(), Error> {
    fs::create_dir_all(dst_dir).map_err(io_error)?;
    for entry in fs::read_dir(src_dir).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let src = entry.path();
        let dst = dst_dir.join(entry.file_name());
        let kind = entry.file_type().map_err(io_error)?;
        if kind.is_dir() {
            copy_dir_files(&src, &dst)?;
        } else if kind.is_file() {
            let mut reader = File::open(&src).map_err(io_error)?;
            let mut writer = File::create(&dst).map_err(io_error)?;
            io::copy(&mut reader, &mut writer).map_err(io_error)?;
            writer.sync_all().map_err(io_error)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn fetch_artifact(
    offer: &Offer,
    artifact: &Artifact,
    path: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u8),
) -> Result<(), Error> {
    // A release on the device is linked into the stage, on the same filesystem, or else copied.
    if let Some(dir) = &offer.local {
        let source = dir.join(&artifact.path);
        if fs::hard_link(&source, path).is_err() {
            fs::copy(&source, path).map_err(|err| {
                #[cfg(unix)]
                if err.raw_os_error() == Some(libc::ENOSPC) {
                    return Error::NoSpace { partition: None, detail: format!("{}: {err}", artifact.path) };
                }
                Error::Other(format!("{}: {err}", artifact.path))
            })?;
        }
        progress(100);
        return verify_file(artifact, path);
    }
    let url = format!("{}/assets/releases/{}/{}", offer.origin, offer.tag, artifact.path);
    download_with_http(&url, path, artifact.bytes, Some((&mut progress, cancel)), offer.allow_http, None)?;
    verify_file(artifact, path)
}

/// The active legacy Launcher version (`launcher-release`'s `legacy_version`),
/// used when staging a channel-switch generation so `gizlet-ota-boot` does not
/// let an older manual dev Launcher on the factory slot override the explicit
/// switch back to stable, while still allowing a newer PC-flashed factory release
/// to take over later.
#[cfg(target_os = "linux")]
fn running_legacy_version() -> Option<String> {
    let selected = fs::read_to_string("/run/gizlet-launcher-release")
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    match selected.as_deref() {
        Some("factory") | None => fs::read_to_string("/run/gizlet-factory-version")
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| version(text).is_some())
            .or_else(|| factory_version().map(str::to_owned)),
        Some(ver) if version(ver).is_some() => Some(ver.to_owned()),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn persist(path: &Path) -> Result<(), Error> {
    run(Command::new("sync").arg("-f").arg(path), "Cannot save update to the card")
}

/// Downloads and stages the offer for the next boot. Setting `cancel` stops
/// the downloads with [`Error::Cancelled`]; once verifying begins, it is ignored.
#[cfg(target_os = "linux")]
pub fn install(offer: &Offer, cancel: &AtomicBool, mut progress: impl FnMut(Progress)) -> Result<(), Error> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::symlink;

    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    if !Path::new("/run/gizlet-data.ready").is_file() {
        return Err(Error::Other("The data partition is not mounted".into()));
    }
    let guard = File::create("/run/gizlet-ota.lock").map_err(io_error)?;
    if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(Error::Busy { detail: "An update is already in progress".into() });
    }
    if pointer("pending").is_some() {
        return Err(Error::Busy { detail: "Restart to finish the pending update".into() });
    }
    let store_buf = store_dir();
    let store = store_buf.as_path();
    fs::create_dir_all(store).map_err(io_error)?;
    // Apps without root pass through to the Launcher's CLI and the Runtime here.
    gizlet_base::users::set_mode(store, 0o711).map_err(io_error)?;
    let current = pointer("current");
    let previous = pointer("previous");
    for entry in fs::read_dir(store).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if (valid_generation(name) || name.starts_with(".stage.")) && entry.file_type().map_err(io_error)?.is_dir()
            && Some(name) != current.as_deref() && Some(name) != previous.as_deref()
            && !gizlet_base::process::isolate_child(Command::new("mountpoint").arg("-q").arg(entry.path().join("root")))
                .status().map_err(io_error)?.success()
        {
            fs::remove_dir_all(entry.path()).map_err(io_error)?;
        }
    }
    let work = Temp::new(&store.join(".stage.XXXXXX"))?;
    let mut os_stage: Option<(Temp, &'static str, PathBuf, PathBuf, PathBuf, PathBuf)> = None;
    if let Some(os_base) = offer.os_base.as_ref() {
        if let Some(bat) = gizlet_base::machine::battery_level(Path::new("/sys/class/power_supply")) {
            if !bat.charging && bat.percent < 20 {
                return Err(Error::LowBattery);
            }
        }
        if !gizlet_base::bootfs::should_mount_bootfs() {
            return Err(Error::Other("Boot partition is not available for system updates".into()));
        }
        let (target_slot, p1_budget) = {
            let ro = gizlet_base::bootfs::BootfsMountGuard::mount("ro").map_err(io_error)?;
            let boot = ro.path();
            if boot.join(crate::storage_v2::MIGRATE_REQ_FILE).exists() {
                return Err(Error::Busy { detail: "Restart to finish pending storage migration first".into() });
            }
            let target_slot = if boot.join("ota_curb.flg").is_file()
                && running_os_slot().as_deref() == Some("b")
            {
                "a"
            } else {
                "b"
            };
            let reclaimable = if target_slot == "b" {
                path_size_bytes(&boot.join("slot_b"))
            } else {
                path_size_bytes(&boot.join("Image")) + path_size_bytes(&boot.join("slot_a"))
            };
            let p1_avail = available_bytes(boot)?;
            (target_slot, p1_avail.saturating_add(reclaimable))
        };
        let p1_needed = os_base.kernel.bytes
            .saturating_add(os_base.dtbs.bytes)
            .saturating_add(4 * 1024 * 1024);
        if p1_budget < p1_needed {
            return Err(Error::NoSpace {
                partition: Some(SpacePartition::Boot),
                detail: format_mib_budget(p1_needed, p1_budget),
            });
        }
        let os_root = os_store_dir();
        fs::create_dir_all(&os_root).map_err(io_error)?;
        for entry in fs::read_dir(&os_root).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            if entry.file_name().to_str().is_some_and(|n| n.starts_with(".stage."))
                && entry.file_type().map_err(io_error)?.is_dir()
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        let reclaimable_p3 = path_size_bytes(&os_root.join(format!("slot_{target_slot}")));
        let p3_avail = available_bytes(&os_root)?;
        let p3_budget = p3_avail.saturating_add(reclaimable_p3);
        let p3_needed = offer.bytes().saturating_add(128 * 1024 * 1024);
        if p3_budget < p3_needed {
            return Err(Error::NoSpace {
                partition: Some(SpacePartition::System),
                detail: format_mib_budget(p3_needed, p3_budget),
            });
        }

        let stage = Temp::new(&os_root.join(".stage.XXXXXX"))?;
        let stage_kernel = stage.0.join("Image");
        let stage_boot_script = stage.0.join("boot.scr");
        let stage_dtbs_tar = stage.0.join("dtbs.tar");
        let stage_dtbs_dir = stage.0.join("dtbs_unpacked");
        let stage_rootfs = stage.0.join("rootfs.sqfs");

        let total_os = (os_base.kernel.bytes
            + os_base.boot_script.bytes
            + os_base.dtbs.bytes
            + os_base.rootfs.bytes).max(1);
        let mut done_os = 0u64;
        let mut last_pct = 0u8;
        progress(Progress::System(0));
        for (artifact, dest) in [
            (&os_base.boot_script, &stage_boot_script),
            (&os_base.dtbs, &stage_dtbs_tar),
            (&os_base.kernel, &stage_kernel),
            (&os_base.rootfs, &stage_rootfs),
        ] {
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            let weight = artifact.bytes;
            fetch_artifact(offer, artifact, dest, cancel, |part_pct| {
                let bytes_now = done_os.saturating_add(weight.saturating_mul(u64::from(part_pct)) / 100);
                let pct = ((bytes_now.min(total_os) * 100) / total_os).min(100) as u8;
                if pct != last_pct {
                    progress(Progress::System(pct));
                    last_pct = pct;
                }
            })?;
            done_os = done_os.saturating_add(weight);
        }
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        verify_os_base_binaries(&stage_kernel, &stage_boot_script, &stage_rootfs)?;
        let extracted_dtbs_bytes = unpack_and_verify_dtbs_tar(&stage_dtbs_tar, &stage_dtbs_dir)?;
        let actual_p1_needed = os_base.kernel.bytes
            .saturating_add(extracted_dtbs_bytes)
            .saturating_add(4 * 1024 * 1024);
        if p1_budget < actual_p1_needed {
            return Err(Error::NoSpace {
                partition: Some(SpacePartition::Boot),
                detail: format_mib_budget(actual_p1_needed, p1_budget),
            });
        }
        os_stage = Some((stage, target_slot, stage_kernel, stage_boot_script, stage_dtbs_dir, stage_rootfs));
    }

    let image = work.0.join("image.sqfs");
    let bundle = work.0.join("launcher.gizlet");
    progress(Progress::Runtime(0));
    if !offer.runtime_changed && fs::hard_link(runtime_image_path(&runtime_root()), &image).is_ok() {
        verify_file(&offer.runtime, &image)?;
    } else {
        fetch_artifact(offer, &offer.runtime, &image, cancel, |percent| progress(Progress::Runtime(percent)))?;
    }
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    progress(Progress::Launcher(0));
    fetch_artifact(offer, &offer.launcher, &bundle, cancel, |percent| progress(Progress::Launcher(percent)))?;
    progress(Progress::Verify);
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    run(
        Command::new("/usr/lib/gizlet/launcher-release")
            .arg("stage").arg(&bundle).arg(work.0.join("launcher")).arg(&offer.tag[1..]),
        "Launcher bundle verification failed",
    )
    .map_err(|err| Error::Verification { kind: VerificationKind::Signature, detail: err.to_string() })?;
    fs::remove_file(bundle).map_err(io_error)?;
    fs::create_dir(work.0.join("root")).map_err(io_error)?;
    let legacy_runtime = fs::read_link(gizlet_base::paths::system_device_path("runtime/1-current")).unwrap_or_default();
    fs::write(work.0.join("legacy-runtime"), legacy_runtime.as_os_str().as_encoded_bytes()).map_err(io_error)?;
    if let Some(legacy_ver) = running_legacy_version() {
        if version(&legacy_ver) > version(&offer.tag[1..]) {
            fs::write(work.0.join("override-legacy"), format!("{legacy_ver}\n")).map_err(io_error)?;
        }
    }
    run(
        Command::new("/usr/lib/gizlet/gizlet-runtime").arg("trial").arg(&work.0),
        "Runtime and Launcher compatibility check failed",
    )
    .map_err(|err| Error::Verification { kind: VerificationKind::Package, detail: err.to_string() })?;
    run(Command::new("umount").arg(work.0.join("root")), "Cannot unmount the staged Runtime")?;
    let staging = work.0.file_name().and_then(|name| name.to_str()).ok_or_else(|| Error::Other("Invalid staging path".into()))?;
    let suffix = staging.strip_prefix(".stage.").ok_or_else(|| Error::Other("Invalid staging directory".into()))?;
    let generation = format!("{}.{suffix}", offer.tag);
    gizlet_base::users::set_mode(&work.0, 0o711).map_err(io_error)?;
    persist(&work.0)?;
    fs::rename(&work.0, store.join(&generation)).map_err(io_error)?;

    // Commit OS-base A/B slot only after Runtime + Launcher also verified cleanly.
    if let (Some(os_base), Some((_stage, target_slot, stage_kernel, stage_boot_script, stage_dtbs_dir, stage_rootfs))) =
        (offer.os_base.as_ref(), os_stage)
    {
        let os_root = os_store_dir();
        let slot_dir = os_root.join(format!("slot_{target_slot}"));
        fs::create_dir_all(&slot_dir).map_err(io_error)?;
        let rootfs_new = slot_dir.join("rootfs.sqfs.new");
        let rootfs_dst = slot_dir.join("rootfs.sqfs");
        let _ = fs::remove_file(&rootfs_new);
        fs::rename(&stage_rootfs, &rootfs_new).map_err(io_error)?;
        gizlet_base::sync_file(&rootfs_new).map_err(io_error)?;
        fs::rename(&rootfs_new, &rootfs_dst).map_err(io_error)?;
        gizlet_base::write_atomic(&os_root.join("pending-tag"), format!("{}\n", offer.tag).as_bytes()).map_err(io_error)?;
        persist(&os_root)?;

        let rw = gizlet_base::bootfs::BootfsMountGuard::mount("rw").map_err(io_error)?;
        let boot = rw.path();
        let other_slot = if target_slot == "b" { "a" } else { "b" };
        let p1_slot_dir = boot.join(format!("slot_{target_slot}"));
        // Remove the inactive bank before copying so peak FAT16 usage never exceeds 2x Image.
        if p1_slot_dir.exists() {
            fs::remove_dir_all(&p1_slot_dir).map_err(io_error)?;
        }
        let kernel_dst = if target_slot == "b" {
            p1_slot_dir.join("Image")
        } else {
            let root_image = boot.join("Image");
            if root_image.exists() {
                fs::remove_file(&root_image).map_err(io_error)?;
            }
            root_image
        };
        copy_dir_files(&stage_dtbs_dir, &p1_slot_dir)?;
        copy_verified_atomic(&stage_kernel, &kernel_dst, &os_base.kernel.sha256)?;
        let boot_scr_dst = boot.join("boot.scr");
        let boot_scr_same = hash(&boot_scr_dst).ok().as_deref() == Some(os_base.boot_script.sha256.as_str());
        if !boot_scr_same {
            copy_verified_atomic(&stage_boot_script, &boot_scr_dst, &os_base.boot_script.sha256)?;
        }
        let _ = gizlet_device::freq::reset_boot_config(boot);
        persist(boot)?;
        let _ = fs::remove_file(boot.join(format!("ota_try{other_slot}.flg")));
        write_ota_att_armed(boot)?;
        persist(boot)?;
        let try_flag = boot.join(format!("ota_try{target_slot}.flg"));
        let try_tmp = boot.join(format!("ota_try{target_slot}.new"));
        {
            use std::io::Write;
            let mut f = File::create(&try_tmp).map_err(io_error)?;
            f.write_all(format!("slot={target_slot}\n").as_bytes()).map_err(io_error)?;
            f.sync_all().map_err(io_error)?;
        }
        fs::rename(&try_tmp, &try_flag).map_err(io_error)?;
        persist(boot)?;
    }

    let next = store.join("pending.new");
    if let Err(err) = fs::remove_file(&next) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(io_error(err));
        }
    }
    symlink(&generation, &next).map_err(io_error)?;
    fs::rename(next, store.join("pending")).map_err(io_error)?;
    persist(store)?;
    if offer.os_base.is_none() {
        if let Err(err) = gizlet_device::freq::reset_on_device() {
            eprintln!("Gizlet OTA: failed to reset boot clock flags: {err}");
        }
    }
    crate::inbox::describe_device(&gizlet_base::paths::prefix());
    Ok(())
}

/// Why a release on the device was not staged by [`stage_local`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalFailure {
    /// The manifest's signature does not verify with the built-in key, or the Launcher bundle's does not.
    Signature,
    /// Not a release this device can install.
    Invalid,
    /// A file does not have the size and SHA-256 the manifest names.
    Checksum,
    /// The data partition is full.
    Space,
    /// Another update is being staged, or one is staged for the next restart.
    Busy,
    Failed,
}

/// What [`stage_local`] did with a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalStaged {
    /// It is staged for the next restart.
    Staged,
    /// This release or a newer one already runs: nothing to do. Says which.
    Current(String),
}

/// Resolves the target channel for a verified local inbox manifest (`stage_local`).
/// Rejects invalid/mismatched tags, channel inconsistencies, and dev releases on
/// cards whose boot scripts do not support system update channels.
#[cfg(any(target_os = "linux", test))]
fn local_target_channel(manifest: &Manifest, tag: &str, supports_channel: bool) -> Result<Channel, String> {
    if manifest.schema_version == 0 || manifest.tag != tag {
        return Err("Unexpected release manifest".into());
    }
    let Some(parsed) = tag.strip_prefix('v').and_then(version) else {
        return Err("Unexpected release manifest".into());
    };
    let target = parsed.channel();
    if manifest.schema_version == 1 {
        let dev = target == Channel::Dev;
        if dev != (manifest.channel.as_deref() == Some("dev"))
            || manifest.channel.as_deref().is_some_and(|c| c != "dev" && c != "stable")
        {
            return Err("Unexpected release manifest".into());
        }
    }
    if target == Channel::Dev && !supports_channel {
        return Err(format!("{tag} is a development release; this card does not support system update channels"));
    }
    Ok(target)
}

/// Stages the release `tag` from `dir`, a folder on the data partition laid out as
/// `<site>/assets/releases/<tag>/` (`manifest.json`, `manifest.json.sig` and the two files its
/// `ota` field names), for the next restart, as [`install`] stages a download: the manifest's
/// signature must verify with the built-in key, and the Runtime image and Launcher bundle must
/// match its sizes and SHA-256 hashes. The Launcher keeps the previous pair until the new one
/// starts, as for any system update. Once staged (or confirmed already current), a verified
/// desktop inbox update also aligns `device/settings/system-channel` to the release's channel
/// on cards that support channels.
#[cfg(target_os = "linux")]
pub fn stage_local(dir: &Path, tag: &str) -> Result<LocalStaged, (LocalFailure, String)> {
    let manifest_file = dir.join("manifest.json");
    let signature = dir.join("manifest.json.sig");
    for (file, limit) in [(&manifest_file, 64 * 1024), (&signature, 4096)] {
        match fs::symlink_metadata(file) {
            Ok(meta) if meta.is_file() && meta.len() <= limit => {}
            _ => return Err((LocalFailure::Invalid, format!("the update has no valid {}", file.file_name().unwrap_or_default().to_string_lossy()))),
        }
    }
    verify_manifest(&manifest_file, &signature).map_err(|_| (LocalFailure::Signature, "the update's signature does not verify".to_string()))?;
    let manifest: Manifest = File::open(&manifest_file).map_err(error).and_then(|file| serde_json::from_reader(file).map_err(error))
        .map_err(|err| (LocalFailure::Invalid, format!("the update's manifest is invalid: {err}")))?;
    let supports_channel = channel_supported();
    let target_channel = local_target_channel(&manifest, tag, supports_channel)
        .map_err(|err| (LocalFailure::Invalid, err))?;
    let active_channel = channel();
    let sync_channel = || -> Result<(), (LocalFailure, String)> {
        if supports_channel && target_channel != active_channel {
            follow_channel(&gizlet_base::paths::prefix(), target_channel)
                .map_err(|err| (LocalFailure::Failed, err))?;
        }
        Ok(())
    };
    let current = installed();
    // Staged by an apply cut short before it recorded so.
    if current.pending.as_deref() == Some(tag) {
        sync_channel()?;
        return Ok(LocalStaged::Staged);
    }
    let mut offer = match offer(manifest, tag, &current, target_channel).map_err(|err| (LocalFailure::Invalid, err.to_string()))? {
        CheckOutcome::Available(offer) => offer,
        CheckOutcome::Current => {
            sync_channel()?;
            let running = current.launcher_tag().unwrap_or(current.launcher);
            return Ok(LocalStaged::Current(format!("{running} already runs")));
        }
        CheckOutcome::NeedsReflash { tag, required_protocol } => {
            return Err((
                LocalFailure::Invalid,
                format!("{tag} requires reflashing the card (OTA protocol {required_protocol})"),
            ));
        }
    };
    // Offline desktop inbox packages may omit OS-base files when desktop already reflashed p1/p2.
    if let Some(ref os_base) = offer.os_base {
        if !dir.join(&os_base.kernel.path).is_file() {
            if offer.is_channel_switch && matches!(current.os_slot.as_deref(), Some("a" | "b")) {
                return Err((
                    LocalFailure::Invalid,
                    format!("{tag} is missing base-system files needed to switch back to stable"),
                ));
            }
            offer.os_base = None;
            offer.os_base_changed = false;
            if !offer.runtime_changed && !offer.launcher_changed {
                sync_channel()?;
                let running = current.launcher_tag().unwrap_or(current.launcher);
                return Ok(LocalStaged::Current(format!("{running} already runs")));
            }
        }
    }
    // Staging checks each file against the manifest as it takes it.
    offer.local = Some(dir.to_path_buf());
    install(&offer, &AtomicBool::new(false), |_| {}).map_err(|err| {
        let kind = match &err {
            Error::Busy { .. } => LocalFailure::Busy,
            Error::Verification { kind: VerificationKind::Signature, .. } => LocalFailure::Signature,
            Error::Verification { kind: VerificationKind::Checksum, .. } => LocalFailure::Checksum,
            Error::NoSpace { .. } => LocalFailure::Space,
            _ => LocalFailure::Failed,
        };
        (kind, err.to_string())
    })?;
    sync_channel()?;
    Ok(LocalStaged::Staged)
}

#[cfg(not(target_os = "linux"))]
pub fn stage_local(_: &Path, _: &str) -> Result<LocalStaged, (LocalFailure, String)> {
    Err((LocalFailure::Failed, "system updates need Gizlet OS".into()))
}

fn runtime_image_path(root: &Path) -> PathBuf {
    if root.ends_with("root") { root.with_file_name("image.sqfs") } else { root.with_extension("sqfs") }
}

#[cfg(not(target_os = "linux"))]
pub fn install(_: &Offer, _: &AtomicBool, _: impl FnMut(Progress)) -> Result<(), Error> {
    Err(Error::Other("OTA requires Gizlet OS".into()))
}

pub fn command(args: &[String]) -> Result<(), String> {
    if args == ["factory-version"] {
        println!("{}", factory_version().unwrap_or("factory"));
        return Ok(());
    }
    let current = installed();
    match args {
        [action] if action == "status" => {
            let launcher = current.launcher_tag();
            println!("Launcher: {}\nRuntime 1: {}\nRuntime release: {}\nOS base: {} (slot: {})\nChannel: {}",
                launcher.as_deref().unwrap_or(&current.launcher),
                current.runtime.as_deref().unwrap_or("unknown"),
                current.runtime_tag.as_deref().unwrap_or("unknown"),
                current.os_base_id.as_deref().unwrap_or("factory"),
                current.os_slot.as_deref().unwrap_or("factory"),
                channel());
            if let Some(tag) = current.pending { println!("Pending restart: {tag}"); }
            if let Some(tag) = current.failed { println!("Rolled back: {tag}"); }
        }
        [action] if action == "channel" => println!("{}", channel()),
        [action, name] if action == "channel" => {
            let to = Channel::parse(name).ok_or("The system update channel is stable or dev")?;
            set_channel(to)?;
            println!("System updates follow the {to} channel");
        }
        [action] if action == "check" => {
            match check(&current).map_err(error)? {
                CheckOutcome::Available(offer) => if offer.os_base_changed {
                    println!("Available: {} (Runtime: {}, Launcher: {}, System: true, {} bytes)", offer.tag, offer.runtime_changed, offer.launcher_changed, offer.bytes());
                } else {
                    println!("Available: {} (Runtime: {}, Launcher: {}, {} bytes)", offer.tag, offer.runtime_changed, offer.launcher_changed, offer.bytes());
                },
                CheckOutcome::NeedsReflash { tag, required_protocol } => println!("Reflash required: {tag} (OTA protocol {required_protocol})"),
                CheckOutcome::Current => println!("No update available"),
            }
        }
        [action, tag] if action == "install" => {
            let offer = match check(&current).map_err(error)? {
                CheckOutcome::Available(offer) if &offer.tag == tag => offer,
                CheckOutcome::NeedsReflash { tag: ref needed, required_protocol } if needed == tag => {
                    return Err(format!("{tag} requires reflashing the card (OTA protocol {required_protocol})"));
                }
                _ => return Err("That release is no longer offered. Check for updates again.".into()),
            };
            install(&offer, &AtomicBool::new(false), |phase| match phase {
                Progress::System(0) => println!("Downloading system"),
                Progress::Runtime(0) => println!("Preparing Runtime"),
                Progress::Launcher(0) => println!("Downloading Launcher"),
                Progress::Verify => println!("Verifying and staging"),
                _ => {}
            }).map_err(error)?;
            println!("Restart to finish installing {tag}");
        }
        _ => return Err("usage: gizlet system ota status|check|install TAG|channel [stable|dev]".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_base::version::Version;

    fn manifest() -> Manifest {
        Manifest {
            schema_version: 1,
            tag: "v1.0.10".into(),
            channel: None,
            ota: Some(serde_json::json!({
                "protocol": OTA_PROTOCOL,
                "arch": "aarch64",
                "runtime_abi": RUNTIME_ABI,
                "runtime": {
                    "path": "runtime/gizlet-runtime-1.sqfs",
                    "sha256": "a".repeat(64),
                    "bytes": 1,
                },
                "launcher": {
                    "path": "launcher/gizlet-launcher-1.0.10.gizlet",
                    "sha256": "b".repeat(64),
                    "bytes": 1,
                },
            })),
        }
    }

    fn current() -> Installed {
        Installed {
            launcher: "1.0.9".into(),
            runtime: Some("a".repeat(64)),
            runtime_tag: None,
            os_base_id: None,
            os_slot: Some("factory".into()),
            soc: Some("rockchip/rk3326".into()),
            model: Some("Game Console R36S V30".into()),
            pending: None,
            failed: None,
        }
    }

    #[test]
    fn reads_release_tags_from_artifact_metadata() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-tags.XXXXXX")).unwrap();
        let runtime_tag = work.0.join("release-tag");
        let runtime_id = work.0.join("runtime-id");
        assert_eq!(runtime_release_tag(&work.0), None);
        fs::write(&runtime_tag, "1\n").unwrap();
        assert_eq!(runtime_release_tag(&work.0), None);
        fs::write(&runtime_tag, "v2.0.1\n").unwrap();
        assert_eq!(runtime_release_tag(&work.0).as_deref(), Some("v2.0.1"));
        // Invalid content IDs are ignored and fall back to legacy release-tag.
        for bad in ["r0-01234567\n", "r01-01234567\n", "r1-0123456\n", "r1-012345678\n", "r1-ABCDEF12\n", "v2.0.2\n"] {
            fs::write(&runtime_id, bad).unwrap();
            assert_eq!(runtime_release_tag(&work.0).as_deref(), Some("v2.0.1"), "{bad:?}");
        }
        // A valid content-derived runtime-id takes precedence over legacy release-tag.
        fs::write(&runtime_id, "r1-7a9c4e12\n").unwrap();
        assert_eq!(runtime_release_tag(&work.0).as_deref(), Some("r1-7a9c4e12"));
        fs::remove_file(&runtime_tag).unwrap();
        assert_eq!(runtime_release_tag(&work.0).as_deref(), Some("r1-7a9c4e12"));
        fs::write(work.0.join("manifest"), "gizlet-launcher-1 2.0.2 aarch64-unknown-linux-gnu runtime-1\n").unwrap();
        assert_eq!(launcher_bundle_version(&work.0), None);
        fs::write(work.0.join("manifest"), "gizlet-launcher-2 2.0.2 aarch64-unknown-linux-gnu runtime-1\n").unwrap();
        assert_eq!(launcher_bundle_version(&work.0).and_then(|release| tag_from_version(&release)).as_deref(), Some("v2.0.2"));
    }

    #[test]
    fn compares_launcher_versions_and_runtime_builds_independently() {
        let mut installed = current();
        let CheckOutcome::Available(update) = offer(manifest(), "v1.0.10", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available");
        };
        assert!(update.launcher_changed);
        assert!(!update.runtime_changed);
        assert!(!update.is_channel_switch);
        installed.launcher = "1.0.10".into();
        assert!(matches!(offer(manifest(), "v1.0.10", &installed, Channel::Stable).unwrap(), CheckOutcome::Current));
        installed.runtime = Some("c".repeat(64));
        let CheckOutcome::Available(update) = offer(manifest(), "v1.0.10", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available");
        };
        assert!(!update.launcher_changed);
        assert!(update.runtime_changed);
        assert!(!update.is_channel_switch);
        installed.launcher = "1.0.11".into();
        assert!(matches!(offer(manifest(), "v1.0.10", &installed, Channel::Stable).unwrap(), CheckOutcome::Current));
    }

    #[test]
    fn refuses_unexpected_release_path_architecture_protocol_and_abi() {
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL - 1);
        assert!(offer(wrong, "v1.0.10", &current(), Channel::Stable).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["runtime"]["path"] = serde_json::json!("../gizlet-runtime-1.sqfs");
        assert!(offer(wrong, "v1.0.10", &current(), Channel::Stable).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["arch"] = serde_json::json!("x86_64");
        assert!(offer(wrong, "v1.0.10", &current(), Channel::Stable).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["runtime_abi"] = serde_json::json!(0);
        assert!(offer(wrong, "v1.0.10", &current(), Channel::Stable).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap().as_object_mut().unwrap().remove("arch");
        assert!(offer(wrong, "v1.0.10", &current(), Channel::Stable).is_err());
        let mut wrong = manifest();
        wrong.schema_version = 0;
        assert!(offer(wrong, "v1.0.10", &current(), Channel::Stable).is_err());
        assert!(offer(manifest(), "v1.0.11", &current(), Channel::Stable).is_err());
        // Stable channel rejects dev manifests even if offered directly.
        assert!(offer(dev_manifest("v1.0.10-dev.4"), "v1.0.10-dev.4", &current(), Channel::Stable).is_err());
    }

    #[test]
    fn reports_needs_reflash_when_future_protocol_or_runtime_abi_exceeds_card() {
        let mut future_proto = manifest();
        let ota = future_proto.ota.as_mut().unwrap().as_object_mut().unwrap();
        ota.insert("protocol".into(), serde_json::json!(OTA_PROTOCOL + 1));
        // Future protocols may change or omit artifact entries; we still return NeedsReflash.
        ota.remove("runtime");
        ota.remove("launcher");
        assert!(matches!(
            offer(future_proto, "v1.0.10", &current(), Channel::Stable).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 1
        ));

        // Future protocol with altered artifact JSON shapes and omitted arch still returns NeedsReflash.
        let future_shape: Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "tag": "v1.0.10",
            "ota": {
                "protocol": OTA_PROTOCOL + 2,
                "runtime_abi": RUNTIME_ABI,
                "runtime": [{"new": "format"}],
                "launcher": "unexpected-shape"
            }
        })).unwrap();
        assert!(matches!(
            offer(future_shape, "v1.0.10", &current(), Channel::Stable).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 2
        ));

        // Explicit wrong arch is still rejected even when protocol is higher.
        let mut wrong_arch = manifest();
        wrong_arch.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL + 1);
        wrong_arch.ota.as_mut().unwrap()["arch"] = serde_json::json!("x86_64");
        assert!(offer(wrong_arch, "v1.0.10", &current(), Channel::Stable).is_err());

        let mut future_abi = manifest();
        future_abi.ota.as_mut().unwrap()["runtime_abi"] = serde_json::json!(RUNTIME_ABI + 1);
        future_abi.ota.as_mut().unwrap()["launcher"] = serde_json::json!({"v2": true});
        assert!(matches!(
            offer(future_abi, "v1.0.10", &current(), Channel::Stable).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL
        ));

        // Future schema_version returns NeedsReflash (for newer tags) even with unknown OTA shape.
        let future_schema: Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "tag": "v1.0.10",
            "channel": "future",
            "ota": {"protocol": OTA_PROTOCOL + 3, "artifacts": []}
        })).unwrap();
        assert!(matches!(
            offer(future_schema, "v1.0.10", &current(), Channel::Stable).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 3
        ));

        let future_schema_no_ota: Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "tag": "v1.0.10"
        })).unwrap();
        assert!(matches!(
            offer(future_schema_no_ota, "v1.0.10", &current(), Channel::Stable).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 1
        ));

        let mut newer_installed = current();
        newer_installed.launcher = "1.0.11".into();
        let older_schema: Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "tag": "v1.0.10"
        })).unwrap();
        assert!(matches!(offer(older_schema, "v1.0.10", &newer_installed, Channel::Stable).unwrap(), CheckOutcome::Current));

        // An older version than installed never asks to reflash even if protocol is higher.
        let mut older = manifest();
        older.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL + 1);
        assert!(matches!(offer(older, "v1.0.10", &newer_installed, Channel::Stable).unwrap(), CheckOutcome::Current));
    }

    /// A development release's manifest: `channel: "dev"`.
    fn dev_manifest(tag: &str) -> Manifest {
        let mut dev = manifest();
        dev.tag = tag.into();
        dev.channel = Some("dev".into());
        dev.ota.as_mut().unwrap()["launcher"]["path"] = serde_json::json!(format!("launcher/gizlet-launcher-{}.gizlet", &tag[1..]));
        dev
    }

    /// The versions and settings that the boot scripts' release-rules answer alike;
    /// the rootfs test runs it on the same file.
    fn release_vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("ota/release_vectors.json")).unwrap()
    }

    fn strings(list: &serde_json::Value) -> Vec<&str> {
        list.as_array().unwrap().iter().map(|item| item.as_str().unwrap()).collect()
    }

    #[test]
    fn orders_development_releases_below_the_release_they_lead_to() {
        let vectors = release_vectors();
        let order: Vec<Version> = strings(&vectors["order"]).into_iter().map(|text| version(text).unwrap()).collect();
        assert!(order.len() > 5);
        for pair in order.windows(2) {
            assert!(pair[0] < pair[1], "{:?} < {:?}", pair[0], pair[1]);
        }
        for wrong in strings(&vectors["invalid"]) {
            assert_eq!(version(wrong), None, "{wrong:?}");
        }
        let v = |text: &str| version(text).unwrap();
        assert_eq!(v("0.4.59-dev.3").channel(), Channel::Dev);
        assert_eq!(v("0.4.59").channel(), Channel::Stable);
        assert!(valid_tag("v0.4.59-dev.2") && valid_generation("v0.4.59-dev.2.a1B2c3"));
        assert_eq!(tag_from_version("0.4.59-dev.2").as_deref(), Some("v0.4.59-dev.2"));
    }

    #[test]
    fn reads_the_system_channel_setting_as_the_boot_scripts_do() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-channel-setting.XXXXXX")).unwrap();
        assert_eq!(read_channel(&work.0), Channel::Stable, "no setting");
        fs::create_dir_all(work.0.join("device/settings")).unwrap();
        let vectors = release_vectors();
        for case in vectors["channel"].as_array().unwrap() {
            let (setting, channel) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
            fs::write(channel_path(&work.0), setting).unwrap();
            assert_eq!(read_channel(&work.0).as_str(), channel, "{setting:?}");
        }
    }

    #[test]
    fn reads_development_bundles_and_runtime_tags() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-dev-tags.XXXXXX")).unwrap();
        fs::write(work.0.join("release-tag"), "v0.4.59-dev.2\n").unwrap();
        assert_eq!(runtime_release_tag(&work.0).as_deref(), Some("v0.4.59-dev.2"));
        fs::write(work.0.join("manifest"), "gizlet-launcher-2 0.4.59-dev.2 aarch64-unknown-linux-gnu runtime-1\n").unwrap();
        assert_eq!(launcher_bundle_version(&work.0).as_deref(), Some("0.4.59-dev.2"));
    }

    #[test]
    fn offers_development_releases_by_semver() {
        let mut installed = current();
        installed.launcher = "1.0.9".into();
        let CheckOutcome::Available(update) = offer(dev_manifest("v1.0.10-dev.4"), "v1.0.10-dev.4", &installed, Channel::Dev).unwrap() else {
            panic!("expected Available");
        };
        assert!(update.launcher_changed);
        assert!(!update.is_channel_switch);
        installed.launcher = "1.0.10-dev.4".into();
        assert!(matches!(offer(dev_manifest("v1.0.10-dev.4"), "v1.0.10-dev.4", &installed, Channel::Dev).unwrap(), CheckOutcome::Current));
        // The stable release a dev build led to is newer; an older dev build is not.
        assert!(matches!(
            offer(manifest(), "v1.0.10", &installed, Channel::Dev).unwrap(),
            CheckOutcome::Available(u) if u.launcher_changed && !u.is_channel_switch
        ));
        installed.launcher = "1.0.10".into();
        assert!(matches!(offer(dev_manifest("v1.0.10-dev.9"), "v1.0.10-dev.9", &installed, Channel::Dev).unwrap(), CheckOutcome::Current));
    }

    #[test]
    fn switching_from_dev_to_stable_rolls_to_latest_stable_release() {
        // Running dev on A/B slot b with a changed os-base-id: switching to stable
        // offers the latest stable release as a full A/B system update into the other slot.
        let mut installed = current();
        installed.launcher = "1.0.11-dev.265".into();
        installed.os_slot = Some("b".into());
        installed.os_base_id = Some("b1-22222222".into());
        let CheckOutcome::Available(full_switch) =
            offer(manifest_with_os_base("b1-11111111"), "v1.0.10", &installed, Channel::Stable).unwrap()
        else {
            panic!("expected Available full A/B switch back to stable");
        };
        assert!(full_switch.is_channel_switch);
        assert!(full_switch.os_base_changed);
        assert!(full_switch.launcher_changed);
        assert!(!full_switch.runtime_changed);

        // When os-base-id matches, switching back skips the ~120 MiB OS-base download
        // and rolls only the Launcher (+ changed Runtime).
        installed.os_base_id = Some("b1-11111111".into());
        let CheckOutcome::Available(launcher_switch) =
            offer(manifest_with_os_base("b1-11111111"), "v1.0.10", &installed, Channel::Stable).unwrap()
        else {
            panic!("expected Available launcher-only switch back to stable");
        };
        assert!(launcher_switch.is_channel_switch);
        assert!(!launcher_switch.os_base_changed);
        assert!(launcher_switch.launcher_changed);

        // Once a higher stable release ships (v1.0.11 > v1.0.11-dev.265), it is a normal forward update.
        let mut next_stable = manifest_with_os_base("b1-33333333");
        next_stable.tag = "v1.0.11".into();
        next_stable.ota.as_mut().unwrap()["launcher"]["path"] = serde_json::json!("launcher/gizlet-launcher-1.0.11.gizlet");
        let CheckOutcome::Available(forward) = offer(next_stable, "v1.0.11", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available forward stable update");
        };
        assert!(!forward.is_channel_switch);
        assert!(forward.os_base_changed);
        assert!(forward.launcher_changed);

        // On an A/B slot, a legacy pre-A/B stable manifest (without os_base) or older protocol
        // returns Current rather than offering an incompatible partial downgrade.
        assert!(matches!(offer(manifest(), "v1.0.10", &installed, Channel::Stable).unwrap(), CheckOutcome::Current));
        let mut old_proto = manifest_with_os_base("b1-11111111");
        old_proto.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL - 1);
        assert!(matches!(offer(old_proto, "v1.0.10", &installed, Channel::Stable).unwrap(), CheckOutcome::Current));

        // On factory (pre-A/B), switching from a Launcher-only dev release to stable works without os_base.
        installed.os_slot = Some("factory".into());
        let CheckOutcome::Available(factory_switch) =
            offer(manifest(), "v1.0.10", &installed, Channel::Stable).unwrap()
        else {
            panic!("expected Available switch on factory slot");
        };
        assert!(factory_switch.is_channel_switch);
        assert!(!factory_switch.os_base_changed);
        assert!(factory_switch.launcher_changed);

        // Never downgrade a stable release to an older stable release.
        installed.launcher = "1.0.11".into();
        assert!(matches!(offer(manifest_with_os_base("b1-11111111"), "v1.0.10", &installed, Channel::Stable).unwrap(), CheckOutcome::Current));
    }

    #[test]
    fn a_release_says_whether_it_is_a_development_one() {
        // A dev tag needs the dev manifest, and a stable one must not claim to be dev.
        let mut unlabelled = dev_manifest("v1.0.10-dev.4");
        unlabelled.channel = None;
        assert!(offer(unlabelled, "v1.0.10-dev.4", &current(), Channel::Dev).is_err());
        let mut relabelled = manifest();
        relabelled.channel = Some("dev".into());
        assert!(offer(relabelled, "v1.0.10", &current(), Channel::Dev).is_err());
        let mut stable = manifest();
        stable.channel = Some("stable".into());
        assert!(offer(stable, "v1.0.10", &current(), Channel::Stable).is_ok());
        // The dev manifest as dev-release.yml writes it: channel "dev" plus boards.
        let written: Manifest = serde_json::from_str(r#"{"schema_version":1,"tag":"v0.4.59-dev.2","channel":"dev","commit":"0123456789abcdef0123456789abcdef01234567",
            "boards":{"rockchip":{"rk3326":{"image":{"path":"soc/rockchip/rk3326/gizlet-os-rk3326.img.gz","checksum":"soc/rockchip/rk3326/SHA256SUMS","sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","bytes":1}}}},
            "runtime":{"arm64":"runtime/gizlet-runtime-1.sqfs"},"launcher":{"arm64":"launcher/gizlet-launcher-0.4.59-dev.2.gizlet"},
            "ota":{"protocol":3,"arch":"aarch64","runtime_abi":1,
              "runtime":{"path":"runtime/gizlet-runtime-1.sqfs","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","bytes":1},
              "launcher":{"path":"launcher/gizlet-launcher-0.4.59-dev.2.gizlet","sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","bytes":1}}}"#).unwrap();
        let mut installed = current();
        installed.launcher = "0.4.58".into();
        let CheckOutcome::Available(update) = offer(written, "v0.4.59-dev.2", &installed, Channel::Dev).unwrap() else {
            panic!("expected Available");
        };
        assert_eq!(update.tag, "v0.4.59-dev.2");
    }

    #[test]
    fn resolves_local_inbox_target_channel_and_rejects_mismatches() {
        assert_eq!(local_target_channel(&manifest(), "v1.0.10", true).unwrap(), Channel::Stable);
        assert_eq!(local_target_channel(&manifest(), "v1.0.10", false).unwrap(), Channel::Stable);
        assert_eq!(
            local_target_channel(&dev_manifest("v1.0.11-dev.4"), "v1.0.11-dev.4", true).unwrap(),
            Channel::Dev,
        );
        // Pre-channel cards reject dev local inbox updates.
        assert!(local_target_channel(&dev_manifest("v1.0.11-dev.4"), "v1.0.11-dev.4", false).is_err());
        // Tag / manifest mismatches and unlabelled dev manifests are rejected before touching channel state.
        assert!(local_target_channel(&manifest(), "v1.0.11-dev.4", true).is_err());
        let mut unlabelled = dev_manifest("v1.0.11-dev.4");
        unlabelled.channel = None;
        assert!(local_target_channel(&unlabelled, "v1.0.11-dev.4", true).is_err());
        let mut relabelled = manifest();
        relabelled.channel = Some("dev".into());
        assert!(local_target_channel(&relabelled, "v1.0.10", true).is_err());
    }

    #[test]
    fn asks_for_development_releases_only_on_dev() {
        assert_eq!(latest_url("https://gizlet.io", Channel::Stable), "https://gizlet.io/api/v1/os/releases/latest");
        assert_eq!(latest_url("https://gizlet.cc", Channel::Dev), "https://gizlet.cc/api/v1/os/releases/latest?channel=dev");
    }

    #[test]
    fn redirects_only_versioned_gizlet_cc_release_downloads() {
        for name in ["manifest.json", "manifest.json.sig", "runtime/gizlet-runtime-1.sqfs", "launcher/gizlet-launcher-1.0.10-dev.2.gizlet"] {
            let path = format!("/assets/releases/v1.0.10-dev.2/{name}");
            assert_eq!(release_cdn_url(&format!("https://gizlet.cc{path}")), Some(format!("https://dl.gizway.com{path}")));
        }
        for url in [
            "https://gizlet.io/assets/releases/v1.2.3/manifest.json",
            "https://gizlet.cc.example/assets/releases/v1.2.3/manifest.json",
            "http://gizlet.cc/assets/releases/v1.2.3/manifest.json",
            "https://gizlet.cc/api/v1/os/releases/latest",
            "https://gizlet.cc/assets/github.com/a/b/v1.2.3/a.gzl",
            "https://gizlet.cc/assets/releases/latest/manifest.json",
            "https://gizlet.cc/assets/releases/v1.2.3/../manifest.json",
            "https://gizlet.cc/assets/releases/v1.2.3/manifest.json?x",
        ] {
            assert_eq!(release_cdn_url(url), None, "{url}");
        }
    }

    #[test]
    fn validates_cdn_redirect_with_optional_signed_query() {
        let base = "https://dl.gizway.com/assets/releases/v1.2.3/manifest.json";
        assert_eq!(cdn_redirect_target(format!("307\n{base}").as_bytes(), base).as_deref(), Some(base));
        for query in [
            "token=1797242700-abc123-0-0123456789abcdef",
            "t=1797242700&sign=AbC_123+x/y%3D",
            "auth_key=1797242700-0-0-deadbeef&extra=a,b:c~d.e",
        ] {
            let target = format!("{base}?{query}");
            assert_eq!(
                cdn_redirect_target(format!("307\n{target}").as_bytes(), base).as_deref(),
                Some(target.as_str()),
                "{query}",
            );
        }
        let oversized = format!("307\n{base}?token={}", "a".repeat(2049));
        for bad in [
            format!("302\n{base}"),
            format!("307\n{base}?"),
            format!("307\n{base}#fragment"),
            format!("307\n{base}?token=abc#fragment"),
            format!("307\n{base}?token=abc?extra"),
            format!("307\n{base}?token=abc def"),
            format!("307\n{base}?token=abc\r"),
            format!("307\n{base}?token=abc\nnext"),
            format!("307\n{base}?token=%2"),
            format!("307\n{base}?token=%ZZ"),
            format!("307\n{base}?token=[1-2]"),
            format!("307\n{base}?token={{a,b}}"),
            format!("307\n{base}?user@host"),
            format!("307\n{base}.other?token=1"),
            oversized,
        ] {
            assert_eq!(cdn_redirect_target(bad.as_bytes(), base), None, "{bad}");
        }
        assert_eq!(
            redact_url_queries("curl: error fetching https://dl.gizway.com/assets/releases/v1.2.3/manifest.json?token=secret-123 failed"),
            "curl: error fetching https://dl.gizway.com/assets/releases/v1.2.3/manifest.json?<redacted> failed",
        );
    }

    #[test]
    fn the_system_channel_is_stable_unless_set_to_dev() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-channel.XXXXXX")).unwrap();
        assert_eq!(read_channel(&work.0), Channel::Stable);
        write_channel(&work.0, Channel::Dev).unwrap();
        assert_eq!(fs::read_to_string(work.0.join("device/settings/system-channel")).unwrap(), "dev\n");
        assert_eq!(read_channel(&work.0), Channel::Dev);
        fs::write(work.0.join("device/settings/system-channel"), "beta\n").unwrap();
        assert_eq!(read_channel(&work.0), Channel::Stable);
    }

    #[test]
    fn switching_the_system_channel_rewrites_info_json() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-channel-info.XXXXXX")).unwrap();
        let info = || -> serde_json::Value { serde_json::from_slice(&fs::read(crate::inbox::info_path(&work.0)).unwrap()).unwrap() };
        follow_channel(&work.0, Channel::Dev).unwrap();
        assert_eq!(read_channel(&work.0), Channel::Dev);
        assert_eq!(info()["system_channel"], "dev", "desktop Launchers read the new channel before the next boot");
        follow_channel(&work.0, Channel::Stable).unwrap();
        assert_eq!(info()["system_channel"], "stable");
    }

    #[test]
    fn rejects_truncated_and_corrupt_downloads() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-ota-test.XXXXXX")).unwrap();
        let path = work.0.join("image.sqfs");
        fs::write(&path, b"complete").unwrap();
        let artifact = Artifact { path: String::new(), sha256: hash(&path).unwrap(), bytes: 8 };
        assert!(verify_file(&artifact, &path).is_ok());
        fs::write(&path, b"partial").unwrap();
        assert!(verify_file(&artifact, &path).is_err());
        fs::write(&path, b"corrupt!").unwrap();
        assert!(verify_file(&artifact, &path).is_err());
    }

    #[test]
    fn runtime_hash_cache_hits_and_invalidates_on_file_change() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-ota-hash-cache.XXXXXX")).unwrap();
        let img = work.0.join("1.sqfs");
        fs::write(&img, b"runtime-payload-v1").unwrap();
        let expected1 = hash(&img).unwrap();
        assert_eq!(runtime_hash_cached(&work.0, &img), Some(expected1.clone()));
        let cache = runtime_hash_cache_path(&work.0);
        assert!(cache.is_file());
        // Second call hits cache with identical SHA-256.
        assert_eq!(runtime_hash_cached(&work.0, &img), Some(expected1));
        // Updating the image invalidates the cache and returns the new digest.
        fs::write(&img, b"runtime-payload-v2-longer").unwrap();
        let expected2 = hash(&img).unwrap();
        assert_eq!(runtime_hash_cached(&work.0, &img), Some(expected2));
    }

    #[cfg(unix)]
    #[test]
    fn pending_in_reads_valid_staged_release_tag_only() {
        use std::os::unix::fs::symlink;

        let work = Temp::new(&std::env::temp_dir().join("gizlet-ota-pending.XXXXXX")).unwrap();
        assert_eq!(pending_in(&work.0), None);
        let store = work.0.join("device/ota");
        fs::create_dir_all(&store).unwrap();
        symlink("not-a-generation", store.join("pending")).unwrap();
        assert_eq!(pending_in(&work.0), None);
        fs::remove_file(store.join("pending")).unwrap();
        symlink("v0.26.0.a1B2c3", store.join("pending")).unwrap();
        assert_eq!(pending_in(&work.0).as_deref(), Some("v0.26.0"));
        fs::remove_file(store.join("pending")).unwrap();
        symlink("v0.26.1-dev.149.x9Y8z7", store.join("pending")).unwrap();
        assert_eq!(pending_in(&work.0).as_deref(), Some("v0.26.1-dev.149"));
    }

    fn manifest_with_os_base(os_base_id: &str) -> Manifest {
        let mut m = manifest();
        m.ota.as_mut().unwrap().as_object_mut().unwrap().insert(
            "os_base".into(),
            serde_json::json!({
                "format": 1,
                "socs": {
                    "rockchip/rk3326": {
                        "os_base_id": os_base_id,
                        "kernel": { "path": "soc/rockchip/rk3326/ota/Image", "sha256": "1".repeat(64), "bytes": 1000 },
                        "boot_script": { "path": "soc/rockchip/rk3326/ota/boot.scr", "sha256": "2".repeat(64), "bytes": 200 },
                        "dtbs": { "path": "soc/rockchip/rk3326/ota/dtbs.tar", "sha256": "3".repeat(64), "bytes": 300 },
                        "rootfs": { "path": "soc/rockchip/rk3326/ota/rootfs.sqfs", "sha256": "4".repeat(64), "bytes": 4000 },
                        "models": ["Game Console R36S V30", "R36MAX2 (1024x768)"],
                    }
                }
            }),
        );
        m
    }

    #[test]
    fn maps_kernel_release_to_soc_and_validates_os_base_id() {
        assert_eq!(soc_from_kernel_and_cmdline("6.12.1-gizlet-r36s", None), Some("rockchip/rk3326"));
        assert_eq!(soc_from_kernel_and_cmdline("6.12.1-gizlet-rk3566", None), Some("rockchip/rk3566"));
        assert_eq!(soc_from_kernel_and_cmdline("6.12.1-gizlet-h700", Some("root=PARTUUID=48373030-02 ro")), Some("allwinner/h700"));
        assert_eq!(soc_from_kernel_and_cmdline("6.12.1-gizlet-h700", Some("root=PARTUUID=48373033-02 ro")), Some("allwinner/h700-lpddr3"));
        assert_eq!(soc_from_kernel_and_cmdline("6.12.1-gizlet-a133", None), Some("allwinner/a133"));
        assert_eq!(soc_from_kernel_and_cmdline("6.12.1-generic", None), None);
        assert!(valid_os_base_id("b1-0123abcd"));
        for bad in ["b0-0123abcd", "r1-0123abcd", "b1-0123ABCd", "b1-0123abc", "b1-0123abcde", "v1.0.0"] {
            assert!(!valid_os_base_id(bad), "{bad}");
        }
    }

    #[test]
    fn offers_os_base_only_when_id_differs_and_model_matches() {
        let mut installed = current();
        installed.launcher = "1.0.10".into();
        // Legacy factory card (os_base_id == None) gets OS-base even when launcher/runtime match.
        let CheckOutcome::Available(update) = offer(manifest_with_os_base("b1-0123abcd"), "v1.0.10", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available");
        };
        assert!(update.os_base_changed);
        assert!(!update.launcher_changed);
        assert!(!update.runtime_changed);
        assert_eq!(update.bytes(), 1000 + 200 + 300 + 4000 + 1);

        // Matching os_base_id skips OS-base download completely (Launcher-only release stays tiny).
        installed.os_base_id = Some("b1-0123abcd".into());
        assert!(matches!(offer(manifest_with_os_base("b1-0123abcd"), "v1.0.10", &installed, Channel::Stable).unwrap(), CheckOutcome::Current));
        installed.launcher = "1.0.9".into();
        let CheckOutcome::Available(launcher_only) = offer(manifest_with_os_base("b1-0123abcd"), "v1.0.10", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available");
        };
        assert!(!launcher_only.os_base_changed);
        assert!(launcher_only.launcher_changed);
        assert_eq!(launcher_only.bytes(), 1);

        // Model not in allowlist skips OS-base instead of risking a wrong board.
        installed.os_base_id = Some("b1-deadbeef".into());
        installed.model = Some("Unknown Board".into());
        let CheckOutcome::Available(model_skip) = offer(manifest_with_os_base("b1-0123abcd"), "v1.0.10", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available");
        };
        assert!(!model_skip.os_base_changed);

        // Future os_base.format != 1 is gracefully ignored.
        installed.model = Some("Game Console R36S V30".into());
        let mut future_fmt = manifest_with_os_base("b1-0123abcd");
        future_fmt.ota.as_mut().unwrap()["os_base"]["format"] = serde_json::json!(2);
        let CheckOutcome::Available(fmt_skip) = offer(future_fmt, "v1.0.10", &installed, Channel::Stable).unwrap() else {
            panic!("expected Available");
        };
        assert!(!fmt_skip.os_base_changed);

        // Invalid path inside matching SoC os_base is rejected.
        let mut bad_path = manifest_with_os_base("b1-0123abcd");
        bad_path.ota.as_mut().unwrap()["os_base"]["socs"]["rockchip/rk3326"]["kernel"]["path"] = serde_json::json!("../Image");
        assert!(offer(bad_path, "v1.0.10", &installed, Channel::Stable).is_err());
    }

    #[test]
    fn validates_os_base_binaries_and_dtbs_tar() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-osbase-val.XXXXXX")).unwrap();
        let kernel = work.0.join("Image");
        let boot_scr = work.0.join("boot.scr");
        let rootfs = work.0.join("rootfs.sqfs");

        let mut kbytes = vec![0u8; 64];
        kbytes[56..60].copy_from_slice(b"ARM\x64");
        fs::write(&kernel, &kbytes).unwrap();
        let mut sbytes = vec![0u8; 64];
        sbytes[0..4].copy_from_slice(&[0x27, 0x05, 0x19, 0x56]);
        sbytes[30] = 6;
        fs::write(&boot_scr, &sbytes).unwrap();
        fs::write(&rootfs, b"hsqs0000").unwrap();
        assert!(verify_os_base_binaries(&kernel, &boot_scr, &rootfs).is_ok());

        kbytes[56] = b'X';
        fs::write(&kernel, &kbytes).unwrap();
        assert!(verify_os_base_binaries(&kernel, &boot_scr, &rootfs).is_err());
        kbytes[56] = b'A';
        fs::write(&kernel, &kbytes).unwrap();

        sbytes[30] = 2; // IH_TYPE_KERNEL instead of IH_TYPE_SCRIPT
        fs::write(&boot_scr, &sbytes).unwrap();
        assert!(verify_os_base_binaries(&kernel, &boot_scr, &rootfs).is_err());
        sbytes[30] = 6;
        fs::write(&boot_scr, &sbytes).unwrap();

        fs::write(&rootfs, b"bad!0000").unwrap();
        assert!(verify_os_base_binaries(&kernel, &boot_scr, &rootfs).is_err());

        // Valid dtbs.tar extracts cleanly.
        let tar_path = work.0.join("dtbs.tar");
        {
            let mut builder = tar::Builder::new(File::create(&tar_path).unwrap());
            for (name, data) in [
                ("dtbs/board.dtb", b"dtb-payload".as_slice()),
                ("dtbs/boards.json", b"{}".as_slice()),
                ("features", b"os-ota-ab\n".as_slice()),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, data).unwrap();
            }
            builder.finish().unwrap();
        }
        let dest = work.0.join("out");
        let bytes = unpack_and_verify_dtbs_tar(&tar_path, &dest).unwrap();
        assert_eq!(bytes, 11 + 2 + 10);
        assert_eq!(fs::read(dest.join("dtbs/board.dtb")).unwrap(), b"dtb-payload");
        assert_eq!(fs::read(dest.join("features")).unwrap(), b"os-ota-ab\n");

        // Rejects dtbs/selection.txt (must never overwrite user selection) and symlinks.
        let bad_tar = work.0.join("bad.tar");
        {
            let mut builder = tar::Builder::new(File::create(&bad_tar).unwrap());
            let data = b"auto\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "dtbs/selection.txt", &data[..]).unwrap();
            builder.finish().unwrap();
        }
        assert!(unpack_and_verify_dtbs_tar(&bad_tar, &work.0.join("out2")).is_err());

        let sym_tar = work.0.join("sym.tar");
        {
            let mut builder = tar::Builder::new(File::create(&sym_tar).unwrap());
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_cksum();
            builder.append_link(&mut header, "dtbs/board.dtb", "/etc/passwd").unwrap();
            builder.finish().unwrap();
        }
        assert!(unpack_and_verify_dtbs_tar(&sym_tar, &work.0.join("out3")).is_err());
    }

    #[test]
    fn classifies_curl_failures_enospc_and_roundtrips_ota_error_json() {
        assert_eq!(
            classify_curl_failure(Some(6), "curl: (6) Could not resolve host: gizlet.cc"),
            Error::Network { detail: "DNS lookup failed (curl 6)".into() }
        );
        assert_eq!(
            classify_curl_failure(Some(7), "curl: (7) Failed to connect"),
            Error::Network { detail: "connection failed (curl 7)".into() }
        );
        assert_eq!(
            classify_curl_failure(Some(28), "curl: (28) Operation timed out"),
            Error::Network { detail: "connection timed out (curl 28)".into() }
        );
        assert_eq!(
            classify_curl_failure(Some(60), "curl: (60) SSL certificate problem: certificate is not yet valid"),
            Error::Network { detail: "TLS/clock error (curl 60)".into() }
        );
        assert_eq!(
            classify_curl_failure(Some(56), "curl: (56) Recv failure: Connection reset by peer"),
            Error::Network { detail: "connection interrupted (curl 56)".into() }
        );
        assert_eq!(
            classify_curl_failure(Some(56), "curl: (56) Recv failure: Connection reset by peer").to_string(),
            "Download failed: connection interrupted (curl 56)"
        );
        assert_eq!(
            classify_curl_failure(Some(99), "curl: (99) weird").to_string(),
            "Download failed: transfer error (curl 99)"
        );
        assert_eq!(classify_curl_failure(None, "").to_string(), "Download failed");
        assert_eq!(
            classify_curl_failure(
                Some(22),
                "curl: (22) The requested URL returned error: 502 while fetching https://dl.gizway.com/assets/releases/v0.38.0/a?token=secret",
            ),
            Error::Network { detail: "HTTP 502 (curl 22)".into() }
        );
        assert_eq!(
            classify_curl_failure(Some(23), "curl: (23) Failure writing output to destination: No space left on device"),
            Error::NoSpace { partition: None, detail: "write failed: no space left (curl 23)".into() }
        );
        assert_eq!(format_mib_budget(42 * 1024 * 1024 + 1, 18 * 1024 * 1024), "need 43 MiB, 18 MiB free");

        #[cfg(unix)]
        {
            let enospc = io_error(io::Error::from_raw_os_error(libc::ENOSPC));
            assert!(matches!(enospc, Error::NoSpace { partition: None, .. }), "{enospc:?}");
        }

        for sample in [
            Error::Cancelled,
            Error::LowBattery,
            Error::Network { detail: "HTTP 502 (curl 22)".into() },
            Error::NoSpace { partition: Some(SpacePartition::Boot), detail: "need 42 MiB, 18 MiB free".into() },
            Error::NoSpace { partition: Some(SpacePartition::System), detail: "need 280 MiB, 112 MiB free".into() },
            Error::Verification { kind: VerificationKind::Checksum, detail: "Update file checksum mismatch".into() },
            Error::Busy { detail: "Restart to finish the pending update".into() },
            Error::NeedsReflash { tag: "v0.40.0".into(), required_protocol: 4 },
            Error::Other("The data partition is not mounted".into()),
        ] {
            let encoded = serde_json::to_string(&sample).unwrap();
            let decoded: Error = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, sample);
            assert!(!decoded.to_string().is_empty());
            let job_state = jobs::State::Failed(sample.clone());
            let job_json = serde_json::to_string(&job_state).unwrap();
            let job_back: jobs::State = serde_json::from_str(&job_json).unwrap();
            assert_eq!(job_back, job_state);
        }
    }
}
