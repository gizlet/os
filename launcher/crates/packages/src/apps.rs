//! Installed apps: `.gzl` packages and the folders they install into.
//!
//! A `.gzl` is the package of the Gizlet store contract: a zip with
//! `manifest.json` at its root and `CHECKSUMS`, the SHA-256 of every other file
//! (`<64 hex>  <path>` per line). Installing extracts it into
//! `<prefix>/device/packages/apps/<id>/`, where the prefix is `/data` on
//! Gizlet OS, once for every profile. Each app keeps its own files in the
//! current profile's `apps/<id>/` (see [`gizlet_base::profiles`]), which outlive
//! updates and uninstalls. A service package installs into
//! `<prefix>/device/packages/services/<id>/` instead and runs in the
//! background (see [`crate::services`]).
//!
//! The reader accepts only what the store accepts: stored or deflated entries
//! with canonical relative names, no symlinks, devices, encryption or ZIP64,
//! and no two entries landing on the same path.

#[cfg(unix)]
pub mod home;

use gizlet_base::names::is_valid_id;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const MANIFEST: &str = "manifest.json";
pub const ASSET_META: &str = "asset.json";
pub const CHECKSUMS: &str = "CHECKSUMS";
const ASSET_DIRS: &str = "DIRS";
pub const MAX_ASSETS: usize = 8;
pub const MAX_ASSET_PACK_BYTES: u64 = 2 << 30;
const MAX_ENTRIES: usize = 20_000;
const MAX_TOTAL_BYTES: u64 = 8 << 30;
const MAX_SPLIT_UNPACKED: u64 = 4 << 30;
const MAX_MANIFEST_BYTES: u64 = 64 << 10;
/// CHECKSUMS is read whole: one line per file is far below this.
const MAX_CHECKSUMS_BYTES: u64 = 4 << 20;
/// The zip directory is read whole: 20,000 entries with long names fit well below this.
const MAX_DIRECTORY_BYTES: u64 = 16 << 20;
/// Asks the launcher on the screen to start an app: it writes the app's ID here
/// and quits, and its start script runs the app, then the launcher again.
pub const LAUNCH_REQUEST: &str = "/run/gizlet-launch";
pub const LAUNCH_RETURN: &str = "/run/gizlet-launcher-return.json";
/// The running launcher's process ID, for `gizlet start`.
pub const LAUNCHER_PID: &str = "/run/gizlet-launcher.pid";

/// Writes the request the launcher's start script reads. Each request is
/// written to its own file, then renamed over the request, so two at once
/// never publish a partial or each other's ID.
pub fn request_launch(id: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let tmp = format!("{LAUNCH_REQUEST}.{}-{}.new", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let result = fs::write(&tmp, format!("{id}\n")).and_then(|()| fs::rename(&tmp, LAUNCH_REQUEST));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The target triple packages are built for here, or `GIZLET_TARGET`.
pub fn device_target() -> String {
    if let Ok(t) = std::env::var("GIZLET_TARGET") {
        return t;
    }
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "linux" => format!("{arch}-unknown-linux-gnu"),
        "macos" => format!("{arch}-apple-darwin"),
        "windows" => format!("{arch}-pc-windows-msvc"),
        os => format!("{arch}-unknown-{os}"),
    }
}

/// `lite` on handhelds, or `GIZLET_TIER`: `lite` packages run on `lite` and `full`, `full` only on `full`.
/// Targets this device runs, its own first: on Linux, also static musl programs of its CPU.
pub fn device_targets() -> Vec<String> {
    let device = device_target();
    let mut targets = vec![device.clone()];
    if device.contains("-linux-") && !device.ends_with("-musl") {
        targets.push(format!("{}-unknown-linux-musl", device.split('-').next().unwrap_or("")));
    }
    targets
}

pub fn device_tier() -> String {
    std::env::var("GIZLET_TIER").unwrap_or_else(|_| "lite".into())
}

/// Linux runs packages for its C library or static musl ones of the same CPU.
pub fn runs_here(target: &str, device: &str) -> bool {
    if target == device {
        return true;
    }
    let arch = |t: &str| t.split('-').next().unwrap_or("").to_string();
    device.contains("-linux-") && target.ends_with("-unknown-linux-musl") && arch(target) == arch(device)
}

/// What a package is, from its manifest: schema 1 (or no `schema`) is always
/// an app; schema 2 names `app` or `service` in `kind`; schema 3 also allows
/// `runtime` packages and runner/payload/platform fields.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
pub enum Kind {
    /// A foreground program, games included: it is shown on the shelf and takes the screen.
    App,
    /// A background program with no screen: installed under `services/` and
    /// run by the system's service manager, never from the shelf.
    Service,
    /// A shared runtime or runner package: installed under `packages/runtimes/`
    /// across all profiles and never shown on the Games/Apps/Services shelves.
    Runtime,
}

/// Linux desktop session host mode declared by an app in `manifest.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopSession {
    /// Guarded foreground desktop scope (cgroup v2 memory/PID limits, workload
    /// OOM isolation, compositor watchdog, pressure HUD, and filtered removable
    /// media). May also run as a profile's home-screen launcher.
    Guarded,
    /// Superset of [`DesktopSession::Guarded`] adding a private 65536 sub-UID
    /// user namespace and boot-time `overlay/` ownership preservation. Requires
    /// `rootfs` and cannot run as a home-screen launcher.
    Container,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

pub use gizlet_rom::rules::{AssetKind, DetectCheck, DetectRule, StringOrVec};

/// One asset slot declared in a Schema 4 or Schema 5 `manifest.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestAsset {
    pub name: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub mount: String,
    #[serde(default, skip_serializing_if = "AssetKind::is_dir")]
    pub kind: AssetKind,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub download: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub titles: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detect: Vec<DetectRule>,
}

impl ManifestAsset {
    /// Localized display label for this slot, falling back to `title` and then `name`.
    pub fn title_for(&self, lang: &str) -> &str {
        localized(&self.titles, lang)
            .or(self.title.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or(&self.name)
    }

    /// Whether this slot may be bound to a local TF2/disk path (either local-only or carrying `detect` rules).
    pub fn is_local_capable(&self) -> bool {
        !self.download || !self.detect.is_empty()
    }

    /// Hosted `.gzla` size and SHA-256 when `download == true`.
    pub fn hosted_pack(&self) -> Option<(u64, &str)> {
        if !self.download {
            return None;
        }
        Some((self.size?, self.sha256.as_deref()?))
    }

    /// Whether `self` declares the same hosted `.gzla` pack (`name`, `mount`, `size`, `sha256`).
    pub fn same_hosted_pack(&self, other: &ManifestAsset) -> bool {
        self.download
            && other.download
            && self.name == other.name
            && self.mount == other.mount
            && self.size == other.size
            && self.sha256 == other.sha256
    }
}

/// Validated metadata from a `.gzla` archive's root `asset.json` (Schema 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetPackMeta {
    pub id: String,
    pub name: String,
    pub mount: String,
}

/// How one Schema 4/5 hosted asset pack is supplied during installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetSource {
    /// Unpack from a local `.gzla` archive file (verified against manifest `size` + `sha256`).
    File(PathBuf),
    /// Reuse already-installed files from the currently installed package of the same ID
    /// (verified via installed manifest + `.gizlet/assets/<name>.CHECKSUMS` + per-file SHA-256,
    /// then hard-linked into staging with file-copy fallback).
    Reuse,
    /// Schema 5: skip unpacking a `download = true && required = true` slot because an existing
    /// local binding or `asset-index.json` cache hit already satisfies it with 0 B download.
    LocalBypass,
}

/// Progress phase emitted while unpacking and committing a `.gzl` package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnpackStage {
    /// Decompressing and hashing entries from the `.gzl` (and any companion `.gzla` packs).
    Unpacking { done: u64, total: u64 },
    /// Committing the unpacked files (including `mksquashfs` repacking on TF1 exFAT).
    Finalizing,
}

/// One resolved hosted asset pack supplied alongside a Schema 4 or Schema 5 `.gzl` package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetInput {
    pub name: String,
    pub mount: String,
    pub size: u64,
    pub sha256: String,
    pub source: AssetSource,
}

/// Error returned by asset-aware installs so callers can distinguish reusable-asset integrity
/// failures (and seamlessly fall back to downloading that `.gzla`) from fatal install errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallError {
    ReuseInvalid { name: String, reason: String },
    Message(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallError::ReuseInvalid { name, reason } => {
                write!(f, "asset {name} cannot be reused ({reason}); full .gzla pack is required")
            }
            InstallError::Message(msg) => f.write_str(msg),
        }
    }
}

impl From<String> for InstallError {
    fn from(msg: String) -> Self {
        InstallError::Message(msg)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    schema: Option<u32>,
    /// As written; [`Manifest::kind`] reads it after validation.
    #[serde(rename = "kind")]
    declared_kind: Option<String>,
    runtime: Option<u32>,
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub version: String,
    pub tier: String,
    pub target: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub entry: String,
    /// A service's settings program: a full-screen program, run like an app, that configures the service.
    pub settings: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    #[serde(default)]
    pub descriptions: BTreeMap<String, String>,
    /// How much memory the app needs: `heavy` ends the app playing in the
    /// background before it starts. Other values mean nothing yet.
    pub memory_tier: Option<String>,
    /// An app's or runtime's own root filesystem: a SquashFS image in the package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rootfs: Option<String>,
    /// The kernel capabilities a service needs, each one of [`CAPABILITIES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// Schema 3 runner package reference (`repo` or `id`) that executes the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Schema 3 shared runtime dependencies (`repo` or `id`) mounted for the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtimes: Vec<String>,
    /// Schema 3 static arguments forwarded to the runner after `--`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Schema 3 single-filename SquashFS payload image inside the app package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    /// Schema 3 mount identifiers exported in `GIZLET_RUNTIMES_JSON`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mount_names: Vec<String>,
    /// Schema 3 runtime platform (`native`, `port`, `portmaster`, `nes`, `snes`, `gb`, `gba`, `pce`, `wswan`, `psp`, `dc`, `naomi`, `atomiswave`, `fbneo`, `neogeo`, `mame`, `md`, `sms`, `gg`, `sega32x`, `segacd`, `saturn`, `psx`, `n64`, `nds`, `atari2600`, `lynx`, `ngp`, `msx`, `vb`, `gw`, `pico8`, `dos`, `j2me`, `openbor`, `easyrpg`) for `kind = "app"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Optional tags declared by a sideloaded package manifest (Store `origins.json` tags win when present).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Schema 4 shared `.gzla` asset packs referenced by this package, in declared order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<ManifestAsset>,
    /// What an app may ask of the root side once its profile grants it, each one of
    /// [`crate::permissions::Permission`]'s IDs (see [`crate::permissions`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    /// Optional Linux desktop session host mode (`"guarded"` or `"container"`), for apps only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_session: Option<DesktopSession>,
}

/// The capabilities a service may declare: networking only.
pub const CAPABILITIES: [&str; 3] = ["CAP_NET_ADMIN", "CAP_NET_BIND_SERVICE", "CAP_NET_RAW"];

impl Manifest {
    /// The manifest schema version (`1` when omitted).
    pub fn schema(&self) -> u32 {
        self.schema.unwrap_or(1)
    }

    /// The manifest says the app is heavy: `memory_tier = "heavy"`.
    pub fn heavy(&self) -> bool {
        self.memory_tier.as_deref() == Some("heavy")
    }

    pub fn parse(text: &str) -> Result<Manifest, String> {
        if !text.trim_start().starts_with('{') {
            return Err(format!("{MANIFEST} must be a JSON object"));
        }
        let manifest: Manifest = serde_json::from_str(text).map_err(|e| format!("{MANIFEST}: {e}"))?;
        manifest.validate()
    }

    fn validate(self) -> Result<Manifest, String> {
        let schema = self.schema.unwrap_or(1);
        match (schema, self.declared_kind.as_deref()) {
            (1, None | Some("app"))
            | (2, Some("app" | "service"))
            | (3, Some("app" | "service" | "runtime"))
            | (4 | 5, Some("app" | "service")) => {}
            (1, Some(kind)) => return Err(format!("manifest schema 1 is always an app, but it has kind {kind:?}")),
            (2, None) => return Err("manifest schema 2 must name its kind (app or service)".into()),
            (3, None) => return Err("manifest schema 3 must name its kind (app, service, or runtime)".into()),
            (4, None) => return Err("manifest schema 4 must name its kind (app or service)".into()),
            (5, None) => return Err("manifest schema 5 must name its kind (app or service)".into()),
            (4, Some("runtime")) => return Err("manifest schema 4 does not support kind \"runtime\"".into()),
            (5, Some("runtime")) => return Err("manifest schema 5 does not support kind \"runtime\"".into()),
            (2..=5, Some(kind)) => return Err(format!("unsupported package kind {kind:?}")),
            (schema, _) => return Err(format!("unsupported manifest schema {schema}")),
        }
        if schema < 4 && !self.assets.is_empty() {
            return Err("manifest assets require schema 4 or 5".into());
        }
        if schema >= 4 {
            if self.assets.is_empty() {
                return Err(format!("manifest schema {schema} requires non-empty assets"));
            }
            if self.assets.len() > MAX_ASSETS {
                return Err(format!("manifest schema {schema} allows at most {MAX_ASSETS} assets"));
            }
            let mut seen_assets = BTreeSet::new();
            let mut local_mounts: Vec<(&str, &str)> = Vec::new();
            let mut generic_count = 0usize;
            for asset in &self.assets {
                if !is_valid_asset_name(&asset.name) {
                    return Err(format!("asset name {:?} must match ^[a-z0-9][a-z0-9._-]{{0,31}}$ without '..'", asset.name));
                }
                if !seen_assets.insert(asset.name.as_str()) {
                    return Err(format!("asset {:?} is listed twice", asset.name));
                }
                if !is_valid_asset_mount(&asset.mount) {
                    return Err(format!("asset {:?} has invalid mount {:?}", asset.name, asset.mount));
                }
                if schema == 4
                    && (asset.kind != AssetKind::Dir
                        || !asset.download
                        || !asset.required
                        || asset.generic
                        || asset.title.is_some()
                        || !asset.titles.is_empty()
                        || !asset.detect.is_empty())
                {
                    return Err(format!("asset {:?} uses schema 5 fields in a schema 4 manifest", asset.name));
                }
                if asset.kind == AssetKind::File && asset.mount.is_empty() {
                    return Err(format!("file asset {:?} must declare a non-empty mount", asset.name));
                }
                if asset.kind == AssetKind::File && asset.download {
                    return Err(format!(
                        "file asset {:?} must set download = false (hosted .gzla packs are directory archives)",
                        asset.name
                    ));
                }
                if asset.generic {
                    generic_count += 1;
                    if generic_count > 1 {
                        return Err("at most one asset slot may set generic = true".into());
                    }
                    if self.kind() != Kind::App {
                        return Err(format!("asset {:?}: generic = true is only allowed for apps", asset.name));
                    }
                    if self
                        .platform
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(|p| p.is_empty() || p.eq_ignore_ascii_case("native"))
                    {
                        return Err(format!(
                            "asset {:?}: generic = true requires a non-native platform",
                            asset.name
                        ));
                    }
                    if asset.kind != AssetKind::File || asset.download || !asset.required {
                        return Err(format!(
                            "asset {:?}: generic = true requires kind = \"file\", download = false, required = true",
                            asset.name
                        ));
                    }
                    if asset.detect.is_empty() {
                        return Err(format!(
                            "asset {:?}: generic = true requires at least one detect rule",
                            asset.name
                        ));
                    }
                    if self.runner.as_deref().is_none_or(|r| r.trim().is_empty()) {
                        return Err(format!(
                            "asset {:?}: generic = true requires a runner runtime",
                            asset.name
                        ));
                    }
                    if self.entry != asset.mount {
                        return Err(format!(
                            "asset {:?}: entry {:?} must match generic asset mount {:?}",
                            asset.name, self.entry, asset.mount
                        ));
                    }
                    if self.rootfs.is_some() || self.payload.is_some() {
                        return Err(format!(
                            "asset {:?}: generic = true must not declare rootfs or payload",
                            asset.name
                        ));
                    }
                }
                if let Some(title) = &asset.title {
                    if title.chars().count() > 80 {
                        return Err(format!("asset {:?} title exceeds 80 characters", asset.name));
                    }
                }
                for (lang, title) in &asset.titles {
                    if lang.trim().is_empty() || title.chars().count() > 80 {
                        return Err(format!("asset {:?} localized title {lang:?} is invalid or exceeds 80 characters", asset.name));
                    }
                }
                if asset.download {
                    let Some(size) = asset.size else {
                        return Err(format!("hosted asset {:?} requires size", asset.name));
                    };
                    if size == 0 || size > MAX_ASSET_PACK_BYTES {
                        return Err(format!("asset {:?} has invalid size {size}", asset.name));
                    }
                    let Some(sha256) = asset.sha256.as_deref() else {
                        return Err(format!("hosted asset {:?} requires sha256", asset.name));
                    };
                    if !is_sha256_lower(sha256) {
                        return Err(format!("asset {:?} has invalid sha256", asset.name));
                    }
                } else if asset.size.is_some() || asset.sha256.is_some() {
                    return Err(format!("non-hosted asset {:?} must not declare size or sha256", asset.name));
                }
                if !asset.detect.is_empty() {
                    validate_detect_rules_with_generic(asset.kind, &asset.detect, asset.generic)
                        .map_err(|e| format!("asset {:?} detect: {e}", asset.name))?;
                }
                if asset.is_local_capable() {
                    for &(prev_name, prev_mount) in &local_mounts {
                        if mounts_overlap(prev_mount, &asset.mount) {
                            return Err(format!(
                                "local-capable assets {prev_name:?} ({prev_mount:?}) and {:?} ({:?}) have overlapping mounts",
                                asset.name, asset.mount
                            ));
                        }
                    }
                    local_mounts.push((asset.name.as_str(), asset.mount.as_str()));
                }
            }
        }
        if let Some(runtime) = self.runtime.filter(|&runtime| runtime != 1) {
            return Err(format!("unsupported Gizlet runtime {runtime}"));
        }
        for (field, value) in [("name", &self.name), ("version", &self.version)] {
            if value.trim().is_empty() {
                return Err(format!("manifest has no {field}"));
            }
        }
        let kind = self.kind();
        if kind == Kind::Runtime {
            if self.rootfs.as_deref().is_none_or(|r| r.trim().is_empty()) {
                return Err(format!("{} is a runtime and must declare rootfs", self.id));
            }
            if !self.entry.is_empty() {
                if self.entry.trim().is_empty() {
                    return Err("manifest has no entry".into());
                }
                if let Some(problem) = name_problem(&self.entry) {
                    return Err(format!("entry {:?} {problem}", self.entry));
                }
            }
        } else {
            if self.entry.trim().is_empty() {
                return Err("manifest has no entry".into());
            }
            if let Some(problem) = name_problem(&self.entry) {
                return Err(format!("entry {:?} {problem}", self.entry));
            }
        }
        if !is_valid_id(&self.id) {
            return Err(format!(
                "id {:?} must be reverse-DNS: lowercase letters, digits, '-' and '_' in dot-separated parts",
                self.id
            ));
        }
        if !matches!(self.tier.as_str(), "lite" | "full") {
            return Err(format!("tier {:?} must be lite or full", self.tier));
        }
        if self.target.split('-').count() < 3 {
            return Err(format!("target {:?} is not a target triple", self.target));
        }
        for (field, path) in [("settings", self.settings.as_ref()), ("icon", self.icon.as_ref())] {
            if let Some(path) = path {
                if let Some(problem) = name_problem(path) {
                    return Err(format!("{field} {path:?} {problem}"));
                }
            }
        }
        if let Some(payload) = &self.payload {
            if kind != Kind::App {
                return Err(format!("{} is {}, which cannot declare payload", self.id, kind_word(kind)));
            }
            if let Some(problem) = single_filename_problem(payload) {
                return Err(format!("payload {payload:?} {problem}"));
            }
        }
        for name in &self.mount_names {
            if let Some(problem) = single_filename_problem(name) {
                return Err(format!("mount_names entry {name:?} {problem}"));
            }
        }
        if let Some(runner) = &self.runner {
            if let Some(problem) = dep_problem(runner) {
                return Err(format!("runner {runner:?} {problem}"));
            }
        }
        for dep in &self.runtimes {
            if let Some(problem) = dep_problem(dep) {
                return Err(format!("runtime dependency {dep:?} {problem}"));
            }
        }
        if let Some(problem) = crate::permissions::declared_problem(kind, &self.permissions) {
            return Err(format!("{}: {problem}", self.id));
        }
        if let Some(session) = self.desktop_session {
            if kind != Kind::App {
                return Err(format!("{} is {}, which cannot declare desktop_session", self.id, kind_word(kind)));
            }
            if session == DesktopSession::Container && self.rootfs.as_deref().is_none_or(|r| r.trim().is_empty()) {
                return Err(format!("{}: desktop_session \"container\" requires rootfs", self.id));
            }
        }
        Ok(self)
    }

    /// Why the package's `rootfs` or `capabilities` cannot be installed: an
    /// app's or runtime's `rootfs` must be a SquashFS image file in the package,
    /// under a relative path; a service may declare only the capabilities of
    /// [`CAPABILITIES`], each once. Neither belongs to the other kind.
    /// `dir` is the unpacked package, when there is one to look in.
    pub fn privilege_problem(&self, dir: Option<&Path>) -> Option<String> {
        self.rootfs_problem(dir).or_else(|| self.capabilities_problem())
    }

    /// Why the package's `rootfs` or `payload` cannot be mounted; see [`Manifest::privilege_problem`].
    pub fn rootfs_problem(&self, dir: Option<&Path>) -> Option<String> {
        let id = &self.id;
        if self.kind() == Kind::Runtime && self.rootfs.as_deref().is_none_or(|r| r.trim().is_empty()) {
            return Some(format!("{id} is a runtime, which must declare its root filesystem (rootfs)"));
        }
        if let Some(rootfs) = &self.rootfs {
            if self.kind() == Kind::Service {
                return Some(format!("{id} is a service, which cannot have its own root filesystem (rootfs)"));
            }
            if let Some(problem) = name_problem(rootfs) {
                return Some(format!("{id}'s root filesystem (rootfs) {rootfs:?} {problem}"));
            }
            if let Some(dir) = dir {
                if !fs::symlink_metadata(dir.join(rootfs)).is_ok_and(|m| m.file_type().is_file()) {
                    return Some(format!("{id}'s root filesystem (rootfs) {rootfs:?} is not a file in the package"));
                }
            }
        }
        if let Some(payload) = &self.payload {
            if self.kind() != Kind::App {
                return Some(format!("{id} is {}, which cannot declare payload", kind_word(self.kind())));
            }
            if let Some(problem) = single_filename_problem(payload) {
                return Some(format!("{id}'s payload {payload:?} {problem}"));
            }
            if let Some(dir) = dir {
                if !fs::symlink_metadata(dir.join(payload)).is_ok_and(|m| m.file_type().is_file()) {
                    return Some(format!("{id}'s payload {payload:?} is not a file in the package"));
                }
            }
        }
        None
    }

    /// Why the package's `capabilities` cannot be given; see [`Manifest::privilege_problem`].
    pub fn capabilities_problem(&self) -> Option<String> {
        let id = &self.id;
        if !self.capabilities.is_empty() && self.kind() != Kind::Service {
            return Some(format!("{id} is {}; only services may declare capabilities", kind_word(self.kind())));
        }
        let mut seen = BTreeSet::new();
        for capability in &self.capabilities {
            if !CAPABILITIES.contains(&capability.as_str()) {
                return Some(format!(
                    "{id} declares the capability {capability:?}; a service may declare only {}",
                    CAPABILITIES.join(", ")
                ));
            }
            if !seen.insert(capability) {
                return Some(format!("{id} declares the capability {capability} twice"));
            }
        }
        None
    }

    /// The package's kind; valid once the manifest is parsed.
    /// Whether this manifest requires at least one user-supplied local asset (`download == false && required`).
    pub fn requires_local_assets(&self) -> bool {
        self.assets.iter().any(|a| !a.download && a.required)
    }

    /// Whether this manifest defines a generic platform-wide ROM auto-discovery descriptor.
    pub fn is_generic_rom_descriptor(&self) -> bool {
        self.assets.iter().any(|a| a.generic)
    }

    pub fn kind(&self) -> Kind {
        match self.declared_kind.as_deref() {
            Some("service") => Kind::Service,
            Some("runtime") => Kind::Runtime,
            _ => Kind::App,
        }
    }

    pub fn name_for(&self, lang: &str) -> &str {
        localized(&self.names, lang).unwrap_or(&self.name)
    }

    /// The description in `lang`, else the default one, unless there is none.
    pub fn description_for(&self, lang: &str) -> Option<&str> {
        localized(&self.descriptions, lang).or(self.description.as_deref()).filter(|text| !text.trim().is_empty())
    }

    /// `#RRGGBB` as RGB.
    pub fn rgb(&self) -> Option<[u8; 3]> {
        let hex = self.color.as_deref()?.strip_prefix('#')?;
        if hex.len() != 6 {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
        Some([byte(0)?, byte(2)?, byte(4)?])
    }

    /// True when this package is a pure shared-runtime retro ROM shell (no bundled code
    /// payload/rootfs, requires local ROM asset, non-native/non-Port platform).
    /// Native apps and Ports (Stardew/GTA/etc.) return `false` and are never touched by `rom-index`.
    pub fn is_pure_rom_shell(&self) -> bool {
        if self.kind() != Kind::App
            || self.is_generic_rom_descriptor()
            || self.runner.is_none()
            || self.payload.is_some()
            || self.rootfs.is_some()
            || !self.requires_local_assets()
        {
            return false;
        }
        let plat = self
            .platform
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        !plat.is_empty() && !matches!(plat.as_str(), "native" | "port" | "portmaster")
    }

    /// True when this Schema 5 runner app (with no SquashFS `payload`) declares an `entry`
    /// covered by a `download = false` local slot (`kind = "file"` exact match or `kind = "dir"`
    /// prefix match, including `mount == ""`).
    pub fn entry_covered_by_local_slot(&self) -> bool {
        self.entry_covered_by_deferred_slot(&BTreeSet::new())
    }

    /// True when this Schema 5 runner app (with no SquashFS `payload`) declares an `entry`
    /// covered by either a `download = false` local slot or a hosted (`download = true`) slot
    /// whose staging unpack was skipped via [`AssetSource::LocalBypass`].
    pub fn entry_covered_by_deferred_slot(&self, local_bypassed: &BTreeSet<String>) -> bool {
        if self.schema() < 5
            || self.kind() != Kind::App
            || self.runner.is_none()
            || self.payload.is_some()
            || self.entry.is_empty()
        {
            return false;
        }
        self.assets.iter().any(|asset| {
            (!asset.download || local_bypassed.contains(&asset.name))
                && match asset.kind {
                    AssetKind::File => asset.mount == self.entry,
                    AssetKind::Dir => {
                        asset.mount.is_empty()
                            || self.entry.starts_with(&format!("{}/", asset.mount))
                    }
                }
        })
    }
}

/// Why a manifest's package cannot run as an app.
/// `an app`, `a service` or `a runtime`.
pub fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::App => "an app",
        Kind::Service => "a service",
        Kind::Runtime => "a runtime",
    }
}

pub fn not_an_app(manifest: &Manifest) -> String {
    match manifest.kind() {
        Kind::Service => format!("{0} is a service, not an app; start it with `gizlet service start {0}`", manifest.id),
        Kind::Runtime => format!("{0} is a runtime, not an app; it cannot run directly", manifest.id),
        Kind::App => format!("{0} is not an app", manifest.id),
    }
}

/// The bytes of every file under `dir`, links not followed. What cannot be read counts nothing.
pub fn disk_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries.flatten().map(|entry| match entry.file_type() {
        Ok(kind) if kind.is_dir() => disk_size(&entry.path()),
        Ok(kind) if kind.is_file() => entry.metadata().map_or(0, |meta| meta.len()),
        _ => 0,
    }).sum()
}

fn localized<'a>(map: &'a BTreeMap<String, String>, lang: &str) -> Option<&'a str> {
    if let Some(v) = map.get(lang) {
        return Some(v);
    }
    let primary = lang.split(['-', '_']).next().unwrap_or(lang);
    map.iter().find(|(k, _)| k.split(['-', '_']).next() == Some(primary)).map(|(_, v)| v.as_str())
}

fn single_filename_problem(name: &str) -> Option<&'static str> {
    if let Some(problem) = name_problem(name) {
        return Some(problem);
    }
    if name.contains('/') {
        return Some("must be a single filename");
    }
    None
}

fn dep_problem(dep: &str) -> Option<&'static str> {
    if dep.trim().is_empty() {
        return Some("is empty");
    }
    if is_valid_id(dep) || crate::store::is_repo(dep) {
        return None;
    }
    if dep.starts_with('/') || dep.contains(['\\', '\0', '?', '#']) {
        return Some("is not a valid runtime reference");
    }
    if dep.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Some("has an empty, . or .. part");
    }
    None
}

/// Why `name` is not a canonical relative path: `/`-separated, no empty, `.` or `..` parts.
/// `:` is refused too, so no name is a Windows drive path (`C:/...`) or alternate stream.
pub(crate) fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("is empty");
    }
    if name.starts_with('/') || name.contains(['\\', '\0', ':']) {
        return Some("is not a relative path");
    }
    if name.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Some("has an empty, . or .. part");
    }
    // Whatever this platform's paths make of it, every part must stay below the folder.
    if !Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return Some("is not a relative path");
    }
    None
}

pub fn is_valid_asset_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=32).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

/// Valid `assets[].mount`: empty string (app root) or a canonical relative POSIX path that
/// does not touch `.gizlet/` or contain control characters.
pub fn is_valid_asset_mount(mount: &str) -> bool {
    if mount.is_empty() {
        return true;
    }
    if mount.len() > 200 || mount.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    if name_problem(mount).is_some() {
        return false;
    }
    let first = mount.split('/').next().unwrap_or("");
    !first.eq_ignore_ascii_case(".gizlet")
}

/// Canonical filename for a shared asset pack (`<id>-assets-<name>.gzla`).
pub fn asset_file(id: &str, name: &str) -> String {
    format!("{id}-assets-{name}.gzla")
}

/// True when two normalized POSIX mount paths are identical or one is an ancestor of the other
/// (case-insensitively; empty mount `""` is the package root and overlaps every mount).
pub fn mounts_overlap(a: &str, b: &str) -> bool {
    let a = a.to_ascii_lowercase();
    let b = b.to_ascii_lowercase();
    a.is_empty()
        || b.is_empty()
        || a == b
        || a.starts_with(&format!("{b}/"))
        || b.starts_with(&format!("{a}/"))
}

pub(crate) fn is_valid_extension(ext: &str) -> bool {
    let bytes = ext.as_bytes();
    (2..=16).contains(&bytes.len())
        && bytes[0] == b'.'
        && bytes[1..].iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Validates Schema 5 declarative `[[assets.detect]]` rules and their constant-cost limits.
pub fn validate_detect_rules(kind: AssetKind, rules: &[DetectRule]) -> Result<(), String> {
    validate_detect_rules_with_generic(kind, rules, false)
}

/// Validates Schema 5 declarative `[[assets.detect]]` rules; when `generic` is true in `file`
/// mode, optional `dirs` and `exclude` are permitted while `sha256` is forbidden.
pub fn validate_detect_rules_with_generic(
    kind: AssetKind,
    rules: &[DetectRule],
    generic: bool,
) -> Result<(), String> {
    const MAX_DETECT_RULES: usize = 4;
    const MAX_DIRS: usize = 8;
    const MAX_FILES: usize = 16;
    const MAX_EXCLUDE: usize = 8;
    const MAX_EXTENSIONS: usize = 8;
    const MAX_HASHES: usize = 16;
    const MAX_CHECKS: usize = 4;
    const MAX_OFFSET: u64 = 1024 * 1024;
    const MAX_HEAD_BYTES: u64 = 65_536;
    const MAX_PATTERN_BYTES: usize = 64;
    const MAX_ZIP_ENTRIES: usize = 8;

    if rules.len() > MAX_DETECT_RULES {
        return Err(format!("at most {MAX_DETECT_RULES} detect rules are allowed"));
    }
    for (idx, rule) in rules.iter().enumerate() {
        if rule.checks.len() > MAX_CHECKS {
            return Err(format!("rule #{idx} allows at most {MAX_CHECKS} checks"));
        }
        match kind {
            AssetKind::Dir => {
                if rule.steam_app_id == Some(0) {
                    return Err(format!("rule #{idx} steam_app_id must be a positive integer"));
                }
                if rule.dirs.len() > MAX_DIRS {
                    return Err(format!("rule #{idx} allows at most {MAX_DIRS} dirs"));
                }
                for dir in &rule.dirs {
                    if let Some(problem) = single_filename_problem(dir) {
                        return Err(format!("rule #{idx} dir {dir:?} {problem}"));
                    }
                }
                if rule.files.is_empty() || rule.files.len() > MAX_FILES {
                    return Err(format!("rule #{idx} must list 1..={MAX_FILES} files"));
                }
                for f in &rule.files {
                    if let Some(problem) = name_problem(f) {
                        return Err(format!("rule #{idx} file {f:?} {problem}"));
                    }
                }
                if rule.exclude.len() > MAX_EXCLUDE {
                    return Err(format!("rule #{idx} allows at most {MAX_EXCLUDE} exclude entries"));
                }
                for ex in &rule.exclude {
                    if let Some(problem) = name_problem(ex) {
                        return Err(format!("rule #{idx} exclude {ex:?} {problem}"));
                    }
                }
                if !rule.root.is_empty() {
                    if let Some(problem) = name_problem(&rule.root) {
                        return Err(format!("rule #{idx} root {:?} {problem}", rule.root));
                    }
                }
                if !rule.extensions.is_empty() || !rule.sha256.is_empty() {
                    return Err(format!("rule #{idx} dir rules cannot use extensions or sha256"));
                }
            }
            AssetKind::File => {
                if rule.extensions.is_empty() || rule.extensions.len() > MAX_EXTENSIONS {
                    return Err(format!("rule #{idx} must list 1..={MAX_EXTENSIONS} extensions"));
                }
                for ext in &rule.extensions {
                    if !is_valid_extension(ext) {
                        return Err(format!("rule #{idx} invalid extension {ext:?}"));
                    }
                }
                if generic {
                    if !rule.sha256.is_empty() {
                        return Err(format!("rule #{idx} generic rules cannot use sha256"));
                    }
                    if rule.steam_app_id.is_some() || !rule.files.is_empty() || !rule.root.is_empty() {
                        return Err(format!("rule #{idx} generic file rules cannot use steam_app_id, files, or root"));
                    }
                    if rule.dirs.len() > MAX_DIRS {
                        return Err(format!("rule #{idx} allows at most {MAX_DIRS} dirs"));
                    }
                    for dir in &rule.dirs {
                        if let Some(problem) = single_filename_problem(dir) {
                            return Err(format!("rule #{idx} dir {dir:?} {problem}"));
                        }
                    }
                    if rule.exclude.len() > MAX_EXCLUDE {
                        return Err(format!("rule #{idx} allows at most {MAX_EXCLUDE} exclude entries"));
                    }
                    for ex in &rule.exclude {
                        if let Some(problem) = name_problem(ex) {
                            return Err(format!("rule #{idx} exclude {ex:?} {problem}"));
                        }
                    }
                } else {
                    if rule.sha256.len() > MAX_HASHES {
                        return Err(format!("rule #{idx} allows at most {MAX_HASHES} sha256 entries"));
                    }
                    for h in &rule.sha256 {
                        if !is_sha256_lower(h) {
                            return Err(format!("rule #{idx} invalid sha256 {h:?}"));
                        }
                    }
                    if rule.steam_app_id.is_some()
                        || !rule.dirs.is_empty()
                        || !rule.files.is_empty()
                        || !rule.exclude.is_empty()
                        || !rule.root.is_empty()
                    {
                        return Err(format!("rule #{idx} file rules cannot use dir fields"));
                    }
                }
            }
        }
        for (cidx, check) in rule.checks.iter().enumerate() {
            match kind {
                AssetKind::Dir => {
                    let Some(file) = check.file.as_deref() else {
                        return Err(format!("rule #{idx} check #{cidx} requires file in dir mode"));
                    };
                    if !rule.files.iter().any(|f| f.eq_ignore_ascii_case(file)) {
                        return Err(format!("rule #{idx} check #{cidx} file {file:?} must be listed in files"));
                    }
                }
                AssetKind::File => {
                    if check.file.is_some() {
                        return Err(format!("rule #{idx} check #{cidx} must omit file in file mode"));
                    }
                }
            }
            if let (Some(min), Some(max)) = (check.min_bytes, check.max_bytes) {
                if min > max {
                    return Err(format!("rule #{idx} check #{cidx} min_bytes > max_bytes"));
                }
            }
            match (check.offset, &check.equals) {
                (Some(off), Some(eq)) => {
                    if off > MAX_OFFSET {
                        return Err(format!("rule #{idx} check #{cidx} offset exceeds 1 MiB"));
                    }
                    if eq.0.is_empty() || eq.0.len() > MAX_HASHES {
                        return Err(format!("rule #{idx} check #{cidx} equals must have 1..={MAX_HASHES} items"));
                    }
                    for s in &eq.0 {
                        if s.is_empty() || s.len() > MAX_PATTERN_BYTES {
                            return Err(format!("rule #{idx} check #{cidx} equals item length must be 1..={MAX_PATTERN_BYTES}"));
                        }
                    }
                }
                (None, None) => {}
                _ => return Err(format!("rule #{idx} check #{cidx} offset and equals must appear together")),
            }
            if let Some(contains) = &check.contains {
                if contains.0.is_empty() || contains.0.len() > MAX_HASHES {
                    return Err(format!("rule #{idx} check #{cidx} contains must have 1..={MAX_HASHES} items"));
                }
                for s in &contains.0 {
                    if s.is_empty() || s.len() > MAX_PATTERN_BYTES {
                        return Err(format!("rule #{idx} check #{cidx} contains item length must be 1..={MAX_PATTERN_BYTES}"));
                    }
                }
            }
            if let Some(head) = check.head_bytes {
                if head == 0 || head > MAX_HEAD_BYTES {
                    return Err(format!("rule #{idx} check #{cidx} head_bytes must be 1..={MAX_HEAD_BYTES}"));
                }
            }
            if check.zip_entries.len() > MAX_ZIP_ENTRIES {
                return Err(format!("rule #{idx} check #{cidx} allows at most {MAX_ZIP_ENTRIES} zip_entries"));
            }
            for ze in &check.zip_entries {
                if let Some(problem) = name_problem(ze) {
                    return Err(format!("rule #{idx} check #{cidx} zip_entry {ze:?} {problem}"));
                }
            }
            if check.head_sha256.len() > MAX_HASHES {
                return Err(format!("rule #{idx} check #{cidx} allows at most {MAX_HASHES} head_sha256 entries"));
            }
            for h in &check.head_sha256 {
                if !is_sha256_lower(h) {
                    return Err(format!("rule #{idx} check #{cidx} invalid head_sha256 {h:?}"));
                }
            }
            let has_any = check.min_bytes.is_some()
                || check.max_bytes.is_some()
                || check.offset.is_some()
                || check.contains.is_some()
                || !check.zip_entries.is_empty()
                || !check.head_sha256.is_empty();
            if !has_any {
                return Err(format!("rule #{idx} check #{cidx} specifies no condition"));
            }
        }
    }
    Ok(())
}

pub(crate) fn is_sha256_lower(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_gizlet_reserved(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    first.eq_ignore_ascii_case(".gizlet")
}

fn has_manifest_basename(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|seg| seg.eq_ignore_ascii_case(MANIFEST))
}

fn join_mount(mount: &str, rel: &str) -> String {
    if mount.is_empty() {
        rel.to_string()
    } else {
        format!("{mount}/{rel}")
    }
}

/// 6: per-volume single-level `(entry_name, mtime, size)` index (exFAT-safe, no `nlink`),
/// supporting user-renamed app directories and directly dropped pending `.gzl` files.
const LIBRARY_INDEX_VERSION: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CachedEntryKind {
    Dir,
    GzlFile,
}

#[derive(Serialize, Deserialize)]
struct LibraryIndex {
    version: u32,
    #[serde(default)]
    volume_key: String,
    entries: Vec<CachedAppEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedAppEntry {
    /// Entry filename inside `<volume>/apps/` (either canonical `<id>`, user-renamed folder, or `<name>.gzl`).
    entry_name: String,
    kind: CachedEntryKind,
    /// `manifest.json` mtime (for `Dir`) or `.gzl` file mtime (for `GzlFile`).
    manifest_mtime: (u64, u32),
    /// `manifest.json` size (for `Dir`) or `.gzl` file size (for `GzlFile`).
    manifest_size: u64,
    icon_stamp: Option<((u64, u32), u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cached_icon: Option<PathBuf>,
    manifest: Manifest,
}

fn sys_time_pair(time: SystemTime) -> Option<(u64, u32)> {
    let dur = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

fn pair_to_sys_time((secs, nanos): (u64, u32)) -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::new(secs, nanos)
}

/// Which version of a file an icon was loaded from: an update or a
/// reinstall writes a new file, with another time or size.
pub type FileId = (SystemTime, u64);

/// Summary of an installed runtime package for Settings -> Runtimes inspection.
#[derive(Clone, Debug)]
pub struct RuntimeUsage {
    pub package: App,
    pub size: u64,
    pub repo: Option<String>,
    pub dependents: Vec<String>,
    pub mounted: bool,
}

/// An installed package: an app, or a service under `services/`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct App {
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// When it was installed or updated.
    pub installed: SystemTime,
    /// Resolved path of `manifest.icon` when it existed as a file at scan time.
    pub icon_path: Option<PathBuf>,
    /// File version `(modified, len)` recorded at scan time so rendering never calls `stat()`.
    pub icon_stamp: Option<FileId>,
    /// Stable identifier of the storage volume holding this package (e.g. `"tf1"` or `"system"`).
    #[serde(default)]
    pub volume_key: String,
    /// Human-readable label of the storage volume (e.g. `"TF1"` or `"System"`).
    #[serde(default)]
    pub volume_label: String,
    /// Non-`None` when the user dropped a `.gzl` archive directly into `/media/tf1/apps/` and
    /// it has not been unpacked on first launch yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_gzl: Option<PathBuf>,
    /// Cached `(mtime, len)` of `pending_gzl` populated off-thread by `Library::scan()`
    /// so the UI loop never runs synchronous `symlink_metadata` per frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_gzl_stamp: Option<(SystemTime, u64)>,
}

impl App {
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    pub fn entry(&self) -> PathBuf {
        self.dir.join(&self.manifest.entry)
    }

    /// True when this app represents a directly dropped `.gzl` file waiting for first-launch unpack.
    pub fn is_pending_gzl(&self) -> bool {
        self.pending_gzl.is_some()
    }

    /// True when this app is a pure shared-runtime retro ROM shell (eligible for `rom-index`
    /// management; native apps and Ports return `false`).
    pub fn is_pure_rom_shell(&self) -> bool {
        self.manifest.is_pure_rom_shell()
    }

    /// A service's settings program, when its manifest names one.
    pub fn settings(&self) -> Option<PathBuf> {
        self.manifest.settings.as_ref().map(|s| self.dir.join(s))
    }

    pub fn icon(&self) -> Option<PathBuf> {
        self.icon_path.clone()
    }

    /// Cached icon path and version stamp from scan time (zero `stat()`).
    pub fn icon_ref(&self) -> Option<(&Path, Option<FileId>)> {
        self.icon_path.as_deref().map(|path| (path, self.icon_stamp))
    }
}

/// O(1) directory index over `apps_rw_dir()` built in a single `read_dir` pass while holding
/// `Library::lock_waiting()`. Used by `rom_index::materialize_rom_shells_batch`.
pub(crate) struct WritableAppsIndex {
    apps_rw: PathBuf,
    dir_by_id: HashMap<String, PathBuf>,
    pending_gzl_ids: HashSet<String>,
    occupied_names: HashSet<String>,
}

impl WritableAppsIndex {
    pub(crate) fn existing_dir(&self, id: &str) -> Option<&PathBuf> {
        if self.pending_gzl_ids.contains(id) {
            return None;
        }
        self.dir_by_id.get(id)
    }

    pub(crate) fn resolve_for_write(&self, id: &str) -> Result<PathBuf, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not a valid app ID"));
        }
        if self.pending_gzl_ids.contains(id) {
            return Err(format!("{id} is a pending .gzl package"));
        }
        if let Some(existing) = self.dir_by_id.get(id) {
            return Ok(existing.clone());
        }
        if self.occupied_names.contains(id) {
            return Err(format!(
                "cannot write {id}: {} is occupied by another entry",
                self.apps_rw.join(id).display()
            ));
        }
        Ok(self.apps_rw.join(id))
    }

    pub(crate) fn record_created(&mut self, id: &str, dir: PathBuf) {
        if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
            self.occupied_names.insert(name.to_owned());
        }
        self.dir_by_id.insert(id.to_owned(), dir);
    }

    pub(crate) fn record_removed(&mut self, id: &str) {
        if let Some(dir) = self.dir_by_id.remove(id) {
            if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
                self.occupied_names.remove(name);
            }
        }
    }
}

/// The apps under `/media/tf1/apps` (4-partition TF1) or `<prefix>/device/packages/apps`
/// (3-partition / desktop) and the services/runtimes under `<prefix>/device/packages/`,
/// shared by every profile, with the current profile's data.
pub struct Library {
    prefix: PathBuf,
    profile: PathBuf,
    manager: Box<dyn crate::services::Manager>,
    run_dir: PathBuf,
    tf1: Option<crate::storage_v2::Tf1Volume>,
}

impl Library {
    /// The prefix is made absolute, since apps run in their own folder.
    pub fn new(prefix: PathBuf) -> Library {
        Library::with_manager(prefix, crate::services::system_manager(), PathBuf::from(crate::services::RUN_DIR))
    }

    /// A library with an explicit TF1 volume configuration (primarily for deterministic tests).
    pub fn with_tf1(prefix: PathBuf, tf1: Option<crate::storage_v2::Tf1Volume>) -> Library {
        let mut lib = Library::with_manager(
            prefix,
            crate::services::system_manager(),
            PathBuf::from(crate::services::RUN_DIR),
        );
        lib.tf1 = tf1;
        lib
    }

    /// A library whose services run under `manager`, with their runtime folders in `run_dir`.
    pub fn with_manager(prefix: PathBuf, manager: Box<dyn crate::services::Manager>, run_dir: PathBuf) -> Library {
        let prefix = std::path::absolute(&prefix).unwrap_or(prefix);
        let profile = gizlet_base::profiles::Profiles::new(prefix.clone()).current_dir_or_mount();
        let tf1 = crate::storage_v2::detect_tf1(&prefix);
        Library { prefix, profile, manager, run_dir, tf1 }
    }

    pub fn open() -> Library {
        Library::new(gizlet_base::paths::prefix())
    }

    /// Active 4-partition TF1 volume, if mounted and ready.
    pub fn tf1(&self) -> Option<&crate::storage_v2::Tf1Volume> {
        self.tf1.as_ref()
    }

    /// Always `<prefix>/device/packages/apps` on the ext4 system state partition.
    /// Holds legacy 3-partition apps and all `.lock` / `.running-<id>` files (zero hidden
    /// pollution on exFAT TF1).
    pub fn legacy_apps_dir(&self) -> PathBuf {
        self.device_dir().join("packages/apps")
    }

    /// Directory holding `.lock` and `.running-<id>` files for apps (always ext4).
    pub fn apps_lock_dir(&self) -> PathBuf {
        self.legacy_apps_dir()
    }

    pub fn prefix(&self) -> &Path {
        &self.prefix
    }

    /// The current profile's folder: `/run/gizlet/profile` on Gizlet OS.
    pub fn profile(&self) -> &Path {
        &self.profile
    }

    /// `<prefix>/device`: what every profile shares.
    pub fn device_dir(&self) -> PathBuf {
        self.prefix.join("device")
    }

    pub(crate) fn manager(&self) -> &dyn crate::services::Manager {
        self.manager.as_ref()
    }

    pub(crate) fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    /// Public directory where user apps live (`/media/tf1/apps` on 4-partition TF1,
    /// `<prefix>/device/packages/apps` otherwise).
    pub fn apps_dir(&self) -> PathBuf {
        match &self.tf1 {
            Some(tf1) => tf1.apps_public_dir(),
            None => self.legacy_apps_dir(),
        }
    }

    /// Writable directory where Launcher/Store installs and removes user apps
    /// (`/run/gizlet/tf1-rw/mnt/apps` on 4-partition TF1, `<prefix>/device/packages/apps` otherwise).
    pub fn apps_rw_dir(&self) -> PathBuf {
        match &self.tf1 {
            Some(tf1) => tf1.apps_rw_dir(),
            None => self.legacy_apps_dir(),
        }
    }

    pub fn runtimes_dir(&self) -> PathBuf {
        self.device_dir().join("packages/runtimes")
    }

    /// Rejects installing or provisioning an app whose ID is already occupied by a
    /// service or runtime package.
    pub fn check_app_kind_conflict(&self, id: &str) -> Result<(), String> {
        if self.services_dir().join(id).exists() {
            return Err(format!("{id} is installed as a service; uninstall it first"));
        }
        if self.runtimes_dir().join(id).exists() {
            return Err(format!("{id} is installed as a runtime; uninstall it first"));
        }
        Ok(())
    }

    pub fn runtime_origin_path(&self, id: &str) -> PathBuf {
        self.runtimes_dir().join(id).join("origin.json")
    }

    /// Reads the Store repository recorded in `<runtimes>/<id>/origin.json`, if present.
    pub fn runtime_origin_repo(&self, id: &str) -> Option<String> {
        #[derive(Deserialize)]
        struct RuntimeOriginRepo {
            repo: String,
        }
        let bytes = fs::read(self.runtime_origin_path(id)).ok()?;
        let parsed: RuntimeOriginRepo = serde_json::from_slice(&bytes).ok()?;
        (!parsed.repo.trim().is_empty()).then_some(parsed.repo)
    }

    /// Installed runtime packages under `packages/runtimes/`, sorted by ID.
    pub fn runtimes(&self) -> Vec<App> {
        let root = self.runtimes_dir();
        let Ok(entries) = fs::read_dir(&root) else { return Vec::new() };
        let mut found: Vec<App> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || !is_valid_id(&name) || !e.file_type().is_ok_and(|t| t.is_dir()) {
                    return None;
                }
                let rt = self.load(&e.path()).ok()?;
                (rt.manifest.kind() == Kind::Runtime && rt.manifest.id == name).then_some(rt)
            })
            .collect();
        found.sort_by(|a, b| a.id().cmp(b.id()));
        found
    }

    /// Loads an installed runtime package by ID.
    pub fn find_runtime(&self, id: &str) -> Result<App, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not a runtime ID"));
        }
        let dir = self.runtimes_dir().join(id);
        let rt = self.load(&dir)?;
        if rt.manifest.kind() != Kind::Runtime {
            return Err(format!("{id} is {}, not a runtime", kind_word(rt.manifest.kind())));
        }
        Ok(rt)
    }

    /// Resolves a `runner` or `runtimes` dependency string (`id` or `origin.json` `repo`)
    /// to its installed package under `packages/runtimes/`.
    pub fn resolve_runtime(&self, spec: &str) -> Result<App, String> {
        for rt in self.runtimes() {
            if rt.id() == spec {
                return Ok(rt);
            }
            if self.runtime_origin_repo(rt.id()).is_some_and(|repo| repo.eq_ignore_ascii_case(spec)) {
                return Ok(rt);
            }
        }
        Err(format!("missing runtime dependency {spec}"))
    }

    pub fn runtime_matches_spec(&self, rt: &App, spec: &str) -> bool {
        rt.id() == spec || self.runtime_origin_repo(rt.id()).is_some_and(|repo| repo.eq_ignore_ascii_case(spec))
    }

    /// Acquires the shared running lock for the runtime matching `spec` BEFORE reading its
    /// manifest, then reloads the locked package so concurrent updates cannot race.
    pub fn lock_and_load_runtime(&self, spec: &str) -> Result<(File, App), String> {
        let mut id = self.resolve_runtime(spec)?.id().to_owned();
        for _ in 0..2 {
            if !self.runtimes_dir().is_dir() {
                return Err(format!("missing runtime dependency {spec}"));
            }
            let lock = self
                .hold_running(&self.runtimes_dir(), &id)
                .map_err(|e| format!("cannot lock runtime {id}: {e}"))?;
            if let Ok(rt) = self.find_runtime(&id) {
                if self.runtime_matches_spec(&rt, spec) {
                    return Ok((lock, rt));
                }
            }
            drop(lock);
            id = self.resolve_runtime(spec)?.id().to_owned();
        }
        Err(format!("missing runtime dependency {spec}"))
    }

    /// Installed app IDs (and services, if any) that reference the runtime `runtime_id`.
    pub fn runtime_dependents(&self, runtime_id: &str) -> Vec<String> {
        let Ok(rt) = self.find_runtime(runtime_id) else { return Vec::new() };
        let origin_repo = self.runtime_origin_repo(runtime_id);
        let all_runtimes = self.runtimes();
        let mut active: BTreeSet<String> = BTreeSet::new();
        let mut direct_for_target = Vec::new();
        let services: Vec<App> = self.services().unwrap_or_default().into_iter().map(|s| s.package).collect();
        for pkg in self.scan().into_iter().chain(services) {
            let mut hits_target = false;
            for dep in pkg.manifest.runner.iter().chain(&pkg.manifest.runtimes) {
                if dep == runtime_id || origin_repo.as_ref().is_some_and(|r| r.eq_ignore_ascii_case(dep)) {
                    hits_target = true;
                }
                for cand in &all_runtimes {
                    if self.runtime_matches_spec(cand, dep) {
                        active.insert(cand.id().to_owned());
                    }
                }
            }
            if hits_target {
                direct_for_target.push(pkg.id().to_owned());
            }
        }
        // Transitive runtime references from other reachable runtimes keep `runtime_id` referenced too.
        let mut queue: Vec<String> = active.iter().cloned().collect();
        while let Some(id) = queue.pop() {
            if let Some(pkg) = all_runtimes.iter().find(|r| r.id() == id) {
                for dep in pkg.manifest.runner.iter().chain(&pkg.manifest.runtimes) {
                    if dep == rt.id() || origin_repo.as_ref().is_some_and(|r| r.eq_ignore_ascii_case(dep)) {
                        if !direct_for_target.contains(&id) {
                            direct_for_target.push(id.clone());
                        }
                    }
                    for cand in &all_runtimes {
                        if self.runtime_matches_spec(cand, dep) && active.insert(cand.id().to_owned()) {
                            queue.push(cand.id().to_owned());
                        }
                    }
                }
            }
        }
        direct_for_target.sort();
        direct_for_target.dedup();
        direct_for_target
    }

    /// Resolves `app`'s `runner` package and deduplicated transitive `runtimes` packages in BFS
    /// order, handling cycles cleanly and validating each runtime's `rootfs`.
    pub fn resolve_runner_deps(&self, app: &App) -> Result<(App, Vec<App>), String> {
        let Some(runner_spec) = app.manifest.runner.as_deref() else {
            return Err(format!("{} does not declare a runner", app.id()));
        };
        let runner = self.resolve_runtime(runner_spec)?;
        if runner.manifest.entry.trim().is_empty() {
            return Err(format!("runner {} declares no entry", runner.id()));
        }
        if let Some(problem) = runner.manifest.rootfs_problem(Some(&runner.dir)) {
            return Err(problem);
        }
        let mut deps = Vec::new();
        let mut seen = BTreeSet::new();
        let mut expanded = BTreeSet::from([runner.id().to_owned()]);
        let mut queue: VecDeque<String> = app
            .manifest
            .runtimes
            .iter()
            .chain(&runner.manifest.runtimes)
            .cloned()
            .collect();
        while let Some(spec) = queue.pop_front() {
            let rt = self.resolve_runtime(&spec)?;
            if let Some(problem) = rt.manifest.rootfs_problem(Some(&rt.dir)) {
                return Err(problem);
            }
            if seen.insert(rt.id().to_owned()) {
                deps.push(rt.clone());
            }
            if expanded.insert(rt.id().to_owned()) {
                for transitive in rt.manifest.runner.iter().chain(&rt.manifest.runtimes) {
                    queue.push_back(transitive.clone());
                }
            }
        }
        Ok((runner, deps))
    }

    /// System data runtimes (such as `io.gizlet.runtime-rom-index`) that are never
    /// referenced by individual app manifests and must be exempted from runtime GC.
    pub const SYSTEM_DATA_RUNTIMES: &'static [&'static str] = &["io.gizlet.runtime-rom-index"];

    /// Removes unreferenced, unmounted runtimes under `packages/runtimes/` under the library lock.
    pub fn gc_runtimes(&self) -> Vec<String> {
        let Some(_lock) = self.lock(true) else { return Vec::new() };
        self.recover();
        self.gc_runtimes_locked()
    }

    fn gc_runtimes_locked(&self) -> Vec<String> {
        let root = self.runtimes_dir();
        if !root.is_dir() {
            return Vec::new();
        }
        let all_runtimes = self.runtimes();
        if all_runtimes.is_empty() {
            return Vec::new();
        }
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        let services: Vec<App> = self.services().unwrap_or_default().into_iter().map(|s| s.package).collect();
        let mut frontier: Vec<App> = Vec::new();
        for pkg in self.scan().into_iter().chain(services) {
            for dep in pkg.manifest.runner.iter().chain(&pkg.manifest.runtimes) {
                for rt in &all_runtimes {
                    if self.runtime_matches_spec(rt, dep) && referenced.insert(rt.id().to_owned()) {
                        frontier.push(rt.clone());
                    }
                }
            }
        }
        while let Some(pkg) = frontier.pop() {
            for dep in pkg.manifest.runner.iter().chain(&pkg.manifest.runtimes) {
                for rt in &all_runtimes {
                    if self.runtime_matches_spec(rt, dep) && referenced.insert(rt.id().to_owned()) {
                        frontier.push(rt.clone());
                    }
                }
            }
        }
        let mut removed = Vec::new();
        for rt in all_runtimes {
            let id = rt.id().to_owned();
            if referenced.contains(&id)
                || Self::SYSTEM_DATA_RUNTIMES.iter().any(|sys| *sys == id)
                || crate::layout::is_runtime_mounted(&id)
            {
                continue;
            }
            let Ok(_unused) = self.not_running(&root, &id) else { continue };
            let trash = root.join(format!(".remove-{}-{}", id, std::process::id()));
            if fs::rename(&rt.dir, &trash).is_ok() {
                let _ = gizlet_base::sync_dir(&root);
                let _ = fs::remove_dir_all(&trash);
                let _ = gizlet_base::sync_dir(&root);
                removed.push(id);
            }
        }
        removed
    }

    /// Installed runtimes together with size on disk, Store repo (if any), and referencing apps.
    pub fn scan_runtimes(&self) -> Vec<RuntimeUsage> {
        let apps = self.scan();
        self.scan_runtimes_with_apps(&apps)
    }

    /// Like [`Self::scan_runtimes`], reusing an already-scanned `apps` slice and reading
    /// installed service manifests directly without spawning `systemctl show`.
    pub fn scan_runtimes_with_apps(&self, apps: &[App]) -> Vec<RuntimeUsage> {
        let runtimes = self.runtimes();
        if runtimes.is_empty() {
            return Vec::new();
        }
        let repos: Vec<Option<String>> = runtimes.iter().map(|rt| self.runtime_origin_repo(rt.id())).collect();
        let services = self.service_packages();
        let mut out = Vec::with_capacity(runtimes.len());
        for (i, rt) in runtimes.into_iter().enumerate() {
            let repo = repos[i].clone();
            let mut dependents = Vec::new();
            for pkg in apps.iter().chain(services.iter()) {
                let hits = pkg.manifest.runner.iter().chain(&pkg.manifest.runtimes).any(|dep| {
                    dep == rt.id() || repo.as_ref().is_some_and(|r| r.eq_ignore_ascii_case(dep))
                });
                if hits {
                    dependents.push(pkg.id().to_owned());
                }
            }
            dependents.sort();
            dependents.dedup();
            let size = disk_size(&rt.dir);
            let mounted = crate::layout::is_runtime_mounted(rt.id());
            out.push(RuntimeUsage { package: rt, size, repo, dependents, mounted });
        }
        out
    }

    /// The app's own files in the current profile (`GIZLET_SAVE_DIR`).
    pub fn saves(&self, id: &str) -> PathBuf {
        self.profile.join("apps").join(id)
    }

    /// Device-wide shared data directory visible to app `id` (`GIZLET_SHARED_DIR`):
    /// `/media/tf1/shared/<id>` on 4-partition TF1, `<prefix>/device/shared/<id>` otherwise.
    pub fn shared(&self, id: &str) -> PathBuf {
        match &self.tf1 {
            Some(tf1) => tf1.shared_public_dir().join(id),
            None => self.device_dir().join("shared").join(id),
        }
    }

    /// Writable root directory holding all apps' shared folders.
    pub fn shared_root_rw(&self) -> PathBuf {
        match &self.tf1 {
            Some(tf1) => tf1.shared_rw_dir(),
            None => self.device_dir().join("shared"),
        }
    }

    /// Writable shared directory for app `id` (used by Launcher, Store, Downloads, and cleanup).
    pub fn shared_rw(&self, id: &str) -> PathBuf {
        self.shared_root_rw().join(id)
    }

    /// True if `shared/<id>` exists and contains at least one entry.
    pub fn has_shared_data(&self, id: &str) -> bool {
        if !is_valid_id(id) {
            return false;
        }
        let dir = self.shared_rw(id);
        fs::read_dir(&dir).ok().is_some_and(|mut rd| rd.next().is_some())
    }

    /// Total byte size of regular files inside `shared/<id>` (0 if missing or empty).
    pub fn shared_data_size(&self, id: &str) -> u64 {
        if !is_valid_id(id) {
            return 0;
        }
        let dir = self.shared_rw(id);
        if !dir.is_dir() {
            return 0;
        }
        fn walk(dir: &Path, depth: usize) -> u64 {
            if depth > 64 {
                return 0;
            }
            let Ok(rd) = fs::read_dir(dir) else { return 0 };
            let mut total = 0u64;
            for entry in rd.flatten() {
                let p = entry.path();
                let Ok(m) = fs::symlink_metadata(&p) else { continue };
                if m.file_type().is_symlink() {
                    continue;
                }
                if m.file_type().is_dir() {
                    total = total.saturating_add(walk(&p, depth + 1));
                } else if m.file_type().is_file() {
                    total = total.saturating_add(m.len());
                }
            }
            total
        }
        walk(&dir, 0)
    }

    /// Removes `shared/<id>` completely (invoked only when user explicitly opts to clear shared data).
    pub fn remove_shared_data(&self, id: &str) -> Result<(), String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        let dir = self.shared_rw(id);
        match fs::remove_dir_all(&dir) {
            Ok(()) => {
                if let Some(parent) = dir.parent() {
                    let _ = gizlet_base::sync_dir(parent);
                }
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", dir.display())),
        }
    }

    pub(crate) fn prepare_shared(&self, id: &str, user: Option<&gizlet_base::users::Credentials>) -> io::Result<PathBuf> {
        if !is_valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid application ID"));
        }
        if let Some(tf1) = &self.tf1 {
            let parent_rw = tf1.shared_rw_dir();
            fs::create_dir_all(&parent_rw)?;
            let dir_rw = parent_rw.join(id);
            fs::create_dir_all(&dir_rw)?;
            let meta = fs::symlink_metadata(&dir_rw)?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(io::Error::other("invalid TF1 shared directory"));
            }
            // Return the public `/media/tf1/shared/<id>` path; `--drop-privileges` bind-mounts
            // `/run/gizlet/tf1-rw/mnt/shared/<id>` onto it writable inside the app's private NS.
            return Ok(tf1.shared_public_dir().join(id));
        }
        let parent = self.device_dir().join("shared");
        self.package_folder(&parent)?;
        if !fs::symlink_metadata(&parent)?.is_dir() {
            return Err(io::Error::other("invalid shared data root"));
        }
        let dir = self.shared(id);
        if let Some(user) = user.filter(|_| gizlet_base::users::is_root()) {
            gizlet_base::ownership::make_dir(&dir, user.uid, user.gid, 0o700)?;
        } else {
            fs::create_dir_all(&dir)?;
        }
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(io::Error::other("invalid shared directory"));
        }
        Ok(dir)
    }

    /// The cache of an app or service that runs as its own user
    /// (`XDG_CACHE_HOME`): its shader cache and GStreamer registry, for every profile.
    pub fn cache_dir(&self, id: &str) -> PathBuf {
        self.device_dir().join("cache/apps").join(id)
    }

    /// Root folder for read-only unpacked `.zip` single-ROM caches (`root 0711`),
    /// kept strictly under root-owned ancestors (outside app-owned `XDG_CACHE_HOME`).
    pub fn rom_cache_root(&self) -> PathBuf {
        self.device_dir().join("rom-cache")
    }

    /// Read-only unpacked `.zip` single-ROM cache for `id` (`root 0755/0644`).
    pub fn rom_cache_dir(&self, id: &str) -> PathBuf {
        self.rom_cache_root().join(id)
    }

    /// Root folder for locally imported unpacked archives (`root 0711`), outside `<pkg_dir>`.
    pub fn user_assets_dir(&self) -> PathBuf {
        self.device_dir().join("user-assets")
    }

    /// Unpacked archive directory for `(id, slot_name)`:
    /// on 4-partition TF1 (for apps, not services), lives at `<tf1_public>/apps/<id>/.gizlet/user-assets/<name>`;
    /// on legacy 3-partition / services, lives at `<prefix>/device/user-assets/<id>/<name>`.
    pub fn user_asset_dir(&self, id: &str, name: &str) -> PathBuf {
        if let Some(tf1) = &self.tf1 {
            if !self.services_dir().join(id).is_dir() {
                let app_dir = self
                    .find_app_entry_in(&tf1.apps_public_dir(), id)
                    .map(|(p, _)| p)
                    .unwrap_or_else(|| tf1.apps_public_dir().join(id));
                return app_dir.join(".gizlet/user-assets").join(name);
            }
        }
        self.user_assets_dir().join(id).join(name)
    }

    /// Writable path for [`Library::user_asset_dir`].
    pub fn user_asset_dir_rw(&self, id: &str, name: &str) -> PathBuf {
        if let Some(tf1) = &self.tf1 {
            if !self.services_dir().join(id).is_dir() {
                let app_dir = self
                    .find_app_entry_in(&tf1.apps_rw_dir(), id)
                    .map(|(p, _)| p)
                    .unwrap_or_else(|| tf1.apps_rw_dir().join(id));
                return app_dir.join(".gizlet/user-assets").join(name);
            }
        }
        self.user_assets_dir().join(id).join(name)
    }

    /// The user the app or service `id` runs as, given one the first time.
    pub fn package_uid(&self, id: &str) -> Result<u32, String> {
        let table = gizlet_base::users::assign(&self.prefix, &[id])?;
        table.get(id).ok_or_else(|| format!("{id} has no user"))
    }

    /// Has `cmd`, the app or service `id`, run as `run_as`: with `gizlet`
    /// from this boot's CLI first in `PATH`, its own cache, and nothing of
    /// the broker that runs commands for whoever started it.
    pub(crate) fn run_unprivileged(&self, cmd: &mut std::process::Command, id: &str, run_as: &gizlet_base::users::Credentials) -> io::Result<()> {
        let cache = self.prepare_cache(id, run_as.uid, run_as.gid)?;
        // Root's own XDG folders are not the program's: it gets the defaults, in its HOME.
        gizlet_base::users::clear_root_env(cmd);
        cmd.env("XDG_CACHE_HOME", &cache)
            .env("PATH", crate::layout::app_path())
            .env_remove(gizlet_base::names::BROKER_ENV)
            .env_remove(gizlet_base::names::FOR_ENV)
            .env_remove(gizlet_base::names::UINPUT_SOCK_ENV);
        // In the command line, so it holds through the systemd scope an app runs in.
        if cfg!(target_os = "linux") {
            *cmd = run_as.wrap(cmd, &std::env::current_exe()?);
        }
        Ok(())
    }

    /// Creates the cache of `id` for `uid`:`gid` (only root changes its owner), under
    /// `cache/apps/`, which with `cache/` is 0711 as [`Library::package_folder`] makes it.
    pub(crate) fn prepare_cache(&self, id: &str, uid: u32, gid: u32) -> io::Result<PathBuf> {
        let cache = self.cache_dir(id);
        if let Some(apps) = cache.parent() {
            self.package_folder(apps)?;
        }
        if gizlet_base::users::is_root() {
            gizlet_base::ownership::make_dir(&cache, uid, gid, 0o700)?;
        } else {
            fs::create_dir_all(&cache)?;
        }
        Ok(cache)
    }

    /// Creates the folder of installed packages `dir` with its parents. Those
    /// it creates from `device/` down are 0711, as card-tool makes them, and
    /// on Gizlet OS those there already become root's and 0711: programs
    /// without root pass through them to their package and Runtime, but
    /// cannot list them.
    pub(crate) fn package_folder(&self, dir: &Path) -> io::Result<()> {
        let device = self.device_dir();
        let mut missing: Vec<&Path> = dir.ancestors().take_while(|a| !a.is_dir()).collect();
        missing.reverse();
        for folder in missing {
            match fs::create_dir(folder) {
                Ok(()) if folder.starts_with(&device) => gizlet_base::users::set_mode(folder, 0o711)?,
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        if gizlet_base::users::enforced() {
            for folder in dir.ancestors().take_while(|a| a.starts_with(&device)) {
                gizlet_base::ownership::fix_dir(folder, 0, 0, 0o711)?;
            }
        }
        Ok(())
    }

    /// When each app last ran in the current profile, for the shelf's order.
    fn played_path(&self) -> PathBuf {
        self.profile.join("launcher/recent.ini")
    }

    /// Changes when an app is installed or removed.
    pub fn stamp(&self) -> Option<SystemTime> {
        fs::metadata(self.apps_dir()).and_then(|m| m.modified()).ok()
    }

    /// Changes when a runtime package is installed, updated, or garbage-collected.
    pub fn runtimes_stamp(&self) -> Option<SystemTime> {
        fs::metadata(self.runtimes_dir()).and_then(|m| m.modified()).ok()
    }

    fn active_volume_meta(&self) -> (&str, &str) {
        match &self.tf1 {
            Some(tf1) => (tf1.volume_key.as_str(), tf1.volume_label.as_str()),
            None => ("system", "System"),
        }
    }

    /// Per-volume library index cache path (`<prefix>/device/cache/launcher/library-vol-<hash16>.json`).
    pub fn volume_index_path(&self, volume_key: &str) -> PathBuf {
        let hash = crate::storage_v2::volume_hash_16(volume_key);
        self.device_dir()
            .join("cache/launcher")
            .join(format!("library-vol-{hash}.json"))
    }

    /// Per-volume icon cache directory for directly dropped `.gzl` packages.
    pub fn volume_icon_cache_dir(&self, volume_key: &str) -> PathBuf {
        let hash = crate::storage_v2::volume_hash_16(volume_key);
        self.device_dir().join("cache/launcher/icons").join(hash)
    }

    pub fn library_index_path(&self) -> PathBuf {
        let (vol_key, _) = self.active_volume_meta();
        self.volume_index_path(vol_key)
    }

    /// Installed apps, ordered by most recent activity (`max(last_played, installed)` descending),
    /// then `last_played` descending, then `installed` descending, then `id` ascending.
    /// Folders without a valid manifest, and services, are skipped.
    ///
    /// Maintains a per-volume incremental cache at
    /// `<prefix>/device/cache/launcher/library-vol-<sha256_16(volume_key)>.json` using single-level
    /// `(entry_name, mtime, size)` validation (exFAT-safe, no `nlink`).
    /// On 4-partition TF1, supports canonical `<id>/` dirs, user-renamed dirs (by `manifest.id`,
    /// rejecting duplicates), and directly dropped `*.gzl` files (extracting icons to icon cache).
    /// Automatically reconciles stale `origins.json` entries when apps are deleted externally
    /// while preserving `profiles/` saves.
    pub fn scan(&self) -> Vec<App> {
        self.scan_inner(true)
    }

    /// Reads installed apps (reusing `LibraryIndex` when valid) without acquiring
    /// `apps/.lock`, running recovery, updating `LibraryIndex`, reconciling `origins.json`,
    /// or writing `asset-rules.json`.
    pub(crate) fn scan_without_rules_sync(&self) -> Vec<App> {
        self.scan_inner(false)
    }

    /// Runs crash recovery and returns live installed apps while the caller already holds
    /// `library.lock_waiting()`.
    pub(crate) fn scan_locked(&self) -> Vec<App> {
        self.recover();
        self.scan_inner(false)
    }

    fn scan_inner(&self, persist_and_sync: bool) -> Vec<App> {
        if persist_and_sync {
            // The launcher scans while `gizlet install` may be running: it never
            // waits for the lock, and recovers only when nothing else holds it.
            if let Some(_lock) = self.lock(false) {
                self.recover();
            }
        }
        let played = self.played();
        let apps_dir = self.apps_dir();
        let (vol_key, vol_label) = self.active_volume_meta();
        let allow_renamed = self.tf1.is_some();
        let allow_gzl_drop = self.tf1.is_some();
        let mut apps = self.scan_volume(
            &apps_dir,
            vol_key,
            vol_label,
            allow_renamed,
            allow_gzl_drop,
            persist_and_sync,
        );
        apps.sort_by(|a, b| {
            let activity = |app: &App| {
                let p = played.get(app.id()).copied().unwrap_or(0);
                let inst_secs = app
                    .installed
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                (p.max(inst_secs), p, app.installed)
            };
            activity(b).cmp(&activity(a)).then(a.id().cmp(b.id()))
        });
        apps
    }

    fn scan_volume(
        &self,
        apps_dir: &Path,
        volume_key: &str,
        volume_label: &str,
        allow_renamed: bool,
        allow_gzl_drop: bool,
        persist_and_sync: bool,
    ) -> Vec<App> {
        let index_path = self.volume_index_path(volume_key);
        let prev_index: Option<LibraryIndex> = fs::read(&index_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LibraryIndex>(&bytes).ok())
            .filter(|idx| idx.version == LIBRARY_INDEX_VERSION);
        let prev_by_name: BTreeMap<String, CachedAppEntry> = prev_index
            .as_ref()
            .map(|idx| {
                idx.entries
                    .iter()
                    .map(|e| (e.entry_name.clone(), e.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let prev_ids: BTreeSet<String> = prev_index
            .as_ref()
            .map(|idx| idx.entries.iter().map(|e| e.manifest.id.clone()).collect())
            .unwrap_or_default();

        let Ok(read_dir) = fs::read_dir(apps_dir) else {
            return Vec::new();
        };

        let mut candidates: Vec<(u8, String, CachedAppEntry, App)> = Vec::new();
        let mut cache_dirty = prev_index.is_none();

        for entry in read_dir.flatten() {
            let name_os = entry.file_name();
            let Some(entry_name) = name_os.to_str() else { continue };
            if entry_name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };

            if ft.is_dir() {
                let manifest_path = path.join(MANIFEST);
                let Ok(m_meta) = fs::metadata(&manifest_path) else { continue };
                if !m_meta.is_file() {
                    continue;
                }
                let Ok(m_mtime_sys) = m_meta.modified() else { continue };
                let Some(m_mtime) = sys_time_pair(m_mtime_sys) else { continue };
                let m_size = m_meta.len();

                let cached_hit = prev_by_name.get(entry_name).and_then(|c| {
                    if c.kind != CachedEntryKind::Dir
                        || c.manifest_mtime != m_mtime
                        || c.manifest_size != m_size
                    {
                        return None;
                    }
                    if !allow_renamed && c.manifest.id != entry_name {
                        return None;
                    }
                    let (icon_path, icon_stamp) = match (&c.manifest.icon, c.icon_stamp) {
                        (Some(rel), Some((i_mtime, i_size))) => {
                            let ip = path.join(rel);
                            let im = fs::metadata(&ip).ok()?;
                            let mod_time = im.modified().ok()?;
                            if !im.is_file() || sys_time_pair(mod_time)? != i_mtime || im.len() != i_size {
                                return None;
                            }
                            (Some(ip), Some((mod_time, i_size)))
                        }
                        (Some(rel), None) => {
                            if path.join(rel).is_file() {
                                return None;
                            }
                            (None, None)
                        }
                        (None, _) => (None, None),
                    };
                    let app = App {
                        dir: path.clone(),
                        manifest: c.manifest.clone(),
                        installed: pair_to_sys_time(c.manifest_mtime),
                        icon_path,
                        icon_stamp,
                        volume_key: volume_key.to_string(),
                        volume_label: volume_label.to_string(),
                        pending_gzl: None,
                        pending_gzl_stamp: None,
                    };
                    Some((c.clone(), app))
                });

                let (cached_entry, app) = if let Some(hit) = cached_hit {
                    hit
                } else {
                    cache_dirty = true;
                    let Ok(app) = self.load_app_dir(&path, volume_key, volume_label, allow_renamed) else {
                        continue;
                    };
                    if app.manifest.kind() != Kind::App {
                        continue;
                    }
                    let icon_stamp = app
                        .icon_stamp
                        .and_then(|(t, len)| Some((sys_time_pair(t)?, len)));
                    let cached_entry = CachedAppEntry {
                        entry_name: entry_name.to_string(),
                        kind: CachedEntryKind::Dir,
                        manifest_mtime: m_mtime,
                        manifest_size: m_size,
                        icon_stamp,
                        cached_icon: None,
                        manifest: app.manifest.clone(),
                    };
                    (cached_entry, app)
                };

                let priority = if entry_name == app.manifest.id { 0 } else { 1 };
                candidates.push((priority, entry_name.to_string(), cached_entry, app));
            } else if allow_gzl_drop
                && ft.is_file()
                && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gzl"))
            {
                let Ok(f_meta) = fs::symlink_metadata(&path) else { continue };
                let Ok(f_mtime_sys) = f_meta.modified() else { continue };
                let Some(f_mtime) = sys_time_pair(f_mtime_sys) else { continue };
                let f_size = f_meta.len();

                let cached_hit = prev_by_name.get(entry_name).and_then(|c| {
                    if c.kind != CachedEntryKind::GzlFile
                        || c.manifest_mtime != f_mtime
                        || c.manifest_size != f_size
                    {
                        return None;
                    }
                    let (icon_path, icon_stamp) = match (&c.cached_icon, c.icon_stamp) {
                        (Some(ip), Some((i_mtime, i_size))) => {
                            let im = fs::metadata(ip).ok()?;
                            let mod_time = im.modified().ok()?;
                            if !im.is_file() || sys_time_pair(mod_time)? != i_mtime || im.len() != i_size {
                                return None;
                            }
                            (Some(ip.clone()), Some((mod_time, i_size)))
                        }
                        (None, None) => (None, None),
                        _ => return None,
                    };
                    let app = App {
                        dir: apps_dir.join(&c.manifest.id),
                        manifest: c.manifest.clone(),
                        installed: pair_to_sys_time(c.manifest_mtime),
                        icon_path,
                        icon_stamp,
                        volume_key: volume_key.to_string(),
                        volume_label: volume_label.to_string(),
                        pending_gzl: Some(path.clone()),
                        pending_gzl_stamp: Some((f_mtime_sys, f_size)),
                    };
                    Some((c.clone(), app))
                });

                let (cached_entry, app) = if let Some(hit) = cached_hit {
                    hit
                } else {
                    cache_dirty = true;
                    let Ok((manifest, icon_bytes)) = package_manifest_and_icon(&path) else {
                        continue;
                    };
                    if manifest.kind() != Kind::App {
                        continue;
                    }
                    let (icon_path, icon_stamp) = if persist_and_sync {
                        if let Some(bytes) = icon_bytes {
                            let icon_dir = self.volume_icon_cache_dir(volume_key);
                            let icon_file = icon_dir.join(format!("{}.png", manifest.id));
                            let _ = fs::create_dir_all(&icon_dir);
                            if gizlet_base::write_atomic(&icon_file, &bytes).is_ok() {
                                let stamp = fs::metadata(&icon_file)
                                    .ok()
                                    .and_then(|m| Some((m.modified().ok()?, m.len())));
                                (Some(icon_file), stamp)
                            } else {
                                (None, None)
                            }
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    };
                    let cached_icon_stamp = icon_stamp
                        .and_then(|(t, len)| Some((sys_time_pair(t)?, len)));
                    let cached_entry = CachedAppEntry {
                        entry_name: entry_name.to_string(),
                        kind: CachedEntryKind::GzlFile,
                        manifest_mtime: f_mtime,
                        manifest_size: f_size,
                        icon_stamp: cached_icon_stamp,
                        cached_icon: icon_path.clone(),
                        manifest: manifest.clone(),
                    };
                    let app = App {
                        dir: apps_dir.join(&manifest.id),
                        manifest,
                        installed: f_mtime_sys,
                        icon_path,
                        icon_stamp,
                        volume_key: volume_key.to_string(),
                        volume_label: volume_label.to_string(),
                        pending_gzl: Some(path.clone()),
                        pending_gzl_stamp: Some((f_mtime_sys, f_size)),
                    };
                    (cached_entry, app)
                };

                candidates.push((2, entry_name.to_string(), cached_entry, app));
            }
        }

        // Canonical `<id>/` wins over renamed dirs, which win over pending `.gzl` files.
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut seen_ids: BTreeMap<String, String> = BTreeMap::new();
        let mut final_entries: Vec<CachedAppEntry> = Vec::with_capacity(candidates.len());
        let mut final_apps: Vec<App> = Vec::with_capacity(candidates.len());
        for (_, entry_name, cached_entry, app) in candidates {
            if let Some(winner) = seen_ids.get(&app.manifest.id) {
                eprintln!(
                    "gizlet: duplicate app id {} in {} (keeping {:?}, ignoring {:?})",
                    app.manifest.id,
                    apps_dir.display(),
                    winner,
                    entry_name
                );
                continue;
            }
            seen_ids.insert(app.manifest.id.clone(), entry_name);
            final_entries.push(cached_entry);
            final_apps.push(app);
        }

        let cur_names: BTreeSet<&str> = final_entries.iter().map(|e| e.entry_name.as_str()).collect();
        if prev_by_name.len() != cur_names.len()
            || prev_by_name.keys().any(|k| !cur_names.contains(k.as_str()))
        {
            cache_dirty = true;
        }

        // Reconcile stale `origins.json` entries for apps deleted externally (e.g. from PC),
        // strictly preserving services, active Store operations, and all profile saves.
        // If either lock is held concurrently, keep the previous index file so the next scan
        // retries reconciliation once the lock is released.
        let mut reconcile_deferred = false;
        if persist_and_sync && !prev_ids.is_empty() {
            let removed_ids: Vec<String> = prev_ids
                .iter()
                .filter(|id| !seen_ids.contains_key(*id))
                .cloned()
                .collect();
            if !removed_ids.is_empty()
                && crate::store::reconcile_deleted_app_origins(self, &removed_ids).is_none()
            {
                reconcile_deferred = true;
            }
        }

        if persist_and_sync && cache_dirty && !reconcile_deferred {
            if !crate::local_assets::try_sync_local_rules(self) {
                return final_apps;
            }
            let index = LibraryIndex {
                version: LIBRARY_INDEX_VERSION,
                volume_key: volume_key.to_string(),
                entries: final_entries,
            };
            if let Ok(bytes) = serde_json::to_vec(&index) {
                if let Some(parent) = index_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = gizlet_base::write_atomic(&index_path, &bytes);
            }
        }

        final_apps
    }

    pub fn load(&self, dir: &Path) -> Result<App, String> {
        let (vol_key, vol_label) = self.active_volume_meta();
        self.load_app_dir(dir, vol_key, vol_label, false)
    }

    fn load_app_dir(
        &self,
        dir: &Path,
        volume_key: &str,
        volume_label: &str,
        allow_renamed: bool,
    ) -> Result<App, String> {
        let path = dir.join(MANIFEST);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let manifest = Manifest::parse(&text)?;
        if !allow_renamed && dir.file_name().is_none_or(|n| n.to_string_lossy() != manifest.id) {
            return Err(format!("{} holds {}", dir.display(), manifest.id));
        }
        let installed = fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        let (icon_path, icon_stamp) = manifest
            .icon
            .as_ref()
            .map(|icon| dir.join(icon))
            .and_then(|icon| {
                let meta = fs::metadata(&icon).ok()?;
                if !meta.is_file() {
                    return None;
                }
                let stamp = meta.modified().ok().map(|modified| (modified, meta.len()));
                Some((icon, stamp))
            })
            .map_or((None, None), |(path, stamp)| (Some(path), stamp));
        Ok(App {
            dir: dir.to_path_buf(),
            manifest,
            installed,
            icon_path,
            icon_stamp,
            volume_key: volume_key.to_string(),
            volume_label: volume_label.to_string(),
            pending_gzl: None,
            pending_gzl_stamp: None,
        })
    }

    /// Reads `dir/manifest.json` and returns it only when `kind == Kind::App` and `manifest.id == id`.
    fn manifest_matches_app_dir(dir: &Path, id: &str) -> Option<Manifest> {
        let text = fs::read_to_string(dir.join(MANIFEST)).ok()?;
        let mf = Manifest::parse(&text).ok()?;
        (mf.kind() == Kind::App && mf.id == id).then_some(mf)
    }

    /// Reads the package manifest ID of a directory (if any valid `manifest.json` exists).
    fn dir_manifest_id(dir: &Path) -> Option<String> {
        let text = fs::read_to_string(dir.join(MANIFEST)).ok()?;
        let mf = Manifest::parse(&text).ok()?;
        Some(mf.id)
    }

    /// Locates an app entry inside `apps_root` by `manifest.id`, checking canonical `<id>/` first
    /// (verifying its `manifest.id == id` so a user-renamed folder holding another app at `<id>/`
    /// is never mistaken for `id`), then any user-renamed directory whose `manifest.json` declares
    /// `id`, and finally any directly dropped `*.gzl` file declaring `id`.
    /// Returns `(path, is_pending_gzl)`.
    pub(crate) fn find_app_entry_in(&self, apps_root: &Path, id: &str) -> Option<(PathBuf, bool)> {
        if !is_valid_id(id) {
            return None;
        }
        let canonical = apps_root.join(id);
        if canonical.is_dir() && Self::manifest_matches_app_dir(&canonical, id).is_some() {
            return Some((canonical, false));
        }
        if self.tf1.is_none() {
            return None;
        }
        let entries = fs::read_dir(apps_root).ok()?;
        let mut renamed_dirs: Vec<PathBuf> = Vec::new();
        let mut gzl_files: Vec<PathBuf> = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                renamed_dirs.push(p);
            } else if e.file_type().is_ok_and(|t| t.is_file())
                && p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("gzl"))
            {
                gzl_files.push(p);
            }
        }
        renamed_dirs.sort();
        for dir in renamed_dirs {
            if Self::manifest_matches_app_dir(&dir, id).is_some() {
                return Some((dir, false));
            }
        }
        gzl_files.sort();
        for gzl in gzl_files {
            if let Ok(mf) = package_manifest(&gzl) {
                if mf.kind() == Kind::App && mf.id == id {
                    return Some((gzl, true));
                }
            }
        }
        None
    }

    /// Lists every directory (canonical or user-renamed) inside `apps_root` whose `manifest.json`
    /// declares `id`. Never matches a folder at `<id>/` that holds a different valid app ID.
    pub(crate) fn find_all_app_dirs_for_id(&self, apps_root: &Path, id: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(entries) = fs::read_dir(apps_root) else { return found };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            if Self::manifest_matches_app_dir(&p, id).is_some() {
                found.push(p);
            }
        }
        found.sort();
        found
    }

    /// Single-pass snapshot of `apps_rw_dir()` for O(1) batch ROM shell resolution
    /// (eliminates O(N²) directory scans on 4-partition TF1 cards with thousands of ROMs).
    /// Callers must hold `library.lock_waiting()`.
    pub(crate) fn snapshot_writable_apps_index(&self) -> WritableAppsIndex {
        let apps_rw = self.apps_rw_dir();
        let allow_renamed = self.tf1.is_some();
        let allow_gzl = self.tf1.is_some();
        let mut dir_by_id: HashMap<String, PathBuf> = HashMap::new();
        let mut pending_gzl_ids: HashSet<String> = HashSet::new();
        let mut occupied_names: HashSet<String> = HashSet::new();

        if let Ok(entries) = fs::read_dir(&apps_rw) {
            let mut dirs: Vec<(String, PathBuf)> = Vec::new();
            let mut gzls: Vec<PathBuf> = Vec::new();
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                occupied_names.insert(name.clone());
                let p = e.path();
                if let Ok(ft) = e.file_type() {
                    if ft.is_dir() {
                        dirs.push((name, p));
                    } else if allow_gzl
                        && ft.is_file()
                        && p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("gzl"))
                    {
                        gzls.push(p);
                    }
                }
            }
            dirs.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, dir) in dirs {
                if let Some(mf_id) = Self::dir_manifest_id(&dir) {
                    if !allow_renamed && mf_id != name {
                        continue;
                    }
                    // Canonical `<id>/` takes precedence over any renamed duplicate.
                    if mf_id == name || !dir_by_id.contains_key(&mf_id) {
                        dir_by_id.insert(mf_id, dir);
                    }
                }
            }
            for gzl in gzls {
                if let Ok(mf) = package_manifest(&gzl) {
                    if mf.kind() == Kind::App {
                        pending_gzl_ids.insert(mf.id);
                    }
                }
            }
        }

        WritableAppsIndex {
            apps_rw,
            dir_by_id,
            pending_gzl_ids,
            occupied_names,
        }
    }

    /// Resolves the writable directory under `apps_rw_dir()` for an existing installed app `id`
    /// (supporting user-renamed directories on 4-partition TF1 cards, e.g. `apps/Contra/`).
    /// Returns `Ok(Some(dir))` for an existing writable unpacked app directory, `Ok(None)` when
    /// not installed, or `Err(...)` if `id` is a pending `.gzl` file or invalid.
    pub(crate) fn existing_writable_app_dir(&self, id: &str) -> Result<Option<PathBuf>, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not a valid app ID"));
        }
        let apps_rw = self.apps_rw_dir();
        match self.find_app_entry_in(&apps_rw, id) {
            Some((_, true)) => Err(format!("{id} is a pending .gzl package")),
            Some((dir, false)) => Ok(Some(dir)),
            None => Ok(None),
        }
    }

    /// Resolves the writable destination directory under `apps_rw_dir()` for installing or
    /// refreshing app `id` in place: reuses an existing renamed directory (preserving its folder
    /// name and assets such as `icon.png`), or returns canonical `apps_rw/<id>` after verifying
    /// that path is not occupied by another app or unrelated directory.
    pub(crate) fn resolve_writable_app_dir_for_write(&self, id: &str) -> Result<PathBuf, String> {
        if let Some(existing) = self.existing_writable_app_dir(id)? {
            return Ok(existing);
        }
        let dest = self.apps_rw_dir().join(id);
        if dest.exists() {
            if let Some(other_id) = Self::dir_manifest_id(&dest) {
                return Err(format!(
                    "cannot write {id}: {} is occupied by another app ({other_id})",
                    dest.display()
                ));
            }
            return Err(format!(
                "cannot write {id}: {} already exists and is not an installation of {id}",
                dest.display()
            ));
        }
        Ok(dest)
    }

    /// Lists all pending dropped `*.gzl` files inside `apps_root` whose manifest declares app `id`.
    pub(crate) fn find_all_pending_gzls_for_id(&self, apps_root: &Path, id: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(entries) = fs::read_dir(apps_root) else { return found };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let p = e.path();
            if p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("gzl")) {
                if let Ok(mf) = package_manifest(&p) {
                    if mf.kind() == Kind::App && mf.id == id {
                        found.push(p);
                    }
                }
            }
        }
        found.sort();
        found
    }

    pub fn get(&self, id: &str) -> Result<App, String> {
        if let Some(_lock) = self.lock(true) {
            self.recover();
        }
        self.find(id)
    }

    /// Lock-free lookup of an installed app, service, or runtime (including renamed TF1 folders
    /// and pending `.gzl` files) without triggering recovery.
    pub fn lookup(&self, id: &str) -> Result<App, String> {
        self.find(id)
    }

    /// The installed app, service or runtime `id`, without recovery or the lock.
    fn find(&self, id: &str) -> Result<App, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        let (vol_key, vol_label) = self.active_volume_meta();
        let apps_dir = self.apps_dir();
        let canonical = apps_dir.join(id);
        if canonical.is_dir() {
            if self.tf1.is_none() {
                return self.load_app_dir(&canonical, vol_key, vol_label, false);
            }
            if let Ok(app) = self.load_app_dir(&canonical, vol_key, vol_label, true) {
                if app.manifest.id == id {
                    return Ok(app);
                }
            }
        }
        if let Some((path, is_gzl)) = self.find_app_entry_in(&apps_dir, id) {
            if !is_gzl {
                return self.load_app_dir(&path, vol_key, vol_label, self.tf1.is_some());
            }
            let manifest = package_manifest(&path)?;
            let installed = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let cached_icon = self.volume_icon_cache_dir(vol_key).join(format!("{id}.png"));
            let (icon_path, icon_stamp) = fs::metadata(&cached_icon)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| {
                    let stamp = m.modified().ok().map(|t| (t, m.len()));
                    (Some(cached_icon), stamp)
                })
                .unwrap_or((None, None));
            let gzl_stamp = fs::symlink_metadata(&path)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            return Ok(App {
                dir: apps_dir.join(id),
                manifest,
                installed,
                icon_path,
                icon_stamp,
                volume_key: vol_key.to_string(),
                volume_label: vol_label.to_string(),
                pending_gzl: Some(path),
                pending_gzl_stamp: gzl_stamp,
            });
        }
        if self.services_dir().join(id).is_dir() {
            return self.find_service(id);
        }
        if self.runtimes_dir().join(id).is_dir() {
            return self.find_runtime(id);
        }
        Err(format!("{id} is not installed"))
    }

    /// Installs or updates the app or service in `package`, a `.gzl`. The
    /// previous version stays in place until the new one is complete and checked.
    pub fn install(&self, package: &Path) -> Result<App, String> {
        self.install_checked(package, None, &[], &mut |_| {}).map_err(|e| e.to_string())
    }

    /// Installs or updates `id`, an app or a service as `kind` says, from
    /// `package`, and nothing else: a package that holds another ID or kind is
    /// refused once unpacked, before anything installed is replaced or started.
    pub fn install_as(&self, package: &Path, id: &str, kind: Kind) -> Result<App, String> {
        self.install_checked(package, Some((id, kind)), &[], &mut |_| {}).map_err(|e| e.to_string())
    }

    /// Installs or updates a package together with its Schema 4 `.gzla` asset inputs.
    pub fn install_with_assets(&self, package: &Path, assets: &[AssetInput]) -> Result<App, InstallError> {
        self.install_checked(package, None, assets, &mut |_| {})
    }

    /// Installs or updates a package together with its Schema 4 `.gzla` asset inputs,
    /// reporting unpack and finalization progress.
    pub fn install_with_assets_progress(
        &self,
        package: &Path,
        assets: &[AssetInput],
        progress: &mut dyn FnMut(UnpackStage),
    ) -> Result<App, InstallError> {
        self.install_checked(package, None, assets, progress)
    }

    /// Installs or updates `id` (`kind`) together with its Schema 4 `.gzla` asset inputs.
    pub fn install_as_with_assets(&self, package: &Path, id: &str, kind: Kind, assets: &[AssetInput]) -> Result<App, InstallError> {
        self.install_checked(package, Some((id, kind)), assets, &mut |_| {})
    }

    /// Installs or updates `id` (`kind`) together with its Schema 4 `.gzla` asset inputs,
    /// reporting unpack and finalization progress.
    pub fn install_as_with_assets_progress(
        &self,
        package: &Path,
        id: &str,
        kind: Kind,
        assets: &[AssetInput],
        progress: &mut dyn FnMut(UnpackStage),
    ) -> Result<App, InstallError> {
        self.install_checked(package, Some((id, kind)), assets, progress)
    }

    /// Whether the currently installed copy of `id` (`kind`) has a verified on-disk asset pack
    /// matching `(name, mount, size, sha256)` that can be reused via hard links without downloading.
    pub fn can_reuse_asset(&self, id: &str, kind: Kind, name: &str, mount: &str, size: u64, sha256: &str) -> bool {
        let Some(old_dir) = self.installed_dir_for(id, kind) else { return false };
        let (vol_key, vol_label) = self.active_volume_meta();
        let Ok(installed) = self.load_app_dir(&old_dir, vol_key, vol_label, kind == Kind::App && self.tf1.is_some()) else {
            return false;
        };
        if installed.manifest.kind() != kind {
            return false;
        }
        let target = ManifestAsset {
            name: name.to_string(),
            mount: mount.to_string(),
            kind: AssetKind::Dir,
            download: true,
            required: true,
            generic: false,
            title: None,
            titles: BTreeMap::new(),
            size: Some(size),
            sha256: Some(sha256.to_string()),
            detect: Vec::new(),
        };
        verify_reusable_asset(&old_dir, &installed.manifest, &target).is_ok()
    }

    /// Names of hosted (`download = true`) asset packs currently installed on disk for `app`
    /// (verified by presence of `<app_dir>/.gizlet/assets/<name>.CHECKSUMS`).
    pub fn installed_hosted_assets(&self, app: &App) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for asset in &app.manifest.assets {
            if asset.download && self.is_hosted_asset_installed(app, &asset.name) {
                out.insert(asset.name.clone());
            }
        }
        out
    }

    /// Whether the hosted asset pack `name` is installed on disk inside `app.dir`.
    pub fn is_hosted_asset_installed(&self, app: &App, name: &str) -> bool {
        if !is_valid_asset_name(name) {
            return false;
        }
        let path = app.dir.join(".gizlet/assets").join(format!("{name}.{CHECKSUMS}"));
        fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
    }

    /// Installs or replaces a single hosted (`download = true`) `.gzla` DLC pack into an
    /// already-installed Schema 4 or Schema 5 app or service, without modifying the base package,
    /// other assets, or profile saves.
    pub fn install_asset_pack(&self, id: &str, name: &str, gzla_path: &Path) -> Result<ManifestAsset, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        if !is_valid_asset_name(name) {
            return Err(format!("{name:?} is not a valid asset slot name"));
        }
        let _lock = self.lock_waiting()?;
        self.recover();
        let pkg = self.find(id)?;
        let kind = pkg.manifest.kind();
        if kind == Kind::Runtime {
            return Err(format!("{id} is a runtime, which does not support asset packs"));
        }
        let lock_root = if kind == Kind::Service { self.services_dir() } else { self.apps_lock_dir() };
        let _not_running = self.not_running(&lock_root, id)?;
        let stage_root = if kind == Kind::Service { self.services_dir() } else { self.apps_rw_dir() };
        let pkg_rw_dir = if kind == Kind::App {
            self.find_app_entry_in(&self.apps_rw_dir(), id)
                .filter(|(_, is_gzl)| !*is_gzl)
                .map(|(p, _)| p)
                .unwrap_or_else(|| pkg.dir.clone())
        } else {
            pkg.dir.clone()
        };
        if pkg.manifest.schema() < 4 {
            return Err(format!("{id} does not declare asset packs"));
        }
        let declared = pkg
            .manifest
            .assets
            .iter()
            .find(|a| a.name == name)
            .cloned()
            .ok_or_else(|| format!("{id} has no asset slot {name:?}"))?;
        if !declared.download {
            return Err(format!("asset slot {name:?} of {id} is local-only (download = false)"));
        }
        if declared.kind == AssetKind::File {
            return Err(format!(
                "asset slot {name:?} of {id} has kind = \"file\" and cannot be installed from a hosted .gzla pack"
            ));
        }

        // Build collision tables from the code CHECKSUMS and every OTHER installed asset pack,
        // plus non-empty mounts of non-hosted (`download = false`) slots.
        let mut entries_count = 0usize;
        let mut unpacked_bytes = 0u64;
        let mut occupied: BTreeMap<String, (String, bool)> = BTreeMap::new();
        let mut occupied_ancestors: BTreeSet<String> = BTreeSet::new();

        let code_sums = open_nofollow(&pkg_rw_dir.join(CHECKSUMS))
            .and_then(|mut f| {
                let mut s = String::new();
                f.read_to_string(&mut s)?;
                Ok(s)
            })
            .map_err(|e| format!("{id}: cannot read {CHECKSUMS}: {e}"))?;
        for line in code_sums.lines().filter(|l| !l.trim().is_empty()) {
            if let Some((_, rel)) = line.split_once("  ") {
                entries_count += 1;
                if let Ok(m) = fs::symlink_metadata(pkg_rw_dir.join(rel)) {
                    unpacked_bytes = unpacked_bytes.saturating_add(m.len());
                }
                register_path(&mut occupied, &mut occupied_ancestors, rel, false)?;
            }
        }
        entries_count += 1; // CHECKSUMS itself
        for other in &pkg.manifest.assets {
            if other.name == name {
                continue;
            }
            if !other.download && !other.mount.is_empty() {
                register_path(&mut occupied, &mut occupied_ancestors, &other.mount, other.kind == AssetKind::Dir)?;
                continue;
            }
            if other.download && self.is_hosted_asset_installed(&pkg, &other.name) {
                let (files, dirs, bytes) = read_installed_asset_entries(&pkg_rw_dir, other)?;
                entries_count = entries_count.saturating_add(files.len() + dirs.len() + 2);
                unpacked_bytes = unpacked_bytes.saturating_add(bytes);
                for d in &dirs {
                    register_path(&mut occupied, &mut occupied_ancestors, d, true)?;
                }
                for f in &files {
                    register_path(&mut occupied, &mut occupied_ancestors, f, false)?;
                }
            }
        }

        // Stage the new `.gzla` pack into a private sibling staging folder first so any validation
        // or checksum error leaves the installed package completely untouched.
        let stage = stage_root.join(format!(".install-asset-{id}-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&stage);
        let mut made = BTreeSet::new();
        let unpack_res = unpack_asset_pack(
            gzla_path,
            &stage,
            id,
            &declared,
            &mut entries_count,
            &mut unpacked_bytes,
            &mut occupied,
            &mut occupied_ancestors,
            &mut made,
        );
        if let Err(err) = unpack_res {
            let _ = fs::remove_dir_all(&stage);
            return Err(err.to_string());
        }

        // If replacing an already-installed version of this slot, clean up its previous files first.
        let previously_installed = self.is_hosted_asset_installed(&pkg, name);
        let old_files_and_dirs = if previously_installed {
            read_installed_asset_entries(&pkg_rw_dir, &declared).ok()
        } else {
            None
        };

        // Read the freshly staged checksums/dirs to know the exact new file set.
        let (new_files, new_dirs, _) = read_installed_asset_entries(&stage, &declared)
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&stage);
            })?;
        let sums_bytes = fs::read(stage.join(".gizlet/assets").join(format!("{name}.{CHECKSUMS}")))
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&stage);
            })
            .map_err(|e| format!("cannot read staged checksums: {e}"))?;
        let dirs_bytes = fs::read(stage.join(".gizlet/assets").join(format!("{name}.{ASSET_DIRS}")))
            .unwrap_or_default();

        // Persist a durable `.pending` journal BEFORE mutating `<pkg_dir>` so a crash or power
        // loss mid-move is cleanly rolled back on the next `recover()` without leaving orphans.
        let mut dst_made = BTreeSet::new();
        let meta_dir = pkg_rw_dir.join(".gizlet/assets");
        if let Err(e) = package_dir(&pkg_rw_dir, &meta_dir, &mut dst_made) {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("{}: {e}", meta_dir.display()));
        }
        let sums_pending = meta_dir.join(format!("{name}.{CHECKSUMS}.pending"));
        let dirs_pending = meta_dir.join(format!("{name}.{ASSET_DIRS}.pending"));
        if let Err(e) = gizlet_base::write_atomic(&dirs_pending, &dirs_bytes)
            .and_then(|()| set_mode_tolerant(&dirs_pending, 0o644))
            .and_then(|()| gizlet_base::write_atomic(&sums_pending, &sums_bytes))
            .and_then(|()| set_mode_tolerant(&sums_pending, 0o644))
        {
            let _ = fs::remove_file(&sums_pending);
            let _ = fs::remove_file(&dirs_pending);
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("cannot write pending DLC journal for {name}: {e}"));
        }

        let publish_res = (|| -> Result<(), String> {
            for dir_rel in &new_dirs {
                let dst = pkg_rw_dir.join(dir_rel);
                package_dir(&pkg_rw_dir, &dst, &mut dst_made).map_err(|e| format!("{}: {e}", dst.display()))?;
            }
            for file_rel in &new_files {
                let src = stage.join(file_rel);
                let dst = pkg_rw_dir.join(file_rel);
                if let Some(parent) = dst.parent() {
                    package_dir(&pkg_rw_dir, parent, &mut dst_made).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                if fs::rename(&src, &dst).is_err() {
                    let exec = fs::symlink_metadata(&src)
                        .ok()
                        .map(|_m| {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                _m.permissions().mode() & 0o111 != 0
                            }
                            #[cfg(not(unix))]
                            false
                        })
                        .unwrap_or(false);
                    link_or_copy(&src, &dst, exec).map_err(|e| format!("cannot install {}: {e}", dst.display()))?;
                }
            }
            // Atomically commit `.DIRS` then `.CHECKSUMS` (the final rename is the commit point).
            let sums_dst = meta_dir.join(format!("{name}.{CHECKSUMS}"));
            let dirs_dst = meta_dir.join(format!("{name}.{ASSET_DIRS}"));
            fs::rename(&dirs_pending, &dirs_dst).map_err(|e| format!("{}: {e}", dirs_dst.display()))?;
            let _ = gizlet_base::sync_dir(&meta_dir);
            fs::rename(&sums_pending, &sums_dst).map_err(|e| format!("{}: {e}", sums_dst.display()))?;
            let _ = gizlet_base::sync_dir(&meta_dir);
            Ok(())
        })();

        let _ = fs::remove_dir_all(&stage);
        if let Err(err) = publish_res {
            self.recover_pending_assets_in(&pkg_rw_dir);
            return Err(err);
        }

        // Remove stale files from a previous copy of this same slot (if any).
        if let Some((old_files, old_dirs, _)) = old_files_and_dirs {
            let new_set: BTreeSet<String> = new_files.iter().map(|s| s.to_lowercase()).collect();
            for old_f in old_files {
                if !new_set.contains(&old_f.to_lowercase()) {
                    let _ = remove_regular_within(&pkg_rw_dir, &old_f);
                }
            }
            prune_empty_dirs(&pkg_rw_dir, &old_dirs);
        }
        let _ = gizlet_base::sync_dir(&pkg_rw_dir);
        Ok(declared)
    }

    /// Removes an optional (`required = false`, `download = true`) hosted DLC pack from `id`
    /// using its `.gizlet/assets/<name>.CHECKSUMS`, pruning empty directories below `<pkg_dir>`
    /// while preserving the base package, other assets, and all profile saves.
    pub fn remove_asset_pack(&self, id: &str, name: &str) -> Result<ManifestAsset, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        if !is_valid_asset_name(name) {
            return Err(format!("{name:?} is not a valid asset slot name"));
        }
        let _lock = self.lock_waiting()?;
        self.recover();
        let pkg = self.find(id)?;
        let kind = pkg.manifest.kind();
        if kind == Kind::Runtime {
            return Err(format!("{id} is a runtime, which does not support asset packs"));
        }
        let lock_root = if kind == Kind::Service { self.services_dir() } else { self.apps_lock_dir() };
        let _not_running = self.not_running(&lock_root, id)?;
        let pkg_rw_dir = if kind == Kind::App {
            self.find_app_entry_in(&self.apps_rw_dir(), id)
                .filter(|(_, is_gzl)| !*is_gzl)
                .map(|(p, _)| p)
                .unwrap_or_else(|| pkg.dir.clone())
        } else {
            pkg.dir.clone()
        };
        if pkg.manifest.schema() < 4 {
            return Err(format!("{id} does not declare asset packs"));
        }
        let declared = pkg
            .manifest
            .assets
            .iter()
            .find(|a| a.name == name)
            .cloned()
            .ok_or_else(|| format!("{id} has no asset slot {name:?}"))?;
        if !declared.download {
            return Err(format!("asset slot {name:?} of {id} is local-only (use unbind instead)"));
        }
        if declared.required {
            return Err(format!("asset slot {name:?} of {id} is required and cannot be removed"));
        }
        if !self.is_hosted_asset_installed(&pkg, name) {
            return Err(format!("asset slot {name:?} of {id} is not installed"));
        }
        let (files, dirs, _) = read_installed_asset_entries(&pkg_rw_dir, &declared)?;

        // Collect parent directories to prune after deleting files.
        let mut candidate_dirs: BTreeSet<String> = dirs.into_iter().collect();
        for rel in &files {
            remove_regular_within(&pkg_rw_dir, rel)?;
            let mut cur = rel.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                candidate_dirs.insert(parent.to_string());
                cur = parent;
            }
        }
        if !declared.mount.is_empty() {
            candidate_dirs.insert(declared.mount.clone());
            let mut cur = declared.mount.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                candidate_dirs.insert(parent.to_string());
                cur = parent;
            }
        }
        let sorted_dirs: Vec<String> = candidate_dirs.into_iter().collect();
        prune_empty_dirs(&pkg_rw_dir, &sorted_dirs);

        let meta_dir = pkg_rw_dir.join(".gizlet/assets");
        let _ = fs::remove_file(meta_dir.join(format!("{name}.{CHECKSUMS}")));
        let _ = fs::remove_file(meta_dir.join(format!("{name}.{ASSET_DIRS}")));
        let _ = gizlet_base::sync_dir(&pkg_rw_dir);
        Ok(declared)
    }

    fn installed_dir_for(&self, id: &str, kind: Kind) -> Option<PathBuf> {
        if !is_valid_id(id) {
            return None;
        }
        match kind {
            Kind::App => self
                .find_app_entry_in(&self.apps_rw_dir(), id)
                .filter(|(_, is_gzl)| !*is_gzl)
                .map(|(p, _)| p)
                .or_else(|| Some(self.apps_rw_dir().join(id))),
            Kind::Service => Some(self.services_dir().join(id)),
            Kind::Runtime => None,
        }
    }

    fn install_checked(
        &self,
        package: &Path,
        expected: Option<(&str, Kind)>,
        assets: &[AssetInput],
        progress: &mut dyn FnMut(UnpackStage),
    ) -> Result<App, InstallError> {
        let _lock = self.lock_waiting()?;
        self.recover();
        // Stage app archives directly on TF1 `p4` when active so multi-GiB packages and asset
        // packs are never bounded by the capped `p3` ext4 system partition.
        let stage_on_tf1 = self.tf1.is_some()
            && match package_manifest(package) {
                Ok(mf) => mf.kind() == Kind::App,
                Err(_) => expected.is_none_or(|(_, k)| k == Kind::App),
            };
        let staging = if let (true, Some(tf1)) = (stage_on_tf1, &self.tf1) {
            let apps_rw = tf1.apps_rw_dir();
            fs::create_dir_all(&apps_rw)
                .map_err(|e| InstallError::Message(format!("{}: {e}", apps_rw.display())))?;
            apps_rw.join(format!(".install-{}", std::process::id()))
        } else {
            self.apps_lock_dir().join(format!(".install-{}", std::process::id()))
        };
        let _ = fs::remove_dir_all(&staging);
        let result = self.install_staged(package, &staging, expected, assets, progress);
        match &result {
            // An update keeps only the grants for permissions it still declares.
            Ok(app) => {
                crate::permissions::reconcile_everywhere(&self.prefix, &app.manifest);
                if app.manifest.kind() != Kind::Runtime {
                    let repo = crate::store::Store::new(self)
                        .origin(&app.manifest.id)
                        .map(|o| o.repo)
                        .unwrap_or_default();
                    let _ = crate::local_assets::upsert_installed_rules_for_package(self, &app.manifest, &repo);
                }
            }
            Err(_) => {
                let _ = fs::remove_dir_all(&staging);
            }
        }
        result
    }

    /// The previous version of `id` in `root`, `apps/` or `services/`, while an update replaces it.
    pub(crate) fn backup_in(&self, root: &Path, id: &str) -> PathBuf {
        root.join(format!(".old-{id}"))
    }

    #[cfg(test)]
    fn backup(&self, id: &str) -> PathBuf {
        self.backup_in(&self.apps_rw_dir(), id)
    }

    /// The library lock, waiting for it (always stored on ext4 `<prefix>/device/packages/apps/.lock`).
    pub(crate) fn lock_waiting(&self) -> Result<Lock, String> {
        let lock_dir = self.apps_lock_dir();
        self.package_folder(&lock_dir).map_err(|e| format!("{}: {e}", lock_dir.display()))?;
        self.lock(true).ok_or_else(|| format!("cannot lock {}", lock_dir.display()))
    }

    /// Holds an exclusive lock on `<prefix>/device/packages/apps/.lock` until dropped
    /// (`flock` on Unix, `LockFileEx` on Windows), unlocking explicitly before closing:
    /// installs, removals and recovery each take it, for services too, so none sees
    /// another half done. Without `wait`, `None` when another process holds it.
    fn lock(&self, wait: bool) -> Option<Lock> {
        let path = self.apps_lock_dir().join(".lock");
        if wait {
            gizlet_base::FileLock::lock(&path).ok()
        } else {
            gizlet_base::FileLock::try_lock(&path).ok().flatten()
        }
    }

    /// Non-blocking exclusive lock on `<prefix>/device/packages/apps/.lock`.
    pub(crate) fn try_lock_exclusive(&self) -> Option<Lock> {
        self.lock(false)
    }

    /// Collects all currently installed app and service IDs directly from disk (including
    /// user-renamed TF1 folders and dropped `.gzl` files) without triggering recovery or
    /// origin reconciliation. Callers should hold the Store/Library locks first.
    pub fn installed_ids_unlocked(&self) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        if let Ok(entries) = fs::read_dir(self.apps_dir()) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    if let Some(rest) = name.strip_prefix(".old-") {
                        let base = match rest.rsplit_once('~') {
                            Some((b, s)) if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) => b,
                            _ => rest,
                        };
                        if is_valid_id(base) {
                            ids.insert(base.to_string());
                        }
                    }
                    continue;
                }
                let path = e.path();
                if path.is_dir() {
                    if let Ok(text) = fs::read_to_string(path.join(MANIFEST)) {
                        if let Ok(mf) = Manifest::parse(&text) {
                            ids.insert(mf.id);
                            continue;
                        }
                    }
                    if is_valid_id(&name) {
                        ids.insert(name);
                    }
                } else if self.tf1.is_some()
                    && name.to_ascii_lowercase().ends_with(".gzl")
                    && path.is_file()
                {
                    if let Ok(mf) = package_manifest(&path) {
                        ids.insert(mf.id);
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir(self.services_dir()) {
            for e in entries.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if is_valid_id(&name) {
                        ids.insert(name);
                    }
                }
            }
        }
        ids
    }

    /// Recovers unless another process, or this one, holds the library lock.
    pub fn recover_if_free(&self) {
        if let Some(_lock) = self.lock(false) {
            self.recover();
        }
    }

    /// Finishes what a crash or power loss cut short, with the lock held: a
    /// backup whose app folder is missing goes back in place, one beside a
    /// complete update is deleted, and staging and removal folders, which
    /// only a lock holder uses, are deleted. A service's backup always goes
    /// back (see [`Library::restore_service`]), and the leftovers of an
    /// interrupted service uninstall are deleted.
    pub(crate) fn recover(&self) {
        let mut roots = vec![self.legacy_apps_dir(), self.services_dir(), self.runtimes_dir()];
        if let Some(tf1) = &self.tf1 {
            let rw = tf1.apps_rw_dir();
            if !roots.contains(&rw) {
                roots.push(rw);
            }
        }
        for root in roots {
            let Ok(entries) = fs::read_dir(&root) else { continue };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(".install-")
                    || name.starts_with(".remove-")
                    || name.starts_with(".staging-")
                    || name.starts_with(".sqfs-build-")
                {
                    let _ = fs::remove_dir_all(e.path());
                    continue;
                }
                if root == self.services_dir() {
                    if let Some(id) = name.strip_prefix(".uninstall-").filter(|id| is_valid_id(id)) {
                        let _ = self.finish_uninstall(id, None);
                        continue;
                    }
                    if let Some(id) = name.strip_prefix(".new-").filter(|id| is_valid_id(id)) {
                        self.drop_unconfirmed(id);
                        continue;
                    }
                }
                let Some(rest) = name.strip_prefix(".old-") else { continue };
                // Numbered duplicate backups use `~<idx>` (`~` is forbidden in package IDs),
                // so hyphenated package IDs like `.old-io.example.my-game` stay intact.
                let id = match rest.rsplit_once('~') {
                    Some((base, suffix))
                        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) =>
                    {
                        base
                    }
                    _ => rest,
                };
                if !is_valid_id(id) {
                    continue;
                }
                if root == self.services_dir() {
                    self.restore_service(id, &e.path());
                    continue;
                }
                let dest = root.join(id);
                if dest.exists() {
                    let _ = fs::remove_dir_all(e.path());
                } else if fs::rename(e.path(), &dest).is_ok() {
                    let _ = gizlet_base::sync_dir(&root);
                }
            }
        }
        self.recover_pending_assets();
        self.sweep_services();
    }

    /// Rolls back any interrupted optional DLC publication (`.gizlet/assets/<name>.CHECKSUMS.pending`)
    /// across installed apps and services without disturbing running packages, base files, or saves.
    fn recover_pending_assets(&self) {
        let apps_rw = self.apps_rw_dir();
        let services = self.services_dir();
        for (root, is_apps) in [(apps_rw, true), (services, false)] {
            let Ok(entries) = fs::read_dir(&root) else { continue };
            for e in entries.flatten() {
                if !e.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let pkg_dir = e.path();
                let meta_dir = pkg_dir.join(".gizlet/assets");
                let has_pending = fs::read_dir(&meta_dir).is_ok_and(|rd| {
                    rd.flatten().any(|f| {
                        f.file_name()
                            .to_string_lossy()
                            .ends_with(".pending")
                    })
                });
                if !has_pending {
                    continue;
                }
                let id = if is_valid_id(&name) {
                    name
                } else if is_apps && self.tf1.is_some() {
                    let Ok(text) = fs::read_to_string(pkg_dir.join(MANIFEST)) else { continue };
                    let Ok(mf) = Manifest::parse(&text) else { continue };
                    mf.id
                } else {
                    continue;
                };
                let lock_root = if is_apps { self.apps_lock_dir() } else { self.services_dir() };
                let Ok(_not_running) = self.not_running(&lock_root, &id) else { continue };
                self.recover_pending_assets_in(&pkg_dir);
            }
        }
    }

    fn recover_pending_assets_in(&self, pkg_dir: &Path) {
        let meta_dir = pkg_dir.join(".gizlet/assets");
        let Ok(entries) = fs::read_dir(&meta_dir) else { return };
        let mut pending_slots: BTreeSet<String> = BTreeSet::new();
        let mut orphan_dirs_pending: Vec<PathBuf> = Vec::new();
        let sums_suffix = format!(".{CHECKSUMS}.pending");
        let dirs_suffix = format!(".{ASSET_DIRS}.pending");
        for e in entries.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if let Some(slot) = fname.strip_suffix(&sums_suffix) {
                if is_valid_asset_name(slot) {
                    pending_slots.insert(slot.to_string());
                }
            } else if fname.ends_with(&dirs_suffix) {
                orphan_dirs_pending.push(e.path());
            }
        }
        if pending_slots.is_empty() {
            for p in orphan_dirs_pending {
                let _ = fs::remove_file(p);
            }
            return;
        }

        let (vol_key, vol_label) = self.active_volume_meta();
        let Ok(pkg) = self.load_app_dir(pkg_dir, vol_key, vol_label, self.tf1.is_some()) else { return };

        // Base package files from `CHECKSUMS` are ALWAYS protected.
        let mut base_files: BTreeSet<String> = BTreeSet::new();
        if let Ok(mut f) = open_nofollow(&pkg_dir.join(CHECKSUMS)) {
            let mut text = String::new();
            if f.read_to_string(&mut text).is_ok() {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    if let Some((_, rel)) = line.split_once("  ") {
                        base_files.insert(rel.to_lowercase());
                    }
                }
            }
        }

        for slot_name in &pending_slots {
            let sums_pending = meta_dir.join(format!("{slot_name}.{CHECKSUMS}.pending"));
            let dirs_pending = meta_dir.join(format!("{slot_name}.{ASSET_DIRS}.pending"));
            let sums_committed = meta_dir.join(format!("{slot_name}.{CHECKSUMS}"));
            let dirs_committed = meta_dir.join(format!("{slot_name}.{ASSET_DIRS}"));

            let Some(declared) = pkg.manifest.assets.iter().find(|a| a.name == *slot_name) else {
                let _ = fs::remove_file(&sums_pending);
                let _ = fs::remove_file(&dirs_pending);
                continue;
            };

            // Protect base files + every OTHER slot's committed files.
            let mut protected = base_files.clone();
            for other in &pkg.manifest.assets {
                if other.name == *slot_name || !other.download {
                    continue;
                }
                if let Ok((other_files, _, _)) = read_installed_asset_entries(pkg_dir, other) {
                    for rel in other_files {
                        protected.insert(rel.to_lowercase());
                    }
                }
            }

            let mut candidate_dirs: BTreeSet<String> = BTreeSet::new();
            let mut files_to_remove: Vec<String> = Vec::new();
            let committed_exists = fs::symlink_metadata(&sums_committed).is_ok_and(|m| m.file_type().is_file());

            if let Ok((p_files, p_dirs, _)) =
                read_asset_entries_from(pkg_dir, &sums_pending, &dirs_pending, &declared.mount)
            {
                candidate_dirs.extend(p_dirs);
                if committed_exists {
                    if let Ok((c_files, c_dirs, _)) = read_installed_asset_entries(pkg_dir, declared) {
                        if !declared.required {
                            // Optional DLC replacement crashed mid-move: roll back cleanly to uninstalled.
                            candidate_dirs.extend(c_dirs);
                            files_to_remove.extend(p_files);
                            files_to_remove.extend(c_files);
                            let _ = fs::remove_file(&sums_committed);
                            let _ = fs::remove_file(&dirs_committed);
                        } else {
                            // Required slot repair crashed: keep existing committed files, drop pending-only files.
                            let committed_set: BTreeSet<String> =
                                c_files.iter().map(|s| s.to_lowercase()).collect();
                            for rel in p_files {
                                if !committed_set.contains(&rel.to_lowercase()) {
                                    files_to_remove.push(rel);
                                }
                            }
                        }
                    }
                } else {
                    files_to_remove.extend(p_files);
                }
            }

            for rel in &files_to_remove {
                if protected.contains(&rel.to_lowercase()) {
                    continue;
                }
                let _ = remove_regular_within(pkg_dir, rel);
                let mut cur = rel.as_str();
                while let Some((parent, _)) = cur.rsplit_once('/') {
                    candidate_dirs.insert(parent.to_string());
                    cur = parent;
                }
            }
            if !declared.mount.is_empty() {
                candidate_dirs.insert(declared.mount.clone());
                let mut cur = declared.mount.as_str();
                while let Some((parent, _)) = cur.rsplit_once('/') {
                    candidate_dirs.insert(parent.to_string());
                    cur = parent;
                }
            }
            let sorted_dirs: Vec<String> = candidate_dirs.into_iter().collect();
            prune_empty_dirs(pkg_dir, &sorted_dirs);

            let _ = fs::remove_file(&sums_pending);
            let _ = fs::remove_file(&dirs_pending);
        }

        for p in orphan_dirs_pending {
            let _ = fs::remove_file(p);
        }
        let _ = gizlet_base::sync_dir(&meta_dir);
        let _ = gizlet_base::sync_dir(pkg_dir);
    }

    /// The app `id` for running, with its running lock held shared. The lock
    /// is taken before the app is read, so no install or removal changes it
    /// between reading its manifest and starting it; hand it to the app's
    /// process so it stays held until the app and its children exit.
    pub fn open_for_run(&self, id: &str) -> Result<(App, File), String> {
        self.open_for_run_inner(id, true)
    }

    pub fn open_for_run_recovered(&self, id: &str) -> Result<(App, File), String> {
        self.open_for_run_inner(id, false)
    }

    fn open_for_run_inner(&self, id: &str, recover: bool) -> Result<(App, File), String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        if self.find_app_entry_in(&self.apps_dir(), id).is_none() {
            if let Ok(service) = self.find_service(id) {
                return Err(not_an_app(&service.manifest));
            }
            if let Ok(runtime) = self.find_runtime(id) {
                return Err(not_an_app(&runtime.manifest));
            }
        }
        let lock_dir = self.apps_lock_dir();
        let _ = fs::create_dir_all(&lock_dir);
        let running = self.hold_running(&lock_dir, id).map_err(|e| format!("cannot mark {id} running: {e}"))?;
        if recover {
            self.recover_if_free();
        }
        let app = self.find(id).or_else(|_| self.get(id))?;
        if app.manifest.kind() != Kind::App {
            return Err(not_an_app(&app.manifest));
        }
        if app.manifest.is_generic_rom_descriptor() {
            return Err(format!(
                "{id} is a shared platform ROM descriptor and cannot be launched directly"
            ));
        }
        Ok((app, running))
    }

    /// Holds `id`'s running lock in `root` shared, waiting while an update
    /// holds it. An app's lock file stays when it is removed: a run waiting
    /// on it must lock the same file an install will try.
    pub(crate) fn hold_running(&self, root: &Path, id: &str) -> io::Result<File> {
        lock_shared(&self.running_in(root, id))
    }

    pub(crate) fn running_in(&self, root: &Path, id: &str) -> PathBuf {
        root.join(format!(".running-{id}"))
    }

    /// Excludes runs of `id` in `root` until dropped, or says it is running:
    /// an update or removal must not change files a running program still reads.
    pub fn not_running(&self, root: &Path, id: &str) -> Result<gizlet_base::FileLock, String> {
        lock_exclusive(&self.running_in(root, id), || format!("{id} is running; quit it first"))
    }

    /// Whether the installed `id` is in use, so updating or removing it now
    /// would be refused: the app running, or a service's settings program open.
    pub fn in_use(&self, id: &str) -> bool {
        if !is_valid_id(id) {
            return false;
        }
        if self.is_service(id) {
            return self.settings_closed(id).is_err();
        }
        self.find_app_entry_in(&self.apps_dir(), id).is_some()
            && self.not_running(&self.apps_lock_dir(), id).is_err()
    }

    /// Unpacks and verifies a `.gzl` package (CHECKSUMS, manifest, target, tier, privileges)
    /// without modifying installed packages.
    pub fn verify_package(&self, package: &Path, expected_id: &str, expected_kind: Kind) -> Result<Manifest, String> {
        let _lock = self.lock_waiting()?;
        let staging = if let (Kind::App, Some(tf1)) = (expected_kind, &self.tf1) {
            let apps_rw = tf1.apps_rw_dir();
            fs::create_dir_all(&apps_rw).map_err(|e| format!("{}: {e}", apps_rw.display()))?;
            apps_rw.join(format!(".install-verify-{}", std::process::id()))
        } else {
            self.apps_lock_dir().join(format!(".install-verify-{}", std::process::id()))
        };
        let _ = fs::remove_dir_all(&staging);
        let result = self.verify_staged(package, &staging, Some((expected_id, expected_kind)), &[], &mut |_| {});
        let _ = fs::remove_dir_all(&staging);
        result.map(|(manifest, _)| manifest).map_err(|e| e.to_string())
    }

    fn verify_staged(
        &self,
        package: &Path,
        staging: &Path,
        expected: Option<(&str, Kind)>,
        assets: &[AssetInput],
        progress: &mut dyn FnMut(UnpackStage),
    ) -> Result<(Manifest, BTreeSet<String>), InstallError> {
        let extra_asset_bytes: u64 = assets
            .iter()
            .filter_map(|a| matches!(a.source, AssetSource::File(_)).then_some(a.size))
            .fold(0u64, u64::saturating_add);
        let mut unpacked = unpack_package_with_progress(package, staging, extra_asset_bytes, progress)?;
        let mut progress_done = unpacked.unpacked_bytes;
        let progress_total = unpacked.unpacked_bytes.saturating_add(extra_asset_bytes);
        let manifest = unpacked.manifest;
        let executables = unpacked.executables;
        if let Some((id, kind)) = expected {
            if manifest.id != id {
                return Err(InstallError::Message(format!("the package holds {}, not {id}", manifest.id)));
            }
            if manifest.kind() != kind {
                return Err(InstallError::Message(format!(
                    "{id} is packaged as {}, not {}",
                    kind_word(manifest.kind()),
                    kind_word(kind)
                )));
            }
        }
        let (device, tier) = (device_target(), device_tier());
        if !runs_here(&manifest.target, &device) {
            return Err(InstallError::Message(format!(
                "{} is built for {}; this device runs {device}",
                manifest.id, manifest.target
            )));
        }
        if manifest.tier == "full" && tier != "full" {
            return Err(InstallError::Message(format!(
                "{} needs a full-tier device; this one is {tier}",
                manifest.id
            )));
        }
        if let Some(problem) = loader_problem(&manifest, staging) {
            return Err(InstallError::Message(problem));
        }
        if manifest.schema() < 4 {
            if let Some(problem) = manifest.privilege_problem(Some(staging)) {
                return Err(InstallError::Message(problem));
            }
            if !assets.is_empty() {
                return Err(InstallError::Message("only schema 4 or 5 packages accept asset packs".into()));
            }
            return Ok((manifest, executables));
        }

        // Validate manifest-level privilege fields (syntax, kind constraints, capabilities) before
        // unpacking `.gzla` packs; file existence of `rootfs` / `payload` is verified after all
        // Schema 4/5 assets are assembled so filesystem images may be supplied by a mounted `.gzla`.
        if let Some(problem) = manifest.privilege_problem(None) {
            return Err(InstallError::Message(problem));
        }

        // For Schema 4/5 services, settings must come from the code `.gzl` before any `.gzla` is mounted.
        if manifest.kind() == Kind::Service {
            crate::services::settings_program(&manifest, staging)?;
        }

        let mut provided_by_name: BTreeMap<&str, &AssetInput> = BTreeMap::new();
        for provided in assets {
            if provided_by_name.insert(provided.name.as_str(), provided).is_some() {
                return Err(InstallError::Message(format!(
                    "asset {:?} was provided twice",
                    provided.name
                )));
            }
        }
        if manifest.schema() == 4 && assets.len() != manifest.assets.len() {
            return Err(InstallError::Message(format!(
                "{} requires {} asset packs, got {}",
                manifest.id,
                manifest.assets.len(),
                assets.len()
            )));
        }
        for provided in assets {
            let Some(declared) = manifest.assets.iter().find(|a| a.name == provided.name) else {
                return Err(InstallError::Message(format!(
                    "asset {:?} is not declared by manifest.json",
                    provided.name
                )));
            };
            if !declared.download {
                return Err(InstallError::Message(format!(
                    "asset {:?} is local-only (download = false) and cannot take a .gzla pack",
                    provided.name
                )));
            }
        }

        let mut matched_assets: Vec<(&ManifestAsset, &AssetInput)> = Vec::with_capacity(assets.len());
        for declared in &manifest.assets {
            if !declared.download {
                continue;
            }
            let Some(&provided) = provided_by_name.get(declared.name.as_str()) else {
                if declared.required {
                    return Err(InstallError::Message(format!(
                        "missing required asset {:?}",
                        declared.name
                    )));
                }
                continue;
            };
            if manifest.schema() == 4 && matches!(provided.source, AssetSource::LocalBypass) {
                return Err(InstallError::Message(format!(
                    "asset {:?} local bypass requires schema 5",
                    provided.name
                )));
            }
            if declared.mount != provided.mount
                || declared.size != Some(provided.size)
                || declared.sha256.as_deref() != Some(provided.sha256.as_str())
            {
                return Err(InstallError::Message(format!(
                    "asset {:?} does not match manifest.json",
                    provided.name
                )));
            }
            matched_assets.push((declared, provided));
        }

        // Reserve non-empty mounts of `download = false` slots against code and hosted files.
        for declared in &manifest.assets {
            if !declared.download && !declared.mount.is_empty() {
                register_path(
                    &mut unpacked.occupied,
                    &mut unpacked.occupied_ancestors,
                    &declared.mount,
                    declared.kind == AssetKind::Dir,
                )
                .map_err(|err| InstallError::Message(format!("local slot {:?}: {err}", declared.name)))?;
            }
        }

        let old_dir = self.installed_dir_for(&manifest.id, manifest.kind());
        let (vol_key, vol_label) = self.active_volume_meta();
        let old_manifest = old_dir
            .as_deref()
            .filter(|d| d.is_dir())
            .and_then(|d| {
                self.load_app_dir(d, vol_key, vol_label, manifest.kind() == Kind::App && self.tf1.is_some())
                    .ok()
            })
            .filter(|app| app.manifest.kind() == manifest.kind())
            .map(|app| app.manifest);

        let mut local_bypassed: BTreeSet<String> = BTreeSet::new();
        for (declared, provided) in matched_assets {
            match &provided.source {
                AssetSource::File(path) => {
                    unpack_asset_pack(
                        path,
                        staging,
                        &manifest.id,
                        declared,
                        &mut unpacked.entries_count,
                        &mut unpacked.unpacked_bytes,
                        &mut unpacked.occupied,
                        &mut unpacked.occupied_ancestors,
                        &mut unpacked.made,
                    )?;
                    progress_done = progress_done.saturating_add(provided.size).min(progress_total);
                    if progress_total > 0 {
                        progress(UnpackStage::Unpacking { done: progress_done, total: progress_total });
                    }
                }
                AssetSource::Reuse => {
                    let (Some(old_dir), Some(old_mf)) = (old_dir.as_deref(), old_manifest.as_ref()) else {
                        return Err(InstallError::ReuseInvalid {
                            name: declared.name.clone(),
                            reason: "package is not currently installed".into(),
                        });
                    };
                    reuse_asset_pack(
                        old_dir,
                        old_mf,
                        declared,
                        staging,
                        &mut unpacked.entries_count,
                        &mut unpacked.unpacked_bytes,
                        &mut unpacked.occupied,
                        &mut unpacked.occupied_ancestors,
                        &mut unpacked.made,
                    )?;
                }
                AssetSource::LocalBypass => {
                    // Satisfied by an existing local binding / index cache hit; reserve its
                    // mountpoint against code/hosted packs and allow runner `entry` inside it.
                    if !declared.mount.is_empty() {
                        register_path(
                            &mut unpacked.occupied,
                            &mut unpacked.occupied_ancestors,
                            &declared.mount,
                            declared.kind == AssetKind::Dir,
                        )
                        .map_err(|err| {
                            InstallError::Message(format!("local bypass slot {:?}: {err}", declared.name))
                        })?;
                    }
                    local_bypassed.insert(declared.name.clone());
                }
            }
        }

        // Validate `rootfs` and `payload` file existence now that all hosted assets are mounted.
        if let Some(problem) = manifest.privilege_problem(Some(staging)) {
            return Err(InstallError::Message(problem));
        }

        // For Schema 4/5 runner apps without a SquashFS payload, `entry` may live in a mounted
        // `.gzla` or (for Schema 5) in a `download = false` local slot or a `LocalBypass`-satisfied
        // hosted slot (`kind = "file"` or `"dir"`).
        if manifest.kind() == Kind::App && manifest.runner.is_some() && manifest.payload.is_none() && !manifest.entry.is_empty() {
            let entry = staging.join(&manifest.entry);
            if !fs::symlink_metadata(&entry).is_ok_and(|m| m.file_type().is_file()) {
                if !manifest.entry_covered_by_deferred_slot(&local_bypassed) {
                    return Err(InstallError::Message(format!("{} has no entry file {:?}", package.display(), manifest.entry)));
                }
            } else if let Some(problem) = loader_problem(&manifest, staging) {
                return Err(InstallError::Message(problem));
            }
        }

        Ok((manifest, executables))
    }

    fn swap_staged(&self, staging: &Path, root: &Path, id: &str) -> Result<App, String> {
        let dest = root.join(id);
        let old = self.backup_in(root, id);
        let had_old = dest.exists();
        if had_old {
            fs::rename(&dest, &old).map_err(|e| format!("{}: {e}", dest.display()))?;
        }
        if let Err(e) = fs::rename(staging, &dest) {
            if had_old {
                let _ = fs::rename(&old, &dest);
            }
            return Err(format!("{}: {e}", dest.display()));
        }
        let _ = gizlet_base::sync_dir(root);
        if had_old {
            let _ = fs::remove_dir_all(&old);
            let _ = gizlet_base::sync_dir(root);
        }
        self.load(&dest)
    }

    fn swap_staged_tf1(
        &self,
        ext4_staging: &Path,
        manifest: &Manifest,
        executables: &BTreeSet<String>,
        tf1: &crate::storage_v2::Tf1Volume,
    ) -> Result<App, String> {
        let id = &manifest.id;
        let apps_rw = tf1.apps_rw_dir();
        fs::create_dir_all(&apps_rw).map_err(|e| format!("{}: {e}", apps_rw.display()))?;
        let staged_on_tf1 = ext4_staging.parent() == Some(apps_rw.as_path());

        let tf1_staging = apps_rw.join(format!(".staging-{id}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tf1_staging);
        let stage_res: Result<(), String> = if crate::storage_v2::should_pack_native_payload(manifest) {
            if staged_on_tf1 {
                crate::storage_v2::stage_native_app_for_tf1_with_modes(
                    ext4_staging,
                    manifest,
                    &tf1_staging,
                    Some(executables),
                    true,
                )
            } else {
                crate::storage_v2::stage_native_app_for_tf1(
                    ext4_staging,
                    manifest,
                    &tf1_staging,
                    &self.apps_lock_dir(),
                )
            }
        } else if staged_on_tf1 && fs::rename(ext4_staging, &tf1_staging).is_ok() {
            Ok(())
        } else {
            crate::storage_v2::copy_dir_verified(ext4_staging, &tf1_staging)
                .map(|_| ())
                .map_err(|e| format!("cannot stage {id} on TF1: {e}"))
        };
        if let Err(err) = stage_res {
            let _ = fs::remove_dir_all(&tf1_staging);
            return Err(err);
        }

        // Locate EVERY existing folder for `id` (canonical `<id>/` AND any user-renamed folders
        // whose `manifest.id == id`) so updating via Store replaces them cleanly into canonical
        // `apps/<id>/` with zero duplicates.
        let existing = self.find_all_app_dirs_for_id(&apps_rw, id);
        let dest_rw = apps_rw.join(id);
        if dest_rw.exists() && !existing.contains(&dest_rw) {
            let _ = fs::remove_dir_all(&tf1_staging);
            if let Some(other_id) = Self::dir_manifest_id(&dest_rw) {
                return Err(format!(
                    "cannot install {id}: {} is occupied by another app ({other_id}); rename or remove it first",
                    dest_rw.display()
                ));
            }
            return Err(format!(
                "cannot install {id}: {} already exists and is not an installation of {id}; rename or remove it first",
                dest_rw.display()
            ));
        }

        // Collect any user-renamed folder prefixes whose `.gizlet/user-assets/` are being
        // canonicalized into `apps/<id>/.gizlet/user-assets/` so `asset-bindings.json` stays valid.
        let canonical_ua_pub = tf1.apps_public_dir().join(id).join(".gizlet/user-assets");
        let mut renamed_ua_prefixes: Vec<PathBuf> = Vec::new();
        for old_dir in &existing {
            if let Some(folder_name) = old_dir.file_name().and_then(|n| n.to_str()) {
                if folder_name != id.as_str() {
                    renamed_ua_prefixes
                        .push(tf1.apps_public_dir().join(folder_name).join(".gizlet/user-assets"));
                    renamed_ua_prefixes.push(old_dir.join(".gizlet/user-assets"));
                }
            }
        }

        // Preserve any locally imported `.gizlet/user-assets/` across updates.
        for old_dir in &existing {
            let old_ua = old_dir.join(".gizlet/user-assets");
            if old_ua.is_dir() {
                let dst_ua = tf1_staging.join(".gizlet/user-assets");
                if !dst_ua.exists() {
                    if let Err(e) = crate::storage_v2::copy_dir_verified(&old_ua, &dst_ua) {
                        let _ = fs::remove_dir_all(&tf1_staging);
                        return Err(format!("cannot preserve user-assets for {id}: {e}"));
                    }
                }
                break;
            }
        }

        let mut moved_aside: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(existing.len());
        for (idx, old_dir) in existing.into_iter().enumerate() {
            let backup = if idx == 0 {
                self.backup_in(&apps_rw, id)
            } else {
                apps_rw.join(format!(".old-{id}~{idx}"))
            };
            let _ = fs::remove_dir_all(&backup);
            if let Err(e) = fs::rename(&old_dir, &backup) {
                for (orig, bak) in moved_aside.into_iter().rev() {
                    let _ = fs::rename(&bak, &orig);
                }
                let _ = fs::remove_dir_all(&tf1_staging);
                return Err(format!("{}: {e}", old_dir.display()));
            }
            moved_aside.push((old_dir, backup));
        }

        if let Err(e) = fs::rename(&tf1_staging, &dest_rw) {
            for (orig, bak) in moved_aside.into_iter().rev() {
                let _ = fs::rename(&bak, &orig);
            }
            let _ = fs::remove_dir_all(&tf1_staging);
            return Err(format!("{}: {e}", dest_rw.display()));
        }
        let _ = gizlet_base::sync_dir(&apps_rw);

        // If any user-renamed folder was canonicalized to `apps/<id>/`, update any unpacked
        // bindings pointing at the old renamed folder BEFORE deleting the moved-aside backups.
        if !renamed_ua_prefixes.is_empty() {
            let update_res = crate::local_assets::update_bindings(&self.prefix, |bindings| {
                let mut changed = false;
                if let Some(app_map) = bindings.apps.get_mut(id) {
                    for binding in app_map.values_mut() {
                        if binding.mode != crate::local_assets::BindingMode::Unpacked {
                            continue;
                        }
                        let current_path = Path::new(&binding.path);
                        for old_prefix in &renamed_ua_prefixes {
                            if let Ok(rel) = current_path.strip_prefix(old_prefix) {
                                let new_path = canonical_ua_pub.join(rel);
                                let new_str = new_path.to_string_lossy().into_owned();
                                if binding.path != new_str {
                                    binding.path = new_str;
                                    changed = true;
                                }
                                break;
                            }
                        }
                    }
                }
                Ok((changed, ()))
            });
            if let Err(e) = update_res {
                let _ = fs::remove_dir_all(&dest_rw);
                for (orig, bak) in moved_aside.into_iter().rev() {
                    let _ = fs::rename(&bak, &orig);
                }
                let _ = gizlet_base::sync_dir(&apps_rw);
                return Err(format!("cannot update imported-asset bindings for {id}: {e}"));
            }
        }

        for (_, bak) in moved_aside {
            let _ = fs::remove_dir_all(&bak);
        }
        // Also remove any stale dropped `.gzl` files for `id` so uninstalling this version later
        // cannot resurrect an older unlaunched archive.
        for gzl in self.find_all_pending_gzls_for_id(&apps_rw, id) {
            let _ = fs::remove_file(&gzl);
        }
        if !tf1.volume_key.is_empty() {
            let _ = fs::remove_file(self.volume_icon_cache_dir(&tf1.volume_key).join(format!("{id}.png")));
        }
        let _ = gizlet_base::sync_dir(&apps_rw);
        let _ = fs::remove_dir_all(ext4_staging);

        // Return the App pointing at the public `/media/tf1/apps/<id>` path.
        let dest_pub = tf1.apps_public_dir().join(id);
        if dest_pub.is_dir() {
            self.load_app_dir(&dest_pub, &tf1.volume_key, &tf1.volume_label, true)
        } else {
            let mut app = self.load_app_dir(&dest_rw, &tf1.volume_key, &tf1.volume_label, true)?;
            app.dir = dest_pub;
            Ok(app)
        }
    }

    fn install_staged(
        &self,
        package: &Path,
        staging: &Path,
        expected: Option<(&str, Kind)>,
        assets: &[AssetInput],
        progress: &mut dyn FnMut(UnpackStage),
    ) -> Result<App, InstallError> {
        let (manifest, executables) = self.verify_staged(package, staging, expected, assets, progress)?;
        progress(UnpackStage::Finalizing);
        // Its user, before anything could run it: an ID keeps its UID for good. Runtimes have no user.
        if gizlet_base::users::enforced() && manifest.kind() != Kind::Runtime {
            self.package_uid(&manifest.id)?;
        }
        if manifest.kind() == Kind::Service {
            return self.install_service(&manifest, staging).map_err(InstallError::Message);
        }
        if manifest.kind() == Kind::Runtime {
            if self.find_app_entry_in(&self.apps_dir(), &manifest.id).is_some() {
                return Err(InstallError::Message(format!("{} is installed as an app; uninstall it first", manifest.id)));
            }
            if self.services_dir().join(&manifest.id).exists() {
                return Err(InstallError::Message(format!("{} is installed as a service; uninstall it first", manifest.id)));
            }
            let root = self.runtimes_dir();
            self.package_folder(&root).map_err(|e| format!("{}: {e}", root.display()))?;
            if crate::layout::is_runtime_mounted(&manifest.id) {
                return Err(InstallError::Message(format!("{} is mounted; quit any app using it first", manifest.id)));
            }
            let _not_running = self.not_running(&root, &manifest.id)?;
            return self.swap_staged(staging, &root, &manifest.id).map_err(InstallError::Message);
        }
        if self.services_dir().join(&manifest.id).exists() {
            return Err(InstallError::Message(format!("{} is installed as a service; uninstall it first", manifest.id)));
        }
        if self.runtimes_dir().join(&manifest.id).exists() {
            return Err(InstallError::Message(format!("{} is installed as a runtime; uninstall it first", manifest.id)));
        }
        let _not_running = self.not_running(&self.apps_lock_dir(), &manifest.id)?;
        let installed = if let Some(tf1) = &self.tf1 {
            self.swap_staged_tf1(staging, &manifest, &executables, tf1).map_err(InstallError::Message)?
        } else {
            self.swap_staged(staging, &self.legacy_apps_dir(), &manifest.id)
                .map_err(InstallError::Message)?
        };
        if installed.manifest.desktop_session == Some(DesktopSession::Container) {
            if let Err(e) = crate::layout::record_container_desktop(self.prefix(), &installed.manifest.id) {
                eprintln!("gizlet: cannot record container desktop {}: {e}", installed.manifest.id);
            }
        }
        Ok(installed)
    }

    /// Removes the installed app, service or runtime. What each profile keeps of it,
    /// its saves or a service's state, stays for when it is installed again.
    /// Returns what was removed. Removing a runtime referenced by an app is refused;
    /// removing an app garbage-collects unreferenced, unmounted runtimes.
    pub fn remove(&self, id: &str) -> Result<Kind, String> {
        let _lock = self.lock(true);
        let kind = self.remove_locked(id)?;
        if kind != Kind::Runtime {
            let _ = crate::local_assets::remove_installed_rules_for_package(&self.prefix, id);
        }
        Ok(kind)
    }

    fn remove_locked(&self, id: &str) -> Result<Kind, String> {
        // An earlier uninstall that stopped short: recovery finishes it, or this says why it cannot.
        let unfinished = is_valid_id(id) && self.uninstalling(id).exists();
        self.recover();
        if unfinished {
            return self.finish_uninstall(id, None).map(|()| Kind::Service);
        }
        if self.is_service(id) {
            return self.remove_service(id, None).map(|()| Kind::Service);
        }
        if is_valid_id(id) && self.runtimes_dir().join(id).is_dir() {
            let deps = self.runtime_dependents(id);
            if !deps.is_empty() {
                return Err(format!("{id} is required by {}", deps.join(", ")));
            }
            if crate::layout::is_runtime_mounted(id) {
                return Err(format!("{id} is currently mounted; quit any app using it first"));
            }
            let rt = self.find_runtime(id)?;
            let not_running = self.not_running(&self.runtimes_dir(), id)?;
            let trash = self.runtimes_dir().join(format!(".remove-{}-{}", id, std::process::id()));
            fs::rename(&rt.dir, &trash).map_err(|e| format!("{}: {e}", rt.dir.display()))?;
            let _ = gizlet_base::sync_dir(&self.runtimes_dir());
            fs::remove_dir_all(&trash).map_err(|e| format!("{}: {e}", trash.display()))?;
            drop(not_running);
            let _ = gizlet_base::sync_dir(&self.runtimes_dir());
            return Ok(Kind::Runtime);
        }
        let app = self.find(id)?;
        let apps_rw = self.apps_rw_dir();
        let not_running = self.not_running(&self.apps_lock_dir(), id)?;
        if self.tf1.is_some() {
            // Remove every discoverable directory (canonical + renamed duplicates) AND every
            // pending dropped `.gzl` archive belonging to `id`, keeping profile saves and shared data.
            let dirs = self.find_all_app_dirs_for_id(&apps_rw, id);
            let gzls = self.find_all_pending_gzls_for_id(&apps_rw, id);
            for (idx, dir) in dirs.into_iter().enumerate() {
                let trash = apps_rw.join(format!(".remove-{}-{}-{idx}", id, std::process::id()));
                let _ = fs::remove_dir_all(&trash);
                fs::rename(&dir, &trash).map_err(|e| format!("{}: {e}", dir.display()))?;
                let _ = gizlet_base::sync_dir(&apps_rw);
                fs::remove_dir_all(&trash).map_err(|e| format!("{}: {e}", trash.display()))?;
            }
            for gzl in gzls {
                fs::remove_file(&gzl).map_err(|e| format!("{}: {e}", gzl.display()))?;
            }
            let (vol_key, _) = self.active_volume_meta();
            let _ = fs::remove_file(self.volume_icon_cache_dir(vol_key).join(format!("{id}.png")));
            drop(not_running);
            let _ = gizlet_base::sync_dir(&apps_rw);
            return Ok(Kind::App);
        }
        let trash = apps_rw.join(format!(".remove-{}-{}", id, std::process::id()));
        fs::rename(&app.dir, &trash).map_err(|e| format!("{}: {e}", app.dir.display()))?;
        let _ = gizlet_base::sync_dir(&apps_rw);
        fs::remove_dir_all(&trash).map_err(|e| format!("{}: {e}", trash.display()))?;
        drop(not_running);
        let _ = gizlet_base::sync_dir(&apps_rw);
        Ok(Kind::App)
    }

    pub fn record_played(&self, id: &str) {
        let mut played = self.played();
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        played.insert(id.to_string(), now);
        let _ = self.write_played(&played);
    }

    pub fn played(&self) -> BTreeMap<String, u64> {
        fs::read_to_string(self.played_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (id, t) = l.split_once(' ')?;
                Some((id.to_string(), t.trim().parse().ok()?))
            })
            .collect()
    }

    fn write_played(&self, played: &BTreeMap<String, u64>) -> io::Result<()> {
        let path = self.played_path();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text: String = played.iter().map(|(id, t)| format!("{id} {t}\n")).collect();
        gizlet_base::write_atomic(&path, text.as_bytes())
    }
}

/// The apps lock; explicitly unlocked when dropped.
pub(crate) type Lock = gizlet_base::FileLock;

struct Entry {
    name: String,
    method: u16,
    compressed: u64,
    size: u64,
    local_offset: u64,
    dir: bool,
    executable: bool,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// The central directory of the zip `file`, checked entry by entry.
fn entries(file: &mut File) -> Result<Vec<Entry>, String> {
    let bad = |what: &str| Err(format!("is not a valid package: {what}"));
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    // The end of central directory record: 22 bytes and a comment of up to 64 KiB.
    let tail_len = len.min(22 + 0xffff);
    let mut tail = vec![0u8; tail_len as usize];
    file.seek(SeekFrom::Start(len - tail_len)).map_err(|e| e.to_string())?;
    file.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let Some(eocd) = (0..tail.len().saturating_sub(21)).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50) else {
        return bad("no zip directory");
    };
    let e = &tail[eocd..];
    let (disk, cd_disk, count_here, count) = (u16_at(e, 4), u16_at(e, 6), u16_at(e, 8), u16_at(e, 10));
    let (cd_size, cd_offset) = (u32_at(e, 12) as u64, u32_at(e, 16) as u64);
    if disk != 0 || cd_disk != 0 || count_here != count {
        return bad("split archives are not supported");
    }
    if count == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff {
        return bad("ZIP64 is not supported");
    }
    if count as usize > MAX_ENTRIES {
        return bad("too many files");
    }
    if cd_offset + cd_size > len {
        return bad("a damaged zip directory");
    }
    if cd_size > MAX_DIRECTORY_BYTES {
        return bad("a zip directory larger than 16 MiB");
    }
    let mut cd = vec![0u8; cd_size as usize];
    file.seek(SeekFrom::Start(cd_offset)).map_err(|e| e.to_string())?;
    file.read_exact(&mut cd).map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut p = 0usize;
    for _ in 0..count {
        if p + 46 > cd.len() || u32_at(&cd, p) != 0x0201_4b50 {
            return bad("a damaged zip directory");
        }
        let made_by = u16_at(&cd, p + 4);
        let flags = u16_at(&cd, p + 8);
        let method = u16_at(&cd, p + 10);
        let compressed = u32_at(&cd, p + 20) as u64;
        let size = u32_at(&cd, p + 24) as u64;
        let (name_len, extra_len, comment_len) =
            (u16_at(&cd, p + 28) as usize, u16_at(&cd, p + 30) as usize, u16_at(&cd, p + 32) as usize);
        let external = u32_at(&cd, p + 38);
        let local_offset = u32_at(&cd, p + 42) as u64;
        let end = p + 46 + name_len + extra_len + comment_len;
        if end > cd.len() {
            return bad("a damaged zip directory");
        }
        let raw = &cd[p + 46..p + 46 + name_len];
        let extra = &cd[p + 46 + name_len..p + 46 + name_len + extra_len];
        p = end;

        if flags & 0x41 != 0 {
            return bad("encrypted files");
        }
        if compressed == 0xffff_ffff || size == 0xffff_ffff || local_offset == 0xffff_ffff {
            return bad("ZIP64 is not supported");
        }
        if flags & 0x800 == 0 && !raw.is_ascii() {
            return bad("a file name that is neither ASCII nor UTF-8");
        }
        let Ok(name) = std::str::from_utf8(raw) else {
            return bad("a file name that is not UTF-8");
        };
        let mut x = 0;
        while x + 4 <= extra.len() {
            if u16_at(extra, x) == 0x7075 {
                return bad("a renamed file (Unicode Path extra field)");
            }
            x += 4 + u16_at(extra, x + 2) as usize;
        }
        let dir = name.ends_with('/');
        let path = name.strip_suffix('/').unwrap_or(name);
        if let Some(problem) = name_problem(path) {
            return Err(format!("is not a valid package: {path:?} {problem}"));
        }
        let mode = if made_by >> 8 == 3 { external >> 16 } else { 0 };
        let kind = mode & 0o170000;
        if kind != 0 && kind != 0o100000 && kind != 0o040000 {
            return Err(format!("is not a valid package: {path:?} is a link or a device"));
        }
        if mode & 0o6000 != 0 {
            return Err(format!("is not a valid package: {path:?} is setuid or setgid"));
        }
        if !dir && method != 0 && method != 8 {
            return Err(format!("is not a valid package: {path:?} uses compression method {method}"));
        }
        if !seen.insert(path.to_lowercase()) {
            return Err(format!("is not a valid package: {path:?} appears twice"));
        }
        out.push(Entry {
            name: path.to_string(),
            method,
            compressed,
            size,
            local_offset,
            dir: dir || kind == 0o040000,
            executable: mode & 0o111 != 0,
        });
    }
    // A file may not also be a folder of another entry.
    for e in &out {
        let mut parent = e.name.as_str();
        while let Some((up, _)) = parent.rsplit_once('/') {
            if out.iter().any(|o| !o.dir && o.name.eq_ignore_ascii_case(up)) {
                return Err(format!("is not a valid package: {up:?} is both a file and a folder"));
            }
            parent = up;
        }
    }
    Ok(out)
}

/// Hashes what passes through.
struct Hashing<W> {
    inner: W,
    hash: Sha256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct HashingProgress<'a, W> {
    inner: W,
    hash: Sha256,
    done: &'a mut u64,
    last_reported: &'a mut u64,
    total: u64,
    progress: &'a mut dyn FnMut(UnpackStage),
}

impl<W: Write> Write for HashingProgress<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        *self.done = self.done.saturating_add(n as u64);
        if self.total > 0 && self.done.saturating_sub(*self.last_reported) >= 256 * 1024 {
            *self.last_reported = *self.done;
            (self.progress)(UnpackStage::Unpacking {
                done: (*self.done).min(self.total),
                total: self.total,
            });
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The ID in `package`'s manifest, read without unpacking it; installing
/// checks the package in full.
pub fn package_id(package: &Path) -> Result<String, String> {
    package_manifest(package).map(|manifest| manifest.id)
}

/// Reads `e` from `file` into memory after verifying its local header signature, name and size.
fn read_zip_entry(file: &mut File, e: &Entry, what: &dyn std::fmt::Display) -> Result<Vec<u8>, String> {
    let damaged = || format!("{what} has a damaged entry for {}", e.name);
    let mut local = [0u8; 30];
    file.seek(SeekFrom::Start(e.local_offset)).map_err(|err| err.to_string())?;
    file.read_exact(&mut local).map_err(|_| damaged())?;
    if u32_at(&local, 0) != 0x0403_4b50 {
        return Err(damaged());
    }
    let mut local_name = vec![0u8; u16_at(&local, 26) as usize];
    file.read_exact(&mut local_name).map_err(|_| damaged())?;
    let local_name = String::from_utf8_lossy(&local_name);
    if local_name.trim_end_matches('/') != e.name {
        return Err(format!("{what} names {} differently in its local header", e.name));
    }
    file.seek(SeekFrom::Current(u16_at(&local, 28) as i64)).map_err(|err| err.to_string())?;
    let data = (&mut *file).take(e.compressed);
    let mut out = Vec::new();
    let read = if e.method == 8 {
        flate2::read::DeflateDecoder::new(data).take(e.size + 1).read_to_end(&mut out)
    } else {
        data.take(e.size + 1).read_to_end(&mut out)
    };
    if read.is_err() || out.len() as u64 != e.size {
        return Err(damaged());
    }
    Ok(out)
}

/// Parses and validates a `.gzla` archive's root `asset.json` (Schema 1).
fn parse_asset_meta(bytes: &[u8]) -> Result<AssetPackMeta, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| format!("{ASSET_META} is not valid UTF-8"))?;
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("{ASSET_META}: {e}"))?;
    let Some(obj) = value.as_object() else {
        return Err(format!("{ASSET_META} must be a JSON object"));
    };
    for forbidden in ["version", "target", "tier"] {
        if obj.contains_key(forbidden) {
            return Err(format!("{ASSET_META} must not contain {forbidden}"));
        }
    }
    for key in obj.keys() {
        if !matches!(key.as_str(), "schema" | "id" | "name" | "mount") {
            return Err(format!("{ASSET_META} has unexpected field {key:?}"));
        }
    }
    if obj.get("schema").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err(format!("{ASSET_META} must have schema 1"));
    }
    let Some(id) = obj.get("id").and_then(serde_json::Value::as_str) else {
        return Err(format!("{ASSET_META} has no id"));
    };
    if !is_valid_id(id) {
        return Err(format!("{ASSET_META} has invalid id {id:?}"));
    }
    let Some(name) = obj.get("name").and_then(serde_json::Value::as_str) else {
        return Err(format!("{ASSET_META} has no name"));
    };
    if !is_valid_asset_name(name) {
        return Err(format!("{ASSET_META} has invalid name {name:?}"));
    }
    let mount = match obj.get("mount") {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(m)) => {
            if !is_valid_asset_mount(m) {
                return Err(format!("{ASSET_META} has invalid mount {m:?}"));
            }
            m.clone()
        }
        Some(_) => return Err(format!("{ASSET_META} mount must be a string")),
    };
    Ok(AssetPackMeta { id: id.to_string(), name: name.to_string(), mount })
}

/// Reads and validates `asset.json` from a `.gzla` asset pack without unpacking it.
pub fn asset_pack_meta(path: &Path) -> Result<AssetPackMeta, String> {
    let what = path.display();
    let mut file = File::open(path).map_err(|e| format!("{what}: {e}"))?;
    let list = entries(&mut file).map_err(|e| format!("{what} {e}"))?;
    let e = list.iter().find(|e| e.name == ASSET_META && !e.dir).ok_or_else(|| format!("{what} has no {ASSET_META}"))?;
    if e.size > MAX_MANIFEST_BYTES {
        return Err(format!("{what} has an {ASSET_META} larger than 64 KiB"));
    }
    let bytes = read_zip_entry(&mut file, e, &what)?;
    parse_asset_meta(&bytes).map_err(|err| format!("{what}: {err}"))
}

/// `package`'s manifest, read without unpacking it; installing checks the
/// package in full.
pub fn package_manifest(package: &Path) -> Result<Manifest, String> {
    let what = package.display();
    let mut file = File::open(package).map_err(|e| format!("{what}: {e}"))?;
    let list = entries(&mut file).map_err(|e| format!("{what} {e}"))?;
    let e = list.iter().find(|e| e.name == MANIFEST && !e.dir).ok_or_else(|| format!("{what} has no {MANIFEST}"))?;
    if e.size > MAX_MANIFEST_BYTES {
        return Err(format!("{what} has a {MANIFEST} larger than 64 KiB"));
    }
    let text = read_zip_entry(&mut file, e, &what)?;
    Manifest::parse(&String::from_utf8_lossy(&text))
}

/// Reads `manifest.json` and (if declared and <= 2 MiB) its icon bytes from a `.gzl` archive
/// in a single zip central-directory pass. Used during incremental scan of dropped `.gzl` files.
pub fn package_manifest_and_icon(package: &Path) -> Result<(Manifest, Option<Vec<u8>>), String> {
    const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;
    let what = package.display();
    let mut file = File::open(package).map_err(|e| format!("{what}: {e}"))?;
    let list = entries(&mut file).map_err(|e| format!("{what} {e}"))?;
    let e = list
        .iter()
        .find(|e| e.name == MANIFEST && !e.dir)
        .ok_or_else(|| format!("{what} has no {MANIFEST}"))?;
    if e.size > MAX_MANIFEST_BYTES {
        return Err(format!("{what} has a {MANIFEST} larger than 64 KiB"));
    }
    let text = read_zip_entry(&mut file, e, &what)?;
    let manifest = Manifest::parse(&String::from_utf8_lossy(&text))?;
    let icon_bytes = manifest.icon.as_deref().and_then(|icon_rel| {
        let icon_entry = list
            .iter()
            .find(|ent| !ent.dir && ent.name == icon_rel && ent.size > 0 && ent.size <= MAX_ICON_BYTES)?;
        read_zip_entry(&mut file, icon_entry, &what).ok()
    });
    Ok((manifest, icon_bytes))
}

struct UnpackedPackage {
    manifest: Manifest,
    entries_count: usize,
    unpacked_bytes: u64,
    occupied: BTreeMap<String, (String, bool)>,
    occupied_ancestors: BTreeSet<String>,
    made: BTreeSet<PathBuf>,
    executables: BTreeSet<String>,
}

/// Records `path` (`is_dir`) in the package's occupied path tables, rejecting file/file,
/// file/dir, and ancestor collisions (case-insensitively).
fn register_path(
    occupied: &mut BTreeMap<String, (String, bool)>,
    occupied_ancestors: &mut BTreeSet<String>,
    path: &str,
    is_dir: bool,
) -> Result<(), String> {
    let land = path.to_lowercase();
    if let Some((existing_path, existing_dir)) = occupied.get(&land) {
        if !(*existing_dir && is_dir) {
            return Err(format!("path {path:?} collides with {existing_path:?}"));
        }
    }
    let mut parent = land.as_str();
    while let Some((up, _)) = parent.rsplit_once('/') {
        if let Some((existing_path, existing_dir)) = occupied.get(up) {
            if !*existing_dir {
                return Err(format!("path {path:?} collides with file {existing_path:?}"));
            }
        }
        parent = up;
    }
    if !is_dir && occupied_ancestors.contains(&land) {
        return Err(format!("file {path:?} collides with a directory at the same path"));
    }
    if !occupied.contains_key(&land) || !is_dir {
        occupied.insert(land.clone(), (path.to_string(), is_dir));
    }
    let mut parent = land.as_str();
    while let Some((up, _)) = parent.rsplit_once('/') {
        occupied_ancestors.insert(up.to_string());
        parent = up;
    }
    Ok(())
}

/// Extracts `package` into the new folder `dest`, checks every file against
/// `CHECKSUMS` and returns its manifest.
pub fn unpack(package: &Path, dest: &Path) -> Result<Manifest, String> {
    unpack_package_with_progress(package, dest, 0, &mut |_| {}).map(|u| u.manifest)
}

fn unpack_package_with_progress(
    package: &Path,
    dest: &Path,
    extra_total: u64,
    progress: &mut dyn FnMut(UnpackStage),
) -> Result<UnpackedPackage, String> {
    let what = package.display();
    let mut file = File::open(package).map_err(|e| format!("{what}: {e}"))?;
    let list = entries(&mut file).map_err(|e| format!("{what} {e}"))?;
    let total = list
        .iter()
        .try_fold(0u64, |acc, e| acc.checked_add(e.size))
        .ok_or_else(|| format!("{what} is larger than 8 GiB unpacked"))?;
    if total > MAX_TOTAL_BYTES {
        return Err(format!("{what} is larger than 8 GiB unpacked"));
    }
    let progress_total = total.saturating_add(extra_total);
    if progress_total > 0 {
        progress(UnpackStage::Unpacking { done: 0, total: progress_total });
    }
    let manifest_entry = list
        .iter()
        .find(|e| e.name == MANIFEST && !e.dir)
        .ok_or_else(|| format!("{what} has no {MANIFEST}"))?;
    if manifest_entry.size > MAX_MANIFEST_BYTES {
        return Err(format!("{what} has a {MANIFEST} larger than 64 KiB"));
    }
    match list.iter().find(|e| e.name == CHECKSUMS && !e.dir) {
        None => return Err(format!("{what} has no CHECKSUMS")),
        Some(e) if e.size > MAX_CHECKSUMS_BYTES => return Err(format!("{what} has a CHECKSUMS larger than 4 MiB")),
        Some(_) => {}
    }

    // Folders are 0755 whatever the umask: programs without root read their package.
    let mut made = BTreeSet::new();
    package_dir(dest, dest, &mut made).map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut sums = BTreeMap::new();
    let mut executables = BTreeSet::new();
    let mut progress_done = 0u64;
    let mut progress_last = 0u64;
    for e in &list {
        let path = dest.join(&e.name);
        if e.dir {
            package_dir(dest, &path, &mut made).map_err(|err| format!("{}: {err}", path.display()))?;
            continue;
        }
        if let Some(parent) = path.parent() {
            package_dir(dest, parent, &mut made).map_err(|err| format!("{}: {err}", parent.display()))?;
        }
        // The local header: its own name and extra field lengths lead to the data.
        let mut local = [0u8; 30];
        file.seek(SeekFrom::Start(e.local_offset)).map_err(|err| err.to_string())?;
        file.read_exact(&mut local).map_err(|_| format!("{what} has a damaged entry for {}", e.name))?;
        if u32_at(&local, 0) != 0x0403_4b50 {
            return Err(format!("{what} has a damaged entry for {}", e.name));
        }
        let mut local_name = vec![0u8; u16_at(&local, 26) as usize];
        file.read_exact(&mut local_name).map_err(|_| format!("{what} has a damaged entry for {}", e.name))?;
        let local_name = String::from_utf8_lossy(&local_name);
        if local_name.trim_end_matches('/') != e.name {
            return Err(format!("{what} names {} differently in its local header", e.name));
        }
        file.seek(SeekFrom::Current(u16_at(&local, 28) as i64)).map_err(|err| err.to_string())?;

        let out = File::create(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let mut out = HashingProgress {
            inner: out,
            hash: Sha256::new(),
            done: &mut progress_done,
            last_reported: &mut progress_last,
            total: progress_total,
            progress,
        };
        let data = (&mut file).take(e.compressed);
        let written = if e.method == 8 {
            io::copy(&mut flate2::read::DeflateDecoder::new(data).take(e.size + 1), &mut out)
        } else {
            io::copy(&mut data.take(e.size + 1), &mut out)
        }
        .map_err(|err| format!("{what}: {}: {err}", e.name))?;
        if written != e.size {
            return Err(format!("{what}: {} has the wrong size", e.name));
        }
        out.inner.sync_all().map_err(|err| format!("{}: {err}", path.display()))?;
        #[cfg(unix)]
        {
            let mode = if e.executable { 0o755 } else { 0o644 };
            set_mode_tolerant(&path, mode)
                .map_err(|err| format!("{}: {err}", path.display()))?;
        }
        if e.executable {
            executables.insert(e.name.clone());
        }
        sums.insert(e.name.clone(), hex(&out.hash.finalize()));
    }
    if progress_total > 0 {
        progress(UnpackStage::Unpacking {
            done: progress_done.min(progress_total),
            total: progress_total,
        });
    }

    let listed = fs::read_to_string(dest.join(CHECKSUMS)).map_err(|e| format!("{what}: CHECKSUMS: {e}"))?;
    sums.remove(CHECKSUMS);
    let mut unchecked = sums.clone();
    for line in listed.lines().filter(|l| !l.trim().is_empty()) {
        let (sum, rel) = line.split_once("  ").ok_or_else(|| format!("{what}: bad CHECKSUMS line {line:?}"))?;
        match unchecked.remove(rel) {
            Some(actual) if actual == sum.to_ascii_lowercase() => {}
            Some(_) => return Err(format!("{what}: {rel} does not match its checksum")),
            None if sums.contains_key(rel) => return Err(format!("{what}: {rel} is listed twice in CHECKSUMS")),
            None => return Err(format!("{what}: {rel} is listed in CHECKSUMS but missing")),
        }
    }
    if let Some(rel) = unchecked.keys().next() {
        return Err(format!("{what}: {rel} is not listed in CHECKSUMS"));
    }

    let text = fs::read_to_string(dest.join(MANIFEST)).map_err(|e| format!("{what}: {MANIFEST}: {e}"))?;
    let manifest = Manifest::parse(&text).map_err(|e| format!("{what}: {e}"))?;
    if manifest.schema() >= 4 {
        if total > MAX_SPLIT_UNPACKED {
            return Err(format!("{what} unpacks to more than 4 GiB"));
        }
        for e in &list {
            if is_gizlet_reserved(&e.name) {
                return Err(format!("{what} writes to reserved .gizlet/ directory at {:?}", e.name));
            }
        }
    }
    let kind = manifest.kind();
    if !manifest.entry.is_empty() {
        let entry = dest.join(&manifest.entry);
        let entry_may_live_in_assets =
            manifest.schema() >= 4 && kind == Kind::App && manifest.runner.is_some() && manifest.payload.is_none();
        let must_exist = kind == Kind::Service || (kind == Kind::App && manifest.payload.is_none() && !entry_may_live_in_assets);
        if must_exist && !entry.is_file() {
            return Err(format!("{what} has no entry file {:?}", manifest.entry));
        }
        if entry.is_file() {
            executables.insert(manifest.entry.clone());
            #[cfg(unix)]
            set_mode_tolerant(&entry, 0o755).map_err(|e| format!("{}: {e}", entry.display()))?;
        }
    }
    #[cfg(unix)]
    if kind == Kind::Service {
        // A service's settings program runs like its entry, whatever mode the zip recorded.
        if let Some(settings) = manifest.settings.as_ref().map(|s| dest.join(s)).filter(|p| p.is_file()) {
            set_mode_tolerant(&settings, 0o755).map_err(|e| format!("{}: {e}", settings.display()))?;
        }
    }
    let mut occupied = BTreeMap::new();
    let mut occupied_ancestors = BTreeSet::new();
    for e in &list {
        register_path(&mut occupied, &mut occupied_ancestors, &e.name, e.dir)
            .map_err(|err| format!("{what}: {err}"))?;
    }
    Ok(UnpackedPackage {
        manifest,
        entries_count: list.len(),
        unpacked_bytes: total,
        occupied,
        occupied_ancestors,
        made,
        executables,
    })
}

pub(crate) fn open_nofollow(path: &Path) -> io::Result<File> {
    let mut opts = File::options();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn sha256_open_file(file: &mut File) -> io::Result<(String, u64, bool)> {
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok((hex(&digest.finalize()), meta.len(), executable))
}

fn sha256_regular_file(path: &Path) -> io::Result<(String, u64, bool)> {
    let mut file = open_nofollow(path)?;
    sha256_open_file(&mut file)
}

fn write_asset_meta_file(staging: &Path, file_name: &str, bytes: &[u8], made: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    let dir = staging.join(".gizlet/assets");
    package_dir(staging, &dir, made).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(file_name);
    let mut out = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    out.write_all(bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    out.sync_all().map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        set_mode_tolerant(&path, 0o644)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// Validates and extracts one `.gzla` asset pack into `<staging>/<mount>/` and archives its
/// verified `CHECKSUMS` into `<staging>/.gizlet/assets/<name>.CHECKSUMS`.
#[allow(clippy::too_many_arguments)]
fn unpack_asset_pack(
    asset_path: &Path,
    staging: &Path,
    app_id: &str,
    declared: &ManifestAsset,
    total_entries: &mut usize,
    total_unpacked: &mut u64,
    occupied: &mut BTreeMap<String, (String, bool)>,
    occupied_ancestors: &mut BTreeSet<String>,
    made: &mut BTreeSet<PathBuf>,
) -> Result<(), InstallError> {
    let what = asset_path.display();
    let meta = fs::symlink_metadata(asset_path).map_err(|e| format!("{what}: {e}"))?;
    if !meta.file_type().is_file() {
        return Err(InstallError::Message(format!("{what} is not a file")));
    }
    let mut file = open_nofollow(asset_path).map_err(|e| format!("{what}: {e}"))?;
    let Some((expected_size, expected_sha256)) = declared.hosted_pack() else {
        return Err(InstallError::Message(format!("asset {:?} is not a hosted pack", declared.name)));
    };
    let (actual_sha, actual_len, _) = sha256_open_file(&mut file).map_err(|e| format!("{what}: {e}"))?;
    if actual_len > MAX_ASSET_PACK_BYTES || actual_len != expected_size {
        return Err(InstallError::Message(format!(
            "{what} has the wrong size ({actual_len} bytes, expected {expected_size})",
        )));
    }
    if actual_sha != expected_sha256 {
        return Err(InstallError::Message(format!("{what} does not match its checksum")));
    }

    let list = entries(&mut file).map_err(|e| format!("{what} {e}"))?;
    let next_entries = total_entries
        .checked_add(list.len())
        .filter(|&n| n <= MAX_ENTRIES)
        .ok_or_else(|| InstallError::Message(format!("{what}: combined package has more than {MAX_ENTRIES} files")))?;
    let pack_unpacked = list
        .iter()
        .try_fold(0u64, |acc, e| acc.checked_add(e.size))
        .ok_or_else(|| InstallError::Message(format!("{what} unpacks to more than 4 GiB")))?;
    let next_unpacked = total_unpacked
        .checked_add(pack_unpacked)
        .filter(|&n| n <= MAX_SPLIT_UNPACKED)
        .ok_or_else(|| InstallError::Message(format!("{what}: combined package unpacks to more than 4 GiB")))?;

    let asset_meta_entry = list
        .iter()
        .find(|e| e.name == ASSET_META && !e.dir)
        .ok_or_else(|| InstallError::Message(format!("{what} has no {ASSET_META}")))?;
    if asset_meta_entry.size > MAX_MANIFEST_BYTES {
        return Err(InstallError::Message(format!("{what} has an {ASSET_META} larger than 64 KiB")));
    }
    let checksums_entry = list
        .iter()
        .find(|e| e.name == CHECKSUMS && !e.dir)
        .ok_or_else(|| InstallError::Message(format!("{what} has no {CHECKSUMS}")))?;
    if checksums_entry.size > MAX_CHECKSUMS_BYTES {
        return Err(InstallError::Message(format!("{what} has a {CHECKSUMS} larger than 4 MiB")));
    }

    // Validate asset.json and CHECKSUMS before unpacking any data files.
    let asset_meta_bytes = read_zip_entry(&mut file, asset_meta_entry, &what)?;
    let asset_meta_hash = hex(&Sha256::digest(&asset_meta_bytes));
    let meta_doc = parse_asset_meta(&asset_meta_bytes).map_err(|e| format!("{what}: {e}"))?;
    if meta_doc.id != app_id {
        return Err(InstallError::Message(format!(
            "{what}: {ASSET_META} has id {:?}, expected {app_id:?}",
            meta_doc.id
        )));
    }
    if meta_doc.name != declared.name {
        return Err(InstallError::Message(format!(
            "{what}: {ASSET_META} has name {:?}, expected {:?}",
            meta_doc.name, declared.name
        )));
    }
    if meta_doc.mount != declared.mount {
        return Err(InstallError::Message(format!(
            "{what}: {ASSET_META} has mount {:?}, expected {:?}",
            meta_doc.mount, declared.mount
        )));
    }

    let checksums_bytes = read_zip_entry(&mut file, checksums_entry, &what)?;
    let checksums_text = std::str::from_utf8(&checksums_bytes)
        .map_err(|_| format!("{what}: {CHECKSUMS} is not valid UTF-8"))?;
    let mut expected_hashes: BTreeMap<String, String> = BTreeMap::new();
    for line in checksums_text.lines().filter(|l| !l.trim().is_empty()) {
        let Some((sum, rel)) = line.split_once("  ") else {
            return Err(InstallError::Message(format!("{what}: bad {CHECKSUMS} line {line:?}")));
        };
        if !is_sha256_lower(sum) {
            return Err(InstallError::Message(format!("{what}: bad {CHECKSUMS} digest {sum:?}")));
        }
        if expected_hashes.insert(rel.to_string(), sum.to_string()).is_some() {
            return Err(InstallError::Message(format!("{what}: {rel} is listed twice in {CHECKSUMS}")));
        }
    }

    // Check forbidden entries, exact 1:1 CHECKSUMS coverage, and cross-pack path collisions.
    let mut regular_names: BTreeSet<&str> = BTreeSet::new();
    let mut explicit_dirs: Vec<String> = Vec::new();
    for e in &list {
        if has_manifest_basename(&e.name) {
            return Err(InstallError::Message(format!("{what} contains forbidden {MANIFEST} at {:?}", e.name)));
        }
        if is_gizlet_reserved(&e.name) {
            return Err(InstallError::Message(format!("{what} writes to reserved .gizlet/ directory at {:?}", e.name)));
        }
        if !e.dir && e.name != CHECKSUMS {
            regular_names.insert(e.name.as_str());
        }
        if e.name == ASSET_META || e.name == CHECKSUMS {
            continue;
        }
        let mounted = join_mount(&declared.mount, &e.name);
        if is_gizlet_reserved(&mounted) || has_manifest_basename(&mounted) {
            return Err(InstallError::Message(format!("{what} mounts onto reserved path {mounted:?}")));
        }
        register_path(occupied, occupied_ancestors, &mounted, e.dir)
            .map_err(|err| format!("{what}: {err}"))?;
        if e.dir {
            explicit_dirs.push(e.name.clone());
        }
    }
    for &rel in &regular_names {
        if !expected_hashes.contains_key(rel) {
            return Err(InstallError::Message(format!("{what}: {rel} is not listed in {CHECKSUMS}")));
        }
    }
    for rel in expected_hashes.keys() {
        if !regular_names.contains(rel.as_str()) {
            return Err(InstallError::Message(format!("{what}: {rel} is listed in {CHECKSUMS} but missing")));
        }
    }
    if expected_hashes.get(ASSET_META).map(String::as_str) != Some(asset_meta_hash.as_str()) {
        return Err(InstallError::Message(format!("{what}: {ASSET_META} does not match its checksum")));
    }

    // Unpack all data entries into `<staging>/<mount>/...` and verify every file's SHA-256.
    for e in &list {
        if e.name == ASSET_META || e.name == CHECKSUMS {
            continue;
        }
        let mounted = join_mount(&declared.mount, &e.name);
        let path = staging.join(&mounted);
        if e.dir {
            package_dir(staging, &path, made).map_err(|err| format!("{}: {err}", path.display()))?;
            continue;
        }
        if let Some(parent) = path.parent() {
            package_dir(staging, parent, made).map_err(|err| format!("{}: {err}", parent.display()))?;
        }
        let mut local = [0u8; 30];
        file.seek(SeekFrom::Start(e.local_offset)).map_err(|err| err.to_string())?;
        file.read_exact(&mut local).map_err(|_| format!("{what} has a damaged entry for {}", e.name))?;
        if u32_at(&local, 0) != 0x0403_4b50 {
            return Err(InstallError::Message(format!("{what} has a damaged entry for {}", e.name)));
        }
        let mut local_name = vec![0u8; u16_at(&local, 26) as usize];
        file.read_exact(&mut local_name).map_err(|_| format!("{what} has a damaged entry for {}", e.name))?;
        let local_name = String::from_utf8_lossy(&local_name);
        if local_name.trim_end_matches('/') != e.name {
            return Err(InstallError::Message(format!("{what} names {} differently in its local header", e.name)));
        }
        file.seek(SeekFrom::Current(u16_at(&local, 28) as i64)).map_err(|err| err.to_string())?;

        let out = File::create(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let mut out = Hashing { inner: out, hash: Sha256::new() };
        let data = (&mut file).take(e.compressed);
        let written = if e.method == 8 {
            io::copy(&mut flate2::read::DeflateDecoder::new(data).take(e.size + 1), &mut out)
        } else {
            io::copy(&mut data.take(e.size + 1), &mut out)
        }
        .map_err(|err| format!("{what}: {}: {err}", e.name))?;
        if written != e.size {
            return Err(InstallError::Message(format!("{what}: {} has the wrong size", e.name)));
        }
        out.inner.sync_all().map_err(|err| format!("{}: {err}", path.display()))?;
        #[cfg(unix)]
        {
            let mode = if e.executable { 0o755 } else { 0o644 };
            set_mode_tolerant(&path, mode)
                .map_err(|err| format!("{}: {err}", path.display()))?;
        }
        let actual = hex(&out.hash.finalize());
        if expected_hashes.get(&e.name).map(String::as_str) != Some(actual.as_str()) {
            return Err(InstallError::Message(format!("{what}: {} does not match its checksum", e.name)));
        }
    }

    explicit_dirs.sort();
    let dirs_bytes: Vec<u8> = if explicit_dirs.is_empty() {
        Vec::new()
    } else {
        let mut s = explicit_dirs.join("\n");
        s.push('\n');
        s.into_bytes()
    };
    write_asset_meta_file(staging, &format!("{}.{CHECKSUMS}", declared.name), &checksums_bytes, made)?;
    write_asset_meta_file(staging, &format!("{}.{ASSET_DIRS}", declared.name), &dirs_bytes, made)?;
    *total_entries = next_entries;
    *total_unpacked = next_unpacked;
    Ok(())
}

struct ReusedFile {
    mounted: String,
    executable: bool,
}

struct ReusedAsset {
    checksums_bytes: Vec<u8>,
    dirs_bytes: Option<Vec<u8>>,
    files: Vec<ReusedFile>,
    dirs: Vec<String>,
    entry_count: usize,
    total_bytes: u64,
}

/// Reads the mounted file & explicit-directory lists from `<pkg_dir>/.gizlet/assets/<name>.{CHECKSUMS,DIRS}`.
fn read_installed_asset_entries(pkg_dir: &Path, declared: &ManifestAsset) -> Result<(Vec<String>, Vec<String>, u64), String> {
    let assets_dir = pkg_dir.join(".gizlet/assets");
    let sums_path = assets_dir.join(format!("{}.{CHECKSUMS}", declared.name));
    let dirs_path = assets_dir.join(format!("{}.{ASSET_DIRS}", declared.name));
    read_asset_entries_from(pkg_dir, &sums_path, &dirs_path, &declared.mount)
}

fn read_asset_entries_from(
    pkg_dir: &Path,
    sums_path: &Path,
    dirs_path: &Path,
    mount: &str,
) -> Result<(Vec<String>, Vec<String>, u64), String> {
    let label = sums_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(CHECKSUMS);
    let sums_meta = fs::symlink_metadata(sums_path)
        .map_err(|_| format!("missing .gizlet/assets/{label}"))?;
    if !sums_meta.file_type().is_file() || sums_meta.len() > MAX_CHECKSUMS_BYTES {
        return Err(format!("invalid .gizlet/assets/{label}"));
    }
    let mut sums_bytes = Vec::new();
    open_nofollow(sums_path)
        .and_then(|mut f| f.read_to_end(&mut sums_bytes))
        .map_err(|e| format!("cannot read .gizlet/assets/{label}: {e}"))?;
    let text = std::str::from_utf8(&sums_bytes)
        .map_err(|_| format!(".gizlet/assets/{label} is not valid UTF-8"))?;
    let mut files = Vec::new();
    let mut total_bytes = sums_bytes.len() as u64;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Some((sum, rel)) = line.split_once("  ") else {
            return Err("malformed CHECKSUMS line".into());
        };
        if !is_sha256_lower(sum)
            || name_problem(rel).is_some()
            || has_manifest_basename(rel)
            || is_gizlet_reserved(rel)
            || rel == CHECKSUMS
        {
            return Err(format!("invalid CHECKSUMS entry {rel:?}"));
        }
        if rel == ASSET_META {
            continue;
        }
        let mounted = join_mount(mount, rel);
        if is_gizlet_reserved(&mounted) || has_manifest_basename(&mounted) {
            return Err(format!("forbidden mounted path {mounted:?}"));
        }
        if let Ok(m) = fs::symlink_metadata(pkg_dir.join(&mounted)) {
            total_bytes = total_bytes.saturating_add(m.len());
        }
        files.push(mounted);
    }
    let mut dirs = Vec::new();
    if let Ok(meta) = fs::symlink_metadata(dirs_path) {
        if meta.file_type().is_file() && meta.len() <= MAX_CHECKSUMS_BYTES {
            let mut bytes = Vec::new();
            if open_nofollow(dirs_path).and_then(|mut f| f.read_to_end(&mut bytes)).is_ok() {
                if let Ok(dirs_text) = std::str::from_utf8(&bytes) {
                    for line in dirs_text.lines().filter(|l| !l.trim().is_empty()) {
                        if name_problem(line).is_none()
                            && !has_manifest_basename(line)
                            && !is_gizlet_reserved(line)
                        {
                            let mounted = join_mount(mount, line);
                            if !is_gizlet_reserved(&mounted) && !has_manifest_basename(&mounted) {
                                dirs.push(mounted);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok((files, dirs, total_bytes))
}

/// Deletes a regular file at `<root>/<rel>` after verifying every path component with `lstat`
/// so no symlink inside `<root>` can ever be followed.
fn remove_regular_within(root: &Path, rel: &str) -> Result<(), String> {
    if name_problem(rel).is_some() || is_gizlet_reserved(rel) || has_manifest_basename(rel) {
        return Err(format!("refusing to remove forbidden path {rel:?}"));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    let mut cur = root.to_path_buf();
    for &part in &parts[..parts.len() - 1] {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Err(format!("non-directory or symlink component along {rel:?}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{}: {e}", cur.display())),
        }
    }
    cur.push(parts[parts.len() - 1]);
    match fs::symlink_metadata(&cur) {
        Ok(m) if m.file_type().is_file() => fs::remove_file(&cur).map_err(|e| format!("{}: {e}", cur.display())),
        Ok(_) => Err(format!("refusing to remove non-regular entry {rel:?}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", cur.display())),
    }
}

/// Removes empty directories listed in `rel_dirs` (deepest first), never deleting `<root>` or `.gizlet`.
fn prune_empty_dirs(root: &Path, rel_dirs: &[String]) {
    let mut sorted = rel_dirs.to_vec();
    sorted.sort_by(|a, b| b.matches('/').count().cmp(&a.matches('/').count()).then_with(|| b.cmp(a)));
    sorted.dedup();
    for rel in sorted {
        if rel.is_empty() || name_problem(&rel).is_some() || is_gizlet_reserved(&rel) {
            continue;
        }
        let path = root.join(&rel);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir()) {
            let _ = fs::remove_dir(&path);
        }
    }
}

/// Checks that `old_dir` holds an intact copy of `declared` matching `old_manifest` and
/// `<old_dir>/.gizlet/assets/<name>.CHECKSUMS` with no symlink traversal and exact SHA-256 on every file.
fn verify_reusable_asset(old_dir: &Path, old_manifest: &Manifest, declared: &ManifestAsset) -> Result<ReusedAsset, String> {
    if old_manifest.schema() < 4 || !old_manifest.assets.iter().any(|a| a.same_hosted_pack(declared)) {
        return Err(format!("installed manifest does not match asset {}", declared.name));
    }
    if !fs::symlink_metadata(old_dir).is_ok_and(|m| m.file_type().is_dir()) {
        return Err("installed package folder is missing".into());
    }
    let gizlet_dir = old_dir.join(".gizlet");
    let assets_dir = gizlet_dir.join("assets");
    if !fs::symlink_metadata(&gizlet_dir).is_ok_and(|m| m.file_type().is_dir())
        || !fs::symlink_metadata(&assets_dir).is_ok_and(|m| m.file_type().is_dir())
    {
        return Err("missing .gizlet/assets directory".into());
    }
    let sums_path = assets_dir.join(format!("{}.{CHECKSUMS}", declared.name));
    let sums_meta = fs::symlink_metadata(&sums_path)
        .map_err(|_| format!("missing .gizlet/assets/{}.{CHECKSUMS}", declared.name))?;
    if !sums_meta.file_type().is_file() || sums_meta.len() > MAX_CHECKSUMS_BYTES {
        return Err(format!("invalid .gizlet/assets/{}.{CHECKSUMS}", declared.name));
    }
    let mut checksums_bytes = Vec::new();
    open_nofollow(&sums_path)
        .and_then(|mut f| f.read_to_end(&mut checksums_bytes))
        .map_err(|e| format!("cannot read .gizlet/assets/{}.{CHECKSUMS}: {e}", declared.name))?;
    if checksums_bytes.len() as u64 > MAX_CHECKSUMS_BYTES {
        return Err(format!(".gizlet/assets/{}.{CHECKSUMS} is larger than 4 MiB", declared.name));
    }
    let text = std::str::from_utf8(&checksums_bytes)
        .map_err(|_| format!(".gizlet/assets/{}.{CHECKSUMS} is not valid UTF-8", declared.name))?;

    let mut seen_lower = BTreeSet::new();
    let mut saw_asset_meta = false;
    let mut files = Vec::new();
    let mut total_bytes = checksums_bytes.len() as u64;

    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Some((sum, rel)) = line.split_once("  ") else {
            return Err("malformed CHECKSUMS line".into());
        };
        if !is_sha256_lower(sum) {
            return Err("invalid sha256 digest in CHECKSUMS".into());
        }
        if name_problem(rel).is_some()
            || has_manifest_basename(rel)
            || is_gizlet_reserved(rel)
            || rel == CHECKSUMS
        {
            return Err(format!("forbidden path {rel:?} in CHECKSUMS"));
        }
        if !seen_lower.insert(rel.to_lowercase()) {
            return Err(format!("duplicate entry {rel:?} in CHECKSUMS"));
        }
        if rel == ASSET_META {
            saw_asset_meta = true;
            continue;
        }
        let mounted = join_mount(&declared.mount, rel);
        if is_gizlet_reserved(&mounted) || has_manifest_basename(&mounted) {
            return Err(format!("forbidden mounted path {mounted:?} in CHECKSUMS"));
        }
        // Walk every path component with symlink_metadata to guarantee no symlinks anywhere.
        let parts: Vec<&str> = mounted.split('/').collect();
        let mut cur = old_dir.to_path_buf();
        for &dir_part in &parts[..parts.len() - 1] {
            cur.push(dir_part);
            if !fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_dir()) {
                return Err(format!("invalid or symlinked directory along {mounted:?}"));
            }
        }
        cur.push(parts[parts.len() - 1]);
        if !fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_file()) {
            return Err(format!("missing or non-regular file {mounted:?}"));
        }
        let (actual_hash, file_len, executable) = sha256_regular_file(&cur)
            .map_err(|e| format!("cannot verify {mounted:?}: {e}"))?;
        if actual_hash != sum {
            return Err(format!("{mounted:?} failed SHA-256 verification"));
        }
        total_bytes = total_bytes
            .checked_add(file_len)
            .filter(|&n| n <= MAX_SPLIT_UNPACKED)
            .ok_or_else(|| "reused asset exceeds 4 GiB limit".to_string())?;
        if files.len() >= MAX_ENTRIES {
            return Err(format!("reused asset exceeds {MAX_ENTRIES} entries"));
        }
        files.push(ReusedFile { mounted, executable });
    }
    if !saw_asset_meta {
        return Err(format!("CHECKSUMS does not list {ASSET_META}"));
    }

    // Read persisted explicit ZIP directory entries (`.gizlet/assets/<name>.DIRS`) when present so
    // empty directories survive code-only updates and participate in collision checks. If absent
    // (e.g. installed by an older/external tool such as card-tool), proceed with no extra dirs.
    let dirs_path = assets_dir.join(format!("{}.{ASSET_DIRS}", declared.name));
    let mut dirs = Vec::new();
    let dirs_bytes = match fs::symlink_metadata(&dirs_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot inspect .gizlet/assets/{}.{ASSET_DIRS}: {e}", declared.name)),
        Ok(meta) => {
            if !meta.file_type().is_file() || meta.len() > MAX_CHECKSUMS_BYTES {
                return Err(format!("invalid .gizlet/assets/{}.{ASSET_DIRS}", declared.name));
            }
            let mut bytes = Vec::new();
            open_nofollow(&dirs_path)
                .and_then(|mut f| f.read_to_end(&mut bytes))
                .map_err(|e| format!("cannot read .gizlet/assets/{}.{ASSET_DIRS}: {e}", declared.name))?;
            if bytes.len() as u64 > MAX_CHECKSUMS_BYTES {
                return Err(format!(".gizlet/assets/{}.{ASSET_DIRS} is larger than 4 MiB", declared.name));
            }
            let dirs_text = std::str::from_utf8(&bytes)
                .map_err(|_| format!(".gizlet/assets/{}.{ASSET_DIRS} is not valid UTF-8", declared.name))?;
            for line in dirs_text.lines().filter(|l| !l.trim().is_empty()) {
                if name_problem(line).is_some()
                    || has_manifest_basename(line)
                    || is_gizlet_reserved(line)
                    || line == CHECKSUMS
                    || line == ASSET_META
                {
                    return Err(format!("forbidden path {line:?} in {ASSET_DIRS}"));
                }
                if !seen_lower.insert(line.to_lowercase()) {
                    return Err(format!("duplicate or colliding entry {line:?} in {ASSET_DIRS}"));
                }
                let mounted = join_mount(&declared.mount, line);
                if is_gizlet_reserved(&mounted) || has_manifest_basename(&mounted) {
                    return Err(format!("forbidden mounted path {mounted:?} in {ASSET_DIRS}"));
                }
                let mut cur = old_dir.to_path_buf();
                for dir_part in mounted.split('/') {
                    cur.push(dir_part);
                    if !fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_dir()) {
                        return Err(format!("missing or symlinked directory {mounted:?}"));
                    }
                }
                if files.len().saturating_add(dirs.len()).saturating_add(2) >= MAX_ENTRIES {
                    return Err(format!("reused asset exceeds {MAX_ENTRIES} entries"));
                }
                dirs.push(mounted);
            }
            Some(bytes)
        }
    };

    // When this asset owns a non-empty mount point without an ancestor/equal sibling mount,
    // also reject any unexpected extra files or symlinks under `<old_dir>/<mount>` (ignoring
    // files owned by code `.gzl` CHECKSUMS and strict child mounts of other declared assets).
    if !declared.mount.is_empty() {
        let shared_with_ancestor_or_same = old_manifest.assets.iter().any(|other| {
            other.download
                && other.name != declared.name
                && (other.mount.is_empty()
                    || other.mount.eq_ignore_ascii_case(&declared.mount)
                    || declared
                        .mount
                        .to_lowercase()
                        .starts_with(&format!("{}/", other.mount.to_lowercase())))
        });
        if !shared_with_ancestor_or_same {
            let mount_lower = declared.mount.to_lowercase();
            let mount_prefix = format!("{mount_lower}/");
            let child_mounts: Vec<String> = old_manifest
                .assets
                .iter()
                .filter(|other| other.name != declared.name)
                .map(|other| other.mount.to_lowercase())
                .filter(|m| m.starts_with(&mount_prefix))
                .collect();
            let mut allowed_files: BTreeSet<String> = files.iter().map(|f| f.mounted.to_lowercase()).collect();
            if let Ok(code_sums) = open_nofollow(&old_dir.join(CHECKSUMS)).and_then(|mut f| {
                let mut s = String::new();
                f.read_to_string(&mut s)?;
                Ok(s)
            }) {
                for line in code_sums.lines().filter(|l| !l.trim().is_empty()) {
                    if let Some((_, rel)) = line.split_once("  ") {
                        allowed_files.insert(rel.to_lowercase());
                    }
                }
            }
            let mut cur = old_dir.to_path_buf();
            let mut mount_ok = true;
            for part in declared.mount.split('/') {
                cur.push(part);
                match fs::symlink_metadata(&cur) {
                    Ok(m) if m.file_type().is_dir() => {}
                    Ok(_) => return Err(format!("invalid or symlinked directory along {:?}", declared.mount)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        mount_ok = false;
                        break;
                    }
                    Err(e) => return Err(format!("cannot inspect {:?}: {e}", declared.mount)),
                }
            }
            if mount_ok {
                check_no_extra_under_mount(&cur, &declared.mount, &allowed_files, &child_mounts)?;
            }
        }
    }

    let entry_count = files.len().saturating_add(dirs.len()).saturating_add(2); // asset.json + CHECKSUMS + files + explicit dirs
    Ok(ReusedAsset { checksums_bytes, dirs_bytes, files, dirs, entry_count, total_bytes })
}

fn check_no_extra_under_mount(
    dir: &Path,
    rel_prefix: &str,
    allowed_files: &BTreeSet<String>,
    child_mounts: &[String],
) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("cannot inspect {rel_prefix:?}: {e}"))?;
    if !meta.file_type().is_dir() {
        return Err(format!("{rel_prefix:?} is not a directory"));
    }
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read {rel_prefix:?}: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {rel_prefix:?}: {e}"))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(format!("non-UTF-8 entry under {rel_prefix:?}"));
        };
        let child_rel = format!("{rel_prefix}/{name}");
        let child_lower = child_rel.to_lowercase();
        if child_mounts.iter().any(|cm| cm == &child_lower) {
            continue;
        }
        let child_meta = fs::symlink_metadata(entry.path())
            .map_err(|e| format!("cannot inspect {child_rel:?}: {e}"))?;
        if child_meta.file_type().is_symlink() {
            return Err(format!("unexpected symlink {child_rel:?} under mount"));
        }
        if child_meta.file_type().is_dir() {
            check_no_extra_under_mount(&entry.path(), &child_rel, allowed_files, child_mounts)?;
        } else if child_meta.file_type().is_file() {
            if !allowed_files.contains(&child_lower) {
                return Err(format!("unexpected extra file {child_rel:?} under mount"));
            }
        } else {
            return Err(format!("unexpected special entry {child_rel:?} under mount"));
        }
    }
    Ok(())
}

fn should_fallback_from_hard_link(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::CrossesDevices | io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        return matches!(
            code,
            libc::EXDEV | libc::EMLINK | libc::EOPNOTSUPP | libc::ENOSYS | libc::EPERM | libc::EACCES
        );
    }
    false
}

fn set_mode_tolerant(path: &Path, mode: u32) -> io::Result<()> {
    match gizlet_base::users::set_mode(path, mode) {
        Ok(()) => Ok(()),
        // exFAT mounted with `dmask`/`fmask` rejects chmod with EPERM / EOPNOTSUPP / EINVAL.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn link_or_copy(src: &Path, dst: &Path, executable: bool) -> io::Result<()> {
    match fs::hard_link(src, dst) {
        Ok(()) => return Ok(()),
        Err(e) if !should_fallback_from_hard_link(&e) => return Err(e),
        Err(_) => {}
    }
    let mut reader = open_nofollow(src)?;
    let mut writer = File::create(dst)?;
    io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    #[cfg(unix)]
    {
        let mode = if executable { 0o755 } else { 0o644 };
        set_mode_tolerant(dst, mode)?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reuse_asset_pack(
    old_dir: &Path,
    old_manifest: &Manifest,
    declared: &ManifestAsset,
    staging: &Path,
    total_entries: &mut usize,
    total_unpacked: &mut u64,
    occupied: &mut BTreeMap<String, (String, bool)>,
    occupied_ancestors: &mut BTreeSet<String>,
    made: &mut BTreeSet<PathBuf>,
) -> Result<(), InstallError> {
    let reused = verify_reusable_asset(old_dir, old_manifest, declared).map_err(|reason| {
        InstallError::ReuseInvalid { name: declared.name.clone(), reason }
    })?;
    let next_entries = total_entries
        .checked_add(reused.entry_count)
        .filter(|&n| n <= MAX_ENTRIES)
        .ok_or_else(|| InstallError::Message(format!("combined package has more than {MAX_ENTRIES} files")))?;
    let next_unpacked = total_unpacked
        .checked_add(reused.total_bytes)
        .filter(|&n| n <= MAX_SPLIT_UNPACKED)
        .ok_or_else(|| InstallError::Message("combined package unpacks to more than 4 GiB".into()))?;

    for dir_mounted in &reused.dirs {
        register_path(occupied, occupied_ancestors, dir_mounted, true)
            .map_err(|err| InstallError::Message(format!("reused asset {}: {err}", declared.name)))?;
    }
    for file in &reused.files {
        register_path(occupied, occupied_ancestors, &file.mounted, false)
            .map_err(|err| InstallError::Message(format!("reused asset {}: {err}", declared.name)))?;
    }

    for dir_mounted in &reused.dirs {
        let dst = staging.join(dir_mounted);
        package_dir(staging, &dst, made).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    for file in &reused.files {
        let src = old_dir.join(&file.mounted);
        let dst = staging.join(&file.mounted);
        if let Some(parent) = dst.parent() {
            package_dir(staging, parent, made).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        link_or_copy(&src, &dst, file.executable)
            .map_err(|e| format!("cannot link {}: {e}", dst.display()))?;
    }
    write_asset_meta_file(staging, &format!("{}.{CHECKSUMS}", declared.name), &reused.checksums_bytes, made)?;
    if let Some(dirs_bytes) = &reused.dirs_bytes {
        write_asset_meta_file(staging, &format!("{}.{ASSET_DIRS}", declared.name), dirs_bytes, made)?;
    }
    *total_entries = next_entries;
    *total_unpacked = next_unpacked;
    Ok(())
}

/// Creates the package folder `dir` and those above it inside `top`, each
/// 0755; `made` remembers the ones done.
fn package_dir(top: &Path, dir: &Path, made: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    if made.contains(dir) {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    for folder in dir.ancestors().take_while(|a| a.starts_with(top)) {
        if made.insert(folder.to_path_buf()) {
            set_mode_tolerant(folder, 0o755)?;
        }
    }
    Ok(())
}

/// Gizlet runtime 1 brings glibc's loader only, so a musl package's entry
/// in `dir` must be static.
fn loader_problem(m: &Manifest, dir: &Path) -> Option<String> {
    if m.entry.is_empty() {
        return None;
    }
    let entry = dir.join(&m.entry);
    (m.target.ends_with("-musl") && entry.is_file() && needs_loader(&entry))
        .then(|| format!("{} is a dynamically linked musl program; musl packages must be static", m.id))
}

/// Whether `path` is an ELF executable that names a program interpreter, so
/// it needs a C library's loader: Gizlet runtime 1's on Gizlet OS. Scripts and
/// static executables run as they are.
pub fn needs_loader(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let mut h = [0u8; 64];
    if f.read_exact(&mut h).is_err() || &h[..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        return false;
    }
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let (phoff, phentsize, phnum) = (u64_at(&h, 32), u16_at(&h, 54) as u64, u16_at(&h, 56) as u64);
    if phentsize < 4 || phnum > 512 {
        return false;
    }
    let mut table = vec![0u8; (phentsize * phnum) as usize];
    if f.seek(SeekFrom::Start(phoff)).is_err() || f.read_exact(&mut table).is_err() {
        return false;
    }
    // PT_INTERP is program header type 3.
    table.chunks(phentsize as usize).any(|ph| u32_at(ph, 0) == 3)
}

fn serialize_runtimes_json(runtimes: &[MountedRuntime<'_>]) -> io::Result<String> {
    #[derive(Serialize)]
    struct RuntimeEnvEntry<'a> {
        id: &'a str,
        mount_names: &'a [String],
        path: &'a Path,
    }
    let rt_entries: Vec<RuntimeEnvEntry<'_>> = runtimes
        .iter()
        .map(|rt| RuntimeEnvEntry { id: rt.package.id(), mount_names: &rt.package.manifest.mount_names, path: rt.mount_path })
        .collect();
    serde_json::to_string(&rt_entries).map_err(io::Error::other)
}

/// The command that runs `app` with the Gizlet app environment: its folder as
/// the working directory, `GIZLET_APP_DIR`, `GIZLET_SAVE_DIR`, `GIZLET_LANG`,
/// `GIZLET_SWAP_AB`, `GIZLET_RUNTIME_1`, and `GIZLET_RUNTIMES_JSON`. With
/// `run_as`, the app runs as that user, which owns its save folder (0700), as
/// on Gizlet OS.
pub fn command(library: &Library, app: &App, lang: &str, swap_ab: bool, args: &[String], run_as: Option<&gizlet_base::users::Credentials>) -> io::Result<std::process::Command> {
    command_in(library, app, &[], None, None, lang, swap_ab, args, run_as)
}

/// Like [`command`], also exporting any mounted `runtimes` in `GIZLET_RUNTIMES_JSON`.
pub fn command_with_runtimes(
    library: &Library,
    app: &App,
    runtimes: &[MountedRuntime<'_>],
    lang: &str,
    swap_ab: bool,
    args: &[String],
    run_as: Option<&gizlet_base::users::Credentials>,
) -> io::Result<std::process::Command> {
    command_in(library, app, runtimes, None, None, lang, swap_ab, args, run_as)
}

/// Like [`command_with_runtimes`], optionally overriding `GIZLET_APP_DIR` (`effective_app_dir`,
/// e.g. a mounted `payload.sqfs` or `/run/gizlet-app-view/<id>`) while inspecting
/// `inspect_entry` on the host before the child enters its private mount namespace.
#[allow(clippy::too_many_arguments)]
pub fn command_in(
    library: &Library,
    app: &App,
    runtimes: &[MountedRuntime<'_>],
    effective_app_dir: Option<&Path>,
    inspect_entry: Option<&Path>,
    lang: &str,
    swap_ab: bool,
    args: &[String],
    run_as: Option<&gizlet_base::users::Credentials>,
) -> io::Result<std::process::Command> {
    let saves = library.saves(app.id());
    #[cfg(unix)]
    let existing = saves.is_dir();
    fs::create_dir_all(&saves)?;
    if let Some(user) = run_as.filter(|_| gizlet_base::users::is_root()) {
        gizlet_base::ownership::make_dir(&saves, user.uid, user.gid, 0o700)?;
    }
    let exec_dir = effective_app_dir.unwrap_or(&app.dir);
    let exec_entry = exec_dir.join(&app.manifest.entry);
    let inspect = inspect_entry.unwrap_or(&exec_entry);
    let runtimes_json = serialize_runtimes_json(runtimes)?;
    let runtime_1 = runtime_1_root(library);
    let mut cmd = entry_command_for(library, &exec_entry, inspect)?;
    // Keep spawn's working directory on an existing path; `--drop-privileges` chdirs into
    // `overlay_view_dir` once it has been mounted inside the child's private mount namespace.
    let spawn_cwd = if exec_dir.is_dir() { exec_dir } else { app.dir.as_path() };
    cmd.args(args)
        .current_dir(spawn_cwd)
        .env("GIZLET_APP_ID", app.id())
        .env("GIZLET_APP_DIR", exec_dir)
        .env("GIZLET_SAVE_DIR", &saves)
        .env("GIZLET_SHARED_DIR", library.prepare_shared(app.id(), run_as)?)
        .env("GIZLET_LANG", lang)
        .env("GIZLET_SWAP_AB", if swap_ab { "1" } else { "0" })
        .env("GIZLET_RUNTIME_1", &runtime_1)
        .env("GIZLET_RUNTIMES_JSON", &runtimes_json);
    if let Some(user) = run_as {
        // Each app gets its own private HOME inside its save folder; `/home` is read-only.
        #[cfg(unix)]
        cmd.env("HOME", home::prepare(&saves, user, existing, &app.manifest.name)?);
        #[cfg(not(unix))]
        cmd.env("HOME", &saves);
        library.run_unprivileged(&mut cmd, app.id(), user)?;
    }
    Ok(cmd)
}

/// Active Gizlet runtime 1 root on this system or prefix.
pub fn runtime_1_root(library: &Library) -> PathBuf {
    if let Some(path) = std::env::var_os("GIZLET_RUNNING_RUNTIME") {
        return PathBuf::from(path);
    }
    let device = library.device_dir().join("runtime");
    let mut candidates = Vec::new();
    if cfg!(feature = "gizlet-os") {
        candidates.push(PathBuf::from("/run/gizlet-ota-runtime"));
    }
    candidates.push(device.join("1-current"));
    candidates.push(device.join("1"));
    for root in candidates {
        if root.join("bin/gizlet-run").is_file() || root.is_dir() {
            return fs::canonicalize(&root).unwrap_or(root);
        }
    }
    device.join("1")
}

/// One mounted runtime dependency passed into [`runner_command`].
pub struct MountedRuntime<'a> {
    pub package: &'a App,
    pub mount_path: &'a Path,
}

/// Builds the command and Gizlet environment variables for an app that uses a
/// Schema 3 `runner` package.
#[allow(clippy::too_many_arguments)]
pub fn runner_command(
    library: &Library,
    app: &App,
    runner: &App,
    runner_mount: &Path,
    runtimes: &[MountedRuntime<'_>],
    payload_mount: Option<&Path>,
    lang: &str,
    swap_ab: bool,
    extra_args: &[String],
    run_as: Option<&gizlet_base::users::Credentials>,
) -> io::Result<std::process::Command> {
    runner_command_in(
        library,
        app,
        None,
        None,
        runner,
        runner_mount,
        runtimes,
        payload_mount,
        lang,
        swap_ab,
        extra_args,
        run_as,
    )
}

/// Like [`runner_command`], optionally overriding the visible app directory (e.g.
/// `/run/gizlet-app-view/<id>` when a non-`runtime-pm` Schema 5 app overlays `mount == ""`)
/// and/or the relative `--entry` path (when a bound local ROM resolves to a dynamic mount
/// extension or arcade ROMset filename).
#[allow(clippy::too_many_arguments)]
pub fn runner_command_in(
    library: &Library,
    app: &App,
    effective_app_dir: Option<&Path>,
    effective_entry: Option<&str>,
    runner: &App,
    runner_mount: &Path,
    runtimes: &[MountedRuntime<'_>],
    payload_mount: Option<&Path>,
    lang: &str,
    swap_ab: bool,
    extra_args: &[String],
    run_as: Option<&gizlet_base::users::Credentials>,
) -> io::Result<std::process::Command> {
    if runner.manifest.entry.trim().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("runner {} declares no entry", runner.id())));
    }
    let pkg_entry = runner.dir.join(&runner.manifest.entry);
    let entry_path = if pkg_entry.is_file() {
        pkg_entry
    } else {
        runner_mount.join(&runner.manifest.entry)
    };
    if !entry_path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("runner entry {:?} not found in {} or {}", runner.manifest.entry, runner.dir.display(), runner_mount.display()),
        ));
    }

    let saves = library.saves(app.id());
    #[cfg(unix)]
    let existing = saves.is_dir();
    fs::create_dir_all(&saves)?;
    if let Some(user) = run_as.filter(|_| gizlet_base::users::is_root()) {
        gizlet_base::ownership::make_dir(&saves, user.uid, user.gid, 0o700)?;
    }

    let runtimes_json = serialize_runtimes_json(runtimes)?;
    let visible_app_dir = effective_app_dir.unwrap_or(&app.dir);
    let app_or_payload_dir = payload_mount.unwrap_or(visible_app_dir);
    let runtime_1 = runtime_1_root(library);

    let entry = effective_entry
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&app.manifest.entry);
    if let Some(problem) = name_problem(entry) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("runner entry {:?} {problem}", entry),
        ));
    }
    let mut cmd = entry_command(library, &entry_path)?;
    let mut dir_arg = std::ffi::OsString::from("--dir=");
    dir_arg.push(app_or_payload_dir);
    let mut entry_arg = std::ffi::OsString::from("--entry=");
    entry_arg.push(entry);
    let mut save_arg = std::ffi::OsString::from("--save=");
    save_arg.push(&saves);
    cmd.arg("run").arg(dir_arg).arg(entry_arg).arg(save_arg);
    if !app.manifest.args.is_empty() || !extra_args.is_empty() {
        cmd.arg("--").args(&app.manifest.args).args(extra_args);
    }

    cmd.current_dir(&app.dir)
        .env("GIZLET_APP_ID", app.id())
        .env("GIZLET_APP_DIR", visible_app_dir)
        .env("GIZLET_SAVE_DIR", &saves)
        .env("GIZLET_SHARED_DIR", library.prepare_shared(app.id(), run_as)?)
        .env("GIZLET_LANG", lang)
        .env("GIZLET_SWAP_AB", if swap_ab { "1" } else { "0" })
        .env("GIZLET_RUNTIME_1", &runtime_1)
        .env("GIZLET_RUNNER_ROOT", runner_mount)
        .env("GIZLET_RUNTIMES_JSON", &runtimes_json);
    if let Some(payload) = payload_mount {
        cmd.env("GIZLET_PAYLOAD_ROOT", payload);
    } else {
        cmd.env_remove("GIZLET_PAYLOAD_ROOT");
    }
    if let Some(user) = run_as {
        #[cfg(unix)]
        cmd.env("HOME", home::prepare(&saves, user, existing, &app.manifest.name)?);
        #[cfg(not(unix))]
        cmd.env("HOME", &saves);
        library.run_unprivileged(&mut cmd, app.id(), user)?;
    }
    Ok(cmd)
}

/// Opens the lock file at `path`, creating it, and holds it shared until
/// dropped, waiting while something holds it exclusively.
pub(crate) fn lock_shared(path: &Path) -> io::Result<File> {
    let file = File::options().create(true).truncate(false).write(true).open(path)?;
    file.lock_shared()?;
    Ok(file)
}

/// Holds the lock file at `path` exclusively until dropped, or says `busy`
/// while something holds it.
pub(crate) fn lock_exclusive(path: &Path, busy: impl FnOnce() -> String) -> Result<gizlet_base::FileLock, String> {
    let file = File::options().create(true).truncate(false).write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(gizlet_base::FileLock::from_locked(file)),
        Err(fs::TryLockError::WouldBlock) => Err(busy()),
        Err(fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}

/// The command that runs a package's entry: through Gizlet runtime 1's
/// `gizlet-run` when it is dynamically linked, as it is otherwise.
pub(crate) fn entry_command(library: &Library, entry: &Path) -> io::Result<std::process::Command> {
    entry_command_for(library, entry, entry)
}

/// Like [`entry_command`], inspecting `inspect_entry` for dynamic-linker ELF headers while
/// executing `exec_entry` (for example, inspecting mounted `payload.sqfs` while executing
/// inside `/run/gizlet-app-view/<id>`).
pub(crate) fn entry_command_for(
    library: &Library,
    exec_entry: &Path,
    inspect_entry: &Path,
) -> io::Result<std::process::Command> {
    let mut cmd = std::process::Command::new(exec_entry);
    cmd.env_remove(gizlet_base::sites::MIRROR_ENV);
    cmd.env_remove(gizlet_base::stun::STUN_SERVERS_ENV);
    if cfg!(target_os = "linux") {
        let runtime = library.device_dir().join("runtime");
        let loader = if cfg!(feature = "gizlet-os") {
            fs::canonicalize("/run/gizlet-ota-runtime/bin/gizlet-run")
                .or_else(|_| fs::canonicalize(runtime.join("1-current/bin/gizlet-run")))
                .unwrap_or_else(|_| runtime.join("1/bin/gizlet-run"))
        } else {
            runtime.join("1/bin/gizlet-run")
        };
        if needs_loader(inspect_entry) {
            if loader.is_file() {
                cmd = std::process::Command::new(&loader);
                cmd.env_remove(gizlet_base::sites::MIRROR_ENV);
    cmd.env_remove(gizlet_base::stun::STUN_SERVERS_ENV);
                cmd.arg(exec_entry);
            } else if cfg!(feature = "gizlet-os") {
                return Err(io::Error::new(io::ErrorKind::NotFound, "Gizlet runtime 1 is not mounted"));
            }
        }
        if let Some(root) = loader.parent().and_then(Path::parent) {
            let fonts = root.join("share/fonts");
            match fonts.canonicalize() {
                Ok(fonts) if fonts.is_dir() => {
                    cmd.env("GIZLET_FONT_DIR", fonts);
                }
                _ if cfg!(feature = "gizlet-os") => {
                    cmd.env_remove("GIZLET_FONT_DIR");
                }
                _ => {}
            }
        }
    }
    Ok(cmd)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testing::{leftovers, manifest, manifest_v, package, sum, zip};
    use gizlet_base::testing::temp;

    #[test]
    fn reads_a_package_id_without_unpacking() {
        let dir = temp("package-id");
        let pkg = package(&dir, &manifest("dev.example.peek", &device_target()), &[]);
        assert_eq!(package_id(&pkg).unwrap(), "dev.example.peek");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_as_refuses_another_id_or_kind_before_replacing() {
        let dir = temp("expected");
        let lib = Library::new(dir.join("prefix"));
        for d in ["mine", "other"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let mine = package(&dir.join("mine"), &manifest("dev.example.mine", &device_target()), &[]);
        lib.install(&mine).unwrap();
        let other = package(&dir.join("other"), &manifest("dev.example.other", &device_target()), &[]);
        let err = lib.install_as(&other, "dev.example.mine", Kind::App).unwrap_err();
        assert!(err.contains("holds dev.example.other"), "{err}");
        assert!(!lib.apps_dir().join("dev.example.other").exists());
        let err = lib.install_as(&mine, "dev.example.mine", Kind::Service).unwrap_err();
        assert!(err.contains("packaged as an app, not a service"), "{err}");
        assert_eq!(lib.scan().iter().map(|a| a.id().to_string()).collect::<Vec<_>>(), ["dev.example.mine"]);
        lib.install_as(&mine, "dev.example.mine", Kind::App).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_scan_update_remove() {
        let dir = temp("cycle");
        let lib = Library::new(dir.join("prefix"));
        let pkg = package(&dir, &manifest("dev.example.hello", &device_target()), &[("icon.png", b"icon", 0o100644)]);
        let app = lib.install(&pkg).unwrap();
        assert_eq!(fs::read_to_string(app.entry()).unwrap(), "#!/bin/sh\necho hello\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(app.entry()).unwrap().permissions().mode() & 0o777, 0o755);
        }
        // An update replaces the folder; saves stay.
        fs::create_dir_all(lib.saves("dev.example.hello")).unwrap();
        lib.install(&pkg).unwrap();
        let apps = lib.scan();
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert_eq!(app.manifest.name_for("zh-CN"), "你好");
        assert_eq!(app.manifest.name_for("en"), "Hello");
        assert_eq!(app.manifest.description, None);
        assert_eq!(app.manifest.descriptions["zh-CN"], "一个测试应用");
        assert_eq!(app.manifest.rgb(), Some([0x7b, 0x4d, 0xff]));
        assert_eq!(app.icon(), Some(app.dir.join("icon.png")));
        assert_eq!(leftovers(&lib), 0, "no staging folders are left");
        lib.remove("dev.example.hello").unwrap();
        assert!(lib.scan().is_empty());
        assert!(lib.saves("dev.example.hello").is_dir());
        assert!(lib.remove("dev.example.hello").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn requires_manifest() {
        let dir = temp("missing-manifest");
        let lib = Library::new(dir.join("prefix"));
        let id = "dev.example.hello";
        let path = dir.join("no-manifest.gzl");
        let exe: &[u8] = b"#!/bin/sh\necho hello\n";
        let sums = format!("{}  bin/hello\n", sum(exe));
        fs::write(&path, zip(&[("bin/hello", exe, 0o100755), (CHECKSUMS, sums.as_bytes(), 0o100644)])).unwrap();
        assert!(lib.install(&path).unwrap_err().contains("has no manifest.json"));

        let app = lib.install(&package(&dir, &manifest(id, &device_target()), &[])).unwrap();
        fs::remove_file(app.dir.join(MANIFEST)).unwrap();
        assert!(lib.get(id).unwrap_err().contains(MANIFEST));
        assert!(lib.scan().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_packages() {
        let dir = temp("bad");
        let lib = Library::new(dir.join("prefix"));
        let target = device_target();
        let err = |m: &str, extra: &[(&str, &[u8], u32)]| lib.install(&package(&dir, m, extra)).unwrap_err();
        assert!(err(&manifest("dev.example.hello", "riscv64gc-unknown-linux-gnu"), &[]).contains("built for"));
        assert!(err(&manifest("Bad", &target), &[]).contains("reverse-DNS"));
        assert!(err("[]", &[]).contains("must be a JSON object"));
        assert!(err(&manifest("dev.example.hello", &target).replace("\"schema\":1", "\"schema\":6"), &[]).contains("unsupported manifest schema 6"));
        assert!(err(&manifest("dev.example.hello", &target).replace("\"schema\":1", "\"schema\":2"), &[]).contains("must name its kind"));
        assert!(err(&manifest("dev.example.hello", &target).replace("\"runtime\":1", "\"runtime\":2"), &[]).contains("unsupported Gizlet runtime"));
        assert!(err(&manifest("dev.example.hello", &target).replace("bin/hello", "../x"), &[]).contains(".."));
        assert!(err(&manifest("dev.example.hello", &target), &[("../evil", b"x", 0o100644)]).contains("evil"));
        assert!(err(&manifest("dev.example.hello", &target), &[("link", b"bin/hello", 0o120777)]).contains("link"));
        assert!(err(&manifest("dev.example.hello", &target), &[("BIN/HELLO", b"x", 0o100644)]).contains("twice"));
        // A file missing from CHECKSUMS, or one that does not match it.
        let exe: &[u8] = b"#!/bin/sh\necho hello\n";
        let m = manifest("dev.example.hello", &target);
        let sums = format!("{}  {MANIFEST}\n", sum(m.as_bytes()));
        let path = dir.join("unlisted.gzl");
        fs::write(&path, zip(&[(MANIFEST, m.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755), ("CHECKSUMS", sums.as_bytes(), 0o100644)])).unwrap();
        assert!(lib.install(&path).unwrap_err().contains("not listed"));
        let sums = format!("{}  {MANIFEST}\n{}  bin/hello\n", sum(m.as_bytes()), sum(b"other"));
        fs::write(&path, zip(&[(MANIFEST, m.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755), ("CHECKSUMS", sums.as_bytes(), 0o100644)])).unwrap();
        assert!(lib.install(&path).unwrap_err().contains("checksum"));
        let huge = vec![b' '; (MAX_CHECKSUMS_BYTES + 1) as usize];
        fs::write(&path, zip(&[(MANIFEST, m.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755), ("CHECKSUMS", &huge, 0o100644)])).unwrap();
        assert!(lib.install(&path).unwrap_err().contains("larger than 4 MiB"));
        assert!(lib.scan().is_empty());
        assert_eq!(leftovers(&lib), 0, "failed installs leave nothing behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_schemas_and_kinds() {
        let id = "dev.example.hello";
        let kind = |schema, k| Manifest::parse(&manifest_v(id, schema, k)).map(|m| m.kind());
        assert_eq!(kind(None, None), Ok(Kind::App), "no schema is schema 1");
        assert_eq!(kind(Some(1), None), Ok(Kind::App));
        assert_eq!(kind(Some(1), Some("app")), Ok(Kind::App));
        assert_eq!(kind(Some(2), Some("app")), Ok(Kind::App));
        assert_eq!(kind(Some(2), Some("service")), Ok(Kind::Service));
        assert_eq!(kind(Some(3), Some("app")), Ok(Kind::App));
        assert_eq!(kind(Some(3), Some("service")), Ok(Kind::Service));
        assert!(kind(Some(1), Some("service")).unwrap_err().contains("schema 1 is always an app"));
        assert!(kind(Some(2), None).unwrap_err().contains("must name its kind"));
        assert!(kind(Some(3), None).unwrap_err().contains("must name its kind"));
        assert!(kind(Some(2), Some("rom")).unwrap_err().contains("unsupported package kind \"rom\""));
        assert!(kind(Some(3), Some("rom")).unwrap_err().contains("unsupported package kind \"rom\""));
        assert!(kind(Some(4), None).unwrap_err().contains("must name its kind"));
        assert!(kind(Some(4), Some("runtime")).unwrap_err().contains("does not support kind \"runtime\""));
        assert!(kind(Some(4), Some("app")).unwrap_err().contains("requires non-empty assets"));
        assert!(kind(Some(5), None).unwrap_err().contains("must name its kind"));
        assert!(kind(Some(5), Some("runtime")).unwrap_err().contains("does not support kind \"runtime\""));
        assert!(kind(Some(5), Some("app")).unwrap_err().contains("requires non-empty assets"));
        assert!(kind(Some(6), Some("app")).unwrap_err().contains("unsupported manifest schema 6"));
    }

    #[test]
    fn a_manifest_may_say_the_app_is_heavy() {
        let with = |tier: Option<&str>| {
            let mut m: serde_json::Value = serde_json::from_str(&manifest_v("dev.example.hello", None, None)).unwrap();
            if let Some(tier) = tier {
                m["memory_tier"] = tier.into();
            }
            Manifest::parse(&m.to_string()).unwrap()
        };
        assert!(with(Some("heavy")).heavy());
        assert!(!with(Some("light")).heavy());
        assert!(!with(None).heavy(), "older manifests have no memory_tier");
    }

    #[test]
    fn every_capability_a_service_may_declare_can_be_given_to_it() {
        for name in CAPABILITIES {
            assert!(gizlet_base::users::capability_number(name).is_some(), "{name}");
        }
    }

    #[test]
    fn rootfs_and_capabilities_are_checked_at_install() {
        let dir = temp("privileges");
        let (lib, _units) = crate::services::tests::library(&dir);
        let with = |id: &str, kind: &str, extra: serde_json::Value| {
            let mut m: serde_json::Value = serde_json::from_str(&manifest_v(id, Some(2), Some(kind))).unwrap();
            m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            m.to_string()
        };
        let refused = |m: String, extra: &[(&str, &[u8], u32)]| lib.install(&package(&dir, &m, extra)).unwrap_err();
        let service = |caps: serde_json::Value| with("dev.example.net", "service", serde_json::json!({ "capabilities": caps }));
        let err = refused(service(serde_json::json!(["CAP_SYS_ADMIN"])), &[]);
        assert!(err.contains("declares the capability \"CAP_SYS_ADMIN\"") && err.contains("CAP_NET_ADMIN, CAP_NET_BIND_SERVICE, CAP_NET_RAW"), "{err}");
        assert!(refused(service(serde_json::json!(["CAP_NET_RAW", "CAP_NET_RAW"])), &[]).contains("twice"));
        assert!(refused(with("dev.example.app", "app", serde_json::json!({ "capabilities": ["CAP_NET_RAW"] })), &[]).contains("only services"));
        assert!(refused(with("dev.example.net", "service", serde_json::json!({ "rootfs": "root.sqfs" })), &[("root.sqfs", b"sqsh", 0o100644)])
            .contains("cannot have its own root filesystem"));
        let app = |rootfs: &str| with("dev.example.app", "app", serde_json::json!({ "rootfs": rootfs }));
        assert!(refused(app("missing.sqfs"), &[]).contains("is not a file in the package"));
        assert!(refused(app("../outside.sqfs"), &[]).contains(".."));
        assert!(refused(app("bin"), &[]).contains("is not a file"), "a folder is not an image");
        assert!(lib.scan().is_empty() && !lib.services_dir().join("dev.example.net").exists(), "nothing refused was installed");
        // What may be declared installs, and is kept in the manifest.
        let installed = lib.install(&package(&dir, &service(serde_json::json!(["CAP_NET_ADMIN", "CAP_NET_RAW"])), &[])).unwrap();
        assert_eq!(installed.manifest.capabilities, ["CAP_NET_ADMIN", "CAP_NET_RAW"]);
        let installed = lib.install(&package(&dir, &app("runtime/root.sqfs"), &[("runtime/root.sqfs", b"sqsh", 0o100644)])).unwrap();
        assert_eq!(installed.manifest.rootfs.as_deref(), Some("runtime/root.sqfs"));
        assert!(installed.manifest.rootfs_problem(Some(&installed.dir)).is_none());
        // Without either, as every package before them.
        assert!(Manifest::parse(&manifest("dev.example.plain", &device_target())).unwrap().privilege_problem(None).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn package_folders_are_readable_whatever_the_umask() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("modes");
        let lib = Library::new(dir.join("prefix"));
        let pkg = package(&dir, &manifest("dev.example.modes", &device_target()), &[("assets/deep/a.txt", b"a", 0o100600)]);
        let old = unsafe { libc::umask(0o077) };
        let installed = lib.install(&pkg);
        unsafe { libc::umask(old) };
        let app = installed.unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        for folder in [app.dir.clone(), app.dir.join("bin"), app.dir.join("assets"), app.dir.join("assets/deep")] {
            assert_eq!(mode(&folder), 0o755, "{}", folder.display());
        }
        assert_eq!(mode(&app.dir.join("assets/deep/a.txt")), 0o644);
        assert_eq!(mode(&app.entry()), 0o755);
        // The folders that hold packages, made by the install, only let programs pass through.
        for folder in [lib.device_dir().join("packages"), lib.apps_dir()] {
            assert_eq!(mode(&folder), 0o711, "{}", folder.display());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installs_and_runs_v1_and_v2_apps() {
        let dir = temp("schemas");
        let lib = Library::new(dir.join("prefix"));
        for (id, schema, kind) in [
            ("dev.example.v1", Some(1), None),
            ("dev.example.noschema", None, None),
            ("dev.example.v2", Some(2), Some("app")),
        ] {
            let app = lib.install(&package(&dir, &manifest_v(id, schema, kind), &[])).unwrap();
            assert_eq!(app.manifest.kind(), Kind::App);
            let (app, running) = lib.open_for_run(id).unwrap();
            assert!(app.entry().is_file());
            drop(running);
        }
        let mut ids: Vec<String> = lib.scan().iter().map(|a| a.id().to_string()).collect();
        ids.sort();
        assert_eq!(ids, ["dev.example.noschema", "dev.example.v1", "dev.example.v2"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn services_are_not_apps() {
        let dir = temp("service");
        let (lib, _units) = crate::services::tests::library(&dir);
        let id = "dev.example.clock";
        let service = manifest_v(id, Some(2), Some("service"));
        // A service installs beside the apps, never among them.
        let installed = lib.install(&package(&dir, &service, &[])).unwrap();
        assert_eq!(installed.manifest.kind(), Kind::Service);
        assert!(!lib.apps_dir().join(id).exists());
        assert!(lib.scan().is_empty());
        assert_eq!(lib.remove(id).unwrap(), Kind::Service);
        assert_eq!(leftovers(&lib), 0);
        // One placed among the apps by hand is neither shown on the shelf nor started, but can be removed.
        let placed = lib.apps_dir().join(id);
        fs::create_dir_all(placed.join("bin")).unwrap();
        fs::write(placed.join(MANIFEST), &service).unwrap();
        fs::write(placed.join("bin/hello"), "#!/bin/sh\n").unwrap();
        assert!(lib.scan().is_empty());
        assert!(lib.open_for_run(id).unwrap_err().contains("is a service, not an app"));
        assert_eq!(lib.get(id).unwrap().manifest.kind(), Kind::Service);
        lib.remove(id).unwrap();
        assert!(!placed.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovery_waits_for_the_lock() {
        let dir = temp("lock");
        let lib = Library::new(dir.join("prefix"));
        let pkg = package(&dir, &manifest("dev.example.hello", &device_target()), &[]);
        lib.install(&pkg).unwrap();
        // An update between its two renames, in another process: the launcher's scan must not undo it.
        let held = lib.lock(true).unwrap();
        fs::rename(lib.apps_dir().join("dev.example.hello"), lib.backup("dev.example.hello")).unwrap();
        fs::create_dir_all(lib.apps_dir().join(".install-1")).unwrap();
        assert!(lib.scan().is_empty());
        assert!(lib.backup("dev.example.hello").exists() && lib.apps_dir().join(".install-1").exists());
        drop(held);
        // Once it is gone, what it left is recovered or reclaimed.
        fs::create_dir_all(lib.apps_dir().join(".remove-dev.example.hello-1")).unwrap();
        // Another test starting a process can hold a copy of the lock's descriptor
        // until that process execs, so give it a moment.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while lib.lock(false).is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(lib.scan().len(), 1);
        assert_eq!(leftovers(&lib), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installed_app_can_open_during_another_install() {
        let dir = temp("launch-during-install");
        let library = Library::new(dir.join("prefix"));
        let id = "dev.example.game";
        let pkg = package(&dir, &manifest(id, &device_target()), &[]);
        library.install(&pkg).unwrap();
        let held = library.lock(true).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || send.send(library.open_for_run(id)).unwrap());
        let opened = receive.recv_timeout(std::time::Duration::from_secs(2));
        drop(held);
        thread.join().unwrap();
        assert_eq!(opened.unwrap().unwrap().0.id(), id);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_update_is_recovered() {
        let dir = temp("recover");
        let lib = Library::new(dir.join("prefix"));
        let pkg = package(&dir, &manifest("dev.example.hello", &device_target()), &[]);
        lib.install(&pkg).unwrap();
        // Cut short after the installed copy became the backup.
        fs::rename(lib.apps_dir().join("dev.example.hello"), lib.backup("dev.example.hello")).unwrap();
        assert_eq!(lib.scan().len(), 1);
        assert!(!lib.backup("dev.example.hello").exists());
        // Cut short after the new copy was in place.
        fs::create_dir_all(lib.backup("dev.example.hello")).unwrap();
        lib.install(&pkg).unwrap();
        assert!(!lib.backup("dev.example.hello").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_prefix_is_absolute() {
        let lib = Library::new(PathBuf::from("./target/test-relative-prefix"));
        assert!(lib.apps_dir().is_absolute() && lib.profile().is_absolute());
    }

    #[test]
    fn names_stay_inside() {
        for bad in ["C:/Users/x.txt", "c:x", "bin/a.txt:stream", "/abs", "a//b", "a/../b", "a\\b"] {
            assert!(name_problem(bad).is_some(), "{bad}");
        }
        assert!(name_problem("bin/hello").is_none());
    }

    #[test]
    fn rejects_huge_directory() {
        let dir = temp("huge-dir");
        let lib = Library::new(dir.join("prefix"));
        // A sparse file whose end record declares a directory just over the limit.
        let path = dir.join("huge.gzl");
        let cd = MAX_DIRECTORY_BYTES + 1;
        let mut f = File::create(&path).unwrap();
        f.set_len(cd).unwrap();
        f.seek(SeekFrom::End(0)).unwrap();
        let mut eocd = 0x0605_4b50u32.to_le_bytes().to_vec();
        eocd.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        eocd.extend_from_slice(&(cd as u32).to_le_bytes());
        eocd.extend_from_slice(&0u32.to_le_bytes());
        eocd.extend_from_slice(&[0, 0]);
        f.write_all(&eocd).unwrap();
        drop(f);
        assert!(lib.install(&path).unwrap_err().contains("larger than 16 MiB"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn running_apps_are_not_replaced() {
        let dir = temp("running");
        let lib = Library::new(dir.join("prefix"));
        let pkg = package(&dir, &manifest("dev.example.hello", &device_target()), &[]);
        lib.install(&pkg).unwrap();
        // Starting holds the lock before reading the app, then until it exits.
        let (app, running) = lib.open_for_run("dev.example.hello").unwrap();
        assert!(lib.install(&pkg).unwrap_err().contains("is running"));
        assert!(lib.remove("dev.example.hello").unwrap_err().contains("is running"));
        assert!(app.entry().is_file(), "the running copy stays in place");
        assert_eq!(leftovers(&lib), 0);
        drop(running);
        lib.install(&pkg).unwrap();
        lib.remove("dev.example.hello").unwrap();
        assert!(lib.open_for_run("dev.example.hello").unwrap_err().contains("not installed"));
        // The lock file outlives removal, so a run already waiting on it locks
        // the file the next install checks.
        let waiting = lib.hold_running(&lib.apps_dir(), "dev.example.hello").unwrap();
        lib.install(&pkg).unwrap_err();
        drop(waiting);
        lib.install(&pkg).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_dynamic_musl() {
        let dir = temp("musl");
        // A minimal 64-bit little-endian ELF header with one PT_INTERP program header.
        let mut elf = vec![0u8; 64 + 56];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());
        elf[64..68].copy_from_slice(&3u32.to_le_bytes());
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/hello"), &elf).unwrap();
        let musl = Manifest::parse(&manifest("dev.example.hello", "aarch64-unknown-linux-musl")).unwrap();
        let gnu = Manifest::parse(&manifest("dev.example.hello", "aarch64-unknown-linux-gnu")).unwrap();
        assert!(loader_problem(&musl, &dir).unwrap().contains("must be static"));
        assert!(loader_problem(&gnu, &dir).is_none(), "glibc programs run through gizlet-run");
        // A script, like a static program, needs no loader.
        fs::write(dir.join("bin/hello"), b"#!/bin/sh\n").unwrap();
        assert!(loader_problem(&musl, &dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn musl_runs_on_gnu() {
        assert!(runs_here("aarch64-unknown-linux-musl", "aarch64-unknown-linux-gnu"));
        assert!(!runs_here("x86_64-unknown-linux-musl", "aarch64-unknown-linux-gnu"));
        assert!(!runs_here("aarch64-unknown-linux-gnu", "aarch64-apple-darwin"));
    }

    #[test]
    fn schema3_runtimes_and_runner_packages_install_and_gc() {
        use std::os::unix::ffi::OsStrExt;
        let dir = temp("schema3-runtime");
        let lib = Library::new(dir.join("prefix"));
        let target = device_target();

        let rt_manifest = serde_json::json!({
            "schema": 3,
            "kind": "runtime",
            "id": "io.gizlet.runtime-frt",
            "name": "FRT Runtime",
            "version": "1.0.0",
            "runtime": 1,
            "target": target,
            "tier": "lite",
            "rootfs": "runtime.sqfs",
            "mount_names": ["frt"]
        })
        .to_string();
        let rt_bad_no_rootfs = serde_json::json!({
            "schema": 3,
            "kind": "runtime",
            "id": "io.gizlet.runtime-bad",
            "name": "Bad Runtime",
            "version": "1.0.0",
            "runtime": 1,
            "target": target,
            "tier": "lite"
        })
        .to_string();
        assert!(Manifest::parse(&rt_bad_no_rootfs).unwrap_err().contains("rootfs"));

        let bad_payload = serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.bad", "name": "Bad",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "entry": "main.pck", "payload": "sub/game.sqfs"
        })
        .to_string();
        assert!(Manifest::parse(&bad_payload).unwrap_err().contains("single filename"));

        let bad_mount_name = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "dev.example.rt", "name": "RT",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "rootfs": "rt.sqfs", "mount_names": ["sub/frt"]
        })
        .to_string();
        assert!(Manifest::parse(&bad_mount_name).unwrap_err().contains("single filename"));

        // Install pure runtime package (no entry, requires rootfs).
        let make_pkg = |name: &str, files: &[(&str, &[u8], u32)]| -> PathBuf {
            let mut all = files.to_vec();
            let sums: String = all.iter().map(|(n, d, _)| format!("{}  {n}\n", sum(d))).collect();
            all.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
            let path = dir.join(name);
            fs::write(&path, zip(&all)).unwrap();
            path
        };

        let rt_gzl = make_pkg(
            "runtime.gzl",
            &[
                (MANIFEST, rt_manifest.as_bytes(), 0o100644),
                ("runtime.sqfs", b"sqsh", 0o100644),
            ],
        );
        let rt = lib.install(&rt_gzl).unwrap();
        assert_eq!(rt.manifest.kind(), Kind::Runtime);
        assert!(rt.dir.starts_with(lib.runtimes_dir()));
        assert!(lib.scan().is_empty(), "runtimes never appear in Library::scan()");
        assert_eq!(lib.runtimes().len(), 1);
        // Runtime cannot be launched as an app, nor replaced by an app.
        assert!(lib.open_for_run("io.gizlet.runtime-frt").unwrap_err().contains("not an app"));
        let wrong_kind = package(&dir, &manifest("io.gizlet.runtime-frt", &target), &[]);
        assert!(lib.install(&wrong_kind).unwrap_err().contains("installed as a runtime"));

        // Install a runner whose entry resides inside its rootfs mount, and a Schema 3 app with payload & args.
        let runner_manifest = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.runner-frt",
            "name": "FRT Runner", "version": "1.0.0", "runtime": 1,
            "target": target, "tier": "lite", "entry": "bin/run-frt", "rootfs": "runner.sqfs"
        })
        .to_string();
        let runner_gzl = make_pkg(
            "runner.gzl",
            &[
                (MANIFEST, runner_manifest.as_bytes(), 0o100644),
                ("runner.sqfs", b"sqsh", 0o100644),
            ],
        );
        let runner = lib.install(&runner_gzl).unwrap();
        fs::write(lib.runtime_origin_path(runner.id()), r#"{"repo":"github.com/gizlet/runner-frt"}"#).unwrap();

        let app_manifest = serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.godot",
            "name": "Godot Game", "category": "game", "platform": "native",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "runner": "github.com/gizlet/runner-frt",
            "runtimes": ["io.gizlet.runtime-frt"],
            "payload": "game.sqfs",
            "entry": "main.pck",
            "args": ["--verbose", "--main-pack=main.pck"]
        })
        .to_string();
        let app_gzl = make_pkg(
            "app.gzl",
            &[
                (MANIFEST, app_manifest.as_bytes(), 0o100644),
                ("game.sqfs", b"sqsh", 0o100644),
            ],
        );
        let app = lib.install(&app_gzl).unwrap();
        assert_eq!(app.manifest.platform.as_deref(), Some("native"));

        // Non-game category = "app" also supports Schema 3 platform (e.g. "nes").
        let nes_app_manifest = serde_json::json!({
            "schema": 3,
            "kind": "app",
            "id": "dev.example.nes-synth",
            "name": "Chiptune Tracker",
            "category": "app",
            "platform": "nes",
            "version": "1.0.0",
            "runtime": 1,
            "target": device_target(),
            "tier": "lite",
            "runner": "io.gizlet.runner-frt",
            "entry": "tracker.nes"
        })
        .to_string();
        let parsed_nes_app = Manifest::parse(&nes_app_manifest).unwrap();
        assert_eq!(parsed_nes_app.kind(), Kind::App);
        assert_eq!(parsed_nes_app.category.as_deref(), Some("app"));
        assert_eq!(parsed_nes_app.platform.as_deref(), Some("nes"));

        // Manual removal of referenced runtimes is refused.
        assert!(lib.remove("io.gizlet.runner-frt").unwrap_err().contains("dev.example.godot"));
        assert!(lib.remove("io.gizlet.runtime-frt").unwrap_err().contains("dev.example.godot"));

        // Build runner_command and verify CLI args + env injection (with entry fallback into runner_mount).
        let runner_mnt = dir.join("mnt/io.gizlet.runner-frt");
        fs::create_dir_all(runner_mnt.join("bin")).unwrap();
        fs::write(runner_mnt.join("bin/run-frt"), b"#!/bin/sh\n").unwrap();
        let rt_mnt = dir.join("mnt/io.gizlet.runtime-frt");
        fs::create_dir_all(&rt_mnt).unwrap();
        let payload_mnt = dir.join("mnt/payload-1");
        fs::create_dir_all(&payload_mnt).unwrap();
        let (res_runner, res_deps) = lib.resolve_runner_deps(&app).unwrap();
        assert_eq!(res_runner.id(), runner.id());
        assert_eq!(res_deps.len(), 1);
        let mounted = vec![MountedRuntime { package: &res_deps[0], mount_path: &rt_mnt }];
        let cmd = runner_command(&lib, &app, &res_runner, &runner_mnt, &mounted, Some(&payload_mnt), "en", false, &[], None).unwrap();
        let argv: Vec<String> = cmd.get_args().map(|a| String::from_utf8_lossy(a.as_bytes()).into_owned()).collect();
        assert_eq!(argv[0], "run");
        assert_eq!(argv[1], format!("--dir={}", payload_mnt.display()));
        assert_eq!(argv[2], "--entry=main.pck");
        assert_eq!(argv[3], format!("--save={}", lib.saves(app.id()).display()));
        assert_eq!(&argv[4..], ["--", "--verbose", "--main-pack=main.pck"]);

        // runner_command_in honors dynamic effective_entry overrides and rejects traversal paths.
        let cmd_override = runner_command_in(
            &lib,
            &app,
            None,
            Some("rom/game.pbp"),
            &res_runner,
            &runner_mnt,
            &mounted,
            None,
            "en",
            false,
            &[],
            None,
        )
        .unwrap();
        let argv_override: Vec<String> = cmd_override
            .get_args()
            .map(|a| String::from_utf8_lossy(a.as_bytes()).into_owned())
            .collect();
        assert_eq!(argv_override[2], "--entry=rom/game.pbp");
        let bad_entry = runner_command_in(
            &lib,
            &app,
            None,
            Some("../escape.pbp"),
            &res_runner,
            &runner_mnt,
            &mounted,
            None,
            "en",
            false,
            &[],
            None,
        );
        assert!(bad_entry.is_err(), "runner_command_in must reject traversal --entry overrides");
        let envs: BTreeMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs["GIZLET_APP_ID"], "dev.example.godot");
        assert_eq!(envs["GIZLET_RUNNER_ROOT"], runner_mnt.to_string_lossy());
        assert_eq!(envs["GIZLET_PAYLOAD_ROOT"], payload_mnt.to_string_lossy());
        let rt_json: serde_json::Value = serde_json::from_str(&envs["GIZLET_RUNTIMES_JSON"]).unwrap();
        assert_eq!(rt_json[0]["id"], "io.gizlet.runtime-frt");
        assert_eq!(rt_json[0]["mount_names"], serde_json::json!(["frt"]));
        assert_eq!(rt_json[0]["path"], rt_mnt.to_string_lossy().as_ref());
        assert!(!envs.contains_key("SDL_GAMECONTROLLERCONFIG"));

        // Native app command exports GIZLET_RUNTIME_1 and GIZLET_RUNTIMES_JSON without overriding SDL_GAMECONTROLLERCONFIG.
        let native_manifest = serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.native-port", "name": "Native Port",
            "category": "game", "platform": "port", "version": "1.0.0", "runtime": 1,
            "target": target, "tier": "lite", "runtimes": ["io.gizlet.runtime-frt"],
            "entry": "bin/launch"
        })
        .to_string();
        let native_gzl = make_pkg("native.gzl", &[(MANIFEST, native_manifest.as_bytes(), 0o100644), ("bin/launch", b"#!/bin/sh\n", 0o100755)]);
        lib.install(&native_gzl).unwrap();
        let native_app = lib.get("dev.example.native-port").unwrap();
        let native_cmd = command_with_runtimes(&lib, &native_app, &mounted, "zh-CN", true, &[], None).unwrap();
        let native_envs: BTreeMap<String, String> = native_cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(native_envs["GIZLET_RUNTIME_1"], runtime_1_root(&lib).to_string_lossy());
        let native_rt_json: serde_json::Value = serde_json::from_str(&native_envs["GIZLET_RUNTIMES_JSON"]).unwrap();
        assert_eq!(native_rt_json[0]["id"], "io.gizlet.runtime-frt");
        assert_eq!(native_rt_json[0]["mount_names"], serde_json::json!(["frt"]));
        assert_eq!(native_rt_json[0]["path"], rt_mnt.to_string_lossy().as_ref());
        assert!(!native_envs.contains_key("SDL_GAMECONTROLLERCONFIG"));
        assert!(!native_envs.contains_key("GIZLET_RUNNER_ROOT"));

        let empty_cmd = command(&lib, &native_app, "en", false, &[], None).unwrap();
        let empty_envs: BTreeMap<String, String> = empty_cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(empty_envs["GIZLET_RUNTIMES_JSON"], "[]");
        assert!(!empty_envs.contains_key("SDL_GAMECONTROLLERCONFIG"));
        assert_eq!(lib.remove("dev.example.native-port").unwrap(), Kind::App);

        // Uninstalling the last referencing app keeps unreferenced runtimes until explicit GC
        // (managed in Settings -> Runtimes so reinstalling does not re-download them).
        assert_eq!(lib.remove("dev.example.godot").unwrap(), Kind::App);
        assert_eq!(lib.runtimes().len(), 2, "unreferenced runtimes are retained until explicit gc_runtimes");
        let removed = lib.gc_runtimes();
        assert_eq!(removed.len(), 2, "explicit gc_runtimes removes both unreferenced runtimes");
        assert!(lib.runtimes().is_empty());

        // Transitive runtime dependencies (runner -> A -> B, with cycle B -> A) resolve once cleanly.
        let rt_b_manifest = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.runtime-b", "name": "B",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "rootfs": "b.sqfs", "mount_names": ["base-b"],
            "runtimes": ["io.gizlet.runtime-a"]
        })
        .to_string();
        let rt_b_gzl = make_pkg("rt_b.gzl", &[(MANIFEST, rt_b_manifest.as_bytes(), 0o100644), ("b.sqfs", b"sqsh", 0o100644)]);
        lib.install(&rt_b_gzl).unwrap();

        let rt_a_manifest = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.runtime-a", "name": "A",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "rootfs": "a.sqfs", "mount_names": ["layer-a"],
            "runtimes": ["io.gizlet.runtime-b"]
        })
        .to_string();
        let rt_a_gzl = make_pkg("rt_a.gzl", &[(MANIFEST, rt_a_manifest.as_bytes(), 0o100644), ("a.sqfs", b"sqsh", 0o100644)]);
        lib.install(&rt_a_gzl).unwrap();

        let runner_t_manifest = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.runner-t", "name": "Runner T",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "entry": "bin/run", "rootfs": "r.sqfs",
            "runtimes": ["io.gizlet.runtime-a"]
        })
        .to_string();
        let runner_t_gzl = make_pkg("runner_t.gzl", &[(MANIFEST, runner_t_manifest.as_bytes(), 0o100644), ("r.sqfs", b"sqsh", 0o100644)]);
        lib.install(&runner_t_gzl).unwrap();

        let app_t_manifest = serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.transitive", "name": "Transitive",
            "category": "game", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "runner": "io.gizlet.runner-t", "entry": "bin/game"
        })
        .to_string();
        let app_t_gzl = make_pkg("app_t.gzl", &[(MANIFEST, app_t_manifest.as_bytes(), 0o100644), ("bin/game", b"#!/bin/sh\n", 0o100755)]);
        let app_t = lib.install(&app_t_gzl).unwrap();
        let (_, transitive_deps) = lib.resolve_runner_deps(&app_t).unwrap();
        let dep_ids: Vec<&str> = transitive_deps.iter().map(App::id).collect();
        assert_eq!(dep_ids, ["io.gizlet.runtime-a", "io.gizlet.runtime-b"]);

        let (rt_lock, locked_runner) = lib.lock_and_load_runtime("io.gizlet.runner-t").unwrap();
        assert_eq!(locked_runner.id(), "io.gizlet.runner-t");
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-t").is_err(), "shared lock blocks exclusive updater lock");
        drop(rt_lock);
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-t").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn library_index_invalidates_older_version_to_reload_manifest_tags() {
        let dir = temp("library-index-v2");
        let lib = Library::new(dir.join("prefix"));
        let tagged_manifest = serde_json::json!({
            "schema": 1,
            "id": "dev.example.tagged",
            "name": "Tagged",
            "version": "1.0.0",
            "runtime": 1,
            "target": device_target(),
            "tier": "lite",
            "category": "game",
            "tags": ["action", "retro"],
            "permissions": ["apps.read"],
            "entry": "bin/hello"
        })
        .to_string();
        let pkg = package(&dir, &tagged_manifest, &[]);
        lib.install(&pkg).unwrap();

        let first = lib.scan();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].manifest.tags, ["action", "retro"]);
        assert_eq!(first[0].manifest.permissions, ["apps.read"]);

        // An older v4 cache, as the Launcher before permissions wrote it: the same mtimes and
        // sizes, without the newer fields.
        let cache_path = lib.library_index_path();
        let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(raw["version"], LIBRARY_INDEX_VERSION);
        raw["version"] = serde_json::json!(4);
        raw["entries"][0]["manifest"].as_object_mut().unwrap().remove("tags");
        raw["entries"][0]["manifest"].as_object_mut().unwrap().remove("permissions");
        fs::write(&cache_path, serde_json::to_vec(&raw).unwrap()).unwrap();

        // Next scan rejects v4, reloads manifest.json from disk, recovers both, and rewrites v6.
        let rescanned = lib.scan();
        assert_eq!(rescanned.len(), 1);
        assert_eq!(rescanned[0].manifest.tags, ["action", "retro"]);
        assert_eq!(rescanned[0].manifest.permissions, ["apps.read"], "switches and launcher choices need them");
        let updated: serde_json::Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(updated["version"], LIBRARY_INDEX_VERSION);
        assert_eq!(updated["entries"][0]["manifest"]["tags"], serde_json::json!(["action", "retro"]));

        let _ = fs::remove_dir_all(&dir);
    }

    fn make_archive_with_sums(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut all = files.to_vec();
        let sums: String = all
            .iter()
            .filter(|(n, _, _)| !n.ends_with('/'))
            .map(|(n, d, _)| format!("{}  {n}\n", sum(d)))
            .collect();
        all.push((CHECKSUMS, sums.as_bytes(), 0o100644));
        zip(&all)
    }

    fn make_gzla(dir: &Path, file_name: &str, id: &str, name: &str, mount: Option<&str>, extra: &[(&str, &[u8], u32)]) -> (PathBuf, Vec<u8>) {
        let mut meta = serde_json::json!({ "schema": 1, "id": id, "name": name });
        if let Some(m) = mount {
            meta["mount"] = m.into();
        }
        let meta_bytes = meta.to_string().into_bytes();
        let mut files: Vec<(&str, &[u8], u32)> = vec![(ASSET_META, &meta_bytes, 0o100644)];
        files.extend_from_slice(extra);
        let bytes = make_archive_with_sums(&files);
        let path = dir.join(file_name);
        fs::write(&path, &bytes).unwrap();
        (path, bytes)
    }

    #[test]
    fn schema4_manifest_validation_rules() {
        let target = device_target();
        let hash = "a".repeat(64);
        let parse_with = |kind: &str, assets: serde_json::Value| {
            let m = serde_json::json!({
                "schema": 4, "kind": kind, "id": "dev.example.split", "name": "Split",
                "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
                "entry": "bin/app", "assets": assets
            })
            .to_string();
            Manifest::parse(&m)
        };

        // Valid app and service with 1-char name, `.`, `_`, `-`, empty/omitted mount, nested mounts.
        let ok = parse_with(
            "app",
            serde_json::json!([
                { "name": "a", "mount": "", "size": 10, "sha256": hash },
                { "name": "pack.v1_2-hd", "size": 20, "sha256": hash },
                { "name": "common", "mount": "assets", "size": 30, "sha256": hash },
                { "name": "hd", "mount": "assets/hd", "size": 40, "sha256": hash }
            ]),
        )
        .unwrap();
        assert_eq!(ok.schema(), 4);
        assert_eq!(ok.assets.len(), 4);
        assert_eq!(ok.assets[1].mount, "");
        assert!(parse_with("service", serde_json::json!([{ "name": "models", "mount": "models", "size": 10, "sha256": hash }])).is_ok());

        // Reject runtime with schema 4, empty assets, >8 assets, duplicate names, invalid names/mounts/size/sha256.
        assert!(parse_with("runtime", serde_json::json!([{ "name": "c", "mount": "a", "size": 10, "sha256": hash }])).is_err());
        assert!(parse_with("app", serde_json::json!([])).unwrap_err().contains("non-empty assets"));
        let nine: Vec<_> = (0..9).map(|i| serde_json::json!({ "name": format!("p{i}"), "mount": format!("m{i}"), "size": 10, "sha256": hash })).collect();
        assert!(parse_with("app", serde_json::Value::Array(nine)).unwrap_err().contains("at most 8"));
        assert!(parse_with("app", serde_json::json!([
            { "name": "dup", "mount": "a", "size": 10, "sha256": hash },
            { "name": "dup", "mount": "b", "size": 10, "sha256": hash }
        ])).unwrap_err().contains("twice"));

        for bad_name in ["", "Upper", "-dash", ".dot", "_under", "a..b", &"a".repeat(33)] {
            assert!(
                parse_with("app", serde_json::json!([{ "name": bad_name, "mount": "a", "size": 10, "sha256": hash }])).is_err(),
                "bad name {bad_name:?} should fail"
            );
        }
        for bad_mount in ["/abs", "trail/", "../up", "a/../b", ".gizlet", ".gizlet/assets", ".GIZLET/x", "a\\b", "a:b", "a\nb"] {
            assert!(
                parse_with("app", serde_json::json!([{ "name": "ok", "mount": bad_mount, "size": 10, "sha256": hash }])).is_err(),
                "bad mount {bad_mount:?} should fail"
            );
        }
        assert!(parse_with("app", serde_json::json!([{ "name": "ok", "mount": "a", "size": 0, "sha256": hash }])).is_err());
        assert!(parse_with("app", serde_json::json!([{ "name": "ok", "mount": "a", "size": MAX_ASSET_PACK_BYTES + 1, "sha256": hash }])).is_err());
        assert!(parse_with("app", serde_json::json!([{ "name": "ok", "mount": "a", "size": 10, "sha256": "A".repeat(64) }])).is_err());

        // Schema < 4 with non-empty assets is rejected.
        let s3_with_assets = serde_json::json!({
            "schema": 3, "kind": "app", "id": "dev.example.s3", "name": "S3",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "entry": "bin/app", "assets": [{ "name": "common", "mount": "assets", "size": 10, "sha256": hash }]
        })
        .to_string();
        assert!(Manifest::parse(&s3_with_assets).unwrap_err().contains("schema 4"));
    }

    #[test]
    fn schema4_gzla_validation_collisions_and_runner_entry() {
        let dir = temp("schema4-validation");
        let (lib, _units) = crate::services::tests::library(&dir);
        let target = device_target();
        let id = "dev.example.split";

        let make_s4_gzl = |fname: &str, kind: &str, runner: Option<&str>, entry: &str, settings: Option<&str>, extra_files: &[(&str, &[u8], u32)], assets: &[(&str, &str, &[u8])]| -> PathBuf {
            let mut m = serde_json::json!({
                "schema": 4, "kind": kind, "id": id, "name": "Split",
                "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
                "entry": entry,
                "assets": assets.iter().map(|(n, mnt, b)| serde_json::json!({
                    "name": n, "mount": mnt, "size": b.len(), "sha256": sum(b)
                })).collect::<Vec<_>>()
            });
            if let Some(r) = runner {
                m["runner"] = r.into();
            }
            if let Some(s) = settings {
                m["settings"] = s.into();
            }
            let mb = m.to_string().into_bytes();
            let mut files: Vec<(&str, &[u8], u32)> = vec![(MANIFEST, &mb, 0o100644)];
            files.extend_from_slice(extra_files);
            let p = dir.join(fname);
            fs::write(&p, make_archive_with_sums(&files)).unwrap();
            p
        };

        let make_input = |name: &str, mount: &str, path: &Path, bytes: &[u8]| AssetInput {
            name: name.into(),
            mount: mount.into(),
            size: bytes.len() as u64,
            sha256: sum(bytes),
            source: AssetSource::File(path.to_path_buf()),
        };

        // 1. Forbidden fields (`version`, `target`, `tier`), wrong schema, unexpected fields, manifest.json, .gizlet/ in .gzla.
        for (tag, bad_meta) in [
            ("version", serde_json::json!({"schema": 1, "id": id, "name": "common", "mount": "assets", "version": "1.0.0"})),
            ("target", serde_json::json!({"schema": 1, "id": id, "name": "common", "mount": "assets", "target": target})),
            ("tier", serde_json::json!({"schema": 1, "id": id, "name": "common", "mount": "assets", "tier": "lite"})),
            ("schema2", serde_json::json!({"schema": 2, "id": id, "name": "common", "mount": "assets"})),
            ("extra", serde_json::json!({"schema": 1, "id": id, "name": "common", "mount": "assets", "foo": 1})),
            ("wrongid", serde_json::json!({"schema": 1, "id": "dev.example.other", "name": "common", "mount": "assets"})),
        ] {
            let mb = bad_meta.to_string().into_bytes();
            let bytes = make_archive_with_sums(&[(ASSET_META, &mb, 0o100644), ("a.bin", b"1", 0o100644)]);
            let p = dir.join(format!("bad-{tag}.gzla"));
            fs::write(&p, &bytes).unwrap();
            let gzl = make_s4_gzl("ok.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755)], &[("common", "assets", &bytes)]);
            let err = lib.install_with_assets(&gzl, &[make_input("common", "assets", &p, &bytes)]).unwrap_err();
            assert!(matches!(err, InstallError::Message(_)), "{tag}: {err}");
        }

        // .gzla containing manifest.json or .gizlet/ is rejected.
        let (bad_mf_p, bad_mf_b) = make_gzla(&dir, "has-mf.gzla", id, "common", Some("assets"), &[("sub/manifest.json", b"{}", 0o100644)]);
        let gzl = make_s4_gzl("mf.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755)], &[("common", "assets", &bad_mf_b)]);
        assert!(lib.install_with_assets(&gzl, &[make_input("common", "assets", &bad_mf_p, &bad_mf_b)]).unwrap_err().to_string().contains("manifest.json"));

        let (bad_gz_p, bad_gz_b) = make_gzla(&dir, "has-giz.gzla", id, "common", Some(""), &[(".gizlet/x", b"1", 0o100644)]);
        let gzl = make_s4_gzl("gz.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755)], &[("common", "", &bad_gz_b)]);
        assert!(lib.install_with_assets(&gzl, &[make_input("common", "", &bad_gz_p, &bad_gz_b)]).unwrap_err().to_string().contains(".gizlet"));

        // 2. Cross-pack path collisions (exact, case-insensitive, file-vs-dir ancestor).
        let (p1, b1) = make_gzla(&dir, "c1.gzla", id, "common", Some("assets"), &[("foo.txt", b"1", 0o100644)]);
        let gzl_coll = make_s4_gzl("coll.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755), ("assets/FOO.TXT", b"2", 0o100644)], &[("common", "assets", &b1)]);
        assert!(lib.install_with_assets(&gzl_coll, &[make_input("common", "assets", &p1, &b1)]).unwrap_err().to_string().contains("collides"));

        let gzl_anc = make_s4_gzl("anc.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755), ("assets", b"a-file", 0o100644)], &[("common", "assets", &b1)]);
        assert!(lib.install_with_assets(&gzl_anc, &[make_input("common", "assets", &p1, &b1)]).unwrap_err().to_string().contains("collides"));

        let (p2, b2) = make_gzla(&dir, "c2.gzla", id, "hd", Some("assets/hd"), &[("same.bin", b"1", 0o100644)]);
        let (p3, b3) = make_gzla(&dir, "c3.gzla", id, "common", Some("assets"), &[("hd/same.bin", b"2", 0o100644)]);
        let gzl_2pack = make_s4_gzl("twopack.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755)], &[("common", "assets", &b3), ("hd", "assets/hd", &b2)]);
        assert!(lib.install_with_assets(&gzl_2pack, &[make_input("common", "assets", &p3, &b3), make_input("hd", "assets/hd", &p2, &b2)]).unwrap_err().to_string().contains("collides"));

        // 3. Native app entry MUST live in `.gzl`, NOT in `.gzla`; runner app entry MAY live in `.gzla`!
        let (rom_p, rom_b) = make_gzla(&dir, "rom.gzla", id, "common", Some("data"), &[("game.rom", b"ROMDATA", 0o100644)]);
        let gzl_native_missing = make_s4_gzl("native-missing.gzl", "app", None, "data/game.rom", None, &[], &[("common", "data", &rom_b)]);
        assert!(lib.install_with_assets(&gzl_native_missing, &[make_input("common", "data", &rom_p, &rom_b)]).unwrap_err().to_string().contains("no entry file"));

        let gzl_runner_ok = make_s4_gzl("runner-ok.gzl", "app", Some("io.gizlet.runner"), "data/game.rom", None, &[], &[("common", "data", &rom_b)]);
        let installed = lib.install_with_assets(&gzl_runner_ok, &[make_input("common", "data", &rom_p, &rom_b)]).unwrap();
        assert_eq!(fs::read(installed.dir.join("data/game.rom")).unwrap(), b"ROMDATA");
        lib.remove(id).unwrap();

        // 4. Two packs both mounted at `""` (omitted mount in asset.json) with disjoint paths succeed!
        let (root1_p, root1_b) = make_gzla(&dir, "r1.gzla", id, "base", None, &[("a/one.txt", b"1", 0o100644)]);
        let (root2_p, root2_b) = make_gzla(&dir, "r2.gzla", id, "extra", Some(""), &[("a/two.txt", b"2", 0o100644)]);
        let gzl_roots = make_s4_gzl("roots.gzl", "app", None, "bin/app", None, &[("bin/app", b"#!/bin/sh\n", 0o100755)], &[("base", "", &root1_b), ("extra", "", &root2_b)]);
        let installed = lib.install_with_assets(&gzl_roots, &[make_input("base", "", &root1_p, &root1_b), make_input("extra", "", &root2_p, &root2_b)]).unwrap();
        assert_eq!(fs::read(installed.dir.join("a/one.txt")).unwrap(), b"1");
        assert_eq!(fs::read(installed.dir.join("a/two.txt")).unwrap(), b"2");
        lib.remove(id).unwrap();

        // 5. Service settings MUST live in `.gzl`, not `.gzla`; valid Schema 4 service installs cleanly.
        let (svc_p, svc_b) = make_gzla(&dir, "svc.gzla", id, "models", Some("models"), &[("model.bin", b"M", 0o100644), ("cfg", b"#!/bin/sh\n", 0o100755)]);
        let svc_bad = make_s4_gzl("svc-bad.gzl", "service", None, "bin/svc", Some("models/cfg"), &[("bin/svc", b"#!/bin/sh\n", 0o100755)], &[("models", "models", &svc_b)]);
        assert!(lib.install_with_assets(&svc_bad, &[make_input("models", "models", &svc_p, &svc_b)]).is_err());

        let svc_ok = make_s4_gzl("svc-ok.gzl", "service", None, "bin/svc", Some("bin/svc"), &[("bin/svc", b"#!/bin/sh\n", 0o100755)], &[("models", "models", &svc_b)]);
        let installed_svc = lib.install_with_assets(&svc_ok, &[make_input("models", "models", &svc_p, &svc_b)]).unwrap();
        assert_eq!(installed_svc.manifest.kind(), Kind::Service);
        assert_eq!(fs::read(installed_svc.dir.join("models/model.bin")).unwrap(), b"M");
        lib.remove(id).unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn schema4_hard_link_reuse_and_tamper_detection() {
        use std::os::unix::fs::MetadataExt;
        let dir = temp("schema4-reuse");
        let lib = Library::new(dir.join("prefix"));
        let target = device_target();
        let id = "dev.example.reuse";

        let (common_p, common_b) = make_gzla(&dir, "common.gzla", id, "common", Some("assets"), &[("pak.bin", b"PACKDATA", 0o100644)]);
        let (hd_p, hd_b) = make_gzla(&dir, "hd.gzla", id, "hd", Some("assets/hd"), &[("tex.bin", b"HDTEX", 0o100644)]);

        let build_gzl = |fname: &str, ver: &str, extra: &[(&str, &[u8], u32)]| -> PathBuf {
            let m = serde_json::json!({
                "schema": 4, "kind": "app", "id": id, "name": "Reuse",
                "version": ver, "runtime": 1, "target": target, "tier": "lite",
                "entry": "bin/app",
                "assets": [
                    { "name": "common", "mount": "assets", "size": common_b.len(), "sha256": sum(&common_b) },
                    { "name": "hd", "mount": "assets/hd", "size": hd_b.len(), "sha256": sum(&hd_b) }
                ]
            })
            .to_string()
            .into_bytes();
            let mut files: Vec<(&str, &[u8], u32)> = vec![(MANIFEST, &m, 0o100644), ("bin/app", b"#!/bin/sh\n", 0o100755)];
            files.extend_from_slice(extra);
            let p = dir.join(fname);
            fs::write(&p, make_archive_with_sums(&files)).unwrap();
            p
        };

        let v1_gzl = build_gzl("v1.gzl", "1.0.0", &[]);
        let v1 = lib
            .install_with_assets(
                &v1_gzl,
                &[
                    AssetInput { name: "common".into(), mount: "assets".into(), size: common_b.len() as u64, sha256: sum(&common_b), source: AssetSource::File(common_p.clone()) },
                    AssetInput { name: "hd".into(), mount: "assets/hd".into(), size: hd_b.len() as u64, sha256: sum(&hd_b), source: AssetSource::File(hd_p.clone()) },
                ],
            )
            .unwrap();
        let pak_ino = fs::metadata(v1.dir.join("assets/pak.bin")).unwrap().ino();
        let tex_ino = fs::metadata(v1.dir.join("assets/hd/tex.bin")).unwrap().ino();
        assert!(!v1.dir.join("assets/asset.json").exists());
        assert!(!v1.dir.join("assets/CHECKSUMS").exists());
        assert!(v1.dir.join(".gizlet/assets/common.CHECKSUMS").is_file());
        assert!(v1.dir.join(".gizlet/assets/hd.CHECKSUMS").is_file());

        // Code-only update reusing both assets via hard links preserves exact inodes and nlink == 1.
        let v2_gzl = build_gzl("v2.gzl", "1.1.0", &[]);
        let reuse_inputs = vec![
            AssetInput { name: "common".into(), mount: "assets".into(), size: common_b.len() as u64, sha256: sum(&common_b), source: AssetSource::Reuse },
            AssetInput { name: "hd".into(), mount: "assets/hd".into(), size: hd_b.len() as u64, sha256: sum(&hd_b), source: AssetSource::Reuse },
        ];
        let v2 = lib.install_with_assets(&v2_gzl, &reuse_inputs).unwrap();
        assert_eq!(v2.manifest.version, "1.1.0");
        let pak_meta = fs::metadata(v2.dir.join("assets/pak.bin")).unwrap();
        let tex_meta = fs::metadata(v2.dir.join("assets/hd/tex.bin")).unwrap();
        assert_eq!(pak_meta.ino(), pak_ino, "common asset must be hard-linked");
        assert_eq!(tex_meta.ino(), tex_ino, "hd asset must be hard-linked");
        assert_eq!(pak_meta.nlink(), 1, "old backup removed so nlink returns to 1");
        assert_eq!(tex_meta.nlink(), 1);

        // Collision between new code `.gzl` and reused asset returns Message (not ReuseInvalid) and keeps v2 intact.
        let v3_coll = build_gzl("v3-coll.gzl", "1.2.0", &[("assets/pak.bin", b"CLASH", 0o100644)]);
        let err = lib.install_with_assets(&v3_coll, &reuse_inputs).unwrap_err();
        assert!(matches!(err, InstallError::Message(ref s) if s.contains("collides")), "{err:?}");
        assert_eq!(lib.get(id).unwrap().manifest.version, "1.1.0");

        // Tamper hd/tex.bin: hd fails reuse with ReuseInvalid, while common STILL passes can_reuse_asset!
        fs::write(v2.dir.join("assets/hd/tex.bin"), b"TAMPERED").unwrap();
        assert!(lib.can_reuse_asset(id, Kind::App, "common", "assets", common_b.len() as u64, &sum(&common_b)));
        assert!(!lib.can_reuse_asset(id, Kind::App, "hd", "assets/hd", hd_b.len() as u64, &sum(&hd_b)));
        let err = lib.install_with_assets(&v2_gzl, &reuse_inputs).unwrap_err();
        assert!(matches!(err, InstallError::ReuseInvalid { ref name, .. } if name == "hd"), "{err:?}");

        // Extra unexpected file under `assets/` invalidates reuse of `common`.
        fs::write(v2.dir.join("assets/rogue.txt"), b"extra").unwrap();
        assert!(!lib.can_reuse_asset(id, Kind::App, "common", "assets", common_b.len() as u64, &sum(&common_b)));
        fs::remove_file(v2.dir.join("assets/rogue.txt")).unwrap();
        assert!(lib.can_reuse_asset(id, Kind::App, "common", "assets", common_b.len() as u64, &sum(&common_b)));

        // Missing `.gizlet/assets/common.CHECKSUMS` invalidates reuse.
        fs::remove_file(v2.dir.join(".gizlet/assets/common.CHECKSUMS")).unwrap();
        assert!(!lib.can_reuse_asset(id, Kind::App, "common", "assets", common_b.len() as u64, &sum(&common_b)));

        // Replacing an installed asset file with a symlink invalidates reuse.
        lib.install_with_assets(
            &v1_gzl,
            &[
                AssetInput { name: "common".into(), mount: "assets".into(), size: common_b.len() as u64, sha256: sum(&common_b), source: AssetSource::File(common_p.clone()) },
                AssetInput { name: "hd".into(), mount: "assets/hd".into(), size: hd_b.len() as u64, sha256: sum(&hd_b), source: AssetSource::File(hd_p.clone()) },
            ],
        )
        .unwrap();
        let target_copy = dir.join("outside.bin");
        fs::write(&target_copy, b"PACKDATA").unwrap();
        let pak_path = lib.apps_dir().join(id).join("assets/pak.bin");
        fs::remove_file(&pak_path).unwrap();
        std::os::unix::fs::symlink(&target_copy, &pak_path).unwrap();
        assert!(!lib.can_reuse_asset(id, Kind::App, "common", "assets", common_b.len() as u64, &sum(&common_b)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema4_rejects_bad_gzla_checksums_and_combined_limits() {
        let dir = temp("schema4-limits");
        let lib = Library::new(dir.join("prefix"));
        let target = device_target();
        let id = "dev.example.limits";

        let make_s4 = |fname: &str, extra: &[(&str, &[u8], u32)], asset_bytes: &[u8]| -> (PathBuf, AssetInput) {
            let m = serde_json::json!({
                "schema": 4, "kind": "app", "id": id, "name": "Limits",
                "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
                "entry": "bin/app",
                "assets": [{ "name": "common", "mount": "assets", "size": asset_bytes.len(), "sha256": sum(asset_bytes) }]
            })
            .to_string()
            .into_bytes();
            let mut files: Vec<(&str, &[u8], u32)> = vec![(MANIFEST, &m, 0o100644), ("bin/app", b"#!/bin/sh\n", 0o100755)];
            files.extend_from_slice(extra);
            let gzl_path = dir.join(format!("{fname}.gzl"));
            fs::write(&gzl_path, make_archive_with_sums(&files)).unwrap();
            let gzla_path = dir.join(format!("{fname}.gzla"));
            fs::write(&gzla_path, asset_bytes).unwrap();
            (
                gzl_path,
                AssetInput {
                    name: "common".into(),
                    mount: "assets".into(),
                    size: asset_bytes.len() as u64,
                    sha256: sum(asset_bytes),
                    source: AssetSource::File(gzla_path),
                },
            )
        };

        let meta = serde_json::json!({ "schema": 1, "id": id, "name": "common", "mount": "assets" }).to_string().into_bytes();

        // Missing file from CHECKSUMS.
        let sums_missing = format!("{}  asset.json\n", sum(&meta));
        let gzla_missing = zip(&[(ASSET_META, &meta, 0o100644), ("a.bin", b"1", 0o100644), (CHECKSUMS, sums_missing.as_bytes(), 0o100644)]);
        let (p, inp) = make_s4("missing-sum", &[], &gzla_missing);
        assert!(lib.install_with_assets(&p, &[inp]).unwrap_err().to_string().contains("not listed"));

        // Extra entry in CHECKSUMS.
        let sums_extra = format!("{}  asset.json\n{}  ghost.bin\n", sum(&meta), sum(b"1"));
        let gzla_extra = zip(&[(ASSET_META, &meta, 0o100644), (CHECKSUMS, sums_extra.as_bytes(), 0o100644)]);
        let (p, inp) = make_s4("extra-sum", &[], &gzla_extra);
        assert!(lib.install_with_assets(&p, &[inp]).unwrap_err().to_string().contains("missing"));

        // Tampered asset.json checksum.
        let sums_bad = format!("{}  asset.json\n", "0".repeat(64));
        let gzla_bad = zip(&[(ASSET_META, &meta, 0o100644), (CHECKSUMS, sums_bad.as_bytes(), 0o100644)]);
        let (p, inp) = make_s4("bad-meta-sum", &[], &gzla_bad);
        assert!(lib.install_with_assets(&p, &[inp]).unwrap_err().to_string().contains("checksum"));

        // Combined unpacked size > 4 GiB rejected before extraction (two 2.5 GiB declared central-dir entries).
        let mut fake_huge = zip(&[
            (ASSET_META, &meta, 0o100644),
            ("big1.bin", b"x", 0o100644),
            ("big2.bin", b"x", 0o100644),
            (CHECKSUMS, sums_missing.as_bytes(), 0o100644),
        ]);
        // Patch the two central directory uncompressed sizes for big1.bin and big2.bin to 2.5 GiB each (sum > 4 GiB).
        let huge_size = (2_500_000_000u32).to_le_bytes();
        let mut patched = 0;
        let mut i = 0;
        while i + 46 <= fake_huge.len() {
            if fake_huge[i..i + 4] == 0x0201_4b50u32.to_le_bytes() {
                let nlen = u16::from_le_bytes([fake_huge[i + 28], fake_huge[i + 29]]) as usize;
                let name = std::str::from_utf8(&fake_huge[i + 46..i + 46 + nlen]).unwrap_or("");
                if name == "big1.bin" || name == "big2.bin" {
                    fake_huge[i + 24..i + 28].copy_from_slice(&huge_size);
                    patched += 1;
                }
            }
            i += 1;
        }
        assert_eq!(patched, 2);
        let (p, inp) = make_s4("huge-unpacked", &[], &fake_huge);
        assert!(lib.install_with_assets(&p, &[inp]).unwrap_err().to_string().contains("4 GiB"));

        // Combined entries > 20,000 rejected before extraction.
        let mut names_storage: Vec<String> = (0..19_998).map(|i| format!("f/{i}")).collect();
        let mut gzla_files: Vec<(&str, &[u8], u32)> = vec![(ASSET_META, &meta, 0o100644)];
        for n in &names_storage {
            gzla_files.push((n.as_str(), b"", 0o100644));
        }
        let gzla_many = make_archive_with_sums(&gzla_files);
        names_storage.clear();
        let (p, inp) = make_s4("too-many", &[], &gzla_many);
        assert!(lib.install_with_assets(&p, &[inp]).unwrap_err().to_string().contains("20000"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema4_asset_provided_payload_and_rootfs() {
        let dir = temp("s4-fs-images");
        let lib = Library::new(dir.join("prefix"));
        let target = device_target();

        // 1. Runner app whose SquashFS `payload` lives in a root-mounted `.gzla` (`mount: ""`).
        let payload_id = "dev.example.asset-payload";
        let (payload_gzla, payload_bytes) = make_gzla(
            &dir,
            &asset_file(payload_id, "data"),
            payload_id,
            "data",
            None,
            &[("game.sqfs", b"hsqs-fake-payload-v1", 0o100644)],
        );
        let make_payload_gzl = |ver: &str, file_name: &str| {
            let m = serde_json::json!({
                "schema": 4, "kind": "app", "id": payload_id, "name": "Payload App",
                "version": ver, "runtime": 1, "target": target, "tier": "lite",
                "runner": "github.com/gizlet/love", "payload": "game.sqfs", "entry": "main.lua",
                "assets": [{ "name": "data", "mount": "", "size": payload_bytes.len(), "sha256": sum(&payload_bytes) }]
            })
            .to_string();
            let path = dir.join(file_name);
            fs::write(&path, make_archive_with_sums(&[(MANIFEST, m.as_bytes(), 0o100644)])).unwrap();
            path
        };
        let gzl_v1 = make_payload_gzl("1.0.0", "payload-v1.gzl");
        let app_v1 = lib
            .install_with_assets(
                &gzl_v1,
                &[AssetInput {
                    name: "data".into(),
                    mount: "".into(),
                    size: payload_bytes.len() as u64,
                    sha256: sum(&payload_bytes),
                    source: AssetSource::File(payload_gzla.clone()),
                }],
            )
            .unwrap();
        assert_eq!(fs::read(app_v1.dir.join("game.sqfs")).unwrap(), b"hsqs-fake-payload-v1");

        // Code-only update reusing the asset-provided payload succeeds too.
        let gzl_v2 = make_payload_gzl("1.1.0", "payload-v2.gzl");
        let app_v2 = lib
            .install_with_assets(
                &gzl_v2,
                &[AssetInput {
                    name: "data".into(),
                    mount: "".into(),
                    size: payload_bytes.len() as u64,
                    sha256: sum(&payload_bytes),
                    source: AssetSource::Reuse,
                }],
            )
            .unwrap();
        assert_eq!(app_v2.manifest.version, "1.1.0");
        assert_eq!(fs::read(app_v2.dir.join("game.sqfs")).unwrap(), b"hsqs-fake-payload-v1");

        // 2. App whose `rootfs` image lives in a mounted `.gzla`.
        let rootfs_id = "dev.example.asset-rootfs";
        let (rootfs_gzla, rootfs_bytes) = make_gzla(
            &dir,
            &asset_file(rootfs_id, "img"),
            rootfs_id,
            "img",
            Some("images"),
            &[("root.sqfs", b"hsqs-fake-rootfs", 0o100644)],
        );
        let rootfs_manifest = serde_json::json!({
            "schema": 4, "kind": "app", "id": rootfs_id, "name": "Rootfs App",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "entry": "bin/app", "rootfs": "images/root.sqfs",
            "assets": [{ "name": "img", "mount": "images", "size": rootfs_bytes.len(), "sha256": sum(&rootfs_bytes) }]
        })
        .to_string();
        let rootfs_gzl = dir.join("rootfs-v1.gzl");
        fs::write(
            &rootfs_gzl,
            make_archive_with_sums(&[(MANIFEST, rootfs_manifest.as_bytes(), 0o100644), ("bin/app", b"#!/bin/sh\n", 0o100755)]),
        )
        .unwrap();
        let rootfs_app = lib
            .install_with_assets(
                &rootfs_gzl,
                &[AssetInput {
                    name: "img".into(),
                    mount: "images".into(),
                    size: rootfs_bytes.len() as u64,
                    sha256: sum(&rootfs_bytes),
                    source: AssetSource::File(rootfs_gzla),
                }],
            )
            .unwrap();
        assert_eq!(fs::read(rootfs_app.dir.join("images/root.sqfs")).unwrap(), b"hsqs-fake-rootfs");

        // 3. Declared `payload` missing from both `.gzl` and `.gzla` is still rejected.
        let missing_manifest = serde_json::json!({
            "schema": 4, "kind": "app", "id": payload_id, "name": "Payload App",
            "version": "1.2.0", "runtime": 1, "target": target, "tier": "lite",
            "runner": "github.com/gizlet/love", "payload": "missing.sqfs", "entry": "main.lua",
            "assets": [{ "name": "data", "mount": "", "size": payload_bytes.len(), "sha256": sum(&payload_bytes) }]
        })
        .to_string();
        let missing_gzl = dir.join("payload-missing.gzl");
        fs::write(&missing_gzl, make_archive_with_sums(&[(MANIFEST, missing_manifest.as_bytes(), 0o100644)])).unwrap();
        let err = lib
            .install_with_assets(
                &missing_gzl,
                &[AssetInput {
                    name: "data".into(),
                    mount: "".into(),
                    size: payload_bytes.len() as u64,
                    sha256: sum(&payload_bytes),
                    source: AssetSource::File(payload_gzla),
                }],
            )
            .unwrap_err();
        assert!(err.to_string().contains("missing.sqfs"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema4_reuse_preserves_empty_dirs_and_matches_fresh_install() {
        let dir = temp("s4-empty-dirs");
        let lib_reuse = Library::new(dir.join("reuse"));
        let lib_fresh = Library::new(dir.join("fresh"));
        let target = device_target();
        let id = "dev.example.empty-dirs";

        let (gzla_path, gzla_bytes) = make_gzla(
            &dir,
            &asset_file(id, "common"),
            id,
            "common",
            Some("assets"),
            &[
                ("plugins/", b"", 0o040755),
                ("plugins/optional/", b"", 0o040755),
                ("empty_root/", b"", 0o040755),
                ("data/core.bin", b"core-asset-bytes", 0o100644),
            ],
        );

        let make_gzl = |ver: &str, file_name: &str, extra: &[(&str, &[u8], u32)]| {
            let m = serde_json::json!({
                "schema": 4, "kind": "app", "id": id, "name": "Empty Dirs",
                "version": ver, "runtime": 1, "target": target, "tier": "lite",
                "entry": "bin/app",
                "assets": [{ "name": "common", "mount": "assets", "size": gzla_bytes.len(), "sha256": sum(&gzla_bytes) }]
            })
            .to_string();
            let script = format!("#!/bin/sh\necho {ver}\n");
            let mut files = vec![
                (MANIFEST, m.as_bytes(), 0o100644),
                ("bin/app", script.as_bytes(), 0o100755),
            ];
            files.extend_from_slice(extra);
            let path = dir.join(file_name);
            fs::write(&path, make_archive_with_sums(&files)).unwrap();
            path
        };

        let gzl_v1 = make_gzl("1.0.0", "v1.gzl", &[]);
        let gzl_v2 = make_gzl("2.0.0", "v2.gzl", &[]);

        let fresh_asset = AssetInput {
            name: "common".into(),
            mount: "assets".into(),
            size: gzla_bytes.len() as u64,
            sha256: sum(&gzla_bytes),
            source: AssetSource::File(gzla_path.clone()),
        };
        let reuse_asset = AssetInput {
            name: "common".into(),
            mount: "assets".into(),
            size: gzla_bytes.len() as u64,
            sha256: sum(&gzla_bytes),
            source: AssetSource::Reuse,
        };

        // Install v1 fresh in `lib_reuse`, then update to v2 via Reuse.
        lib_reuse.install_with_assets(&gzl_v1, std::slice::from_ref(&fresh_asset)).unwrap();
        let reused_v2 = lib_reuse.install_with_assets(&gzl_v2, std::slice::from_ref(&reuse_asset)).unwrap();

        // Install v2 completely fresh in `lib_fresh`.
        let fresh_v2 = lib_fresh.install_with_assets(&gzl_v2, std::slice::from_ref(&fresh_asset)).unwrap();

        fn snapshot_tree(root: &Path, cur: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
            for entry in fs::read_dir(cur).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.file_type().is_dir() {
                    out.insert(rel, None);
                    snapshot_tree(root, &path, out);
                } else {
                    out.insert(rel, Some(fs::read(&path).unwrap()));
                }
            }
        }
        let mut snap_reuse = BTreeMap::new();
        let mut snap_fresh = BTreeMap::new();
        snapshot_tree(&reused_v2.dir, &reused_v2.dir, &mut snap_reuse);
        snapshot_tree(&fresh_v2.dir, &fresh_v2.dir, &mut snap_fresh);
        assert_eq!(snap_reuse, snap_fresh, "reused install tree must match fresh install identically");
        assert!(reused_v2.dir.join("assets/plugins/optional").is_dir());
        assert!(reused_v2.dir.join("assets/empty_root").is_dir());

        // Collision check during reuse: a code update placing a regular file at a preserved empty dir fails.
        let gzl_collide = make_gzl("3.0.0", "v3-collide.gzl", &[("assets/plugins/optional", b"clash", 0o100644)]);
        let err = lib_reuse.install_with_assets(&gzl_collide, std::slice::from_ref(&reuse_asset)).unwrap_err();
        assert!(matches!(err, InstallError::Message(_)), "expected collision Message error, got {err:?}");
        assert!(err.to_string().contains("collides"), "unexpected error: {err}");

        // Deleting an empty dir on disk invalidates reuse (triggers fallback re-download in Store).
        fs::remove_dir(reused_v2.dir.join("assets/plugins/optional")).unwrap();
        assert!(!lib_reuse.can_reuse_asset(id, Kind::App, "common", "assets", gzla_bytes.len() as u64, &sum(&gzla_bytes)));
        let err = lib_reuse.install_with_assets(&gzl_v2, std::slice::from_ref(&reuse_asset)).unwrap_err();
        assert!(matches!(err, InstallError::ReuseInvalid { ref name, .. } if name == "common"), "expected ReuseInvalid, got {err:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_orders_by_max_of_last_played_and_install_time() {
        use std::time::Duration;

        let dir = temp("scan-activity-order");
        let lib = Library::new(dir.join("prefix"));
        let make_app = |id: &str| {
            serde_json::json!({
                "schema": 1,
                "id": id,
                "name": id,
                "version": "1.0.0",
                "runtime": 1,
                "target": device_target(),
                "tier": device_tier(),
                "entry": "bin/run",
            })
            .to_string()
        };
        let a = lib
            .install(&package(&dir, &make_app("dev.example.a"), &[("bin/run", b"#!/bin/sh\n", 0o100755)]))
            .unwrap();
        let b = lib
            .install(&package(&dir, &make_app("dev.example.b"), &[("bin/run", b"#!/bin/sh\n", 0o100755)]))
            .unwrap();
        let c = lib
            .install(&package(&dir, &make_app("dev.example.c"), &[("bin/run", b"#!/bin/sh\n", 0o100755)]))
            .unwrap();
        let set_mtime = |p: &Path, secs: u64, nanos: u32| {
            let t = SystemTime::UNIX_EPOCH + Duration::new(secs, nanos);
            fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(t).unwrap();
        };

        // Set explicit install timestamps: A = 1000, B = 2000, C = 3000.
        set_mtime(&a.dir.join(MANIFEST), 1_000, 0);
        set_mtime(&b.dir.join(MANIFEST), 2_000, 0);
        set_mtime(&c.dir.join(MANIFEST), 3_000, 0);

        // A was played at 2500 (older than C's install at 3000, newer than B's install at 2000).
        let mut played = BTreeMap::new();
        played.insert("dev.example.a".to_string(), 2_500);
        lib.write_played(&played).unwrap();

        let ids: Vec<String> = lib.scan().into_iter().map(|app| app.id().to_owned()).collect();
        assert_eq!(ids, ["dev.example.c", "dev.example.a", "dev.example.b"]);

        // Playing A at 4000 moves A ahead of newly installed C.
        played.insert("dev.example.a".to_string(), 4_000);
        lib.write_played(&played).unwrap();
        let ids: Vec<String> = lib.scan().into_iter().map(|app| app.id().to_owned()).collect();
        assert_eq!(ids, ["dev.example.a", "dev.example.c", "dev.example.b"]);

        // Same-second tie-break: A and B installed in the same second (B later sub-second),
        // playing A in that same second still puts A ahead of unplayed B.
        set_mtime(&a.dir.join(MANIFEST), 5_000, 100_000_000);
        set_mtime(&b.dir.join(MANIFEST), 5_000, 200_000_000);
        set_mtime(&c.dir.join(MANIFEST), 1_000, 0);
        played.clear();
        played.insert("dev.example.a".to_string(), 5_000);
        lib.write_played(&played).unwrap();
        let ids: Vec<String> = lib.scan().into_iter().map(|app| app.id().to_owned()).collect();
        assert_eq!(ids, ["dev.example.a", "dev.example.b", "dev.example.c"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn unprivileged_app_command_gets_private_home_inside_saves_and_refuses_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("app-home");
        let lib = Library::new(dir.clone());
        let app_dir = lib.apps_dir().join("dev.example.homeapp");
        fs::create_dir_all(app_dir.join("bin")).unwrap();
        fs::write(app_dir.join("bin/run"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(app_dir.join("bin/run"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            app_dir.join(MANIFEST),
            serde_json::json!({
                "schema": 1, "id": "dev.example.homeapp", "name": "HomeApp",
                "version": "1.0.0", "runtime": 1, "target": device_target(),
                "tier": "lite", "entry": "bin/run"
            })
            .to_string(),
        )
        .unwrap();
        let app = lib.get("dev.example.homeapp").unwrap();
        let creds = gizlet_base::users::Credentials::app(20111);
        let cmd = command(&lib, &app, "en", false, &[], Some(&creds)).unwrap();
        let expected_home = lib.saves("dev.example.homeapp").join(".home");
        assert!(expected_home.is_dir());
        assert_eq!(fs::metadata(&expected_home).unwrap().permissions().mode() & 0o7777, 0o700);
        let home_env = cmd.get_envs().find(|(k, _)| *k == "HOME").and_then(|(_, v)| v);
        assert_eq!(home_env, Some(expected_home.as_os_str()));

        // Already made: run again, nothing more is copied in.
        assert!(command(&lib, &app, "en", false, &[], Some(&creds)).is_ok());

        // A symlink planted at `.home` must be refused instead of followed.
        fs::remove_dir(&expected_home).unwrap();
        std::os::unix::fs::symlink(&dir, &expected_home).unwrap();
        assert!(command(&lib, &app, "en", false, &[], Some(&creds)).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn home_migration_never_follows_a_staging_link_and_stays_within_size_and_room() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("app-home-staging");
        let legacy = dir.join("home");
        let saves = dir.join("apps/dev.example.stage");
        fs::create_dir_all(legacy.join(".config/stage")).unwrap();
        fs::write(legacy.join(".config/stage/a.ini"), vec![b'x'; 4096]).unwrap();
        fs::create_dir_all(&saves).unwrap();
        let outside = dir.join("system");
        fs::create_dir_all(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;

        // An interrupted staging path is removed without following a link.
        let staging = dir.join("apps/.home.migrating-dev.example.stage");
        std::os::unix::fs::symlink(&outside, &staging).unwrap();
        assert!(home::migrate(&legacy, &saves, 20111, "Stage", 0).unwrap());
        assert_eq!(mode(&outside), 0o755, "the link's target keeps its mode");
        assert!(fs::read_dir(&outside).unwrap().next().is_none(), "nothing was copied through the link");
        assert!(fs::symlink_metadata(&staging).is_err());
        assert_eq!(fs::read(saves.join(".home/.config/stage/a.ini")).unwrap().len(), 4096);
        assert_eq!(mode(&saves.join(".home")), 0o700);
        fs::remove_dir_all(saves.join(".home")).unwrap();
        // A power loss left only the root-owned staging tree. Retry from
        // the original files and never publish the partially written tree.
        fs::create_dir_all(staging.join(".config/stage")).unwrap();
        fs::write(staging.join(".config/stage/a.ini"), b"partial").unwrap();
        fs::write(staging.join("stale"), b"incomplete").unwrap();
        assert!(home::migrate(&legacy, &saves, 20111, "Stage", 0).unwrap());
        assert!(!saves.join(".home/stale").exists());
        assert!(!staging.exists());
        assert_eq!(fs::read(saves.join(".home/.config/stage/a.ini")).unwrap(), vec![b'x'; 4096]);
        fs::remove_dir_all(saves.join(".home")).unwrap();

        // A large matching save must be retried in full once there is space.
        let large = legacy.join(".config/stage/large.sav");
        let length = (65 << 20) + 17;
        let mut original = File::create(&large).unwrap();
        original.set_len(length).unwrap();
        original.seek(SeekFrom::End(-3)).unwrap();
        original.write_all(b"end").unwrap();
        drop(original);
        assert!(home::migrate(&legacy, &saves, 20111, "Stage", u64::MAX / 4).is_err());
        assert!(!saves.join(".home").exists());
        assert!(!staging.exists());
        let user = gizlet_base::users::Credentials::app(20111);
        let home = home::prepare(&saves, &user, true, "Stage").unwrap();
        let mut copied = File::open(home.join(".config/stage/large.sav")).unwrap();
        assert_eq!(copied.metadata().unwrap().len(), length);
        copied.seek(SeekFrom::End(-3)).unwrap();
        let mut tail = [0; 3];
        copied.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, b"end");
        assert_eq!(fs::metadata(large).unwrap().len(), length);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn home_migration_keeps_nested_game_state_without_copying_sibling_games() {
        let dir = temp("organization-home");
        let legacy = dir.join("home");
        let saves = dir.join("apps/dev.example.game");
        fs::create_dir_all(&saves).unwrap();
        let paths = [
            ".local/share/Example/Game",
            ".local/share/Publisher/Demo Title",
            ".config/unity3d/Example/Game",
            ".local/share/godot/app_userdata/Demo Title",
            ".local/state/Publisher/dev.example.game",
        ];
        for path in paths {
            fs::create_dir_all(legacy.join(path)).unwrap();
            fs::write(legacy.join(path).join("slot.sav"), b"progress").unwrap();
        }
        fs::create_dir_all(legacy.join(".local/share/Example/Other")).unwrap();
        fs::write(legacy.join(".local/share/Example/Other/slot.sav"), b"other").unwrap();
        std::os::unix::fs::symlink("Example", legacy.join(".local/share/Alias")).unwrap();
        let user = gizlet_base::users::Credentials::app(20112);
        let home = home::prepare(&saves, &user, true, "Demo Title").unwrap();
        for path in paths {
            assert_eq!(fs::read(home.join(path).join("slot.sav")).unwrap(), b"progress", "{path}");
        }
        assert!(!home.join(".local/share/Example/Other").exists());
        assert!(!home.join(".local/share/Alias").exists());
        fs::write(home.join(".local/share/Example/Game/slot.sav"), b"next").unwrap();
        assert_eq!(fs::read(legacy.join(".local/share/Example/Game/slot.sav")).unwrap(), b"progress");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_upgraded_app_keeps_the_settings_it_kept_in_the_shared_home() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("app-home-upgrade");
        let lib = Library::new(dir.clone());
        let app_dir = lib.apps_dir().join("dev.example.oldhome");
        fs::create_dir_all(app_dir.join("bin")).unwrap();
        fs::write(app_dir.join("bin/run"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(app_dir.join("bin/run"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            app_dir.join(MANIFEST),
            serde_json::json!({
                "schema": 1, "id": "dev.example.oldhome", "name": "OldHome",
                "version": "1.0.0", "runtime": 1, "target": device_target(),
                "tier": "lite", "entry": "bin/run"
            })
            .to_string(),
        )
        .unwrap();
        // What the app left in `HOME=/home` on the OS before.
        let saves = lib.saves("dev.example.oldhome");
        fs::create_dir_all(&saves).unwrap();
        let legacy = saves.parent().unwrap().parent().unwrap().join("home");
        fs::create_dir_all(legacy.join(".config/oldhome")).unwrap();
        fs::write(legacy.join(".config/oldhome/settings.ini"), b"volume=7\n").unwrap();
        fs::create_dir_all(legacy.join(".local/share/oldhome")).unwrap();
        fs::write(legacy.join(".local/share/oldhome/progress.sav"), b"level 9").unwrap();
        fs::write(legacy.join(".oldhomerc"), b"x=1\n").unwrap();
        std::os::unix::fs::symlink(".config/oldhome", legacy.join(".oldhome-link")).unwrap();
        fs::create_dir_all(legacy.join(".config/unrelated")).unwrap();
        fs::write(legacy.join(".config/unrelated/settings.ini"), b"another app").unwrap();
        fs::write(legacy.join(".asoundrc"), b"global").unwrap();
        fs::create_dir_all(legacy.join(".local/state/dev.example.oldhome")).unwrap();
        fs::write(legacy.join(".local/state/dev.example.oldhome/slot"), b"1").unwrap();
        std::os::unix::fs::symlink(&dir, legacy.join(".config/oldhome/link")).unwrap();
        fs::create_dir_all(legacy.join(".cache/oldhome")).unwrap();
        fs::write(legacy.join(".cache/oldhome/blob"), b"cache").unwrap();
        fs::write(legacy.join("song.mp3"), b"user file").unwrap();

        let app = lib.get("dev.example.oldhome").unwrap();
        let creds = gizlet_base::users::Credentials::app(20112);
        command(&lib, &app, "en", false, &[], Some(&creds)).unwrap();
        let home = saves.join(".home");
        assert_eq!(fs::read(home.join(".config/oldhome/settings.ini")).unwrap(), b"volume=7\n");
        assert_eq!(fs::read(home.join(".local/share/oldhome/progress.sav")).unwrap(), b"level 9");
        assert_eq!(fs::read(home.join(".oldhomerc")).unwrap(), b"x=1\n");
        assert_eq!(fs::read(home.join(".local/state/dev.example.oldhome/slot")).unwrap(), b"1");
        for skipped in [".asoundrc", ".config/unrelated", ".oldhome-link", ".config/oldhome/link"] {
            assert!(!home.join(skipped).is_symlink() && !home.join(skipped).exists(), "{skipped}");
        }
        assert!(!home.join(".cache").exists(), "the cache is not carried over");
        assert!(!home.join("song.mp3").exists(), "user files stay in /home");
        assert_eq!(fs::metadata(&home).unwrap().permissions().mode() & 0o7777, 0o700);
        assert!(legacy.join(".config/oldhome/settings.ini").is_file(), "the shared home keeps its copy");
        assert!(fs::read_dir(saves.parent().unwrap()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".home.migrating")));

        // Once made, `.home` is the app's own: later changes to /home are not copied again.
        // (A failed copy, below, makes no `.home` and is tried again.)
        fs::write(legacy.join(".config/oldhome/settings.ini"), b"volume=1\n").unwrap();
        command(&lib, &app, "en", false, &[], Some(&creds)).unwrap();
        assert_eq!(fs::read(home.join(".config/oldhome/settings.ini")).unwrap(), b"volume=7\n");

        // A copy that fails leaves no `.home` behind, and the next launch tries again.
        if !gizlet_base::users::is_root() {
            fs::remove_dir_all(&home).unwrap();
            let unreadable = legacy.join(".config/oldhome/locked.dat");
            fs::write(&unreadable, b"locked").unwrap();
            fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
            assert!(command(&lib, &app, "en", false, &[], Some(&creds)).is_err());
            assert!(!home.exists(), "a failed copy makes no .home");
            assert!(fs::read_dir(saves.parent().unwrap()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".home.migrating")));
            fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
            command(&lib, &app, "en", false, &[], Some(&creds)).unwrap();
            assert_eq!(fs::read(home.join(".config/oldhome/locked.dat")).unwrap(), b"locked");
            assert_eq!(fs::read(home.join(".config/oldhome/settings.ini")).unwrap(), b"volume=1\n");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_session_validates_kind_and_rootfs() {
        let base = |extra: &str| {
            format!(
                r#"{{"schema":3,"id":"dev.example.desk","name":"Desk","version":"1.0.0","runtime":1,"target":"aarch64-unknown-linux-gnu","tier":"lite","entry":"bin/desk"{extra}}}"#
            )
        };
        let guarded = Manifest::parse(&base(r#","kind":"app","desktop_session":"guarded""#)).unwrap();
        assert_eq!(guarded.desktop_session, Some(DesktopSession::Guarded));
        let container = Manifest::parse(&base(
            r#","kind":"app","rootfs":"desktop.sqfs","desktop_session":"container""#,
        ))
        .unwrap();
        assert_eq!(container.desktop_session, Some(DesktopSession::Container));
        let none = Manifest::parse(&base(r#","kind":"app""#)).unwrap();
        assert_eq!(none.desktop_session, None);
        assert!(Manifest::parse(&base(r#","kind":"app","desktop_session":"container""#))
            .unwrap_err()
            .contains("requires rootfs"));
        assert!(Manifest::parse(&base(r#","kind":"service","desktop_session":"guarded""#))
            .unwrap_err()
            .contains("cannot declare desktop_session"));
        assert!(Manifest::parse(&base(
            r#","kind":"runtime","rootfs":"rt.sqfs","desktop_session":"container""#,
        ))
        .unwrap_err()
        .contains("cannot declare desktop_session"));
        assert!(Manifest::parse(&base(r#","kind":"app","desktop_session":"unknown""#)).is_err());
    }

    #[test]
    fn scan_runtimes_with_apps_matches_scan_runtimes_for_apps_and_services() {
        let dir = std::env::temp_dir().join(format!("gizlet-scan-rt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let lib = Library::new(dir.clone());
        let rt_dir = lib.runtimes_dir().join("dev.example.rt");
        let app_dir = lib.apps_dir().join("dev.example.game");
        let svc_dir = lib.services_dir().join("dev.example.svc");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&svc_dir).unwrap();
        let target = device_target();
        fs::write(
            rt_dir.join(MANIFEST),
            format!(r#"{{"schema":3,"kind":"runtime","id":"dev.example.rt","name":"RT","version":"1.0.0","runtime":1,"target":"{target}","tier":"lite","entry":"bin/run","rootfs":"rt.sqfs"}}"#),
        )
        .unwrap();
        fs::write(
            app_dir.join(MANIFEST),
            format!(r#"{{"schema":3,"kind":"app","id":"dev.example.game","name":"Game","version":"1.0.0","runtime":1,"target":"{target}","tier":"lite","entry":"bin/game","runner":"dev.example.rt"}}"#),
        )
        .unwrap();
        fs::write(
            svc_dir.join(MANIFEST),
            format!(r#"{{"schema":3,"kind":"service","id":"dev.example.svc","name":"Svc","version":"1.0.0","runtime":1,"target":"{target}","tier":"lite","entry":"bin/svc","runtimes":["dev.example.rt"]}}"#),
        )
        .unwrap();
        let apps = lib.scan();
        let via_apps = lib.scan_runtimes_with_apps(&apps);
        let via_full = lib.scan_runtimes();
        assert_eq!(via_apps.len(), 1);
        assert_eq!(via_apps[0].dependents, vec!["dev.example.game", "dev.example.svc"]);
        assert_eq!(via_apps[0].dependents, via_full[0].dependents);
        let _ = fs::remove_dir_all(&dir);
    }
}
