//! Opt-in graphics driver selection (`Mesa` / `G31`) for Mali-G31 devices
//! (RK3326, Allwinner H700), persisted on `/data/device/settings/gpu-driver.ini`
//! and latched once per boot by Runtime 1's `gizlet-run` into `/run/gizlet/gpu-driver`.
//!
//! Mesa (Panfrost) is the default. Switching to the experimental G31 Rust
//! userspace driver takes effect on the next restart so Launcher and all apps
//! share a single graphics stack for the entire boot session.

use std::fs;
use std::path::{Path, PathBuf};

/// Path relative to the Gizlet data prefix (`/data` on Gizlet OS).
pub const GPU_DRIVER_CONFIG_REL: &str = "device/settings/gpu-driver.ini";

/// Boot-latched active driver state written once per boot by `gizlet-run`.
pub const GPU_DRIVER_LATCH_PATH: &str = "/run/gizlet/gpu-driver";

/// Environment variable set by `gizlet-run` naming the active driver (`mesa` or `g31`).
pub const GPU_DRIVER_ACTIVE_ENV: &str = "GIZLET_GPU_DRIVER_ACTIVE";

/// Runtime-relative paths required for the isolated G31 driver bundle
/// (kept in sync with `has_g31_driver_bundle` in `runtime/gizlet-run.c`).
pub const G31_REQUIRED_FILES: &[&str] = &[
    "drivers/g31/lib/libg31_core.so.1",
    "drivers/g31/lib/libEGL_g31.so.0",
    "drivers/g31/lib/libgbm.so.1",
    "drivers/g31/share/glvnd/egl_vendor.d/50_g31.json",
    "drivers/g31/share/vulkan/icd.d/g31_icd.json",
];

/// Returns `true` if `runtime_root` contains a complete isolated G31 bundle.
pub fn runtime_has_g31_bundle(runtime_root: &Path) -> bool {
    G31_REQUIRED_FILES.iter().all(|rel| runtime_root.join(rel).is_file())
}

/// Device Tree compatible strings for Mali-G31 SoCs supported by G31.
pub const MALI_G31_COMPATIBLES: &[&str] = &[
    "rockchip,rk3326",
    "rockchip,px30",
    "allwinner,sun50i-h700",
    "allwinner,sun50i-h616",
];

/// Selectable userspace graphics driver on Mali-G31 boards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuDriver {
    #[default]
    Mesa,
    G31,
}

impl GpuDriver {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mesa => "mesa",
            Self::G31 => "g31",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("mesa") {
            Some(Self::Mesa)
        } else if trimmed.eq_ignore_ascii_case("g31") {
            Some(Self::G31)
        } else {
            None
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Mesa => Self::G31,
            Self::G31 => Self::Mesa,
        }
    }
}

/// Configured vs boot-time active state for Mali-G31 graphics driver selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuDriverState {
    /// Whether this device has Mali-G31 hardware and Runtime 1 carries the G31 bundle.
    pub supported: bool,
    /// Persisted preference in `device/settings/gpu-driver.ini`.
    pub configured: GpuDriver,
    /// Driver active for the current boot (latched by `gizlet-run`).
    pub active: GpuDriver,
}

impl GpuDriverState {
    pub fn needs_reboot(self) -> bool {
        self.supported && self.configured != self.active
    }
}

/// Returns `true` if a NUL-separated `/proc/device-tree/compatible` buffer names
/// a Mali-G31 SoC supported by `gizlet/g31`.
pub fn is_mali_g31_compatible(compatible_bytes: &[u8]) -> bool {
    compatible_bytes.split(|&b| b == 0).any(|entry| {
        std::str::from_utf8(entry)
            .is_ok_and(|s| MALI_G31_COMPATIBLES.contains(&s))
    })
}

/// Detects whether this host has Mali-G31 hardware and Runtime 1 includes `drivers/g31`.
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub fn detect_supported() -> bool {
    if std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1") {
        return true;
    }
    let hw_ok = fs::read("/proc/device-tree/compatible")
        .map(|bytes| is_mali_g31_compatible(&bytes))
        .unwrap_or(false);
    if !hw_ok {
        return false;
    }
    let active_runtime = if let Some(path) = std::env::var_os("GIZLET_RUNNING_RUNTIME") {
        Some(PathBuf::from(path))
    } else {
        let candidates = [
            PathBuf::from("/run/gizlet-ota-runtime"),
            crate::profiles::system_device_path("runtime/1-current"),
            crate::profiles::system_device_path("runtime/1"),
        ];
        candidates
            .into_iter()
            .find(|rt| rt.join("bin/gizlet-run").is_file() || rt.is_dir())
    };
    active_runtime.is_some_and(|rt| runtime_has_g31_bundle(&rt))
}

#[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
pub fn detect_supported() -> bool {
    true
}

/// Full path to `gpu-driver.ini` under `prefix`.
pub fn config_path(prefix: &Path) -> PathBuf {
    prefix.join(GPU_DRIVER_CONFIG_REL)
}

/// Parses `device/settings/gpu-driver.ini`, defaulting to `GpuDriver::Mesa` on
/// absent or invalid input. Matches `runtime/gizlet-run.c`: last `driver=...`
/// line wins, and only `g31` (case-insensitive) selects G31.
pub fn parse_config(text: &str) -> GpuDriver {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut selected = GpuDriver::Mesa;
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("driver") {
            selected = if v.trim().eq_ignore_ascii_case("g31") {
                GpuDriver::G31
            } else {
                GpuDriver::Mesa
            };
        }
    }
    selected
}

/// Renders `device/settings/gpu-driver.ini` contents.
pub fn render_config(driver: GpuDriver) -> String {
    format!(
        "# Graphics driver selection for Mali-G31 devices, read at boot by gizlet-run.\ndriver = {}\n",
        driver.as_str()
    )
}

/// Loads the persisted graphics driver preference from `prefix/device/settings/gpu-driver.ini`.
pub fn load(prefix: &Path) -> GpuDriver {
    fs::read_to_string(config_path(prefix))
        .map(|raw| parse_config(&raw))
        .unwrap_or(GpuDriver::Mesa)
}

/// Detects which graphics driver is active for the current boot.
#[cfg(all(target_os = "linux", unix))]
pub fn detect_active() -> GpuDriver {
    if std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1") {
        return GpuDriver::Mesa;
    }
    if let Ok(val) = std::env::var(GPU_DRIVER_ACTIVE_ENV) {
        if let Some(d) = GpuDriver::parse(&val) {
            return d;
        }
    }
    fs::read_to_string(GPU_DRIVER_LATCH_PATH)
        .ok()
        .and_then(|raw| GpuDriver::parse(&raw))
        .unwrap_or(GpuDriver::Mesa)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn detect_active() -> GpuDriver {
    GpuDriver::Mesa
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gizlet-gpu-driver-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_renders_and_loads_gpu_driver_config_safely() {
        assert_eq!(parse_config(""), GpuDriver::Mesa);
        assert_eq!(parse_config("# comment\n"), GpuDriver::Mesa);
        assert_eq!(parse_config("driver = g31\n"), GpuDriver::G31);
        assert_eq!(parse_config("\u{feff}  DRIVER = G31 \r\n"), GpuDriver::G31);
        assert_eq!(parse_config("driver = mesa\n"), GpuDriver::Mesa);
        assert_eq!(parse_config("driver = g31\ndriver = mesa\n"), GpuDriver::Mesa);
        assert_eq!(parse_config("driver = mesa\ndriver = g31\n"), GpuDriver::G31);
        assert_eq!(parse_config("driver = g31\ndriver = unknown\n"), GpuDriver::Mesa);

        assert_eq!(parse_config(&render_config(GpuDriver::G31)), GpuDriver::G31);
        assert_eq!(parse_config(&render_config(GpuDriver::Mesa)), GpuDriver::Mesa);

        let prefix = temp_dir("load");
        assert_eq!(load(&prefix), GpuDriver::Mesa);
        let path = config_path(&prefix);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, render_config(GpuDriver::G31)).unwrap();
        assert_eq!(load(&prefix), GpuDriver::G31);
        fs::write(&path, render_config(GpuDriver::Mesa)).unwrap();
        assert_eq!(load(&prefix), GpuDriver::Mesa);
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn detects_mali_g31_socs_only() {
        assert!(is_mali_g31_compatible(b"gameconsole,r36s-v30\0rockchip,rk3326\0"));
        assert!(is_mali_g31_compatible(b"anbernic,rg35xx-h\0allwinner,sun50i-h700\0"));
        assert!(is_mali_g31_compatible(b"rockchip,px30\0"));
        assert!(!is_mali_g31_compatible(b"anbernic,rg353v\0rockchip,rk3566\0"));
        assert!(!is_mali_g31_compatible(b"trimui,smart-pro\0allwinner,sun50i-a133\0"));
        assert!(!is_mali_g31_compatible(b"linux,dummy-virt\0"));
        assert!(!is_mali_g31_compatible(b""));
    }

    #[test]
    fn state_reports_reboot_only_when_supported_and_changed() {
        let unsupported = GpuDriverState {
            supported: false,
            configured: GpuDriver::G31,
            active: GpuDriver::Mesa,
        };
        assert!(!unsupported.needs_reboot());

        let same = GpuDriverState {
            supported: true,
            configured: GpuDriver::Mesa,
            active: GpuDriver::Mesa,
        };
        assert!(!same.needs_reboot());

        let pending = GpuDriverState {
            supported: true,
            configured: GpuDriver::G31,
            active: GpuDriver::Mesa,
        };
        assert!(pending.needs_reboot());
    }
}
