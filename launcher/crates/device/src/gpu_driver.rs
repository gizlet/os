//! Opt-in graphics driver selection (`Mesa` / `G31`) for Mali-G31 devices
//! (RK3326, Allwinner H700), persisted on `/data/device/settings/gpu-driver.ini`
//! and latched once per boot by Runtime 1's `gizlet-run` into `/run/gizlet/gpu-driver`.
//!
//! Mesa (Panfrost) is the default. Switching to the experimental G31 Rust
//! userspace driver takes effect on the next restart so Launcher and all apps
//! share a single graphics stack for the entire boot session.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Path relative to the Gizlet data prefix (`/data` on Gizlet OS).
pub const GPU_DRIVER_CONFIG_REL: &str = "device/settings/gpu-driver.ini";

/// Boot-latched active driver state written once per boot by `gizlet-run`.
pub const GPU_DRIVER_LATCH_PATH: &str = "/run/gizlet/gpu-driver";

/// Marker created once per boot by Launcher after its first visible G31 frame
/// renders cleanly without Panfrost kernel faults.
pub const GPU_DRIVER_HEALTHY_PATH: &str = "/run/gizlet/gpu-driver-healthy";

/// Diagnostic marker written when the boot-time failsafe reverts G31 to Mesa.
pub const GPU_DRIVER_FALLBACK_PATH: &str = "/run/gizlet/gpu-driver-fallback";

/// Maximum time the session waits for G31's initial visible frame before
/// assuming a startup hang and falling back to Mesa.
pub const G31_STARTUP_TIMEOUT: Duration = Duration::from_secs(20);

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
            gizlet_base::paths::system_device_path("runtime/1-current"),
            gizlet_base::paths::system_device_path("runtime/1"),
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

/// Returns `true` if `rgba` (`RGBA8888`) contains at least one visibly non-black
/// pixel (`max(r, g, b) > 8`). A GPU fragment job fault (`DATA_INVALID_FAULT`)
/// leaves newly allocated framebuffers all-zero black.
pub fn frame_has_visible_pixels(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).any(|px| px[0] > 8 || px[1] > 8 || px[2] > 8)
}

/// Parses one Linux `/dev/kmsg` record (`<prio>,<seq>,<ts_us>,<flags>;<msg>`).
pub fn parse_kmsg_record(record: &str) -> Option<(u64, &str)> {
    let (header, msg) = record.split_once(';')?;
    let mut parts = header.split(',');
    let _prio = parts.next()?;
    let seq = parts.next()?.trim().parse::<u64>().ok()?;
    Some((seq, msg.trim()))
}

/// Returns `true` if a kernel log line reports a Panfrost GPU execution fault.
pub fn is_panfrost_fault_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if !lower.contains("panfrost") {
        return false;
    }
    [
        "js fault",
        "gpu fault",
        "data_invalid_fault",
        "mmu fault",
        "as_fault",
        "sched timedout",
        "job timed out",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Checks a block of `/dev/kmsg` lines for any Panfrost fault strictly after `after_seq`.
pub fn kmsg_has_panfrost_fault_after_seq(records: &str, after_seq: u64) -> bool {
    records.lines().any(|line| {
        parse_kmsg_record(line)
            .is_some_and(|(seq, msg)| seq > after_seq && is_panfrost_fault_message(msg))
    })
}

/// Returns the latest `/dev/kmsg` sequence number before GPU initialization, or
/// `None` if `/dev/kmsg` cannot be read.
#[cfg(target_os = "linux")]
pub fn kmsg_latest_seq() -> Option<u64> {
    let mut latest = 0u64;
    read_kmsg_records(|seq, _| {
        latest = latest.max(seq);
        false
    })?;
    Some(latest)
}

#[cfg(not(target_os = "linux"))]
pub fn kmsg_latest_seq() -> Option<u64> {
    None
}

/// Returns `true` if `/dev/kmsg` recorded any Panfrost GPU fault with sequence
/// number strictly greater than `after_seq`.
#[cfg(target_os = "linux")]
pub fn has_panfrost_fault_after_seq(after_seq: Option<u64>) -> bool {
    let Some(after_seq) = after_seq else {
        return false;
    };
    let mut faulted = false;
    let _ = read_kmsg_records(|seq, msg| {
        if seq > after_seq && is_panfrost_fault_message(msg) {
            faulted = true;
            return true;
        }
        false
    });
    faulted
}

#[cfg(not(target_os = "linux"))]
pub fn has_panfrost_fault_after_seq(_after_seq: Option<u64>) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn read_kmsg_records(mut on_record: impl FnMut(u64, &str) -> bool) -> Option<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/kmsg")
        .ok()?;
    let fd = file.as_raw_fd();
    let mut buf = [0u8; 4096];
    for _ in 0..32_768 {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            let line = String::from_utf8_lossy(&buf[..n as usize]);
            if let Some((seq, msg)) = parse_kmsg_record(&line) {
                if on_record(seq, msg) {
                    break;
                }
            }
            continue;
        }
        if n == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EPIPE) => continue,
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => break,
            _ => break,
        }
    }
    Some(())
}

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Atomically writes `content` to `path` with mode `0644` (never following
/// symlinks at the temporary staging path).
pub fn write_atomic_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let existed = parent.exists();
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o755));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tmp");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(&tmp)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Records that G31 rendered its first visible frame cleanly on this boot.
pub fn mark_healthy(path: &Path) -> std::io::Result<()> {
    write_atomic_file(path, b"ok\n")
}

/// Reverts both the per-boot driver latch and persisted `gpu-driver.ini` to
/// Mesa, and writes a diagnostic fallback marker for the current boot.
pub fn fallback_to_mesa(prefix: &Path, latch_path: &Path, fallback_marker: &Path, reason: &str) {
    if let Err(err) = write_atomic_file(latch_path, b"mesa\n") {
        eprintln!("Gizlet gpu-driver: failed to update latch {}: {err}", latch_path.display());
    }
    let cfg = config_path(prefix);
    if let Err(err) = write_atomic_file(&cfg, render_config(GpuDriver::Mesa).as_bytes()) {
        eprintln!("Gizlet gpu-driver: failed to reset {}: {err}", cfg.display());
    }
    let _ = write_atomic_file(fallback_marker, format!("{reason}\n").as_bytes());
}

/// Syncs the legacy `/var/lib/gizlet/device/settings/gpu-driver.ini` path to
/// Mesa when it exists separately from `prefix` and still selects G31.
#[cfg(target_os = "linux")]
pub fn sync_legacy_config_to_mesa() {
    let legacy = Path::new("/var/lib/gizlet/device/settings/gpu-driver.ini");
    let is_reg = fs::symlink_metadata(legacy).is_ok_and(|m| m.file_type().is_file());
    if is_reg && fs::read_to_string(legacy).is_ok_and(|raw| parse_config(&raw) == GpuDriver::G31) {
        let _ = write_atomic_file(legacy, render_config(GpuDriver::Mesa).as_bytes());
    }
}

#[cfg(not(target_os = "linux"))]
pub fn sync_legacy_config_to_mesa() {}

/// Returns `true` if `path` exists as a regular file without following symlinks.
pub fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// Pure decision mirror of `resolve_use_g31` in `runtime/gizlet-run.c`.
pub fn g31_will_be_active_for(
    prefix: &Path,
    runtime_root: &Path,
    latch_path: &Path,
    env_override: Option<&str>,
    always_software: bool,
    hw_is_mali_g31: bool,
) -> bool {
    if always_software {
        return false;
    }
    let bundle_ok = runtime_has_g31_bundle(runtime_root);
    if let Some(val) = env_override.map(str::trim).filter(|v| !v.is_empty()) {
        if val.eq_ignore_ascii_case("g31") {
            return bundle_ok;
        }
        if val.eq_ignore_ascii_case("mesa") {
            return false;
        }
    }
    if !bundle_ok {
        return false;
    }
    if is_regular_file(latch_path) {
        if let Some(latched) = fs::read_to_string(latch_path).ok().and_then(|s| GpuDriver::parse(&s)) {
            return latched == GpuDriver::G31;
        }
    }
    let want_g31 = if is_regular_file(&config_path(prefix)) {
        load(prefix) == GpuDriver::G31
    } else {
        load(Path::new("/var/lib/gizlet")) == GpuDriver::G31
    };
    want_g31 && hw_is_mali_g31
}

/// Returns `true` if `gizlet-run` under `runtime_root` will launch the next
/// process with the G31 driver.
pub fn g31_will_be_active(prefix: &Path, runtime_root: &Path, latch_path: &Path) -> bool {
    let always_software = std::env::var("LIBGL_ALWAYS_SOFTWARE").is_ok_and(|v| v == "1");
    let env_override = std::env::var("GIZLET_GPU_DRIVER").ok();
    let hw_ok = fs::read("/proc/device-tree/compatible")
        .map(|bytes| is_mali_g31_compatible(&bytes))
        .unwrap_or(false);
    g31_will_be_active_for(
        prefix,
        runtime_root,
        latch_path,
        env_override.as_deref(),
        always_software,
        hw_ok,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn visible_frame_and_panfrost_kmsg_checks_detect_gpu_faults() {
        assert!(!frame_has_visible_pixels(&[]));
        assert!(!frame_has_visible_pixels(&[0, 0, 0, 255, 8, 8, 8, 255]));
        assert!(frame_has_visible_pixels(&[0, 0, 0, 255, 0, 9, 0, 255]));

        let log = "\
6,100,1000000,-;panfrost 1800000.gpu: mali-g31 id 0x7093 major 0x0 minor 0x0 status 0x0
3,105,1500000,-;panfrost 1800000.gpu: js fault, js=0, status=DATA_INVALID_FAULT, head=0x23b9000, tail=0x23b9000
6,110,2000000,-;panfrost 1800000.gpu: clock rate = 432000000
";
        assert!(!kmsg_has_panfrost_fault_after_seq(log, 105));
        assert!(!kmsg_has_panfrost_fault_after_seq(log, 110));
        assert!(kmsg_has_panfrost_fault_after_seq(log, 100));
        assert!(kmsg_has_panfrost_fault_after_seq(log, 0));
        assert!(!is_panfrost_fault_message("panfrost 1800000.gpu: mali-g31 id 0x7093"));
        assert!(is_panfrost_fault_message("panfrost 1800000.gpu: gpu sched timedout"));
    }

    #[test]
    fn fallback_to_mesa_updates_latch_config_and_marker_atomically() {
        let root = temp_dir("fallback");
        let rt = root.join("rt");
        for rel in G31_REQUIRED_FILES {
            let p = rt.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"stub").unwrap();
        }
        let latch = root.join("run/gpu-driver");
        let marker = root.join("run/gpu-driver-fallback");
        let healthy = root.join("run/gpu-driver-healthy");
        write_atomic_file(&config_path(&root), render_config(GpuDriver::G31).as_bytes()).unwrap();
        write_atomic_file(&latch, b"g31\n").unwrap();

        assert!(g31_will_be_active_for(&root, &rt, &latch, None, false, true));
        assert!(!g31_will_be_active_for(&root, &rt, &latch, Some("mesa"), false, true));
        assert!(!g31_will_be_active_for(&root, &rt, &latch, None, true, true));

        fallback_to_mesa(&root, &latch, &marker, "exit_1");
        assert_eq!(fs::read_to_string(&latch).unwrap(), "mesa\n");
        assert_eq!(load(&root), GpuDriver::Mesa);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "exit_1\n");
        assert!(!g31_will_be_active_for(&root, &rt, &latch, None, false, true));

        mark_healthy(&healthy).unwrap();
        assert!(healthy.is_file());
        let _ = fs::remove_dir_all(root);
    }
}
