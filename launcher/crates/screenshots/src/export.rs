//! External storage card detection (TF2 & 4-partition TF1 user data volume) and
//! idempotent, FAT32/exFAT/NTFS-safe screenshot export.

use crate::store::{
    create_exclusive_temp, fstat_raw, open_dir_at_nofollow, open_dir_root, open_reg_at_nofollow,
    open_screenshot_for_read, publish_no_replace, SYSTEM_DIR_NAME,
};
use crate::{ExportSummary, ExportTarget, ExportTargetKind, ScreenshotEntry};
use gizlet_packages::files::{self, FsKind};
use gizlet_packages::storage_v2;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

/// Free-space headroom kept on external storage cards during export (16 MiB).
const EXPORT_RESERVE: u64 = 16 << 20;

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_writable_dir(path: &Path) -> bool {
    let Ok(dir) = File::open(path) else {
        return false;
    };
    files::space_of(dir.as_raw_fd()).is_ok_and(|s| !s.read_only)
}

/// Detects mounted, writable external storage destinations for screenshot export:
/// - TF2 (`storage_v2::tf2_mount(prefix)` -> `<tf2>/Screenshots/`), verifying it is actually
///   a mounted filesystem via `gizlet_packages::files::mounted` (never an empty rootfs stub dir).
/// - 4-partition TF1 user volume (`storage_v2::detect_tf1(prefix)` -> `<tf1.rw_root>/Screenshots/`).
pub fn detect_export_targets(prefix: &Path) -> Vec<ExportTarget> {
    let mut targets = Vec::new();

    if let Some(tf2) = storage_v2::tf2_mount(prefix) {
        if files::mounted(&tf2) && is_writable_dir(&tf2) {
            targets.push(ExportTarget {
                kind: ExportTargetKind::Tf2,
                dest_dir: tf2.join(SYSTEM_DIR_NAME),
                root: tf2,
            });
        }
    }

    if let Some(tf1) = storage_v2::detect_tf1(prefix) {
        if tf1.rw_root.is_dir() && is_writable_dir(&tf1.rw_root) {
            targets.push(ExportTarget {
                kind: ExportTargetKind::Tf1,
                dest_dir: tf1.rw_root.join(SYSTEM_DIR_NAME),
                root: tf1.rw_root,
            });
        }
    }

    targets
}

/// Sanitizes `app_id` and `orig_name` into a FAT32/exFAT/NTFS-safe export filename
/// `<sanitized_app>-<sanitized_orig>`, guaranteed to pass `files::check_name(FsKind::Fat32, ...)`.
pub fn sanitize_export_filename(app_id: &str, orig_name: &str) -> String {
    let sanitize_part = |s: &str, max_len: usize| -> String {
        let mut out = String::new();
        for ch in s.chars() {
            let bad = ch.is_control()
                || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
            let c = if bad { '_' } else { ch };
            if out.len() + c.len_utf8() > max_len {
                break;
            }
            out.push(c);
        }
        out.trim_matches(|c: char| c == ' ' || c == '.').to_string()
    };

    let (raw_stem, raw_ext) = match orig_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 8 => (s, e),
        _ => (orig_name, "png"),
    };

    let app_part = sanitize_part(app_id, 48);
    let stem_part = sanitize_part(raw_stem, 96);
    let ext_part = sanitize_part(raw_ext, 8).to_ascii_lowercase();
    let ext = if ext_part.is_empty() { "png".to_string() } else { ext_part };

    let mut stem = match (app_part.is_empty(), stem_part.is_empty()) {
        (true, true) => "screenshot".to_string(),
        (true, false) => stem_part,
        (false, true) => app_part,
        (false, false) => {
            if stem_part.starts_with(&format!("{app_part}-")) {
                stem_part
            } else {
                format!("{app_part}-{stem_part}")
            }
        }
    };

    let upper = stem.to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&upper.as_str()) {
        stem.insert(0, '_');
    }

    let mut candidate = format!("{stem}.{ext}");
    if files::check_name(FsKind::Fat32, &candidate).is_err() {
        candidate = format!("screenshot.{ext}");
    }
    candidate
}

fn with_numeric_suffix(name: &str, suffix: u32) -> String {
    if suffix == 0 {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}-{suffix}.{ext}"),
        None => format!("{name}-{suffix}"),
    }
}

fn files_equal(a: &mut File, b: &mut File) -> io::Result<bool> {
    a.seek(SeekFrom::Start(0))?;
    b.seek(SeekFrom::Start(0))?;
    let mut ba = [0u8; 32 * 1024];
    let mut bb = [0u8; 32 * 1024];
    loop {
        let na = read_chunk(a, &mut ba)?;
        let nb = read_chunk(b, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn read_chunk(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// Exports `entries` into `target.dest_dir` with `O_NOFOLLOW` fd traversal, `O_EXCL` temp
/// creation, no-replace publish, and content-verified idempotent skipping.
pub fn export_entries(
    profile_dir: &Path,
    entries: &[ScreenshotEntry],
    target: &ExportTarget,
) -> Result<ExportSummary, String> {
    export_to_root(
        profile_dir,
        entries,
        target.kind,
        &target.root,
        SYSTEM_DIR_NAME,
        EXPORT_RESERVE,
    )
}

pub fn export_to_dir(
    profile_dir: &Path,
    entries: &[ScreenshotEntry],
    kind: ExportTargetKind,
    dest_dir: &Path,
    reserve_bytes: u64,
) -> Result<ExportSummary, String> {
    let parent = dest_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("invalid export destination {}", dest_dir.display()))?;
    let name = dest_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| format!("invalid export directory name {}", dest_dir.display()))?;
    export_to_root(profile_dir, entries, kind, parent, name, reserve_bytes)
}

/// Walks `root_dir` -> `dest_name` using directory fds without following symlinks and
/// exports `entries` safely using `O_CREAT | O_EXCL | O_NOFOLLOW` temporary files.
pub fn export_to_root(
    profile_dir: &Path,
    entries: &[ScreenshotEntry],
    kind: ExportTargetKind,
    root_dir: &Path,
    dest_name: &str,
    reserve_bytes: u64,
) -> Result<ExportSummary, String> {
    let root_fd = open_dir_root(root_dir)
        .map_err(|e| format!("cannot open export root {}: {e}", root_dir.display()))?;
    let root_dev = fstat_raw(root_fd.as_raw_fd())
        .map_err(|e| format!("cannot stat export root {}: {e}", root_dir.display()))?
        .st_dev as u64;

    let c_dest = CString::new(dest_name)
        .map_err(|_| "invalid export directory name".to_string())?;
    if unsafe { libc::mkdirat(root_fd.as_raw_fd(), c_dest.as_ptr(), 0o755) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(format!("cannot create export directory {dest_name}: {err}"));
        }
    }
    let dest_fd = open_dir_at_nofollow(root_fd.as_raw_fd(), dest_name, root_dev)
        .map_err(|e| format!("cannot safely open export directory {dest_name}: {e}"))?;

    if files::space_of(dest_fd.as_raw_fd())
        .map_err(|e| format!("cannot inspect export destination: {e}"))?
        .read_only
    {
        return Err("export destination is mounted read-only".to_string());
    }

    let mut copied = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;

    for entry in entries {
        let Ok((mut src_file, src_size)) = open_screenshot_for_read(profile_dir, &entry.path) else {
            failed += 1;
            continue;
        };
        let orig_name = entry
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("screenshot.png");
        let base_name = sanitize_export_filename(&entry.app_id, orig_name);

        // Scan existing candidate slots without following symlinks:
        // - Identical regular file (same size AND identical bytes) -> idempotent skip.
        // - Different regular file, symlink, or non-regular entry -> advance suffix.
        let mut first_free_suffix: Option<u32> = None;
        let mut already_present = false;
        for suffix in 0u32..1000 {
            let name = with_numeric_suffix(&base_name, suffix);
            match open_reg_at_nofollow(dest_fd.as_raw_fd(), &name, root_dev) {
                Ok((mut existing, st)) => {
                    if (st.st_size.max(0) as u64) == src_size
                        && files_equal(&mut existing, &mut src_file).unwrap_or(false)
                    {
                        already_present = true;
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    first_free_suffix.get_or_insert(suffix);
                    break;
                }
                Err(_) => {
                    // Symlink, directory, or non-regular entry: skip this slot without touching it.
                    continue;
                }
            }
        }
        if already_present {
            skipped += 1;
            continue;
        }
        let Some(start_suffix) = first_free_suffix else {
            failed += 1;
            continue;
        };

        if files::require_space(dest_fd.as_raw_fd(), src_size, reserve_bytes).is_err() {
            return Err("insufficient free space on export storage card".to_string());
        }

        let Ok((mut out, c_tmp)) = create_exclusive_temp(dest_fd.as_raw_fd(), "shotexp", 0o644) else {
            failed += 1;
            continue;
        };
        let copy_res = (|| -> io::Result<()> {
            src_file.seek(SeekFrom::Start(0))?;
            io::copy(&mut src_file, &mut out)?;
            out.flush()?;
            out.sync_all()?;
            Ok(())
        })();
        drop(out);

        if copy_res.is_err() {
            unsafe { libc::unlinkat(dest_fd.as_raw_fd(), c_tmp.as_ptr(), 0) };
            failed += 1;
            continue;
        }

        let mut published = false;
        for suffix in start_suffix..1000 {
            let name = with_numeric_suffix(&base_name, suffix);
            let c_final = CString::new(name.as_str()).unwrap();
            match publish_no_replace(dest_fd.as_raw_fd(), &c_tmp, &c_final, true) {
                Ok(()) => {
                    published = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => break,
            }
        }
        if published {
            copied += 1;
        } else {
            unsafe { libc::unlinkat(dest_fd.as_raw_fd(), c_tmp.as_ptr(), 0) };
            failed += 1;
        }
    }

    let _ = unsafe { libc::fsync(dest_fd.as_raw_fd()) };
    Ok(ExportSummary {
        target: kind,
        dest_dir: root_dir.join(dest_name),
        copied,
        skipped,
        failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{list_screenshots, save_png_bytes_with_reserve};
    use std::collections::HashMap;
    use std::os::unix::fs::symlink;

    #[test]
    fn sanitizes_fat32_illegal_chars_and_windows_reserved_names() {
        let name = sanitize_export_filename("io:bad/app*name?", "shot<1>:2027.png");
        assert!(files::check_name(FsKind::Fat32, &name).is_ok());
        assert!(!name.contains(':') && !name.contains('*') && !name.contains('<'));

        let reserved = sanitize_export_filename("", "CON.png");
        assert!(files::check_name(FsKind::Fat32, &reserved).is_ok());
        assert_ne!(reserved.to_ascii_uppercase(), "CON.PNG");
    }

    #[test]
    fn exports_idempotently_and_disambiguates_different_sizes() {
        let profile = gizlet_base::testing::temp("export-profile");
        let card = gizlet_base::testing::temp("export-card");
        let dest = card.join("Screenshots");

        let png1 = gizlet_base::png::encode_rgb(8, 8, &vec![10u8; 8 * 8 * 3]).unwrap();
        let png2 = gizlet_base::png::encode_rgb(12, 8, &vec![200u8; 12 * 8 * 3]).unwrap();
        save_png_bytes_with_reserve(&profile, Some("io.demo"), 8, 8, &png1, 0).unwrap();
        save_png_bytes_with_reserve(&profile, Some("io.demo"), 12, 8, &png2, 0).unwrap();

        let index = list_screenshots(&profile, &HashMap::new());
        assert_eq!(index.items.len(), 2);

        let first = export_to_dir(&profile, &index.items, ExportTargetKind::Tf2, &dest, 0).unwrap();
        assert_eq!((first.copied, first.skipped, first.failed), (2, 0, 0));

        // Second export of the exact same files skips both cleanly.
        let second = export_to_dir(&profile, &index.items, ExportTargetKind::Tf2, &dest, 0).unwrap();
        assert_eq!((second.copied, second.skipped, second.failed), (0, 2, 0));
    }

    #[test]
    fn exports_distinct_same_sized_files_with_same_basename_and_skips_on_repeat() {
        let profile = gizlet_base::testing::temp("export-same-size-profile");
        let card = gizlet_base::testing::temp("export-same-size-card");
        let dest = card.join("Screenshots");

        // Two different 8x8 solid-color PNGs that have the exact same encoded byte length.
        let png_a = gizlet_base::png::encode_rgb(8, 8, &vec![11u8; 8 * 8 * 3]).unwrap();
        let png_b = gizlet_base::png::encode_rgb(8, 8, &vec![99u8; 8 * 8 * 3]).unwrap();
        assert_eq!(png_a.len(), png_b.len());
        assert_ne!(png_a, png_b);

        let dir_a = profile.join("apps/io.ppsspp/PSP/SCREENSHOT/ULUS10001");
        let dir_b = profile.join("apps/io.ppsspp/PSP/SCREENSHOT/ULUS10002");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_a.join("0001.png"), &png_a).unwrap();
        std::fs::write(dir_b.join("0001.png"), &png_b).unwrap();

        let index = list_screenshots(&profile, &HashMap::new());
        assert_eq!(index.items.len(), 2);

        let first = export_to_dir(&profile, &index.items, ExportTargetKind::Tf2, &dest, 0).unwrap();
        assert_eq!((first.copied, first.skipped, first.failed), (2, 0, 0));
        assert!(dest.join("io.ppsspp-0001.png").is_file());
        assert!(dest.join("io.ppsspp-0001-1.png").is_file());

        // Re-exporting skips both cleanly after content verification.
        let second = export_to_dir(&profile, &index.items, ExportTargetKind::Tf2, &dest, 0).unwrap();
        assert_eq!((second.copied, second.skipped, second.failed), (0, 2, 0));
    }

    #[test]
    fn refuses_destination_dir_symlink_and_never_follows_file_symlinks() {
        let profile = gizlet_base::testing::temp("export-symlink-profile");
        let outside = gizlet_base::testing::temp("export-symlink-outside");
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, b"do-not-overwrite").unwrap();

        let png = gizlet_base::png::encode_rgb(8, 8, &vec![77u8; 8 * 8 * 3]).unwrap();
        let src_dir = profile.join("apps/io.demo/screenshots");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("0001.png"), &png).unwrap();
        let index = list_screenshots(&profile, &HashMap::new());
        assert_eq!(index.items.len(), 1);

        // Case 1: `Screenshots` itself on the card is a symlink pointing outside.
        let card1 = gizlet_base::testing::temp("export-symlink-card1");
        symlink(&outside, card1.join("Screenshots")).unwrap();
        assert!(export_to_root(&profile, &index.items, ExportTargetKind::Tf2, &card1, "Screenshots", 0).is_err());

        // Case 2: A symlink sits at the exact destination filename inside `Screenshots`.
        let card2 = gizlet_base::testing::temp("export-symlink-card2");
        let shots2 = card2.join("Screenshots");
        std::fs::create_dir_all(&shots2).unwrap();
        symlink(&victim, shots2.join("io.demo-0001.png")).unwrap();

        let res = export_to_root(&profile, &index.items, ExportTargetKind::Tf2, &card2, "Screenshots", 0).unwrap();
        assert_eq!((res.copied, res.skipped, res.failed), (1, 0, 0));
        assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-overwrite");
        assert!(shots2.join("io.demo-0001-1.png").is_file());
    }
}
