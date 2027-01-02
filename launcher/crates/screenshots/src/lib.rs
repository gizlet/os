//! Global DRM screenshot capture, multi-source `O_NOFOLLOW` aggregation, and TF card export.
//!
//! Layer 4 feature crate (uses only `base`, `device`, and `packages`). Shared by
//! `system-ui`, `remote`, `cli`, and the Launcher's `我的口袋 → 截图` subview.

gizlet_base::same_target!();

pub mod export;
pub mod store;

use gizlet_device::drm_capture::CapturedFrame;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Origin of a screenshot shown in the unified handheld/Web gallery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotSource {
    /// Captured via Gizlet OS global capture (`<profile>/home/Screenshots/...`).
    System,
    /// Captured inside an emulator or app sandbox (`<profile>/apps/<id>/...`).
    App,
}

/// One validated screenshot entry on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotEntry {
    /// Profile-relative POSIX identifier (e.g. `home/Screenshots/system/20270102-061000.png`).
    pub id: String,
    /// Absolute filesystem path to the image file.
    pub path: PathBuf,
    /// Origin (`system` vs `app`).
    pub source: ScreenshotSource,
    /// Owning app ID, or `"system"` for Launcher / root-level system screenshots.
    pub app_id: String,
    /// Human-readable display name resolved from installed packages (or fallback).
    pub app_name: String,
    pub width: u32,
    pub height: u32,
    pub size: u64,
    /// Modification timestamp in whole seconds since Unix epoch.
    pub modified: u64,
}

/// Aggregated gallery listing for one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotIndex {
    pub items: Vec<ScreenshotEntry>,
    pub total_bytes: u64,
}

/// Destination kind for external storage card export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportTargetKind {
    Tf2,
    Tf1,
}

impl ExportTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tf2 => "tf2",
            Self::Tf1 => "tf1",
        }
    }
}

/// One detected writable external export destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportTarget {
    pub kind: ExportTargetKind,
    pub root: PathBuf,
    pub dest_dir: PathBuf,
}

/// Result summary of exporting one or more screenshots to external storage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSummary {
    pub target: ExportTargetKind,
    pub dest_dir: PathBuf,
    pub copied: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// Encodes `frame` as PNG and saves it atomically under `<profile_dir>/home/Screenshots/<app_id>/`.
pub fn save_captured_frame(
    profile_dir: &Path,
    app_id: Option<&str>,
    frame: &CapturedFrame,
) -> Result<ScreenshotEntry, String> {
    let png = gizlet_base::png::encode_rgb(frame.width, frame.height, &frame.rgb)?;
    store::save_png_bytes(profile_dir, app_id, frame.width, frame.height, &png)
}

/// Captures the active DRM/KMS scanout frame and saves it atomically under `<profile_dir>/home/Screenshots/<app_id>/`.
pub fn capture_and_save(profile_dir: &Path, app_id: Option<&str>) -> Result<ScreenshotEntry, String> {
    #[cfg(target_os = "linux")]
    {
        let frame = gizlet_device::drm_capture::linux::capture_active_rgb()
            .map_err(|e| e.to_string())?;
        save_captured_frame(profile_dir, app_id, &frame)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (profile_dir, app_id);
        Err("DRM framebuffer capture is only available on Linux".into())
    }
}
