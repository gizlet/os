//! Installed apps: `.gzl` packages and the folders they install into.
//!
//! A `.gzl` is the package of the Gizlet store contract: a zip with
//! `manifest.json` at its root and `CHECKSUMS`, the SHA-256 of every other file
//! (`<64 hex>  <path>` per line). Installing extracts it into
//! `<prefix>/device/packages/apps/<id>/`, where the prefix is `/data` on
//! Gizlet OS, once for every profile. Each app keeps its own files in the
//! current profile's `apps/<id>/` (see [`crate::profiles`]), which outlive
//! updates and uninstalls. A service package installs into
//! `<prefix>/device/packages/services/<id>/` instead and runs in the
//! background (see [`crate::services`]).
//!
//! The reader accepts only what the store accepts: stored or deflated entries
//! with canonical relative names, no symlinks, devices, encryption or ZIP64,
//! and no two entries landing on the same path.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const MANIFEST: &str = "manifest.json";
pub const CHECKSUMS: &str = "CHECKSUMS";
const MAX_ENTRIES: usize = 20_000;
const MAX_TOTAL_BYTES: u64 = 8 << 30;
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

/// The data root: `/data` on Gizlet OS, the launcher's data folder elsewhere, or `GIZLET_PREFIX`.
pub fn prefix() -> PathBuf {
    if let Some(dir) = std::env::var_os("GIZLET_PREFIX") {
        return PathBuf::from(dir);
    }
    crate::settings::data_dir()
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

fn null_as_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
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
    /// Schema 3 runtime platform (`native`, `portmaster`, `nes`, `snes`, `gb`, `gba`, `pce`, `wswan`, `psp`) for `kind = "app"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Optional tags declared by a sideloaded package manifest (Store `origins.json` tags win when present).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// The capabilities a service may declare: networking only.
pub const CAPABILITIES: [&str; 3] = ["CAP_NET_ADMIN", "CAP_NET_BIND_SERVICE", "CAP_NET_RAW"];

impl Manifest {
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
        match (self.schema.unwrap_or(1), self.declared_kind.as_deref()) {
            (1, None | Some("app"))
            | (2, Some("app" | "service"))
            | (3, Some("app" | "service" | "runtime")) => {}
            (1, Some(kind)) => return Err(format!("manifest schema 1 is always an app, but it has kind {kind:?}")),
            (2, None) => return Err("manifest schema 2 must name its kind (app or service)".into()),
            (3, None) => return Err("manifest schema 3 must name its kind (app, service, or runtime)".into()),
            (2 | 3, Some(kind)) => return Err(format!("unsupported package kind {kind:?}")),
            (schema, _) => return Err(format!("unsupported manifest schema {schema}")),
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

pub fn is_valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    id.len() <= 128
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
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
fn name_problem(name: &str) -> Option<&'static str> {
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

const LIBRARY_INDEX_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct LibraryIndex {
    version: u32,
    apps_dir_mtime: (u64, u32),
    apps_dir_nlink: u64,
    entries: Vec<CachedAppEntry>,
}

#[derive(Serialize, Deserialize)]
struct CachedAppEntry {
    dir_name: String,
    manifest_mtime: (u64, u32),
    manifest_size: u64,
    icon_stamp: Option<((u64, u32), u64)>,
    manifest: Manifest,
}

fn sys_time_pair(time: SystemTime) -> Option<(u64, u32)> {
    let dur = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

fn dir_stamp(path: &Path) -> Option<((u64, u32), u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = sys_time_pair(meta.modified().ok()?)?;
    #[cfg(unix)]
    let nlink = {
        use std::os::unix::fs::MetadataExt;
        meta.nlink()
    };
    #[cfg(not(unix))]
    let nlink = 0u64;
    Some((mtime, nlink))
}

/// Which version of a file an icon was loaded from: an update or a
/// reinstall writes a new file, with another time or size.
pub type FileId = (SystemTime, u64);

/// Summary of an installed runtime package for Settings -> Storage inspection.
#[derive(Clone, Debug)]
pub struct RuntimeUsage {
    pub package: App,
    pub size: u64,
    pub repo: Option<String>,
    pub dependents: Vec<String>,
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
}

impl App {
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    pub fn entry(&self) -> PathBuf {
        self.dir.join(&self.manifest.entry)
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

/// The apps under `<prefix>/device/packages/apps` and the services under
/// `<prefix>/device/packages/services`, shared by every profile, with the
/// current profile's data.
pub struct Library {
    prefix: PathBuf,
    profile: PathBuf,
    manager: Box<dyn crate::services::Manager>,
    run_dir: PathBuf,
}

impl Library {
    /// The prefix is made absolute, since apps run in their own folder.
    pub fn new(prefix: PathBuf) -> Library {
        Library::with_manager(prefix, crate::services::system_manager(), PathBuf::from(crate::services::RUN_DIR))
    }

    /// A library whose services run under `manager`, with their runtime folders in `run_dir`.
    pub fn with_manager(prefix: PathBuf, manager: Box<dyn crate::services::Manager>, run_dir: PathBuf) -> Library {
        let prefix = std::path::absolute(&prefix).unwrap_or(prefix);
        let profile = crate::profiles::Profiles::new(prefix.clone()).current_dir().unwrap_or_else(|e| {
            eprintln!("gizlet: {e}");
            PathBuf::from(crate::profiles::MOUNT)
        });
        Library { prefix, profile, manager, run_dir }
    }

    pub fn open() -> Library {
        Library::new(prefix())
    }

    pub(crate) fn prefix(&self) -> &Path {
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

    pub fn apps_dir(&self) -> PathBuf {
        self.device_dir().join("packages/apps")
    }

    pub fn runtimes_dir(&self) -> PathBuf {
        self.device_dir().join("packages/runtimes")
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
            if referenced.contains(&id) || crate::layout::is_runtime_mounted(&id) {
                continue;
            }
            let Ok(_unused) = self.not_running(&root, &id) else { continue };
            let trash = root.join(format!(".remove-{}-{}", id, std::process::id()));
            if fs::rename(&rt.dir, &trash).is_ok() {
                let _ = crate::sync_dir(&root);
                let _ = fs::remove_dir_all(&trash);
                let _ = crate::sync_dir(&root);
                removed.push(id);
            }
        }
        removed
    }

    /// Installed runtimes together with size on disk, Store repo (if any), and referencing apps.
    pub fn scan_runtimes(&self) -> Vec<RuntimeUsage> {
        let runtimes = self.runtimes();
        if runtimes.is_empty() {
            return Vec::new();
        }
        let repos: Vec<Option<String>> = runtimes.iter().map(|rt| self.runtime_origin_repo(rt.id())).collect();
        let services: Vec<App> = self.services().unwrap_or_default().into_iter().map(|s| s.package).collect();
        let packages: Vec<App> = self.scan().into_iter().chain(services).collect();
        let mut out = Vec::with_capacity(runtimes.len());
        for (i, rt) in runtimes.into_iter().enumerate() {
            let repo = repos[i].clone();
            let mut dependents = Vec::new();
            for pkg in &packages {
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
            out.push(RuntimeUsage { package: rt, size, repo, dependents });
        }
        out
    }

    /// The app's own files in the current profile (`GIZLET_SAVE_DIR`).
    pub fn saves(&self, id: &str) -> PathBuf {
        self.profile.join("apps").join(id)
    }

    /// Device-wide data belongs to exactly one application UID, even for runner packages.
    pub fn shared(&self, id: &str) -> PathBuf {
        self.device_dir().join("shared").join(id)
    }

    pub(crate) fn prepare_shared(&self, id: &str, user: Option<&crate::accounts::Credentials>) -> io::Result<PathBuf> {
        if !is_valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid application ID"));
        }
        let parent = self.device_dir().join("shared");
        self.package_folder(&parent)?;
        if !fs::symlink_metadata(&parent)?.is_dir() {
            return Err(io::Error::other("invalid shared data root"));
        }
        let dir = self.shared(id);
        if let Some(user) = user.filter(|_| crate::accounts::is_root()) {
            crate::layout::make_dir(&dir, user.uid, user.gid, 0o700)?;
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

    /// The user the app or service `id` runs as, given one the first time.
    pub fn package_uid(&self, id: &str) -> Result<u32, String> {
        let table = crate::accounts::assign(&self.prefix, &[id])?;
        table.get(id).ok_or_else(|| format!("{id} has no user"))
    }

    /// Has `cmd`, the app or service `id`, run as `run_as`: with `gizlet`
    /// from this boot's CLI first in `PATH`, its own cache, and nothing of
    /// the broker that runs commands for whoever started it.
    pub(crate) fn run_unprivileged(&self, cmd: &mut std::process::Command, id: &str, run_as: &crate::accounts::Credentials) -> io::Result<()> {
        let cache = self.prepare_cache(id, run_as.uid, run_as.gid)?;
        // Root's own XDG folders are not the program's: it gets the defaults, in its HOME.
        crate::accounts::clear_root_env(cmd);
        cmd.env("XDG_CACHE_HOME", &cache)
            .env("PATH", crate::layout::app_path())
            .env_remove(crate::broker::BROKER_ENV)
            .env_remove(crate::broker::FOR_ENV)
            .env_remove(crate::uinput_broker::UINPUT_SOCK_ENV);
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
        if crate::accounts::is_root() {
            crate::layout::make_dir(&cache, uid, gid, 0o700)?;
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
                Ok(()) if folder.starts_with(&device) => crate::accounts::set_mode(folder, 0o711)?,
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        if crate::accounts::enforced() {
            for folder in dir.ancestors().take_while(|a| a.starts_with(&device)) {
                crate::layout::fix_dir(folder, 0, 0, 0o711)?;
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

    /// Installed apps, most recently played first, then most recently installed.
    /// Folders without a valid manifest, and services, are skipped.
    /// Uses `<prefix>/device/cache/launcher/library-index-v1.json` validated against
    /// `apps_dir` mtime and each entry's manifest/icon `(mtime, size)` so warm starts
    /// skip reading and parsing every `manifest.json`.
    pub fn scan(&self) -> Vec<App> {
        // The launcher scans while `gizlet install` may be running: it never
        // waits for the lock, and recovers only when nothing else holds it.
        if let Some(_lock) = self.lock(false) {
            self.recover();
        }
        let played = self.played();
        let apps_dir = self.apps_dir();
        let dir_meta = dir_stamp(&apps_dir);
        let mut apps = dir_meta
            .and_then(|(mtime, nlink)| self.load_cached_scan(&apps_dir, mtime, nlink))
            .unwrap_or_else(|| {
                let scanned: Vec<App> = fs::read_dir(&apps_dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .filter_map(|e| self.load(&e.path()).ok())
                    .filter(|app| app.manifest.kind() == Kind::App)
                    .collect();
                if let Some((mtime, nlink)) = dir_meta {
                    self.save_cached_scan(mtime, nlink, &scanned);
                }
                scanned
            });
        apps.sort_by(|a, b| {
            let pa = played.get(a.id()).copied().unwrap_or(0);
            let pb = played.get(b.id()).copied().unwrap_or(0);
            pb.cmp(&pa).then(b.installed.cmp(&a.installed)).then(a.id().cmp(b.id()))
        });
        apps
    }

    fn library_index_path(&self) -> PathBuf {
        self.device_dir().join("cache/launcher/library-index-v1.json")
    }

    fn load_cached_scan(&self, apps_dir: &Path, dir_mtime: (u64, u32), dir_nlink: u64) -> Option<Vec<App>> {
        let bytes = fs::read(self.library_index_path()).ok()?;
        let index: LibraryIndex = serde_json::from_slice(&bytes).ok()?;
        if index.version != LIBRARY_INDEX_VERSION
            || index.apps_dir_mtime != dir_mtime
            || index.apps_dir_nlink != dir_nlink
        {
            return None;
        }
        let mut out = Vec::with_capacity(index.entries.len());
        for entry in index.entries {
            let dir = apps_dir.join(&entry.dir_name);
            let manifest_path = dir.join(MANIFEST);
            let m_meta = fs::metadata(&manifest_path).ok()?;
            let m_mtime = m_meta.modified().ok()?;
            let m_pair = sys_time_pair(m_mtime)?;
            if m_pair != entry.manifest_mtime || m_meta.len() != entry.manifest_size {
                return None;
            }
            let (icon_path, icon_stamp) = match (&entry.manifest.icon, entry.icon_stamp) {
                (Some(rel), Some((i_mtime, i_size))) => {
                    let ip = dir.join(rel);
                    let im = fs::metadata(&ip).ok()?;
                    let mod_time = im.modified().ok()?;
                    if !im.is_file() || sys_time_pair(mod_time)? != i_mtime || im.len() != i_size {
                        return None;
                    }
                    (Some(ip), Some((mod_time, i_size)))
                }
                (Some(rel), None) => {
                    // If an icon was added since caching, fall back to full scan.
                    if dir.join(rel).is_file() {
                        return None;
                    }
                    (None, None)
                }
                (None, _) => (None, None),
            };
            out.push(App {
                dir,
                manifest: entry.manifest,
                installed: m_mtime,
                icon_path,
                icon_stamp,
            });
        }
        Some(out)
    }

    fn save_cached_scan(&self, dir_mtime: (u64, u32), dir_nlink: u64, apps: &[App]) {
        let mut entries = Vec::with_capacity(apps.len());
        for app in apps {
            let Some(dir_name) = app.dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            let manifest_path = app.dir.join(MANIFEST);
            let Ok(m_meta) = fs::metadata(&manifest_path) else { continue };
            let Some(manifest_mtime) = m_meta.modified().ok().and_then(sys_time_pair) else { continue };
            let icon_stamp = app
                .icon_stamp
                .and_then(|(t, len)| Some((sys_time_pair(t)?, len)));
            entries.push(CachedAppEntry {
                dir_name,
                manifest_mtime,
                manifest_size: m_meta.len(),
                icon_stamp,
                manifest: app.manifest.clone(),
            });
        }
        let index = LibraryIndex {
            version: LIBRARY_INDEX_VERSION,
            apps_dir_mtime: dir_mtime,
            apps_dir_nlink: dir_nlink,
            entries,
        };
        let path = self.library_index_path();
        if let Ok(bytes) = serde_json::to_vec(&index) {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = crate::write_atomic(&path, &bytes);
        }
    }

    pub(crate) fn load(&self, dir: &Path) -> Result<App, String> {
        let path = dir.join(MANIFEST);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let manifest = Manifest::parse(&text)?;
        if dir.file_name().is_none_or(|n| n.to_string_lossy() != manifest.id) {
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
        Ok(App { dir: dir.to_path_buf(), manifest, installed, icon_path, icon_stamp })
    }

    pub fn get(&self, id: &str) -> Result<App, String> {
        if let Some(_lock) = self.lock(true) {
            self.recover();
        }
        self.find(id)
    }

    /// The installed app, service or runtime `id`, without recovery or the lock.
    fn find(&self, id: &str) -> Result<App, String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        let dir = self.apps_dir().join(id);
        if dir.is_dir() {
            return self.load(&dir);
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
        self.install_checked(package, None)
    }

    /// Installs or updates `id`, an app or a service as `kind` says, from
    /// `package`, and nothing else: a package that holds another ID or kind is
    /// refused once unpacked, before anything installed is replaced or started.
    pub fn install_as(&self, package: &Path, id: &str, kind: Kind) -> Result<App, String> {
        self.install_checked(package, Some((id, kind)))
    }

    fn install_checked(&self, package: &Path, expected: Option<(&str, Kind)>) -> Result<App, String> {
        let _lock = self.lock_waiting()?;
        self.recover();
        let staging = self.apps_dir().join(format!(".install-{}", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        let result = self.install_staged(package, &staging, expected);
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// The previous version of `id` in `root`, `apps/` or `services/`, while an update replaces it.
    pub(crate) fn backup_in(&self, root: &Path, id: &str) -> PathBuf {
        root.join(format!(".old-{id}"))
    }

    #[cfg(test)]
    fn backup(&self, id: &str) -> PathBuf {
        self.backup_in(&self.apps_dir(), id)
    }

    /// The library lock, waiting for it.
    pub(crate) fn lock_waiting(&self) -> Result<Lock, String> {
        let apps = self.apps_dir();
        self.package_folder(&apps).map_err(|e| format!("{}: {e}", apps.display()))?;
        self.lock(true).ok_or_else(|| format!("cannot lock {}", apps.display()))
    }

    /// Holds an exclusive lock on `<prefix>/device/packages/apps/.lock` until dropped
    /// (`flock` on Unix, `LockFileEx` on Windows): installs, removals and
    /// recovery each take it, for services too, so none sees another half
    /// done. Without `wait`, `None` when another process holds it.
    fn lock(&self, wait: bool) -> Option<Lock> {
        let file = File::options().create(true).truncate(false).write(true).open(self.apps_dir().join(".lock")).ok()?;
        let locked = if wait { file.lock().is_ok() } else { file.try_lock().is_ok() };
        locked.then_some(Lock(file))
    }

    /// Recovers unless another process, or this one, holds the library lock.
    pub(crate) fn recover_if_free(&self) {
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
        for root in [self.apps_dir(), self.services_dir(), self.runtimes_dir()] {
            let Ok(entries) = fs::read_dir(&root) else { continue };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(".install-") || name.starts_with(".remove-") {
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
                let Some(id) = name.strip_prefix(".old-").filter(|id| is_valid_id(id)) else { continue };
                if root == self.services_dir() {
                    self.restore_service(id, &e.path());
                    continue;
                }
                let dest = root.join(id);
                if dest.exists() {
                    let _ = fs::remove_dir_all(e.path());
                } else if fs::rename(e.path(), &dest).is_ok() {
                    let _ = crate::sync_dir(&root);
                }
            }
        }
        self.sweep_services();
    }

    /// The app `id` for running, with its running lock held shared. The lock
    /// is taken before the app is read, so no install or removal changes it
    /// between reading its manifest and starting it; hand it to the app's
    /// process so it stays held until the app and its children exit.
    pub fn open_for_run(&self, id: &str) -> Result<(App, File), String> {
        self.open_for_run_inner(id, true)
    }

    pub(crate) fn open_for_run_recovered(&self, id: &str) -> Result<(App, File), String> {
        self.open_for_run_inner(id, false)
    }

    fn open_for_run_inner(&self, id: &str, recover: bool) -> Result<(App, File), String> {
        if !is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        if !self.apps_dir().join(id).is_dir() {
            if let Ok(service) = self.find_service(id) {
                return Err(not_an_app(&service.manifest));
            }
            if let Ok(runtime) = self.find_runtime(id) {
                return Err(not_an_app(&runtime.manifest));
            }
        }
        let running = self.hold_running(&self.apps_dir(), id).map_err(|e| format!("cannot mark {id} running: {e}"))?;
        if recover {
            self.recover_if_free();
        }
        let app = self.find(id).or_else(|_| self.get(id))?;
        if app.manifest.kind() != Kind::App {
            return Err(not_an_app(&app.manifest));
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
    pub(crate) fn not_running(&self, root: &Path, id: &str) -> Result<File, String> {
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
        self.apps_dir().join(id).is_dir() && self.not_running(&self.apps_dir(), id).is_err()
    }

    /// Unpacks and verifies a `.gzl` package (CHECKSUMS, manifest, target, tier, privileges)
    /// without modifying installed packages.
    pub fn verify_package(&self, package: &Path, expected_id: &str, expected_kind: Kind) -> Result<Manifest, String> {
        let _lock = self.lock_waiting()?;
        let staging = self.apps_dir().join(format!(".install-verify-{}", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        let result = self.verify_staged(package, &staging, Some((expected_id, expected_kind)));
        let _ = fs::remove_dir_all(&staging);
        result
    }

    fn verify_staged(&self, package: &Path, staging: &Path, expected: Option<(&str, Kind)>) -> Result<Manifest, String> {
        let manifest = unpack(package, staging)?;
        if let Some((id, kind)) = expected {
            if manifest.id != id {
                return Err(format!("the package holds {}, not {id}", manifest.id));
            }
            if manifest.kind() != kind {
                return Err(format!("{id} is packaged as {}, not {}", kind_word(manifest.kind()), kind_word(kind)));
            }
        }
        let (device, tier) = (device_target(), device_tier());
        if !runs_here(&manifest.target, &device) {
            return Err(format!("{} is built for {}; this device runs {device}", manifest.id, manifest.target));
        }
        if manifest.tier == "full" && tier != "full" {
            return Err(format!("{} needs a full-tier device; this one is {tier}", manifest.id));
        }
        if let Some(problem) = loader_problem(&manifest, staging) {
            return Err(problem);
        }
        if let Some(problem) = manifest.privilege_problem(Some(staging)) {
            return Err(problem);
        }
        Ok(manifest)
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
        let _ = crate::sync_dir(root);
        if had_old {
            let _ = fs::remove_dir_all(&old);
            let _ = crate::sync_dir(root);
        }
        self.load(&dest)
    }

    fn install_staged(&self, package: &Path, staging: &Path, expected: Option<(&str, Kind)>) -> Result<App, String> {
        let manifest = self.verify_staged(package, staging, expected)?;
        // Its user, before anything could run it: an ID keeps its UID for good. Runtimes have no user.
        if crate::accounts::enforced() && manifest.kind() != Kind::Runtime {
            self.package_uid(&manifest.id)?;
        }
        if manifest.kind() == Kind::Service {
            return self.install_service(&manifest, staging);
        }
        if manifest.kind() == Kind::Runtime {
            if self.apps_dir().join(&manifest.id).exists() {
                return Err(format!("{} is installed as an app; uninstall it first", manifest.id));
            }
            if self.services_dir().join(&manifest.id).exists() {
                return Err(format!("{} is installed as a service; uninstall it first", manifest.id));
            }
            let root = self.runtimes_dir();
            self.package_folder(&root).map_err(|e| format!("{}: {e}", root.display()))?;
            if crate::layout::is_runtime_mounted(&manifest.id) {
                return Err(format!("{} is mounted; quit any app using it first", manifest.id));
            }
            let _not_running = self.not_running(&root, &manifest.id)?;
            return self.swap_staged(staging, &root, &manifest.id);
        }
        if self.services_dir().join(&manifest.id).exists() {
            return Err(format!("{} is installed as a service; uninstall it first", manifest.id));
        }
        if self.runtimes_dir().join(&manifest.id).exists() {
            return Err(format!("{} is installed as a runtime; uninstall it first", manifest.id));
        }
        let _not_running = self.not_running(&self.apps_dir(), &manifest.id)?;
        self.swap_staged(staging, &self.apps_dir(), &manifest.id)
    }

    /// Removes the installed app, service or runtime. What each profile keeps of it,
    /// its saves or a service's state, stays for when it is installed again.
    /// Returns what was removed. Removing a runtime referenced by an app is refused;
    /// removing an app garbage-collects unreferenced, unmounted runtimes.
    pub fn remove(&self, id: &str) -> Result<Kind, String> {
        let _lock = self.lock(true);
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
            let _ = crate::sync_dir(&self.runtimes_dir());
            fs::remove_dir_all(&trash).map_err(|e| format!("{}: {e}", trash.display()))?;
            drop(not_running);
            let _ = crate::sync_dir(&self.runtimes_dir());
            return Ok(Kind::Runtime);
        }
        let app = self.find(id)?;
        let not_running = self.not_running(&self.apps_dir(), id)?;
        let trash = self.apps_dir().join(format!(".remove-{}-{}", id, std::process::id()));
        fs::rename(&app.dir, &trash).map_err(|e| format!("{}: {e}", app.dir.display()))?;
        let _ = crate::sync_dir(&self.apps_dir());
        fs::remove_dir_all(&trash).map_err(|e| format!("{}: {e}", trash.display()))?;
        drop(not_running);
        let _ = crate::sync_dir(&self.apps_dir());
        self.gc_runtimes_locked();
        Ok(Kind::App)
    }

    pub fn record_played(&self, id: &str) {
        let mut played = self.played();
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        played.insert(id.to_string(), now);
        let _ = self.write_played(&played);
    }

    fn played(&self) -> BTreeMap<String, u64> {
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
        crate::write_atomic(&path, text.as_bytes())
    }
}

/// The apps lock; released when dropped.
pub(crate) struct Lock(#[allow(dead_code)] File);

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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The ID in `package`'s manifest, read without unpacking it; installing
/// checks the package in full.
pub fn package_id(package: &Path) -> Result<String, String> {
    package_manifest(package).map(|manifest| manifest.id)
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
    let damaged = || format!("{what} has a damaged entry for {MANIFEST}");
    let mut local = [0u8; 30];
    file.seek(SeekFrom::Start(e.local_offset)).map_err(|err| err.to_string())?;
    file.read_exact(&mut local).map_err(|_| damaged())?;
    if u32_at(&local, 0) != 0x0403_4b50 {
        return Err(damaged());
    }
    let skip = u16_at(&local, 26) as i64 + u16_at(&local, 28) as i64;
    file.seek(SeekFrom::Current(skip)).map_err(|err| err.to_string())?;
    let data = (&mut file).take(e.compressed);
    let mut text = Vec::new();
    let read = if e.method == 8 {
        flate2::read::DeflateDecoder::new(data).take(e.size + 1).read_to_end(&mut text)
    } else {
        data.take(e.size + 1).read_to_end(&mut text)
    };
    if read.is_err() || text.len() as u64 != e.size {
        return Err(damaged());
    }
    Manifest::parse(&String::from_utf8_lossy(&text))
}

/// Extracts `package` into the new folder `dest`, checks every file against
/// `CHECKSUMS` and returns its manifest.
pub fn unpack(package: &Path, dest: &Path) -> Result<Manifest, String> {
    let what = package.display();
    let mut file = File::open(package).map_err(|e| format!("{what}: {e}"))?;
    let list = entries(&mut file).map_err(|e| format!("{what} {e}"))?;
    let total: u64 = list.iter().map(|e| e.size).sum();
    if total > MAX_TOTAL_BYTES {
        return Err(format!("{what} is larger than 8 GiB unpacked"));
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
        let mut out = Hashing { inner: out, hash: Sha256::new() };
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
            use std::os::unix::fs::PermissionsExt;
            let mode = if e.executable { 0o755 } else { 0o644 };
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                .map_err(|err| format!("{}: {err}", path.display()))?;
        }
        sums.insert(e.name.clone(), hex(&out.hash.finalize()));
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
    let kind = manifest.kind();
    if !manifest.entry.is_empty() {
        let entry = dest.join(&manifest.entry);
        let must_exist = kind == Kind::Service || (kind == Kind::App && manifest.payload.is_none());
        if must_exist && !entry.is_file() {
            return Err(format!("{what} has no entry file {:?}", manifest.entry));
        }
        #[cfg(unix)]
        if entry.is_file() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", entry.display()))?;
        }
    }
    #[cfg(unix)]
    if kind == Kind::Service {
        use std::os::unix::fs::PermissionsExt;
        // A service's settings program runs like its entry, whatever mode the zip recorded.
        if let Some(settings) = manifest.settings.as_ref().map(|s| dest.join(s)).filter(|p| p.is_file()) {
            fs::set_permissions(&settings, fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", settings.display()))?;
        }
    }
    Ok(manifest)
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
            crate::accounts::set_mode(folder, 0o755)?;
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

/// The command that runs `app` with the Gizlet app environment: its folder as
/// the working directory, `GIZLET_APP_DIR`, `GIZLET_SAVE_DIR`, `GIZLET_LANG`
/// and `GIZLET_SWAP_AB`. With `run_as`, the app runs as that user, which
/// owns its save folder (0700), as on Gizlet OS.
pub fn command(library: &Library, app: &App, lang: &str, swap_ab: bool, args: &[String], run_as: Option<&crate::accounts::Credentials>) -> io::Result<std::process::Command> {
    let saves = library.saves(app.id());
    fs::create_dir_all(&saves)?;
    if let Some(user) = run_as.filter(|_| crate::accounts::is_root()) {
        crate::layout::make_dir(&saves, user.uid, user.gid, 0o700)?;
    }
    let mut cmd = entry_command(library, &app.entry())?;
    cmd.args(args)
        .current_dir(&app.dir)
        .env("GIZLET_APP_ID", app.id())
        .env("GIZLET_APP_DIR", &app.dir)
        .env("GIZLET_SAVE_DIR", &saves)
        .env("GIZLET_SHARED_DIR", library.prepare_shared(app.id(), run_as)?)
        .env("GIZLET_LANG", lang)
        .env("GIZLET_SWAP_AB", if swap_ab { "1" } else { "0" });
    if let Some(user) = run_as {
        // The profile's shared home, as before: root's own is somewhere else (`accounts::ROOT_HOME`).
        cmd.env("HOME", "/home");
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
    run_as: Option<&crate::accounts::Credentials>,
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
    fs::create_dir_all(&saves)?;
    if let Some(user) = run_as.filter(|_| crate::accounts::is_root()) {
        crate::layout::make_dir(&saves, user.uid, user.gid, 0o700)?;
    }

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
    let runtimes_json = serde_json::to_string(&rt_entries).map_err(io::Error::other)?;
    let app_or_payload_dir = payload_mount.unwrap_or(&app.dir);
    let runtime_1 = runtime_1_root(library);

    let mut cmd = entry_command(library, &entry_path)?;
    let mut dir_arg = std::ffi::OsString::from("--dir=");
    dir_arg.push(app_or_payload_dir);
    let mut entry_arg = std::ffi::OsString::from("--entry=");
    entry_arg.push(&app.manifest.entry);
    let mut save_arg = std::ffi::OsString::from("--save=");
    save_arg.push(&saves);
    cmd.arg("run").arg(dir_arg).arg(entry_arg).arg(save_arg);
    if !app.manifest.args.is_empty() || !extra_args.is_empty() {
        cmd.arg("--").args(&app.manifest.args).args(extra_args);
    }

    cmd.current_dir(&app.dir)
        .env("GIZLET_APP_ID", app.id())
        .env("GIZLET_APP_DIR", &app.dir)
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
        cmd.env("HOME", "/home");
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
pub(crate) fn lock_exclusive(path: &Path, busy: impl FnOnce() -> String) -> Result<File, String> {
    let file = File::options().create(true).truncate(false).write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(busy()),
        Err(fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}

/// The command that runs a package's entry: through Gizlet runtime 1's
/// `gizlet-run` when it is dynamically linked, as it is otherwise.
pub(crate) fn entry_command(library: &Library, entry: &Path) -> io::Result<std::process::Command> {
    let mut cmd = std::process::Command::new(entry);
    cmd.env_remove(crate::sites::MIRROR_ENV);
    if cfg!(target_os = "linux") {
        // Only root routes the sound; a service without root starts with the route as it is.
        if cfg!(feature = "gizlet-os") && crate::accounts::is_root() {
            let _ = crate::bluetooth::sync_audio_output_if_needed(&library.device_dir());
        }
        let runtime = library.device_dir().join("runtime");
        let loader = if cfg!(feature = "gizlet-os") {
            fs::canonicalize("/run/gizlet-ota-runtime/bin/gizlet-run")
                .or_else(|_| fs::canonicalize(runtime.join("1-current/bin/gizlet-run")))
                .unwrap_or_else(|_| runtime.join("1/bin/gizlet-run"))
        } else {
            runtime.join("1/bin/gizlet-run")
        };
        if needs_loader(entry) {
            if loader.is_file() {
                cmd = std::process::Command::new(&loader);
                cmd.env_remove(crate::sites::MIRROR_ENV);
                cmd.arg(entry);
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

    /// A minimal zip writer for the tests: stored entries with Unix modes.
    pub(crate) fn zip(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let (mut out, mut cd) = (Vec::new(), Vec::new());
        for (name, data, mode) in files {
            let offset = out.len() as u32;
            let crc = 0u32;
            let local = |v: &mut Vec<u8>, sig: u32| {
                v.extend_from_slice(&sig.to_le_bytes());
            };
            local(&mut out, 0x0403_4b50);
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            local(&mut cd, 0x0201_4b50);
            cd.extend_from_slice(&(0x0314u16).to_le_bytes());
            cd.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            cd.extend_from_slice(&(mode << 16).to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }

    pub(crate) fn sum(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    pub(crate) fn manifest(id: &str, target: &str) -> String {
        serde_json::json!({
            "schema": 1,
            "id": id,
            "name": "Hello",
            "names": {"zh-CN": "你好"},
            "version": "0.1.0",
            "description": null,
            "descriptions": {"zh-CN": "一个测试应用"},
            "color": "#7b4dff",
            "runtime": 1,
            "target": target,
            "tier": "lite",
            "entry": "bin/hello",
            "icon": "icon.png",
        }).to_string()
    }

    pub(crate) fn package(dir: &Path, manifest: &str, extra: &[(&str, &[u8], u32)]) -> PathBuf {
        let exe: &[u8] = b"#!/bin/sh\necho hello\n";
        let mut files: Vec<(&str, &[u8], u32)> =
            vec![(MANIFEST, manifest.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755)];
        files.extend_from_slice(extra);
        let sums: String = files.iter().map(|(n, d, _)| format!("{}  {n}\n", sum(d))).collect();
        files.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
        let path = dir.join("hello.gzl");
        fs::write(&path, zip(&files)).unwrap();
        path
    }

    pub(crate) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-apps-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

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
        assert!(err(&manifest("dev.example.hello", &target).replace("\"schema\":1", "\"schema\":4"), &[]).contains("unsupported manifest schema 4"));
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

    /// The test manifest with `schema` (left out when `None`) and `kind` (left out when `None`).
    pub(crate) fn manifest_v(id: &str, schema: Option<u32>, kind: Option<&str>) -> String {
        let mut m: serde_json::Value = serde_json::from_str(&manifest(id, &device_target())).unwrap();
        let o = m.as_object_mut().unwrap();
        o.remove("schema");
        if let Some(schema) = schema {
            o.insert("schema".into(), schema.into());
        }
        if let Some(kind) = kind {
            o.insert("kind".into(), kind.into());
            // Every service provides a settings program; the test package's one executable serves.
            if kind == "service" {
                o.insert("settings".into(), "bin/hello".into());
            }
        }
        m.to_string()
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
        assert!(kind(Some(4), Some("app")).unwrap_err().contains("unsupported manifest schema 4"));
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

    /// Hidden folders under apps/: staging, removals and backups.
    pub(crate) fn leftovers(lib: &Library) -> usize {
        fs::read_dir(lib.apps_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with('.') && e.path().is_dir()).count()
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

        // Uninstalling the last referencing app garbage-collects both unreferenced runtimes.
        assert_eq!(lib.remove("dev.example.godot").unwrap(), Kind::App);
        assert!(lib.runtimes().is_empty(), "unreferenced runtimes are GC'd on uninstall");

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
            "entry": "bin/hello"
        })
        .to_string();
        let pkg = package(&dir, &tagged_manifest, &[]);
        lib.install(&pkg).unwrap();

        let first = lib.scan();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].manifest.tags, ["action", "retro"]);

        // Simulate an older v1 cache that kept the same mtimes/sizes but omitted `manifest.tags`.
        let cache_path = lib.library_index_path();
        let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(raw["version"], 2);
        raw["version"] = serde_json::json!(1);
        raw["entries"][0]["manifest"].as_object_mut().unwrap().remove("tags");
        fs::write(&cache_path, serde_json::to_vec(&raw).unwrap()).unwrap();

        // Next scan rejects v1, reloads manifest.json from disk, recovers tags, and rewrites v2.
        let rescanned = lib.scan();
        assert_eq!(rescanned.len(), 1);
        assert_eq!(rescanned[0].manifest.tags, ["action", "retro"]);
        let updated: serde_json::Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(updated["version"], 2);
        assert_eq!(updated["entries"][0]["manifest"]["tags"], serde_json::json!(["action", "retro"]));

        let _ = fs::remove_dir_all(&dir);
    }
}
