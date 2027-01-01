//! Host proxy handlers for `assets.*` (stateless L1 volume/index/scan) and `store.install`.
//!
//! Security boundaries:
//! - `assets.scan` reads ONLY a relative POSIX `rules_path` inside the calling app's own
//!   read-only package root, walking every path component with `O_NOFOLLOW` + same-device
//!   checks and enforcing a hard 2 MiB file size cap. It NEVER writes `asset-rules.json`,
//!   `asset-index.json`, or `asset-bindings.json`.
//! - `store.install` enforces `Permission::StoreInstall`, blocks kids mode, caps batch size,
//!   rejects invalid repo keys and `kind == "runtime"` (or non-app) repos directly, presents
//!   ONE hardware-overlay confirmation showing count/total size/required runtimes, and enqueues
//!   confirmed installs sequentially into `store_jobs`.

use super::{files, Backend, Ctx, Error, ResolvedStoreInstall, StoreInstallResolution};
use crate::confirm::{Action, InstallRequest};
use gizlet_packages::apps::{self, AssetKind, DetectRule};
use gizlet_packages::local_assets::{AssetRuleEntry, AssetRuleSource, ScanMode};
use gizlet_packages::store::{self, Channel};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

/// Maximum byte size allowed for an installer's `rules/asset-rules.json` (2 MiB).
pub const MAX_RULES_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of rule entries accepted in a single `assets.scan` call.
pub const MAX_RULES_ENTRIES: usize = 2_000;
/// Maximum number of matched files returned per `(id, asset)` entry in `assets.scan`.
pub const MAX_MATCHES_PER_ENTRY: usize = 8;
/// Target byte ceiling for the serialized `assets.scan` `result` object, leaving generous
/// headroom under the Host Proxy's 256 KiB (`LINE_MAX`) NDJSON framing limit.
pub const MAX_SCAN_RESPONSE_BYTES: usize = 192 * 1024;
/// Maximum number of repository keys accepted in a single `store.install` call.
pub const MAX_INSTALL_REPOS: usize = 200;

#[derive(Deserialize)]
struct InstallerRulesFile {
    schema: u32,
    #[serde(default)]
    #[allow(dead_code)]
    slug: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    platform: Option<String>,
    #[serde(default)]
    entries: Vec<InstallerRuleEntry>,
}

#[derive(Deserialize)]
struct InstallerRuleEntry {
    #[serde(default)]
    repo: String,
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    names: BTreeMap<String, String>,
    asset: String,
    #[serde(default)]
    kind: AssetKind,
    #[serde(default)]
    detect: Vec<DetectRule>,
}

fn opt_volume<'a>(map: &'a Map<String, Value>) -> Result<Option<&'a str>, Error> {
    match map.get("volume") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && !s.contains('\0') => Ok(Some(s.as_str())),
        _ => Err(Error::invalid("volume must be a non-empty string")),
    }
}

fn opt_mode(map: &Map<String, Value>) -> Result<ScanMode, Error> {
    match map.get("mode") {
        None | Some(Value::Null) => Ok(ScanMode::Fast),
        Some(Value::String(s)) => match s.as_str() {
            "fast" => Ok(ScanMode::Fast),
            "deep" => Ok(ScanMode::Deep),
            other => Err(Error::invalid(format!("mode {other:?} must be \"fast\" or \"deep\""))),
        },
        _ => Err(Error::invalid("mode must be \"fast\" or \"deep\"")),
    }
}

/// Validates a relative POSIX path inside the calling app's package root.
fn parse_relative_rules_path(raw: &str) -> Result<Vec<&str>, Error> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.ends_with('/')
        || raw.contains('\0')
        || raw.contains('\\')
    {
        return Err(Error::invalid("rules_path must be a relative POSIX path inside the app package"));
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(Error::invalid("rules_path must not contain empty, '.' or '..' segments"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(Error::invalid("rules_path must not be empty"));
    }
    Ok(parts)
}

fn fstat_fd(fd: i32) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { st.assume_init() })
}

fn open_dir_nofollow(parent_fd: Option<i32>, name: &CString, follow_root: bool) -> io::Result<OwnedFd> {
    let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    if !follow_root {
        flags |= libc::O_NOFOLLOW;
    }
    let fd = match parent_fd {
        Some(dir_fd) => unsafe { libc::openat(dir_fd, name.as_ptr(), flags) },
        None => unsafe { libc::open(name.as_ptr(), flags) },
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_file_nofollow(dir_fd: i32, name: &CString) -> io::Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = unsafe { libc::openat(dir_fd, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn path_cstring(path: &Path) -> Result<CString, Error> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| Error::invalid("path contains NUL byte"))
}

fn read_package_rules_file(app_dir: &Path, rules_path: &str) -> Result<Vec<u8>, Error> {
    let parts = parse_relative_rules_path(rules_path)?;
    let canon_root = fs::canonicalize(app_dir)
        .map_err(|e| Error::not_found(format!("app package directory unavailable: {e}")))?;
    let root_c = path_cstring(&canon_root)?;
    let mut current_dir = open_dir_nofollow(None, &root_c, true)
        .map_err(|e| Error::not_found(format!("cannot open app package root: {e}")))?;
    let root_stat = fstat_fd(current_dir.as_raw_fd())
        .map_err(|e| Error::io(format!("cannot stat app package root: {e}")))?;

    let (parents, file_seg) = parts.split_at(parts.len() - 1);
    for seg in parents {
        let seg_c = CString::new(*seg).map_err(|_| Error::invalid("rules_path contains NUL byte"))?;
        let next = open_dir_nofollow(Some(current_dir.as_raw_fd()), &seg_c, false).map_err(|e| {
            match e.raw_os_error() {
                Some(libc::ELOOP) => Error::invalid("rules_path must not traverse symbolic links"),
                Some(libc::ENOENT) => Error::not_found(format!("rules_path {rules_path:?} not found")),
                Some(libc::ENOTDIR) => Error::invalid(format!("rules_path {rules_path:?} is not a valid directory path")),
                _ => Error::io(format!("cannot open {rules_path:?}: {e}")),
            }
        })?;
        let st = fstat_fd(next.as_raw_fd())
            .map_err(|e| Error::io(format!("cannot stat {rules_path:?}: {e}")))?;
        if st.st_dev != root_stat.st_dev {
            return Err(Error::invalid("rules_path must stay inside the app package filesystem"));
        }
        current_dir = next;
    }

    let file_c = CString::new(file_seg[0]).map_err(|_| Error::invalid("rules_path contains NUL byte"))?;
    let file_fd = open_file_nofollow(current_dir.as_raw_fd(), &file_c).map_err(|e| {
        match e.raw_os_error() {
            Some(libc::ELOOP) => Error::invalid("rules_path must not be a symbolic link"),
            Some(libc::ENOENT) => Error::not_found(format!("rules_path {rules_path:?} not found")),
            Some(libc::EISDIR) => Error::invalid("rules_path must refer to a regular file"),
            _ => Error::io(format!("cannot open {rules_path:?}: {e}")),
        }
    })?;
    let st = fstat_fd(file_fd.as_raw_fd())
        .map_err(|e| Error::io(format!("cannot stat {rules_path:?}: {e}")))?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(Error::invalid("rules_path must refer to a regular file"));
    }
    if st.st_dev != root_stat.st_dev {
        return Err(Error::invalid("rules_path must stay inside the app package filesystem"));
    }
    if st.st_size < 0 || (st.st_size as u64) > (MAX_RULES_BYTES as u64) {
        return Err(Error::invalid(format!(
            "rules file exceeds maximum size of {} bytes",
            MAX_RULES_BYTES
        )));
    }
    // Defense-in-depth canonical containment check.
    let joined = canon_root.join(rules_path);
    let canon_file = fs::canonicalize(&joined)
        .map_err(|e| Error::not_found(format!("rules_path {rules_path:?} unavailable: {e}")))?;
    if !canon_file.starts_with(&canon_root) {
        return Err(Error::invalid("rules_path escapes the app package root"));
    }

    let file = File::from(file_fd);
    let mut buf = Vec::with_capacity((st.st_size as usize).min(MAX_RULES_BYTES));
    file.take(MAX_RULES_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| Error::io(format!("cannot read {rules_path:?}: {e}")))?;
    if buf.len() > MAX_RULES_BYTES {
        return Err(Error::invalid(format!(
            "rules file exceeds maximum size of {} bytes",
            MAX_RULES_BYTES
        )));
    }
    Ok(buf)
}

fn parse_rules_json(bytes: &[u8]) -> Result<Vec<AssetRuleEntry>, Error> {
    let parsed: InstallerRulesFile = serde_json::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid rules JSON: {e}")))?;
    if parsed.schema != 1 {
        return Err(Error::invalid(format!(
            "unsupported rules schema {}; expected 1",
            parsed.schema
        )));
    }
    if parsed.entries.len() > MAX_RULES_ENTRIES {
        return Err(Error::invalid(format!(
            "rules file has {} entries (maximum is {})",
            parsed.entries.len(),
            MAX_RULES_ENTRIES
        )));
    }
    let mut out: Vec<AssetRuleEntry> = Vec::with_capacity(parsed.entries.len());
    let mut seen: std::collections::HashMap<(String, String), usize> =
        std::collections::HashMap::with_capacity(parsed.entries.len());
    for (idx, entry) in parsed.entries.into_iter().enumerate() {
        if !gizlet_base::names::is_valid_id(&entry.id) {
            return Err(Error::invalid(format!("entry[{idx}] has invalid app id {:?}", entry.id)));
        }
        if !apps::is_valid_asset_name(&entry.asset) {
            return Err(Error::invalid(format!("entry[{idx}] has invalid asset name {:?}", entry.asset)));
        }
        if !entry.repo.is_empty() && !store::is_repo(&entry.repo) {
            return Err(Error::invalid(format!("entry[{idx}] has invalid repo key {:?}", entry.repo)));
        }
        if entry.detect.is_empty() {
            return Err(Error::invalid(format!("entry[{idx}] ({}) has no detect rules", entry.id)));
        }
        apps::validate_detect_rules(entry.kind, &entry.detect)
            .map_err(|e| Error::invalid(format!("entry[{idx}] ({}): {e}", entry.id)))?;
        let key = (entry.id.clone(), entry.asset.clone());
        if let Some(&pos) = seen.get(&key) {
            out[pos].detect.extend(entry.detect);
            continue;
        }
        seen.insert(key, out.len());
        out.push(AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: entry.repo,
            id: entry.id,
            name: entry.name,
            names: entry.names,
            asset: entry.asset,
            kind: entry.kind,
            mount: String::new(),
            required: true,
            download: false,
            detect: entry.detect,
        });
    }
    Ok(out)
}

/// `assets.volumes`: returns mounted removable/user volumes and their L1 index status.
pub fn assets_volumes(backend: &dyn Backend) -> Result<Value, Error> {
    let volumes = backend.assets_volumes()?;
    Ok(json!({ "volumes": volumes }))
}

/// `assets.refresh_index`: refreshes L1 `VolumeFileIndex` without mutating L2/L3.
pub fn assets_refresh_index(backend: &dyn Backend, params: &Map<String, Value>) -> Result<Value, Error> {
    let volume = opt_volume(params)?;
    let mode = opt_mode(params)?;
    let summary = backend.assets_refresh_index(volume, mode)?;
    serde_json::to_value(summary).map_err(|e| Error::io(e.to_string()))
}

fn opt_cursor(map: &Map<String, Value>) -> Result<usize, Error> {
    match map.get("cursor") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| Error::invalid("cursor must be a non-negative integer")),
    }
}

fn opt_limit(map: &Map<String, Value>) -> Result<usize, Error> {
    match map.get("limit") {
        None | Some(Value::Null) => Ok(MAX_RULES_ENTRIES),
        Some(v) => {
            let n = v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| Error::invalid("limit must be a positive integer"))?;
            if n == 0 || n > MAX_RULES_ENTRIES {
                return Err(Error::invalid(format!(
                    "limit must be between 1 and {}",
                    MAX_RULES_ENTRIES
                )));
            }
            Ok(n)
        }
    }
}

/// `assets.scan`: reads relative `rules_path` inside the caller's package root and runs
/// stateless in-memory matching against cached L1 `VolumeFileIndex` snapshots, paginating
/// results so each JSON-RPC response line stays safely below `LINE_MAX` (256 KiB).
pub fn assets_scan(ctx: &Ctx, backend: &dyn Backend, params: &Map<String, Value>) -> Result<Value, Error> {
    let rules_path = params
        .get("rules_path")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::invalid("rules_path must be a string"))?;
    let volume = opt_volume(params)?;
    let mode = opt_mode(params)?;
    let cursor = opt_cursor(params)?;
    let limit = opt_limit(params)?;

    let app_dir = backend.app_dir(ctx)?;
    let raw = read_package_rules_file(&app_dir, rules_path)?;
    let entries = parse_rules_json(&raw)?;
    let total_entries = entries.len();
    let slice = if cursor < total_entries { &entries[cursor..] } else { &[] };
    let key_to_idx: std::collections::HashMap<(&str, &str), usize> = slice
        .iter()
        .enumerate()
        .map(|(rel, e)| ((e.id.as_str(), e.asset.as_str()), cursor + rel))
        .collect();

    let result = backend.assets_scan(slice, volume, mode)?;

    // Pack matched results within both `limit` and `MAX_SCAN_RESPONSE_BYTES` so the
    // serialized Host Proxy NDJSON reply line never exceeds `LINE_MAX` (256 KiB).
    let base_bytes = serde_json::to_vec(&json!({
        "unindexed_volumes": &result.unindexed_volumes,
        "results": [],
        "total_entries": total_entries,
        "next_cursor": total_entries,
    }))
    .map_err(|e| Error::io(e.to_string()))?
    .len();
    let mut used_bytes = base_bytes;
    let mut page_results = Vec::new();
    let mut next_cursor: Option<usize> = None;

    for mut item in result.results {
        let orig_idx = key_to_idx
            .get(&(item.id.as_str(), item.asset.as_str()))
            .copied()
            .unwrap_or(total_entries);
        item.matches.truncate(MAX_MATCHES_PER_ENTRY);
        let mut item_bytes = serde_json::to_vec(&item)
            .map_err(|e| Error::io(e.to_string()))?
            .len()
            + 1;
        if page_results.is_empty() && used_bytes + item_bytes > MAX_SCAN_RESPONSE_BYTES {
            while item.matches.len() > 1 && used_bytes + item_bytes > MAX_SCAN_RESPONSE_BYTES {
                item.matches.pop();
                item_bytes = serde_json::to_vec(&item)
                    .map_err(|e| Error::io(e.to_string()))?
                    .len()
                    + 1;
            }
        } else if !page_results.is_empty()
            && (page_results.len() >= limit || used_bytes + item_bytes > MAX_SCAN_RESPONSE_BYTES)
        {
            next_cursor = Some(orig_idx);
            break;
        }
        used_bytes += item_bytes;
        page_results.push(item);
    }

    let mut out = json!({
        "unindexed_volumes": result.unindexed_volumes,
        "results": page_results,
        "total_entries": total_entries,
    });
    if let Some(next) = next_cursor {
        out["next_cursor"] = json!(next);
    }
    Ok(out)
}

/// `store.install`: validates repos, resolves metadata/sizes/runtimes, prompts ONE confirmation
/// dialog, and enqueues confirmed installs sequentially into `store_jobs`.
pub fn store_install(ctx: &Ctx, backend: &dyn Backend, params: &Map<String, Value>) -> Result<Value, Error> {
    if ctx.kids {
        return Err(Error::kids("Store installs are not allowed in kids mode"));
    }
    let Some(repos_val) = params.get("repos").and_then(Value::as_array) else {
        return Err(Error::invalid("repos must be an array of repository keys"));
    };
    if repos_val.is_empty() {
        return Err(Error::invalid("repos must not be empty"));
    }
    if repos_val.len() > MAX_INSTALL_REPOS {
        return Err(Error::invalid(format!(
            "repos exceeds maximum batch size of {}",
            MAX_INSTALL_REPOS
        )));
    }
    let channel = match params.get("channel") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match Channel::parse(s) {
            Some(ch) => Some(ch),
            None => return Err(Error::invalid(format!("channel {s:?} must be \"stable\" or \"dev\""))),
        },
        _ => return Err(Error::invalid("channel must be \"stable\" or \"dev\"")),
    };

    let mut repos = Vec::with_capacity(repos_val.len());
    let mut seen_repos = HashSet::new();
    for item in repos_val {
        let Some(repo) = item.as_str() else {
            return Err(Error::invalid("every entry in repos must be a string"));
        };
        if !store::is_repo(repo) {
            return Err(Error::invalid(format!("{repo:?} is not a valid repository key")));
        }
        if seen_repos.insert(repo.to_ascii_lowercase()) {
            repos.push(repo.to_string());
        }
    }

    let mut already_installed: Vec<String> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();
    let mut to_install: Vec<ResolvedStoreInstall> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for repo in &repos {
        match backend.resolve_store_install(ctx, repo, channel)? {
            StoreInstallResolution::AlreadyInstalled => already_installed.push(repo.clone()),
            StoreInstallResolution::DisallowedKind(kind) => {
                return Err(Error::invalid(format!(
                    "{repo} has kind {kind:?}; store.install only installs apps"
                )));
            }
            StoreInstallResolution::Unavailable(_) => rejected.push(repo.clone()),
            StoreInstallResolution::Ready(resolved) => {
                if resolved.kind != apps::Kind::App {
                    return Err(Error::invalid(format!(
                        "{repo} is not an app; store.install only installs apps"
                    )));
                }
                if seen_ids.insert(resolved.id.clone()) {
                    to_install.push(resolved);
                } else {
                    rejected.push(repo.clone());
                }
            }
        }
    }

    if to_install.is_empty() {
        return Ok(json!({
            "accepted": !already_installed.is_empty(),
            "queued": Vec::<String>::new(),
            "already_installed": already_installed,
            "rejected": rejected,
        }));
    }

    // Aggregate total download bytes (apps + deduplicated required runtimes) for ONE confirmation prompt.
    let mut total_bytes: u64 = 0;
    let mut runtime_sizes: BTreeMap<String, u64> = BTreeMap::new();
    for item in &to_install {
        total_bytes = total_bytes.saturating_add(item.size_bytes);
        for (rt_id, rt_bytes) in &item.runtimes {
            runtime_sizes
                .entry(rt_id.clone())
                .and_modify(|s| *s = (*s).max(*rt_bytes))
                .or_insert(*rt_bytes);
        }
    }
    for &rt_bytes in runtime_sizes.values() {
        total_bytes = total_bytes.saturating_add(rt_bytes);
    }
    let runtime_names: Vec<String> = runtime_sizes.keys().cloned().collect();
    let is_zh = ctx.lang.to_ascii_lowercase().starts_with("zh");
    let detail = if runtime_names.is_empty() {
        None
    } else if is_zh {
        Some(format!("含运行库：{}", runtime_names.join(", ")))
    } else {
        Some(format!("Requires: {}", runtime_names.join(", ")))
    };

    let (target_key, target_name, version) = if to_install.len() == 1 {
        let one = &to_install[0];
        (one.repo.clone(), one.name.clone(), one.version.clone())
    } else {
        let count = to_install.len();
        let name = if is_zh {
            format!("{count} 款应用")
        } else {
            format!("{count} apps")
        };
        (to_install[0].repo.clone(), name, String::new())
    };

    let ask = InstallRequest {
        action: Action::Install,
        requester_id: ctx.app_id.clone(),
        requester_name: files::app_name(ctx, backend, &ctx.app_id),
        target_key,
        target_name,
        version,
        size_bytes: total_bytes,
        detail,
    };
    let items: Vec<crate::confirm::InstallItem> = to_install
        .iter()
        .map(|item| crate::confirm::InstallItem {
            repo: item.repo.clone(),
            id: item.id.clone(),
            name: item.name.clone(),
            version: item.version.clone(),
            channel: Some(item.channel.as_str().to_string()),
        })
        .collect();
    match backend.confirm_store_install(ctx, ask, &items) {
        crate::confirm::HostAnswer::Accepted => {}
        crate::confirm::HostAnswer::Deferred => {
            backend.handoff(
                crate::handoff::Target::System { target: crate::handoff::SystemTarget::Confirm.as_string() },
                Some(ctx.as_target()),
            )?;
            return Ok(json!({
                "accepted": false,
                "deferred": true,
                "handoff": "exit_to_system",
                "queued": Vec::<String>::new(),
                "already_installed": already_installed,
                "rejected": rejected,
            }));
        }
        other => files::confirmed(ctx, other)?,
    }

    let queued = backend.enqueue_store_installs(&to_install)?;
    let queued_set: BTreeSet<&str> = queued.iter().map(String::as_str).collect();
    for item in &to_install {
        if !queued_set.contains(item.repo.as_str()) {
            rejected.push(item.repo.clone());
        }
    }

    Ok(json!({
        "accepted": true,
        "queued": queued,
        "already_installed": already_installed,
        "rejected": rejected,
    }))
}
