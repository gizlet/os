//! Atomic system screenshot persistence, multi-source `O_NOFOLLOW` scanning, and safe deletion.
//!
//! Security invariants:
//! - Every directory hop and file open inside `<profile>/home/Screenshots/` and
//!   `<profile>/apps/<id>/` uses `openat(..., O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)` and
//!   verifies identical `st_dev` + `S_IFREG`, preventing symlink escapes when root scans
//!   or deletes files inside app-writable directories.
//! - Image dimensions are validated directly on the already-open file descriptor via
//!   `gizlet_base::image_size::dimensions` (`<= 4096×4096`, `<= 16 MiB`).
//! - System saves enforce `gizlet_packages::files::DATA_RESERVE` (256 MiB free), write to a
//!   sibling temp file, `sync_all()`, apply `home_permissions` (`1000:1000`, `0750`/`0640`),
//!   atomically `renameat`, and `sync_dir()`.

use crate::{ScreenshotEntry, ScreenshotIndex, ScreenshotSource};
use gizlet_base::image_size;
use gizlet_packages::apps::Library;
use gizlet_packages::files::{self, DATA_RESERVE};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const SYSTEM_DIR_NAME: &str = "Screenshots";
pub const SYSTEM_APP_ID: &str = "system";
pub const MAX_IMAGE_PIXELS: u64 = 4096 * 4096;
pub const MAX_IMAGE_BYTES: u64 = 16 << 20;
pub const MAX_SCAN_ENTRIES: usize = 2000;
const MAX_SCAN_INSPECTED: usize = 20_000;

struct AppScanSpec {
    sub_parts: &'static [&'static str],
    max_depth: usize,
}

/// Declarative per-runtime screenshot locations under `<profile>/apps/<app_id>/`.
const APP_SCAN_SPECS: &[AppScanSpec] = &[
    // runtime-rag, runtime-retroarch, fbneo, psx, n64, nds, dos-extra, native apps
    AppScanSpec { sub_parts: &["screenshots"], max_depth: 1 },
    // runtime-openbor
    AppScanSpec { sub_parts: &["ScreenShots"], max_depth: 1 },
    // runtime-ppsspp (`--memstick=/save` -> `/save/PSP/SCREENSHOT/<GAMEID>/*.png`)
    AppScanSpec { sub_parts: &["PSP", "SCREENSHOT"], max_depth: 2 },
];

/// System screenshots folder for a profile: `<profile_dir>/home/Screenshots`.
pub fn system_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("home").join(SYSTEM_DIR_NAME)
}

/// Sanitizes an optional app ID into one safe directory name under `home/Screenshots/`.
pub fn sanitize_app_id(app_id: Option<&str>) -> String {
    let raw = app_id.unwrap_or("").trim();
    if raw.is_empty() || raw == "." || raw == ".." {
        return SYSTEM_APP_ID.to_string();
    }
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if clean.is_empty() || clean.chars().all(|c| c == '.' || c == '_') {
        SYSTEM_APP_ID.to_string()
    } else {
        clean
    }
}

fn is_supported_image_name(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp"
    )
}

pub(crate) fn fstat_raw(fd: RawFd) -> io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

pub(crate) fn open_dir_root(path: &Path) -> io::Result<OwnedFd> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(crate) fn open_dir_at_nofollow(parent: RawFd, name: &str, expected_dev: u64) -> io::Result<OwnedFd> {
    let cname = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))?;
    let fd = unsafe {
        libc::openat(
            parent,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let st = fstat_raw(owned.as_raw_fd())?;
    if st.st_dev as u64 != expected_dev {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to cross filesystem boundary",
        ));
    }
    Ok(owned)
}

fn ensure_home_dir_at(parent: RawFd, name: &str, expected_dev: u64) -> io::Result<OwnedFd> {
    let cname = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))?;
    if unsafe { libc::mkdirat(parent, cname.as_ptr(), 0o750) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    let dir = open_dir_at_nofollow(parent, name, expected_dev)?;
    let _ = files::home_permissions(dir.as_raw_fd(), true);
    Ok(dir)
}

pub(crate) fn open_reg_at_nofollow(parent: RawFd, name: &str, expected_dev: u64) -> io::Result<(File, libc::stat)> {
    let cname = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))?;
    let fd = unsafe {
        libc::openat(
            parent,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let st = fstat_raw(file.as_raw_fd())?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "not a regular file"));
    }
    if st.st_dev as u64 != expected_dev {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to cross filesystem boundary",
        ));
    }
    Ok((file, st))
}

/// Atomically publishes `tmp_name` as `final_name` inside `dir_fd` without replacing an
/// existing destination entry. Returns `ErrorKind::AlreadyExists` when `final_name` exists.
pub(crate) fn publish_no_replace(
    dir_fd: RawFd,
    tmp_name: &CStr,
    final_name: &CStr,
    allow_fat_fallback: bool,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        const RENAME_NOREPLACE: libc::c_uint = 1;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                dir_fd,
                tmp_name.as_ptr(),
                dir_fd,
                final_name.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)) {
            return Err(err);
        }
    }

    // Portable atomic no-replace publish via hard link + unlink temp.
    let link_rc = unsafe { libc::linkat(dir_fd, tmp_name.as_ptr(), dir_fd, final_name.as_ptr(), 0) };
    if link_rc == 0 {
        let _ = unsafe { libc::unlinkat(dir_fd, tmp_name.as_ptr(), 0) };
        return Ok(());
    }
    let link_err = io::Error::last_os_error();
    if !allow_fat_fallback
        || !matches!(link_err.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::EMLINK))
    {
        return Err(link_err);
    }

    // FAT32/exFAT external cards do not support hard links: verify absence right before renameat.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir_fd, final_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
        return Err(io::Error::from_raw_os_error(libc::EEXIST));
    }
    if unsafe { libc::renameat(dir_fd, tmp_name.as_ptr(), dir_fd, final_name.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Creates a unique exclusive temporary file inside `dir_fd` (`O_CREAT | O_EXCL | O_NOFOLLOW`).
pub(crate) fn create_exclusive_temp(
    dir_fd: RawFd,
    prefix: &str,
    mode: libc::mode_t,
) -> io::Result<(File, CString)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(".{prefix}.{pid}.{seq}.tmp");
        let cname = CString::new(name.as_str())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "temp name contains NUL"))?;
        let fd = unsafe {
            libc::openat(
                dir_fd,
                cname.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                mode as libc::c_uint,
            )
        };
        if fd >= 0 {
            return Ok((unsafe { File::from_raw_fd(fd) }, cname));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot allocate unique temporary file",
    ))
}

fn read_dir_names(dir_fd: RawFd) -> io::Result<Vec<String>> {
    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let err = io::Error::last_os_error();
        unsafe { libc::close(dup_fd) };
        return Err(err);
    }
    let mut names = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            break;
        }
        let cstr = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        if let Ok(s) = cstr.to_str() {
            if s != "." && s != ".." {
                names.push(s.to_owned());
            }
        }
    }
    unsafe { libc::closedir(dirp) };
    Ok(names)
}

fn local_timestamp_stem() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if ok {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    } else {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("shot-{secs}")
    }
}

/// Atomically writes `png_bytes` to `<profile_dir>/home/Screenshots/<app_id>/<YYYYMMDD-HHMMSS>.png`,
/// enforcing [`DATA_RESERVE`] free bytes and profile home permissions (`1000:1000`, `0750`/`0640`).
pub fn save_png_bytes(
    profile_dir: &Path,
    app_id: Option<&str>,
    width: u32,
    height: u32,
    png_bytes: &[u8],
) -> Result<ScreenshotEntry, String> {
    save_png_bytes_with_reserve(profile_dir, app_id, width, height, png_bytes, DATA_RESERVE)
}

pub fn save_png_bytes_with_reserve(
    profile_dir: &Path,
    app_id: Option<&str>,
    width: u32,
    height: u32,
    png_bytes: &[u8],
    reserve_bytes: u64,
) -> Result<ScreenshotEntry, String> {
    let clean_app = sanitize_app_id(app_id);
    if !profile_dir.is_dir() {
        std::fs::create_dir_all(profile_dir)
            .map_err(|e| format!("cannot create profile directory: {e}"))?;
    }
    let profile_fd = open_dir_root(profile_dir)
        .map_err(|e| format!("cannot open profile directory: {e}"))?;
    let root_dev = fstat_raw(profile_fd.as_raw_fd())
        .map_err(|e| format!("cannot stat profile directory: {e}"))?
        .st_dev as u64;

    let home_fd = ensure_home_dir_at(profile_fd.as_raw_fd(), "home", root_dev)
        .map_err(|e| format!("cannot prepare home directory: {e}"))?;
    let shots_fd = ensure_home_dir_at(home_fd.as_raw_fd(), SYSTEM_DIR_NAME, root_dev)
        .map_err(|e| format!("cannot prepare Screenshots directory: {e}"))?;
    let app_fd = ensure_home_dir_at(shots_fd.as_raw_fd(), &clean_app, root_dev)
        .map_err(|e| format!("cannot prepare app screenshot directory: {e}"))?;

    files::require_space(app_fd.as_raw_fd(), png_bytes.len() as u64, reserve_bytes).map_err(|e| {
        if e.raw_os_error() == Some(libc::ENOSPC) {
            "insufficient free space on system partition".to_string()
        } else {
            format!("space check failed: {e}")
        }
    })?;

    let stem = local_timestamp_stem();
    let (mut file, c_tmp) = create_exclusive_temp(app_fd.as_raw_fd(), "shot", 0o640)
        .map_err(|e| format!("cannot create screenshot temp file: {e}"))?;

    let write_res = (|| -> io::Result<u64> {
        file.write_all(png_bytes)?;
        file.sync_all()?;
        let _ = files::home_permissions(file.as_raw_fd(), false);
        let st = fstat_raw(file.as_raw_fd())?;
        Ok(st.st_mtime.max(0) as u64)
    })();

    let modified = match write_res {
        Ok(mtime) => mtime,
        Err(e) => {
            drop(file);
            unsafe { libc::unlinkat(app_fd.as_raw_fd(), c_tmp.as_ptr(), 0) };
            return Err(format!("failed writing screenshot: {e}"));
        }
    };
    drop(file);

    let mut final_name = None;
    for suffix in 0u32..1000 {
        let candidate = if suffix == 0 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{suffix}.png")
        };
        let c_final = CString::new(candidate.as_str()).unwrap();
        match publish_no_replace(app_fd.as_raw_fd(), &c_tmp, &c_final, false) {
            Ok(()) => {
                final_name = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                unsafe { libc::unlinkat(app_fd.as_raw_fd(), c_tmp.as_ptr(), 0) };
                return Err(format!("failed committing screenshot: {e}"));
            }
        }
    }
    let Some(final_name) = final_name else {
        unsafe { libc::unlinkat(app_fd.as_raw_fd(), c_tmp.as_ptr(), 0) };
        return Err("cannot allocate unique screenshot filename".to_string());
    };

    let _ = unsafe { libc::fsync(app_fd.as_raw_fd()) };
    let dir_path = system_dir(profile_dir).join(&clean_app);
    let rel_id = format!("home/{SYSTEM_DIR_NAME}/{clean_app}/{final_name}");
    Ok(ScreenshotEntry {
        id: rel_id,
        path: dir_path.join(&final_name),
        source: ScreenshotSource::System,
        app_id: clean_app.clone(),
        app_name: clean_app,
        width,
        height,
        size: png_bytes.len() as u64,
        modified,
    })
}

fn scan_image_dir(
    dir_fd: RawFd,
    dir_path: &Path,
    rel_prefix: &str,
    expected_dev: u64,
    source: ScreenshotSource,
    app_id: &str,
    app_name: &str,
    remaining_depth: usize,
    out: &mut Vec<ScreenshotEntry>,
) {
    if out.len() >= MAX_SCAN_INSPECTED {
        return;
    }
    let Ok(mut names) = read_dir_names(dir_fd) else {
        return;
    };
    // Inspect newest timestamp-named entries first so even huge directories keep newest captures.
    names.sort_by(|a, b| b.cmp(a));
    for name in names {
        if out.len() >= MAX_SCAN_INSPECTED {
            break;
        }
        if name.starts_with('.') {
            continue;
        }
        if remaining_depth > 0 {
            if let Ok(sub_fd) = open_dir_at_nofollow(dir_fd, &name, expected_dev) {
                let sub_path = dir_path.join(&name);
                let sub_rel = format!("{rel_prefix}/{name}");
                scan_image_dir(
                    sub_fd.as_raw_fd(),
                    &sub_path,
                    &sub_rel,
                    expected_dev,
                    source,
                    app_id,
                    app_name,
                    remaining_depth - 1,
                    out,
                );
                continue;
            }
        }
        if is_supported_image_name(&name) {
            if let Ok((file, st)) = open_reg_at_nofollow(dir_fd, &name, expected_dev) {
                let size = st.st_size.max(0) as u64;
                if size == 0 || size > MAX_IMAGE_BYTES {
                    continue;
                }
                let dims = image_size::dimensions(BufReader::new(file));
                if !image_size::fits(dims, MAX_IMAGE_PIXELS) {
                    continue;
                }
                let (width, height) = dims.unwrap();
                let modified = st.st_mtime.max(0) as u64;
                out.push(ScreenshotEntry {
                    id: format!("{rel_prefix}/{name}"),
                    path: dir_path.join(&name),
                    source,
                    app_id: app_id.to_owned(),
                    app_name: app_name.to_owned(),
                    width,
                    height,
                    size,
                    modified,
                });
            }
        }
    }
}

/// Scans system screenshots (`<profile>/home/Screenshots`) and all app sandbox screenshot
/// directories (`<profile>/apps/<id>/{screenshots,ScreenShots,PSP/SCREENSHOT}`), safely
/// skipping symlinks, non-regular files, cross-device mounts, and oversized/invalid images.
pub fn list_screenshots(profile_dir: &Path, app_names: &HashMap<String, String>) -> ScreenshotIndex {
    list_screenshots_with_limit(profile_dir, app_names, MAX_SCAN_ENTRIES)
}

fn list_screenshots_with_limit(
    profile_dir: &Path,
    app_names: &HashMap<String, String>,
    max_entries: usize,
) -> ScreenshotIndex {
    let mut items = Vec::new();
    let Ok(profile_fd) = open_dir_root(profile_dir) else {
        return ScreenshotIndex::default();
    };
    let Ok(root_st) = fstat_raw(profile_fd.as_raw_fd()) else {
        return ScreenshotIndex::default();
    };
    let root_dev = root_st.st_dev as u64;

    let display_for = |app_id: &str| -> String {
        if app_id == SYSTEM_APP_ID {
            SYSTEM_APP_ID.to_string()
        } else {
            app_names
                .get(app_id)
                .cloned()
                .unwrap_or_else(|| app_id.to_string())
        }
    };

    // 1. System screenshots: `<profile>/home/Screenshots/` (depth 0 loose files + depth 1 `<app_id>/`).
    if let Ok(home_fd) = open_dir_at_nofollow(profile_fd.as_raw_fd(), "home", root_dev) {
        if let Ok(shots_fd) = open_dir_at_nofollow(home_fd.as_raw_fd(), SYSTEM_DIR_NAME, root_dev) {
            let shots_path = system_dir(profile_dir);
            if let Ok(mut top_names) = read_dir_names(shots_fd.as_raw_fd()) {
                top_names.sort_by(|a, b| b.cmp(a));
                for name in top_names {
                    if items.len() >= MAX_SCAN_INSPECTED {
                        break;
                    }
                    if name.starts_with('.') {
                        continue;
                    }
                    if let Ok(app_fd) = open_dir_at_nofollow(shots_fd.as_raw_fd(), &name, root_dev) {
                        let app_label = display_for(&name);
                        let sub_path = shots_path.join(&name);
                        let rel = format!("home/{SYSTEM_DIR_NAME}/{name}");
                        scan_image_dir(
                            app_fd.as_raw_fd(),
                            &sub_path,
                            &rel,
                            root_dev,
                            ScreenshotSource::System,
                            &name,
                            &app_label,
                            0,
                            &mut items,
                        );
                    } else if is_supported_image_name(&name) {
                        if let Ok((file, st)) = open_reg_at_nofollow(shots_fd.as_raw_fd(), &name, root_dev) {
                            let size = st.st_size.max(0) as u64;
                            if size > 0 && size <= MAX_IMAGE_BYTES {
                                let dims = image_size::dimensions(BufReader::new(file));
                                if image_size::fits(dims, MAX_IMAGE_PIXELS) {
                                    let (width, height) = dims.unwrap();
                                    items.push(ScreenshotEntry {
                                        id: format!("home/{SYSTEM_DIR_NAME}/{name}"),
                                        path: shots_path.join(&name),
                                        source: ScreenshotSource::System,
                                        app_id: SYSTEM_APP_ID.to_string(),
                                        app_name: SYSTEM_APP_ID.to_string(),
                                        width,
                                        height,
                                        size,
                                        modified: st.st_mtime.max(0) as u64,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. App sandbox screenshots: `<profile>/apps/<app_id>/<spec>/...`.
    if let Ok(apps_fd) = open_dir_at_nofollow(profile_fd.as_raw_fd(), "apps", root_dev) {
        if let Ok(mut app_ids) = read_dir_names(apps_fd.as_raw_fd()) {
            app_ids.sort();
            for app_id in app_ids {
                if items.len() >= MAX_SCAN_INSPECTED {
                    break;
                }
                if app_id.starts_with('.') {
                    continue;
                }
                let Ok(app_fd) = open_dir_at_nofollow(apps_fd.as_raw_fd(), &app_id, root_dev) else {
                    continue;
                };
                let app_label = display_for(&app_id);
                let mut seen_dirs: HashSet<(u64, u64)> = HashSet::new();
                for spec in APP_SCAN_SPECS {
                    let mut cur = open_dir_at_nofollow(app_fd.as_raw_fd(), spec.sub_parts[0], root_dev);
                    for &part in &spec.sub_parts[1..] {
                        cur = cur.and_then(|fd| open_dir_at_nofollow(fd.as_raw_fd(), part, root_dev));
                    }
                    let Ok(target_fd) = cur else {
                        continue;
                    };
                    // Deduplicate case-insensitive filesystems (e.g. macOS APFS / casefold)
                    // where `screenshots` and `ScreenShots` resolve to the same directory inode.
                    let Ok(target_st) = fstat_raw(target_fd.as_raw_fd()) else {
                        continue;
                    };
                    if !seen_dirs.insert((target_st.st_dev as u64, target_st.st_ino as u64)) {
                        continue;
                    }
                    let mut dir_path = profile_dir.join("apps").join(&app_id);
                    let mut rel = format!("apps/{app_id}");
                    for &part in spec.sub_parts {
                        dir_path.push(part);
                        rel.push('/');
                        rel.push_str(part);
                    }
                    // `max_depth == 1` means files directly inside `sub_parts`; `2` allows 1 subdir (e.g. PSP/<GAMEID>).
                    let sub_depth = spec.max_depth.saturating_sub(1);
                    scan_image_dir(
                        target_fd.as_raw_fd(),
                        &dir_path,
                        &rel,
                        root_dev,
                        ScreenshotSource::App,
                        &app_id,
                        &app_label,
                        sub_depth,
                        &mut items,
                    );
                }
            }
        }
    }

    items.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.id.cmp(&a.id)));
    items.truncate(max_entries);
    let total_bytes = items.iter().map(|i| i.size).sum();
    ScreenshotIndex { items, total_bytes }
}

/// Convenience helper resolving localized app names from [`Library`].
pub fn list_for_library(profile_dir: &Path, library: &Library, lang: &str) -> ScreenshotIndex {
    let names = library
        .scan()
        .into_iter()
        .map(|pkg| (pkg.id().to_owned(), pkg.manifest.name_for(lang).to_owned()))
        .collect();
    list_screenshots(profile_dir, &names)
}

/// Validates that `rel` (relative to `profile_dir`) strictly targets an allowed screenshot file.
fn parse_allowed_rel_components(profile_dir: &Path, target: &Path) -> Result<Vec<String>, String> {
    let rel = target
        .strip_prefix(profile_dir)
        .map_err(|_| "screenshot path is outside the active profile".to_string())?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => {
                let s = os
                    .to_str()
                    .ok_or_else(|| "non-UTF-8 path component".to_string())?;
                if s.is_empty() || s.starts_with('.') || s.contains('\0') {
                    return Err("invalid screenshot path component".to_string());
                }
                parts.push(s.to_owned());
            }
            _ => return Err("disallowed path traversal component".to_string()),
        }
    }
    let Some(file_name) = parts.last() else {
        return Err("empty screenshot path".to_string());
    };
    if !is_supported_image_name(file_name) {
        return Err("unsupported screenshot file extension".to_string());
    }

    // Allowed shapes:
    // - home / Screenshots / <file>
    // - home / Screenshots / <app_id> / <file>
    // - apps / <app_id> / <spec.sub_parts...> / [<subdir>/]{0..max_depth-1} / <file>
    let allowed = if parts.len() >= 3 && parts[0] == "home" && parts[1] == SYSTEM_DIR_NAME {
        parts.len() == 3 || parts.len() == 4
    } else if parts.len() >= 4 && parts[0] == "apps" {
        APP_SCAN_SPECS.iter().any(|spec| {
            let prefix_len = 2 + spec.sub_parts.len();
            if parts.len() <= prefix_len {
                return false;
            }
            let tail_len = parts.len() - prefix_len; // includes filename
            parts[2..prefix_len]
                .iter()
                .map(String::as_str)
                .eq(spec.sub_parts.iter().copied())
                && tail_len >= 1
                && tail_len <= spec.max_depth
        })
    } else {
        false
    };

    if !allowed {
        return Err("path is outside allowed screenshot directories".to_string());
    }
    Ok(parts)
}

/// Safely opens a screenshot file for reading, enforcing containment, `O_NOFOLLOW`,
/// identical `st_dev`, and regular-file (`S_IFREG`) invariants.
pub fn open_screenshot_for_read(profile_dir: &Path, target: &Path) -> Result<(File, u64), String> {
    let parts = parse_allowed_rel_components(profile_dir, target)?;
    let profile_fd = open_dir_root(profile_dir)
        .map_err(|e| format!("cannot open profile directory: {e}"))?;
    let root_dev = fstat_raw(profile_fd.as_raw_fd())
        .map_err(|e| format!("cannot stat profile directory: {e}"))?
        .st_dev as u64;

    let (file_name, dirs) = parts.split_last().unwrap();
    let mut cur = profile_fd;
    for dir in dirs {
        cur = open_dir_at_nofollow(cur.as_raw_fd(), dir, root_dev)
            .map_err(|e| format!("cannot open screenshot directory {dir}: {e}"))?;
    }
    let (file, st) = open_reg_at_nofollow(cur.as_raw_fd(), file_name, root_dev)
        .map_err(|e| format!("cannot open screenshot {file_name}: {e}"))?;
    let size = st.st_size.max(0) as u64;
    if size == 0 || size > MAX_IMAGE_BYTES {
        return Err("screenshot file size is out of allowed bounds".to_string());
    }
    Ok((file, size))
}

/// An open, containment-verified, dimension-checked screenshot file handle ready for
/// bounded decoding without re-opening the path.
pub struct ValidatedScreenshot {
    file: File,
    pub ext: String,
    pub stamp: (u64, u32, u64),
}

impl ValidatedScreenshot {
    /// Reads the already-opened screenshot descriptor up to [`MAX_IMAGE_BYTES`] and
    /// re-validates image dimensions on the exact buffered bytes before returning them.
    pub fn read_bounded(self) -> Result<Vec<u8>, String> {
        let mut buf = Vec::with_capacity((self.stamp.2 as usize).min(1 << 20));
        self.file
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading screenshot: {e}"))?;
        if buf.is_empty() || buf.len() as u64 > MAX_IMAGE_BYTES {
            return Err("screenshot size exceeded bounds during read".to_string());
        }
        let dims = image_size::dimensions(io::Cursor::new(&buf));
        if !image_size::fits(dims, MAX_IMAGE_PIXELS) {
            return Err("screenshot dimensions exceeded bounds during read".to_string());
        }
        Ok(buf)
    }
}

/// Opens `target` under `profile_dir` using `O_NOFOLLOW` + same-`st_dev` + `S_IFREG`
/// containment checks, validates its image header and dimensions directly on that open
/// descriptor (`<= 4096x4096`, `<= 16 MiB`), and returns the rewound handle + file stamp.
pub fn open_validated_screenshot(profile_dir: &Path, target: &Path) -> Result<ValidatedScreenshot, String> {
    let (mut file, size) = open_screenshot_for_read(profile_dir, target)?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat open screenshot: {e}"))?;
    let dur = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    let stamp = (dur.as_secs(), dur.subsec_nanos(), size);

    let dims = image_size::dimensions(BufReader::new(&file));
    if !image_size::fits(dims, MAX_IMAGE_PIXELS) {
        return Err("screenshot image dimensions exceed bounds or header is invalid".to_string());
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot rewind screenshot: {e}"))?;
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_else(|| ".png".to_string());
    Ok(ValidatedScreenshot { file, ext, stamp })
}

/// Safely deletes one screenshot file via `openat(..., O_NOFOLLOW)` + `unlinkat(parent, name, 0)`.
/// Never follows symlinks and refuses paths outside allowed screenshot trees.
pub fn delete_screenshot(profile_dir: &Path, target: &Path) -> Result<(), String> {
    let parts = parse_allowed_rel_components(profile_dir, target)?;
    let profile_fd = open_dir_root(profile_dir)
        .map_err(|e| format!("cannot open profile directory: {e}"))?;
    let root_dev = fstat_raw(profile_fd.as_raw_fd())
        .map_err(|e| format!("cannot stat profile directory: {e}"))?
        .st_dev as u64;

    let (file_name, dirs) = parts.split_last().unwrap();
    let mut cur = profile_fd;
    for dir in dirs {
        cur = open_dir_at_nofollow(cur.as_raw_fd(), dir, root_dev)
            .map_err(|e| format!("cannot open screenshot directory {dir}: {e}"))?;
    }

    let cname = CString::new(file_name.as_str()).unwrap();
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(cur.as_raw_fd(), cname.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(format!("cannot stat screenshot: {}", io::Error::last_os_error()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err("refusing to delete non-regular file or symlink".to_string());
    }
    if st.st_dev as u64 != root_dev {
        return Err("refusing to delete file on another filesystem".to_string());
    }
    if unsafe { libc::unlinkat(cur.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
        return Err(format!("failed deleting screenshot: {}", io::Error::last_os_error()));
    }
    if let Some(parent) = target.parent() {
        let _ = gizlet_base::sync_dir(parent);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn sample_png(w: u32, h: u32) -> Vec<u8> {
        let rgb = vec![0x42u8; (w as usize) * (h as usize) * 3];
        gizlet_base::png::encode_rgb(w, h, &rgb).unwrap()
    }

    #[test]
    fn saves_aggregates_and_deletes_across_system_and_runtime_sandboxes() {
        let profile = gizlet_base::testing::temp("shots-store");
        let png = sample_png(16, 12);

        // Save two system screenshots in same second -> deduplicated filenames.
        let e1 = save_png_bytes_with_reserve(&profile, Some("io.gizlet.demo"), 16, 12, &png, 0).unwrap();
        let e2 = save_png_bytes_with_reserve(&profile, Some("io.gizlet.demo"), 16, 12, &png, 0).unwrap();
        assert_ne!(e1.path, e2.path);
        assert!(e1.path.is_file() && e2.path.is_file());

        // App screenshots across standard (`screenshots/`), OpenBOR (`ScreenShots/`), and PPSSPP (`PSP/SCREENSHOT/<GAMEID>/`).
        let rag_dir = profile.join("apps/io.rag/screenshots");
        let openbor_dir = profile.join("apps/io.bor/ScreenShots");
        let psp_dir = profile.join("apps/io.psp/PSP/SCREENSHOT/ULJM05800");
        std::fs::create_dir_all(&rag_dir).unwrap();
        std::fs::create_dir_all(&openbor_dir).unwrap();
        std::fs::create_dir_all(&psp_dir).unwrap();
        std::fs::write(rag_dir.join("gba-01.png"), &png).unwrap();
        std::fs::write(openbor_dir.join("bor-01.png"), &png).unwrap();
        std::fs::write(psp_dir.join("psp-01.png"), &png).unwrap();

        // Corrupt image and decode-bomb PNG (> 4096x4096) must be ignored.
        std::fs::write(rag_dir.join("corrupt.png"), b"not a png").unwrap();
        let mut bomb = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        bomb.extend_from_slice(&10000u32.to_be_bytes());
        bomb.extend_from_slice(&10000u32.to_be_bytes());
        bomb.extend_from_slice(&[8, 2, 0, 0, 0]);
        std::fs::write(rag_dir.join("bomb.png"), &bomb).unwrap();

        let mut names = HashMap::new();
        names.insert("io.gizlet.demo".into(), "Demo Game".into());
        names.insert("io.psp".into(), "Monster Hunter P3".into());
        let index = list_screenshots(&profile, &names);
        assert_eq!(index.items.len(), 5);
        assert_eq!(index.total_bytes, (png.len() as u64) * 5);
        assert!(index.items.iter().any(|i| i.app_name == "Demo Game" && i.source == ScreenshotSource::System));
        assert!(index.items.iter().any(|i| i.app_name == "Monster Hunter P3" && i.source == ScreenshotSource::App));
        assert!(index.items.iter().any(|i| i.app_id == "io.bor" && i.source == ScreenshotSource::App));

        // Safe delete works for allowed screenshot.
        delete_screenshot(&profile, &e1.path).unwrap();
        assert!(!e1.path.exists());
        assert_eq!(list_screenshots(&profile, &names).items.len(), 4);
    }

    #[test]
    fn refuses_symlink_escapes_and_out_of_bounds_deletes() {
        let profile = gizlet_base::testing::temp("shots-sec");
        let outside = gizlet_base::testing::temp("shots-outside");
        let png = sample_png(8, 8);
        let secret = outside.join("secret.png");
        std::fs::write(&secret, &png).unwrap();

        let app_shots = profile.join("apps/io.evil/screenshots");
        std::fs::create_dir_all(&app_shots).unwrap();
        let file_link = app_shots.join("escape.png");
        symlink(&secret, &file_link).unwrap();

        let dir_link_parent = profile.join("apps/io.evildir");
        std::fs::create_dir_all(&dir_link_parent).unwrap();
        symlink(&outside, dir_link_parent.join("screenshots")).unwrap();

        // Symlinked files and directories must never appear in listing, be readable, or be deletable.
        let index = list_screenshots(&profile, &HashMap::new());
        assert!(index.items.is_empty(), "symlinks must never be scanned: {:?}", index.items);
        assert!(open_screenshot_for_read(&profile, &file_link).is_err());
        assert!(delete_screenshot(&profile, &file_link).is_err());
        assert!(delete_screenshot(&profile, &dir_link_parent.join("screenshots/secret.png")).is_err());
        assert!(secret.exists(), "target outside profile must stay intact");

        // Regular file outside allowed screenshot subdirs (e.g. app save) cannot be deleted.
        let save_file = profile.join("apps/io.evil/save.png");
        std::fs::write(&save_file, &png).unwrap();
        assert!(delete_screenshot(&profile, &save_file).is_err());
        assert!(save_file.exists());
    }

    #[test]
    fn enforces_space_reserve_before_writing() {
        let profile = gizlet_base::testing::temp("shots-space");
        let png = sample_png(8, 8);
        let err = save_png_bytes_with_reserve(&profile, Some("io.test"), 8, 8, &png, u64::MAX / 2).unwrap_err();
        assert!(err.contains("insufficient free space"), "unexpected err: {err}");
    }

    #[test]
    fn publish_no_replace_refuses_to_overwrite_existing_file() {
        let dir = gizlet_base::testing::temp("shots-noreplace");
        std::fs::write(dir.join("existing.png"), b"first").unwrap();
        let dir_fd = open_dir_root(&dir).unwrap();
        let (mut tmp, c_tmp) = create_exclusive_temp(dir_fd.as_raw_fd(), "shot", 0o640).unwrap();
        tmp.write_all(b"second").unwrap();
        drop(tmp);

        let c_existing = CString::new("existing.png").unwrap();
        let err = publish_no_replace(dir_fd.as_raw_fd(), &c_tmp, &c_existing, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(dir.join("existing.png")).unwrap(), b"first");

        let c_fresh = CString::new("fresh.png").unwrap();
        publish_no_replace(dir_fd.as_raw_fd(), &c_tmp, &c_fresh, false).unwrap();
        assert_eq!(std::fs::read(dir.join("fresh.png")).unwrap(), b"second");
    }

    #[test]
    fn scan_limit_keeps_newest_screenshots_instead_of_oldest() {
        let profile = gizlet_base::testing::temp("shots-newest-cap");
        let dir = system_dir(&profile).join("io.demo");
        std::fs::create_dir_all(&dir).unwrap();
        let png = sample_png(8, 8);
        for name in [
            "20270101-000001.png",
            "20270101-000002.png",
            "20270101-000003.png",
            "20270101-000004.png",
            "20270101-000005.png",
        ] {
            std::fs::write(dir.join(name), &png).unwrap();
        }
        let capped = list_screenshots_with_limit(&profile, &HashMap::new(), 2);
        assert_eq!(capped.items.len(), 2);
        assert!(capped.items[0].id.ends_with("20270101-000005.png"));
        assert!(capped.items[1].id.ends_with("20270101-000004.png"));
    }

    #[test]
    fn app_id_ending_with_image_extension_still_scans_its_system_screenshots() {
        let profile = gizlet_base::testing::temp("shots-appid-ext");
        let png = sample_png(8, 8);
        let saved = save_png_bytes_with_reserve(&profile, Some("io.demo.png"), 8, 8, &png, 0).unwrap();
        assert!(saved.path.is_file());

        let index = list_screenshots(&profile, &HashMap::new());
        assert_eq!(index.items.len(), 1);
        assert_eq!(index.items[0].app_id, "io.demo.png");
        assert_eq!(index.items[0].path, saved.path);

        // Validated descriptor read succeeds for real PNG and rejects decode-bomb replacement.
        let validated = open_validated_screenshot(&profile, &saved.path).unwrap();
        assert_eq!(validated.ext, ".png");
        assert_eq!(validated.read_bounded().unwrap(), png);

        let mut bomb = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        bomb.extend_from_slice(&10000u32.to_be_bytes());
        bomb.extend_from_slice(&10000u32.to_be_bytes());
        bomb.extend_from_slice(&[8, 2, 0, 0, 0]);
        std::fs::write(&saved.path, &bomb).unwrap();
        assert!(open_validated_screenshot(&profile, &saved.path).is_err());
    }
}
