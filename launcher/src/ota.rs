//! Gizlet OS system updates: the Launcher with its CLI, and runtime 1, from
//! gizlet.io's signed releases. A device follows the system update channel in
//! `<prefix>/device/settings/system-channel`: `stable` (`vX.Y.Z` releases, the
//! default) or `dev` (`vX.Y.Z-dev.N` too). Only a card whose boot scripts
//! choose a Launcher by that channel has `/usr/lib/gizlet/features/system-channel`;
//! elsewhere the device follows stable.

use crate::sites;
pub use crate::store::Channel;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

pub mod jobs;

fn store_dir() -> PathBuf {
    crate::profiles::system_device_path("ota")
}
const SIGNERS: &str = "/usr/lib/gizlet/launcher/allowed_signers";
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

fn factory_version() -> Option<&'static str> {
    option_env!("GIZLET_RELEASE_VERSION").filter(|text| version(text).is_some())
}

#[derive(Clone, Debug, Deserialize)]
struct Artifact {
    path: String,
    sha256: String,
    bytes: u64,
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
}

#[derive(Debug, Deserialize)]
struct Manifest {
    schema_version: u32,
    tag: String,
    /// `dev` for a development release, which has no card image; stable ones do not say.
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
    pub runtime_changed: bool,
    pub launcher_changed: bool,
    #[cfg(target_os = "linux")]
    origin: String,
    #[cfg(target_os = "linux")]
    allow_http: bool,
    /// The release's folder on the device, laid out as on the site, instead of the site.
    #[cfg(target_os = "linux")]
    local: Option<PathBuf>,
    runtime: Artifact,
    launcher: Artifact,
}

impl Offer {
    pub fn bytes(&self) -> u64 {
        self.launcher.bytes + if self.runtime_changed { self.runtime.bytes } else { 0 }
    }

    #[doc(hidden)]
    pub fn for_test(tag: &str, runtime_changed: bool, launcher_changed: bool, runtime_bytes: u64, launcher_bytes: u64) -> Self {
        Self {
            tag: tag.into(),
            runtime_changed,
            launcher_changed,
            #[cfg(target_os = "linux")]
            origin: sites::CANONICAL.into(),
            #[cfg(target_os = "linux")]
            allow_http: false,
            #[cfg(target_os = "linux")]
            local: None,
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

#[derive(Clone, Debug)]
pub struct Installed {
    pub launcher: String,
    pub runtime: Option<String>,
    pub runtime_tag: Option<String>,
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
    Runtime(u8),
    Launcher(u8),
    Verify,
}

/// A Gizlet OS release: `MAJOR.MINOR.PATCH`, or `MAJOR.MINOR.PATCH-dev.N` from the dev
/// channel, which ranks below the release it leads to and above the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    core: [u32; 3],
    dev: Option<u32>,
}

impl Version {
    pub fn channel(self) -> Channel {
        if self.dev.is_some() { Channel::Dev } else { Channel::Stable }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // A release ranks above its development builds: None above every Some.
        self.core.cmp(&other.core).then_with(|| match (self.dev, other.dev) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(&b),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A number as release versions write it: 1 to 9 digits, no leading zero.
fn number(field: &str) -> Option<u32> {
    if field.is_empty() || field.len() > 9 || (field.len() > 1 && field.starts_with('0')) || !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

pub fn version(text: &str) -> Option<Version> {
    let (core, dev) = match text.split_once('-') {
        Some((core, build)) => (core, Some(number(build.strip_prefix("dev.")?)?)),
        None => (text, None),
    };
    let mut fields = core.split('.');
    let mut parts = [0; 3];
    for part in &mut parts {
        *part = number(fields.next()?)?;
    }
    fields.next().is_none().then_some(Version { core: parts, dev })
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
    channel_in(&crate::apps::prefix())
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

/// Makes the device follow `channel` for system updates. The next boot runs the newest
/// installed Launcher on it: back on stable, the newest stable one installed. Settings and
/// `gizlet system ota channel` both come here.
pub fn set_channel(channel: Channel) -> Result<(), String> {
    if !channel_supported() {
        return Err("This card does not support system update channels; update the card first".into());
    }
    follow_channel(&crate::apps::prefix(), channel)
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
    crate::write_atomic(&path, format!("{channel}\n").as_bytes()).map_err(error)
}

fn tag_from_version(release: &str) -> Option<String> {
    version(release).map(|_| format!("v{release}"))
}

fn launcher_bundle_version(root: &Path) -> Option<String> {
    let manifest = fs::read_to_string(root.join("manifest")).ok()?;
    let mut fields = manifest.split_whitespace();
    if fields.next()? != "gizlet-launcher-2" {
        return None;
    }
    let release = fields.next()?;
    version(release).map(|_| release.to_owned())
}

pub fn launcher_release_tag() -> Option<String> {
    let bundle_version = |exe: &Path| {
        let exe = exe.canonicalize().ok()?;
        launcher_bundle_version(exe.parent()?.parent()?)
    };
    std::env::args_os().next()
        .and_then(|exe| bundle_version(Path::new(&exe)))
        .or_else(|| std::env::current_exe().ok().and_then(|exe| bundle_version(&exe)))
        .and_then(|release| tag_from_version(&release))
        .or_else(|| factory_version().and_then(tag_from_version))
}

fn valid_runtime_id(id: &str) -> bool {
    let Some((abi, digest)) = id.split_once('-') else { return false };
    let Some(abi) = abi.strip_prefix('r') else { return false };
    number(abi).is_some_and(|n| n >= 1)
        && digest.len() == 8
        && digest.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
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
    let current = crate::profiles::system_device_path("runtime/1-current");
    let base = crate::profiles::system_device_path("runtime/1");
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
    let output = crate::process::isolate_child(&mut cmd).output().ok()?;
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
        let _ = crate::write_atomic(&cache_path, &body);
    }
    Some(sha256)
}

/// Cached SHA-256 of the running Runtime SquashFS image, for desktop LAN updates.
pub(crate) fn running_runtime_sha256(prefix: &Path) -> Option<String> {
    let root = runtime_root();
    runtime_hash_cached(prefix, &runtime_image_path(&root))
}

/// Fast startup version of [`installed`] that reads only release tags and OTA
/// state without hashing the 80-250 MiB Runtime SquashFS image.
pub fn installed_fast() -> Installed {
    let launcher = running_launcher();
    let failed = fs::read_to_string(store_dir().join("failed")).ok()
        .map(|text| text.trim().to_owned()).filter(|tag| valid_tag(tag));
    let pending = pointer("pending").and_then(|generation| generation.rsplit_once('.').map(|(tag, _)| tag.to_owned()));
    let root = runtime_root();
    Installed {
        launcher,
        runtime: None,
        runtime_tag: runtime_release_tag(&root),
        pending,
        failed,
    }
}

pub fn installed() -> Installed {
    let mut info = installed_fast();
    let root = runtime_root();
    info.runtime = runtime_hash_cached(&crate::apps::prefix(), &runtime_image_path(&root));
    info
}

fn run(command: &mut Command, error: &str) -> Result<(), String> {
    crate::process::isolate_child(command);
    if !command.status().map_err(|err| format!("{error}: {err}"))?.success() {
        return Err(error.into());
    }
    Ok(())
}

struct Temp(PathBuf);

impl Temp {
    fn new(template: &Path) -> Result<Self, String> {
        let mut cmd = Command::new("mktemp");
        cmd.arg("-d").arg(template);
        let output = crate::process::isolate_child(&mut cmd).output().map_err(error)?;
        if !output.status.success() {
            return Err("Cannot create update staging directory".into());
        }
        let path = String::from_utf8(output.stdout).map_err(error)?;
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
) -> Result<(), String> {
    let cdn = release_cdn_url(url);
    // Unsigned OTA API metadata (cdn == None) uses DualSanVerifier via reqwest so both the IP
    // and logical mirror DNS SAN are verified, and 3xx/4xx/5xx/timeouts fall back cleanly to curl.
    if cdn.is_none() {
        if let Some(candidate) = crate::mirror_ip::candidate_ip_url(url, None) {
            if crate::mirror_ip::dual_san_fetch_to_file(&candidate, destination, max_bytes, device_id) {
                return Ok(());
            }
            let _ = fs::remove_file(destination);
            crate::mirror_ip::record_fallback(&candidate.logical_host);
        }
    }
    let mut ip_candidate = cdn.as_ref().and_then(|_| crate::mirror_ip::candidate_ip_url(url, None));
    let mut endpoint = ip_candidate
        .as_ref()
        .map_or_else(|| url.to_string(), |candidate| candidate.url.clone());
    let mut redirected = false;
    let mut resigned = false;
    let mut fell_back_to_domain = false;
    loop {
        let mut curl = Command::new("curl");
        crate::process::isolate_scoped_child(&mut curl);
        let proto = if allow_http { "=http,https" } else { "=https" };
        curl.args(["-q", "-g", "-fsS", "--proto", proto, "--proto-redir", proto, "--connect-timeout", "15",
            "--max-time", if max_bytes <= 64 * 1024 { "30" } else { "1200" }, "--speed-limit", "1024", "--speed-time", "30",
            "--retry", "2", "--retry-all-errors", "--retry-max-time", "20",
            "--max-filesize", &max_bytes.to_string(),
            "-A", crate::http::user_agent()]);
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
                .stdout(File::create(&status).map_err(error)?);
        }
        curl.arg("--output").arg(destination).arg("--").arg(&endpoint);
        if let Err(err) = run_download(&mut curl, destination, max_bytes, &mut progress) {
            if cdn.is_some() {
                let response = fs::read(&status).ok();
                let _ = fs::remove_file(&status);
                // A signed CDN URL may expire before a retry completes; ask gizlet.cc once
                // for a fresh redirect instead of looping on the expired token.
                if redirected && !resigned && err != CANCELLED
                    && response.as_deref().is_some_and(|r| r.starts_with(b"403\n"))
                {
                    let _ = fs::remove_file(destination);
                    resigned = true;
                    redirected = false;
                    ip_candidate = crate::mirror_ip::candidate_ip_url(url, None);
                    endpoint = ip_candidate
                        .as_ref()
                        .map_or_else(|| url.to_string(), |candidate| candidate.url.clone());
                    continue;
                }
            }
            if !redirected && !fell_back_to_domain && err != CANCELLED {
                if let Some(candidate) = ip_candidate.take() {
                    let _ = fs::remove_file(destination);
                    let _ = fs::remove_file(&status);
                    crate::mirror_ip::record_fallback(&candidate.logical_host);
                    fell_back_to_domain = true;
                    endpoint = url.to_string();
                    continue;
                }
            }
            return Err(err);
        }
        let Some(target) = cdn.as_deref() else { return Ok(()) };
        let response = fs::read(&status).map_err(error)?;
        let _ = fs::remove_file(&status);
        if response.starts_with(b"200\n") {
            return Ok(());
        }
        if redirected {
            return Err("Unexpected release redirect".into());
        }
        if let Some(next) = cdn_redirect_target(&response, target) {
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
                crate::mirror_ip::record_fallback(&candidate.logical_host);
                fell_back_to_domain = true;
                endpoint = url.to_string();
                continue;
            }
        }
        return Err("Unexpected release redirect".into());
    }
}

fn run_download(
    curl: &mut Command,
    destination: &Path,
    max_bytes: u64,
    progress: &mut Option<(&mut dyn FnMut(u8), &AtomicBool)>,
) -> Result<(), String> {
    let output = if let Some((progress, cancel)) = progress {
        let mut child = curl.stderr(std::process::Stdio::piped()).spawn().map_err(error)?;
        let mut last = 0;
        while child.try_wait().map_err(error)?.is_none() {
            if cancel.load(Ordering::Acquire) {
                crate::process::kill_process_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(CANCELLED.into());
            }
            let bytes = fs::metadata(destination).map_or(0, |metadata| metadata.len());
            let percent = (bytes.min(max_bytes) * 100 / max_bytes) as u8;
            if percent != last {
                progress(percent);
                last = percent;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        child.wait_with_output().map_err(error)?
    } else {
        curl.output().map_err(error)?
    };
    if !output.status.success() {
        eprintln!("Gizlet OTA: {}", redact_url_queries(String::from_utf8_lossy(&output.stderr).trim()));
        return Err("Download failed".into());
    }
    Ok(())
}

fn verify_manifest(manifest: &Path, signature: &Path) -> Result<(), String> {
    run(
        Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f", SIGNERS, "-I", "launcher", "-n", "gizlet-launcher", "-s"])
            .arg(signature)
            .stdin(File::open(manifest).map_err(error)?)
            .stdout(std::process::Stdio::null()),
        "Release signature verification failed",
    )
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

fn offer(manifest: Manifest, tag: &str, current: &Installed) -> Result<CheckOutcome, String> {
    if manifest.schema_version == 0 || manifest.tag != tag || !valid_tag(tag) {
        return Err("Unexpected release manifest".into());
    }
    let installed_version = version(&current.launcher);
    let candidate_version = version(&tag[1..]);
    if manifest.schema_version > 1 {
        if candidate_version < installed_version {
            return Ok(CheckOutcome::Current);
        }
        return Ok(CheckOutcome::NeedsReflash {
            tag: tag.into(),
            required_protocol: future_required_protocol(manifest.ota.as_ref()),
        });
    }
    // A development release says so, and only one does.
    let dev = tag.contains('-');
    if dev != (manifest.channel.as_deref() == Some("dev")) || manifest.channel.as_deref().is_some_and(|c| c != "dev" && c != "stable") {
        return Err("Unexpected release manifest".into());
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
        if arch.is_some_and(|a| a != "aarch64") || protocol < OTA_PROTOCOL || runtime_abi < RUNTIME_ABI {
            return Err("Release does not support this device or OTA protocol".into());
        }
        if candidate_version < installed_version {
            return Ok(CheckOutcome::Current);
        }
        if protocol > OTA_PROTOCOL || runtime_abi > RUNTIME_ABI {
            return Ok(CheckOutcome::NeedsReflash {
                tag: tag.into(),
                required_protocol: protocol,
            });
        }
    }
    let ota: Metadata = serde_json::from_value(ota_value).map_err(error)?;
    if ota.arch != "aarch64" || ota.protocol < OTA_PROTOCOL || ota.runtime_abi < RUNTIME_ABI {
        return Err("Release does not support this device or OTA protocol".into());
    }
    if candidate_version < installed_version {
        return Ok(CheckOutcome::Current);
    }
    let (Some(runtime), Some(launcher)) = (ota.runtime, ota.launcher) else {
        return Err("Release does not support this device or OTA protocol".into());
    };
    if !artifact_valid(&runtime, "runtime/gizlet-runtime-1.sqfs", RUNTIME_LIMIT) ||
        !artifact_valid(&launcher, &format!("launcher/gizlet-launcher-{launcher_version}.gizlet"), LAUNCHER_LIMIT)
    {
        return Err("Release does not support this device or OTA protocol".into());
    }
    let runtime_changed = current.runtime.as_ref() != Some(&runtime.sha256);
    let launcher_changed = candidate_version > installed_version;
    if runtime_changed || launcher_changed {
        Ok(CheckOutcome::Available(Offer {
            tag: tag.into(),
            runtime_changed,
            launcher_changed,
            #[cfg(target_os = "linux")]
            origin: sites::CANONICAL.into(),
            #[cfg(target_os = "linux")]
            allow_http: false,
            #[cfg(target_os = "linux")]
            local: None,
            runtime,
            launcher,
        }))
    } else {
        Ok(CheckOutcome::Current)
    }
}

pub fn check(current: &Installed) -> Result<CheckOutcome, String> {
    check_at(current, &sites::current(&crate::apps::prefix()).origin(), channel())
}

pub(crate) fn origin_for_target(target: &str) -> Result<String, String> {
    origin_for_target_with_override(target, sites::env_override().as_deref())
}

pub(crate) fn origin_for_target_with_override(target: &str, mirror_override: Option<&str>) -> Result<String, String> {
    if let Some(origin) = sites::parse_mirror_origin(target) {
        let effective = mirror_override
            .and_then(sites::parse_mirror_origin)
            .or_else(sites::env_override);
        if origin.starts_with("https://") || effective.as_deref() == Some(origin.as_str()) {
            return Ok(origin);
        }
        return Err("Invalid update mirror origin".into());
    }
    if target.is_empty() || sites::mirror_domain(target).as_deref() != Some(target) {
        return Err("Invalid update mirror domain".into());
    }
    Ok(format!("https://{target}"))
}

/// Checks the system update channel for a newer release, from `host`.
/// Lazily computes & caches the Runtime SquashFS SHA-256 if `current` was read via [`installed_fast`].
pub fn check_with_host(current: &Installed, host: &str) -> Result<CheckOutcome, String> {
    let origin = origin_for_target(host)?;
    let mut resolved;
    let effective = if current.runtime.is_none() {
        resolved = current.clone();
        let root = runtime_root();
        resolved.runtime = runtime_hash_cached(&crate::apps::prefix(), &runtime_image_path(&root));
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

fn check_at(current: &Installed, origin: &str, channel: Channel) -> Result<CheckOutcome, String> {
    let work = Temp::new(Path::new("/tmp/gizlet-ota.XXXXXX"))?;
    let latest_file = work.0.join("latest.json");
    let prefix = crate::apps::prefix();
    let device_id = sites::current(&prefix)
        .is_official_origin(origin)
        .then(|| crate::store::Store::new(&crate::apps::Library::new(prefix)).device_id().ok())
        .flatten();
    let latest = latest_url(origin, channel);
    download_with_http(&latest, &latest_file, 4096, None, sites::allow_plain_http(&latest), device_id.as_deref())?;
    let release: LatestRelease = serde_json::from_reader(File::open(&latest_file).map_err(error)?).map_err(error)?;
    let tag = release.tag.as_str();
    let base = format!("/assets/releases/{tag}");
    let manifest_path = format!("{base}/manifest.json");
    let matches = |url: &str, path: &str| [origin, sites::CANONICAL].into_iter()
        .any(|host| url.strip_prefix(host) == Some(path));
    // Stable never offers a development release, whatever the server says.
    let on_channel = tag.strip_prefix('v').and_then(version).is_some_and(|v| channel == Channel::Dev || v.channel() == Channel::Stable);
    if !valid_tag(tag) || !on_channel || !matches(&release.manifest_url, &manifest_path) {
        return Err("Invalid release URL".into());
    }
    let signature_path = format!("{manifest_path}.sig");
    let has_signature = release.signature_url.as_deref().is_some_and(|url| matches(url, &signature_path));
    read_offer_with_http(current, origin, tag, &work, has_signature, sites::allow_plain_http(origin))
}

fn read_offer_with_http(
    current: &Installed,
    origin: &str,
    tag: &str,
    work: &Temp,
    has_signature: bool,
    allow_http: bool,
) -> Result<CheckOutcome, String> {
    let manifest_path = format!("/assets/releases/{tag}/manifest.json");
    let manifest_file = work.0.join("manifest.json");
    download_with_http(&format!("{origin}{manifest_path}"), &manifest_file, 64 * 1024, None, allow_http, None)?;
    let manifest: Manifest = serde_json::from_reader(File::open(&manifest_file).map_err(error)?).map_err(error)?;
    if manifest.ota.is_some() || manifest.schema_version > 1 {
        if !has_signature {
            return Err("Invalid release signature URL".into());
        }
        let signature = work.0.join("manifest.json.sig");
        download_with_http(&format!("{origin}{manifest_path}.sig"), &signature, 4096, None, allow_http, None)?;
        verify_manifest(&manifest_file, &signature)?;
    }
    let outcome = offer(manifest, tag, current)?;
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
fn verify_file(artifact: &Artifact, path: &Path) -> Result<(), String> {
    if fs::metadata(path).map_err(error)?.len() != artifact.bytes || hash(path).map_err(error)? != artifact.sha256 {
        return Err("Update file checksum mismatch".into());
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
) -> Result<(), String> {
    // A release on the device is linked into the stage, on the same filesystem, or else copied.
    if let Some(dir) = &offer.local {
        let source = dir.join(&artifact.path);
        if fs::hard_link(&source, path).is_err() {
            fs::copy(&source, path).map_err(|err| format!("{}: {err}", artifact.path))?;
        }
        progress(100);
        return verify_file(artifact, path);
    }
    let url = format!("{}/assets/releases/{}/{}", offer.origin, offer.tag, artifact.path);
    download_with_http(&url, path, artifact.bytes, Some((&mut progress, cancel)), offer.allow_http, None)?;
    verify_file(artifact, path)
}

#[cfg(target_os = "linux")]
fn persist(path: &Path) -> Result<(), String> {
    run(Command::new("sync").arg("-f").arg(path), "Cannot save update to the card")
}

/// Downloads and stages the offer for the next boot. Setting `cancel` stops
/// the downloads with [`CANCELLED`]; once verifying begins, it is ignored.
#[cfg(target_os = "linux")]
pub fn install(offer: &Offer, cancel: &AtomicBool, mut progress: impl FnMut(Progress)) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::symlink;

    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    if !Path::new("/run/gizlet-data.ready").is_file() {
        return Err("The data partition is not mounted".into());
    }
    let guard = File::create("/run/gizlet-ota.lock").map_err(error)?;
    if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("An update is already in progress".into());
    }
    if pointer("pending").is_some() {
        return Err("Restart to finish the pending update".into());
    }
    let store_buf = store_dir();
    let store = store_buf.as_path();
    fs::create_dir_all(store).map_err(error)?;
    // Apps without root pass through to the Launcher's CLI and the Runtime here.
    crate::accounts::set_mode(store, 0o711).map_err(error)?;
    let current = pointer("current");
    let previous = pointer("previous");
    // The newest stable release stays too, so a device back on stable starts it without a download.
    let stable = newest_stable_generation(store);
    for entry in fs::read_dir(store).map_err(error)? {
        let entry = entry.map_err(error)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if (valid_generation(name) || name.starts_with(".stage.")) && entry.file_type().map_err(error)?.is_dir()
            && Some(name) != current.as_deref() && Some(name) != previous.as_deref() && Some(name) != stable.as_deref()
            && !crate::process::isolate_child(Command::new("mountpoint").arg("-q").arg(entry.path().join("root")))
                .status().map_err(error)?.success()
        {
            fs::remove_dir_all(entry.path()).map_err(error)?;
        }
    }
    let work = Temp::new(&store.join(".stage.XXXXXX"))?;
    let image = work.0.join("image.sqfs");
    let bundle = work.0.join("launcher.gizlet");
    progress(Progress::Runtime(0));
    if !offer.runtime_changed && fs::hard_link(runtime_image_path(&runtime_root()), &image).is_ok() {
        verify_file(&offer.runtime, &image)?;
    } else {
        fetch_artifact(offer, &offer.runtime, &image, cancel, |percent| progress(Progress::Runtime(percent)))?;
    }
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    progress(Progress::Launcher(0));
    fetch_artifact(offer, &offer.launcher, &bundle, cancel, |percent| progress(Progress::Launcher(percent)))?;
    progress(Progress::Verify);
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    run(
        Command::new("/usr/lib/gizlet/launcher-release")
            .arg("stage").arg(&bundle).arg(work.0.join("launcher")).arg(&offer.tag[1..]),
        "Launcher bundle verification failed",
    )?;
    fs::remove_file(bundle).map_err(error)?;
    fs::create_dir(work.0.join("root")).map_err(error)?;
    let legacy_runtime = fs::read_link(crate::profiles::system_device_path("runtime/1-current")).unwrap_or_default();
    fs::write(work.0.join("legacy-runtime"), legacy_runtime.as_os_str().as_encoded_bytes()).map_err(error)?;
    run(
        Command::new("/usr/lib/gizlet/gizlet-runtime").arg("trial").arg(&work.0),
        "Runtime and Launcher compatibility check failed",
    )?;
    run(Command::new("umount").arg(work.0.join("root")), "Cannot unmount the staged Runtime")?;
    let staging = work.0.file_name().and_then(|name| name.to_str()).ok_or("Invalid staging path")?;
    let suffix = staging.strip_prefix(".stage.").ok_or("Invalid staging directory")?;
    let generation = format!("{}.{suffix}", offer.tag);
    crate::accounts::set_mode(&work.0, 0o711).map_err(error)?;
    persist(&work.0)?;
    fs::rename(&work.0, store.join(&generation)).map_err(error)?;
    let next = store.join("pending.new");
    if let Err(err) = fs::remove_file(&next) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(error(err));
        }
    }
    symlink(&generation, &next).map_err(error)?;
    fs::rename(next, store.join("pending")).map_err(error)?;
    persist(store)?;
    if let Err(err) = crate::freq::reset_on_device() {
        eprintln!("Gizlet OTA: failed to reset boot clock flags: {err}");
    }
    crate::inbox::describe_device(&crate::apps::prefix());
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

/// Stages the release `tag` from `dir`, a folder on the data partition laid out as
/// `<site>/assets/releases/<tag>/` (`manifest.json`, `manifest.json.sig` and the two files its
/// `ota` field names), for the next restart, as [`install`] stages a download: the manifest's
/// signature must verify with the built-in key, and the Runtime image and Launcher bundle must
/// match its sizes and SHA-256 hashes. The Launcher keeps the previous pair until the new one
/// starts, as for any system update.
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
    let dev = version(tag.strip_prefix('v').unwrap_or("")).is_some_and(|release| release.channel() == Channel::Dev);
    if dev && channel() == Channel::Stable {
        return Err((LocalFailure::Invalid, format!("{tag} is a development release; this device follows stable system updates")));
    }
    let current = installed();
    // Staged by an apply cut short before it recorded so.
    if current.pending.as_deref() == Some(tag) {
        return Ok(LocalStaged::Staged);
    }
    let mut offer = match offer(manifest, tag, &current).map_err(|err| (LocalFailure::Invalid, err))? {
        CheckOutcome::Available(offer) => offer,
        CheckOutcome::Current => {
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
    // Staging checks each file against the manifest as it takes it.
    offer.local = Some(dir.to_path_buf());
    install(&offer, &AtomicBool::new(false), |_| {}).map_err(|err| {
        let kind = match err.as_str() {
            "An update is already in progress" | "Restart to finish the pending update" => LocalFailure::Busy,
            "Launcher bundle verification failed" => LocalFailure::Signature,
            "Update file checksum mismatch" => LocalFailure::Checksum,
            _ if err.contains("No space left on device") || err.contains("os error 28") => LocalFailure::Space,
            _ => LocalFailure::Failed,
        };
        (kind, err)
    })?;
    Ok(LocalStaged::Staged)
}

#[cfg(not(target_os = "linux"))]
pub fn stage_local(_: &Path, _: &str) -> Result<LocalStaged, (LocalFailure, String)> {
    Err((LocalFailure::Failed, "system updates need Gizlet OS".into()))
}

/// The installed generation of the newest stable release in `store` whose Launcher started
/// (gizlet-ota-boot marks it `confirmed`; a rolled-back one has no mark), by its directory name.
#[cfg(any(target_os = "linux", test))]
fn newest_stable_generation(store: &Path) -> Option<String> {
    fs::read_dir(store).ok()?.flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| entry.path().join("confirmed").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| valid_generation(name))
        .filter_map(|name| {
            let release = version(name.rsplit_once('.')?.0.strip_prefix('v')?)?;
            (release.channel() == Channel::Stable).then_some((release, name))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, name)| name)
}

fn runtime_image_path(root: &Path) -> PathBuf {
    if root.ends_with("root") { root.with_file_name("image.sqfs") } else { root.with_extension("sqfs") }
}

#[cfg(not(target_os = "linux"))]
pub fn install(_: &Offer, _: &AtomicBool, _: impl FnMut(Progress)) -> Result<(), String> {
    Err("OTA requires Gizlet OS".into())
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
            println!("Launcher: {}\nRuntime 1: {}\nRuntime release: {}\nChannel: {}",
                launcher.as_deref().unwrap_or(&current.launcher),
                current.runtime.as_deref().unwrap_or("unknown"),
                current.runtime_tag.as_deref().unwrap_or("unknown"),
                channel());
            if let Some(tag) = current.pending { println!("Pending restart: {tag}"); }
            if let Some(tag) = current.failed { println!("Rolled back: {tag}"); }
        }
        [action] if action == "channel" => println!("{}", channel()),
        [action, name] if action == "channel" => {
            let to = Channel::parse(name).ok_or("The system update channel is stable or dev")?;
            set_channel(to)?;
            println!("System updates follow the {to} channel; the next boot starts the newest Launcher installed on it");
        }
        [action] if action == "check" => {
            match check(&current)? {
                CheckOutcome::Available(offer) => println!("Available: {} (Runtime: {}, Launcher: {}, {} bytes)", offer.tag, offer.runtime_changed, offer.launcher_changed, offer.bytes()),
                CheckOutcome::NeedsReflash { tag, required_protocol } => println!("Reflash required: {tag} (OTA protocol {required_protocol})"),
                CheckOutcome::Current => println!("No update available"),
            }
        }
        [action, tag] if action == "install" => {
            let offer = match check(&current)? {
                CheckOutcome::Available(offer) if &offer.tag == tag => offer,
                CheckOutcome::NeedsReflash { tag: ref needed, required_protocol } if needed == tag => {
                    return Err(format!("{tag} requires reflashing the card (OTA protocol {required_protocol})"));
                }
                _ => return Err("That release is no longer offered. Check for updates again.".into()),
            };
            install(&offer, &AtomicBool::new(false), |phase| match phase {
                Progress::Runtime(0) => println!("Preparing Runtime"),
                Progress::Launcher(0) => println!("Downloading Launcher"),
                Progress::Verify => println!("Verifying and staging"),
                _ => {}
            })?;
            println!("Restart to finish installing {tag}");
        }
        _ => return Err("usage: gizlet system ota status|check|install TAG|channel [stable|dev]".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        Installed { launcher: "1.0.9".into(), runtime: Some("a".repeat(64)), runtime_tag: None, pending: None, failed: None }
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
        let CheckOutcome::Available(update) = offer(manifest(), "v1.0.10", &installed).unwrap() else {
            panic!("expected Available");
        };
        assert!(update.launcher_changed);
        assert!(!update.runtime_changed);
        installed.launcher = "1.0.10".into();
        assert!(matches!(offer(manifest(), "v1.0.10", &installed).unwrap(), CheckOutcome::Current));
        installed.runtime = Some("c".repeat(64));
        let CheckOutcome::Available(update) = offer(manifest(), "v1.0.10", &installed).unwrap() else {
            panic!("expected Available");
        };
        assert!(!update.launcher_changed);
        assert!(update.runtime_changed);
        installed.launcher = "1.0.11".into();
        assert!(matches!(offer(manifest(), "v1.0.10", &installed).unwrap(), CheckOutcome::Current));
    }

    #[test]
    fn refuses_unexpected_release_path_architecture_protocol_and_abi() {
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL - 1);
        assert!(offer(wrong, "v1.0.10", &current()).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["runtime"]["path"] = serde_json::json!("../gizlet-runtime-1.sqfs");
        assert!(offer(wrong, "v1.0.10", &current()).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["arch"] = serde_json::json!("x86_64");
        assert!(offer(wrong, "v1.0.10", &current()).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap()["runtime_abi"] = serde_json::json!(0);
        assert!(offer(wrong, "v1.0.10", &current()).is_err());
        let mut wrong = manifest();
        wrong.ota.as_mut().unwrap().as_object_mut().unwrap().remove("arch");
        assert!(offer(wrong, "v1.0.10", &current()).is_err());
        let mut wrong = manifest();
        wrong.schema_version = 0;
        assert!(offer(wrong, "v1.0.10", &current()).is_err());
        assert!(offer(manifest(), "v1.0.11", &current()).is_err());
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
            offer(future_proto, "v1.0.10", &current()).unwrap(),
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
            offer(future_shape, "v1.0.10", &current()).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 2
        ));

        // Explicit wrong arch is still rejected even when protocol is higher.
        let mut wrong_arch = manifest();
        wrong_arch.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL + 1);
        wrong_arch.ota.as_mut().unwrap()["arch"] = serde_json::json!("x86_64");
        assert!(offer(wrong_arch, "v1.0.10", &current()).is_err());

        let mut future_abi = manifest();
        future_abi.ota.as_mut().unwrap()["runtime_abi"] = serde_json::json!(RUNTIME_ABI + 1);
        future_abi.ota.as_mut().unwrap()["launcher"] = serde_json::json!({"v2": true});
        assert!(matches!(
            offer(future_abi, "v1.0.10", &current()).unwrap(),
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
            offer(future_schema, "v1.0.10", &current()).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 3
        ));

        let future_schema_no_ota: Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "tag": "v1.0.10"
        })).unwrap();
        assert!(matches!(
            offer(future_schema_no_ota, "v1.0.10", &current()).unwrap(),
            CheckOutcome::NeedsReflash { ref tag, required_protocol }
                if tag == "v1.0.10" && required_protocol == OTA_PROTOCOL + 1
        ));

        let mut newer_installed = current();
        newer_installed.launcher = "1.0.11".into();
        let older_schema: Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "tag": "v1.0.10"
        })).unwrap();
        assert!(matches!(offer(older_schema, "v1.0.10", &newer_installed).unwrap(), CheckOutcome::Current));

        // An older version than installed never asks to reflash even if protocol is higher.
        let mut older = manifest();
        older.ota.as_mut().unwrap()["protocol"] = serde_json::json!(OTA_PROTOCOL + 1);
        assert!(matches!(offer(older, "v1.0.10", &newer_installed).unwrap(), CheckOutcome::Current));
    }

    /// A development release's manifest: `channel: "dev"`, no card image.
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
        let CheckOutcome::Available(update) = offer(dev_manifest("v1.0.10-dev.4"), "v1.0.10-dev.4", &installed).unwrap() else {
            panic!("expected Available");
        };
        assert!(update.launcher_changed);
        installed.launcher = "1.0.10-dev.4".into();
        assert!(matches!(offer(dev_manifest("v1.0.10-dev.4"), "v1.0.10-dev.4", &installed).unwrap(), CheckOutcome::Current));
        // The stable release a dev build led to is newer; an older dev build is not.
        assert!(matches!(
            offer(manifest(), "v1.0.10", &installed).unwrap(),
            CheckOutcome::Available(u) if u.launcher_changed
        ));
        installed.launcher = "1.0.10".into();
        assert!(matches!(offer(dev_manifest("v1.0.10-dev.9"), "v1.0.10-dev.9", &installed).unwrap(), CheckOutcome::Current));
    }

    #[test]
    fn a_release_says_whether_it_is_a_development_one() {
        // A dev tag needs the dev manifest, and a stable one must not claim to be dev.
        let mut unlabelled = dev_manifest("v1.0.10-dev.4");
        unlabelled.channel = None;
        assert!(offer(unlabelled, "v1.0.10-dev.4", &current()).is_err());
        let mut relabelled = manifest();
        relabelled.channel = Some("dev".into());
        assert!(offer(relabelled, "v1.0.10", &current()).is_err());
        let mut stable = manifest();
        stable.channel = Some("stable".into());
        assert!(offer(stable, "v1.0.10", &current()).is_ok());
        // The dev manifest as dev-release.yml writes it: a channel and no boards.
        let written: Manifest = serde_json::from_str(r#"{"schema_version":1,"tag":"v0.4.59-dev.2","channel":"dev","commit":"0123456789abcdef0123456789abcdef01234567",
            "runtime":{"arm64":"runtime/gizlet-runtime-1.sqfs"},"launcher":{"arm64":"launcher/gizlet-launcher-0.4.59-dev.2.gizlet"},
            "ota":{"protocol":3,"arch":"aarch64","runtime_abi":1,
              "runtime":{"path":"runtime/gizlet-runtime-1.sqfs","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","bytes":1},
              "launcher":{"path":"launcher/gizlet-launcher-0.4.59-dev.2.gizlet","sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","bytes":1}}}"#).unwrap();
        let mut installed = current();
        installed.launcher = "0.4.58".into();
        let CheckOutcome::Available(update) = offer(written, "v0.4.59-dev.2", &installed).unwrap() else {
            panic!("expected Available");
        };
        assert_eq!(update.tag, "v0.4.59-dev.2");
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
    fn keeps_the_newest_stable_generation() {
        let work = Temp::new(&std::env::temp_dir().join("gizlet-generations.XXXXXX")).unwrap();
        assert_eq!(newest_stable_generation(&work.0), None);
        for name in ["v0.4.57.aaaaaa", "v0.4.58.bbbbbb", "v0.4.59-dev.3.cccccc", "v0.4.59-dev.4.dddddd", ".stage.eeeeee", "v0.4.99.bad"] {
            fs::create_dir(work.0.join(name)).unwrap();
            fs::write(work.0.join(name).join("confirmed"), "").unwrap();
        }
        fs::write(work.0.join("v0.5.0.ffffff"), "a file, not a generation").unwrap();
        // A newer stable release that was rolled back has no mark: never the one to go back to.
        fs::create_dir(work.0.join("v0.4.60.gggggg")).unwrap();
        assert_eq!(newest_stable_generation(&work.0).as_deref(), Some("v0.4.58.bbbbbb"));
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
}
