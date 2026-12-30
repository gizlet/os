//! Saving the text export: the latest copy in the data partition and a single
//! overwritten copy in `GIZLETBOOT/diagnostics/`, mounting the boot partition
//! when needed and cleaning up any legacy timestamped files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(all(target_os = "linux", unix))]
use gizlet_base::bootfs::BootfsMountGuard;
use super::model::{HardwareReport, SavedSnapshot};
use gizlet_base::bootfs::should_mount_bootfs;

/// Fixed filename under `GIZLETBOOT/diagnostics/` for the latest hardware & sleep report.
pub const BOOT_HW_REPORT_NAME: &str = "hw-report.txt";

/// Saves a rendered report to `<prefix>/device/diagnostics/hw-report-latest.txt`
/// and, when on Gizlet OS (or when `boot_dir_override` is set), atomically overwrites
/// `GIZLETBOOT/diagnostics/hw-report.txt` (removing any legacy timestamped `hw-*.txt`).
///
/// If a compatibility test run has been recorded under `prefix`, its redacted
/// summary is appended to the report and the latest compatibility log is also
/// mirrored to `GIZLETBOOT/diagnostics/compatibility-test.log` in the same mount.
pub fn save_snapshot(
    report: &HardwareReport,
    prefix: &Path,
    boot_dir_override: Option<&Path>,
) -> io::Result<SavedSnapshot> {
    let mut text = report.render_text();
    if let Some(compat_summary) = crate::compatibility::render_export_summary(prefix) {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
        text.push_str(&compat_summary);
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    let bytes = text.len();

    let data_dir = prefix.join("device/diagnostics");
    fs::create_dir_all(&data_dir)?;
    let data_path = data_dir.join("hw-report-latest.txt");
    gizlet_base::write_atomic(&data_path, text.as_bytes())?;

    let compat_log = crate::compatibility::read_bounded_boot_log(prefix).ok();

    let mut boot_files: Vec<(&str, &[u8])> = vec![(BOOT_HW_REPORT_NAME, text.as_bytes())];
    if let Some(log_bytes) = compat_log.as_deref() {
        boot_files.push((crate::compatibility::BOOT_LOG_NAME, log_bytes));
    }

    let (boot_path, boot_warning) = if boot_dir_override.is_some() || should_mount_bootfs() {
        match write_boot_files(&boot_files, boot_dir_override) {
            Ok(paths) => (paths.into_iter().next(), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };

    Ok(SavedSnapshot {
        data_path,
        boot_path,
        bytes,
        boot_warning,
    })
}

/// Writes one text diagnostic file under `GIZLETBOOT/diagnostics/`.
///
/// The data-partition caller remains responsible for its own durable copy. This
/// helper is public so compatibility runs can mirror each step without creating
/// a second report format.
pub fn write_boot_file(filename: &str, content: &[u8], boot_dir_override: Option<&Path>) -> io::Result<PathBuf> {
    let mut written = write_boot_files(&[(filename, content)], boot_dir_override)?;
    Ok(written
        .pop()
        .unwrap_or_else(|| PathBuf::from("GIZLETBOOT/diagnostics").join(filename)))
}

/// Writes multiple diagnostic files under `GIZLETBOOT/diagnostics/` within a
/// single mount/sync/unmount cycle.
pub fn write_boot_files(
    files: &[(&str, &[u8])],
    boot_dir_override: Option<&Path>,
) -> io::Result<Vec<PathBuf>> {
    if let Some(boot_dir) = boot_dir_override {
        return write_boot_snapshots(boot_dir, files);
    }
    if should_mount_bootfs() {
        return save_batch_to_gizletboot(files);
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, "GIZLETBOOT is unavailable"))
}

fn write_boot_snapshots(boot_dir: &Path, files: &[(&str, &[u8])]) -> io::Result<Vec<PathBuf>> {
    let diag_dir = boot_dir.join("diagnostics");
    fs::create_dir_all(&diag_dir)?;
    let mut written = Vec::with_capacity(files.len());
    let mut wrote_hw_report = false;
    let mut wrote_compat_log = false;
    for (filename, content) in files {
        let dest = diag_dir.join(filename);
        gizlet_base::write_atomic(&dest, content)?;
        written.push(PathBuf::from("GIZLETBOOT/diagnostics").join(filename));
        if *filename == BOOT_HW_REPORT_NAME {
            wrote_hw_report = true;
        } else if *filename == crate::compatibility::BOOT_LOG_NAME {
            wrote_compat_log = true;
        }
    }
    // Prune each legacy timestamped family only after its fixed-name replacement
    // has been written so unrelated snapshots are preserved.
    if wrote_hw_report {
        prune_legacy_boot_files(&diag_dir, "hw-", ".txt", BOOT_HW_REPORT_NAME);
    }
    if wrote_compat_log {
        prune_legacy_boot_files(&diag_dir, "compat-", ".log", crate::compatibility::BOOT_LOG_NAME);
    }
    Ok(written)
}

fn prune_legacy_boot_files(diag_dir: &Path, prefix: &str, suffix: &str, keep_name: &str) {
    let Ok(entries) = fs::read_dir(diag_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name != keep_name && name.starts_with(prefix) && name.ends_with(suffix) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(all(target_os = "linux", unix))]
fn save_batch_to_gizletboot(files: &[(&str, &[u8])]) -> io::Result<Vec<PathBuf>> {
    let guard = BootfsMountGuard::mount("rw")?;
    write_boot_snapshots(guard.path(), files)
}

#[cfg(not(all(target_os = "linux", unix)))]
fn save_batch_to_gizletboot(_files: &[(&str, &[u8])]) -> io::Result<Vec<PathBuf>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "GIZLETBOOT mount is only available on Gizlet OS",
    ))
}
