//! External storage card detection (TF2 & 4-partition TF1 user data volume) and
//! idempotent, FAT32/exFAT/NTFS-safe screenshot export.

use crate::store::{open_screenshot_for_read, SYSTEM_DIR_NAME};
use crate::{ExportSummary, ExportTarget, ExportTargetKind, ScreenshotEntry};
use gizlet_packages::files::{self, FsKind};
use gizlet_packages::storage_v2;
use std::fs::{self, File};
use std::io::{self, Write};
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

/// Exports `entries` into `target.dest_dir` with atomic temp+fsync+rename and idempotent skipping.
pub fn export_entries(
    profile_dir: &Path,
    entries: &[ScreenshotEntry],
    target: &ExportTarget,
) -> Result<ExportSummary, String> {
    export_to_dir(profile_dir, entries, target.kind, &target.dest_dir, EXPORT_RESERVE)
}

pub fn export_to_dir(
    profile_dir: &Path,
    entries: &[ScreenshotEntry],
    kind: ExportTargetKind,
    dest_dir: &Path,
    reserve_bytes: u64,
) -> Result<ExportSummary, String> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("cannot create export directory {}: {e}", dest_dir.display()))?;
    let dir_file = File::open(dest_dir)
        .map_err(|e| format!("cannot open export directory {}: {e}", dest_dir.display()))?;
    if files::space_of(dir_file.as_raw_fd())
        .map_err(|e| format!("cannot inspect export destination: {e}"))?
        .read_only
    {
        return Err("export destination is mounted read-only".to_string());
    }

    let mut copied = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let pid = std::process::id();

    for (idx, entry) in entries.iter().enumerate() {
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

        // Idempotent skip if a file with the same name and byte size already exists;
        // otherwise disambiguate colliding filenames cleanly.
        let mut chosen = None;
        let mut already_present = false;
        for suffix in 0u32..1000 {
            let name = with_numeric_suffix(&base_name, suffix);
            let dst_path = dest_dir.join(&name);
            match fs::symlink_metadata(&dst_path) {
                Ok(meta) if meta.is_file() && meta.len() == src_size => {
                    already_present = true;
                    break;
                }
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    chosen = Some((name, dst_path));
                    break;
                }
                Err(_) => break,
            }
        }
        if already_present {
            skipped += 1;
            continue;
        }
        let Some((name, dst_path)) = chosen else {
            failed += 1;
            continue;
        };

        if files::require_space(dir_file.as_raw_fd(), src_size, reserve_bytes).is_err() {
            return Err("insufficient free space on export storage card".to_string());
        }

        let tmp_path = dest_dir.join(format!(".{name}.{pid}.{idx}.tmp"));
        let copy_res = (|| -> io::Result<()> {
            let mut out = File::create(&tmp_path)?;
            io::copy(&mut src_file, &mut out)?;
            out.flush()?;
            out.sync_all()?;
            Ok(())
        })();

        match copy_res {
            Ok(()) => {
                if fs::rename(&tmp_path, &dst_path).is_ok() {
                    copied += 1;
                } else {
                    let _ = fs::remove_file(&tmp_path);
                    failed += 1;
                }
            }
            Err(_) => {
                let _ = fs::remove_file(&tmp_path);
                failed += 1;
            }
        }
    }

    let _ = gizlet_base::sync_dir(dest_dir);
    Ok(ExportSummary {
        target: kind,
        dest_dir: dest_dir.to_path_buf(),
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

    #[test]
    fn sanitizes_fat32_illegal_chars_and_windows_reserved_names() {
        let name = sanitize_export_filename("io:bad/app*name?", "shot<1>:2027.png");
        assert_eq!(files::check_name(FsKind::Fat32, &name).is_ok(), true);
        assert!(!name.contains(':') && !name.contains('*') && !name.contains('<'));

        let reserved = sanitize_export_filename("", "CON.png");
        assert!(files::check_name(FsKind::Fat32, &reserved).is_ok());
        assert_ne!(reserved.to_ascii_uppercase(), "CON.PNG");
    }

    #[test]
    fn exports_idempotently_and_disambiguates_different_sizes() {
        let profile = gizlet_base::testing::temp("export-profile");
        let dest = gizlet_base::testing::temp("export-card").join("Screenshots");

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
}
