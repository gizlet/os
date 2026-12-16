//! Board-declared CPU and GPU overclock toggles backed by `GIZLETBOOT` marker
//! files (`overclock-cpu`, `overclock-gpu`) and the `/gizlet-overclock` Device
//! Tree node patched by `boot.scr` before Linux boots.

use std::fs;
use std::io;
use std::path::Path;

/// Device Tree node exposed by RK3326 board DTBs describing opt-in overclock OPPs.
pub const DT_OVERCLOCK_DIR: &str = "/proc/device-tree/gizlet-overclock";

/// Empty marker file on `GIZLETBOOT` enabling the board's CPU overclock OPP.
pub const CPU_FLAG_FILE: &str = "overclock-cpu";

/// Empty marker file on `GIZLETBOOT` enabling the board's GPU overclock OPP.
pub const GPU_FLAG_FILE: &str = "overclock-gpu";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverclockTarget {
    Cpu,
    Gpu,
}

impl OverclockTarget {
    pub fn flag_name(self) -> &'static str {
        match self {
            OverclockTarget::Cpu => CPU_FLAG_FILE,
            OverclockTarget::Gpu => GPU_FLAG_FILE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverclockOption {
    /// Safe stock ceiling in MHz when overclock is off.
    pub default_mhz: u32,
    /// Opt-in overclock ceiling in MHz when enabled.
    pub max_mhz: u32,
    /// Configured state persisted on `GIZLETBOOT` (applies on next boot).
    pub enabled: bool,
    /// Active state for the current boot, patched into DT by `boot.scr`.
    pub active: bool,
}

impl OverclockOption {
    pub fn needs_reboot(self) -> bool {
        self.enabled != self.active
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct OverclockState {
    pub cpu: Option<OverclockOption>,
    pub gpu: Option<OverclockOption>,
}

impl OverclockState {
    pub fn has_any(self) -> bool {
        self.cpu.is_some() || self.gpu.is_some()
    }

    pub fn needs_reboot(self) -> bool {
        self.cpu.is_some_and(OverclockOption::needs_reboot)
            || self.gpu.is_some_and(OverclockOption::needs_reboot)
    }

    pub fn option(self, target: OverclockTarget) -> Option<OverclockOption> {
        match target {
            OverclockTarget::Cpu => self.cpu,
            OverclockTarget::Gpu => self.gpu,
        }
    }

    pub fn set_enabled(&mut self, target: OverclockTarget, enabled: bool) -> bool {
        let slot = match target {
            OverclockTarget::Cpu => &mut self.cpu,
            OverclockTarget::Gpu => &mut self.gpu,
        };
        if let Some(opt) = slot.as_mut() {
            opt.enabled = enabled;
            true
        } else {
            false
        }
    }
}

fn read_dt_u32(dir: &Path, prop: &str) -> Option<u32> {
    let bytes = fs::read(dir.join(prop)).ok()?;
    let arr: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn read_dt_option(dir: &Path, prefix: &str) -> Option<OverclockOption> {
    let default_mhz = read_dt_u32(dir, &format!("{prefix}-default-mhz"))?;
    let max_mhz = read_dt_u32(dir, &format!("{prefix}-overclock-mhz"))?;
    if default_mhz == 0 || max_mhz <= default_mhz {
        return None;
    }
    let active = read_dt_u32(dir, &format!("{prefix}-active")).unwrap_or(0) != 0;
    Some(OverclockOption {
        default_mhz,
        max_mhz,
        enabled: active,
        active,
    })
}

/// Reads the board's overclock capability and active boot state from a
/// `/proc/device-tree/gizlet-overclock`-shaped directory.
pub fn read_dt_overclock(dt_dir: &Path) -> Option<OverclockState> {
    if !dt_dir.is_dir() {
        return None;
    }
    let state = OverclockState {
        cpu: read_dt_option(dt_dir, "cpu"),
        gpu: read_dt_option(dt_dir, "gpu"),
    };
    state.has_any().then_some(state)
}

/// Updates `enabled` flags from the marker files present in `boot_dir`.
pub fn apply_boot_flags(state: &mut OverclockState, boot_dir: &Path) {
    if let Some(cpu) = state.cpu.as_mut() {
        cpu.enabled = boot_dir.join(CPU_FLAG_FILE).is_file();
    }
    if let Some(gpu) = state.gpu.as_mut() {
        gpu.enabled = boot_dir.join(GPU_FLAG_FILE).is_file();
    }
}

/// Creates or removes the `overclock-cpu` / `overclock-gpu` marker file inside `boot_dir`.
pub fn write_boot_flag(boot_dir: &Path, target: OverclockTarget, enabled: bool) -> io::Result<()> {
    let path = boot_dir.join(target.flag_name());
    if enabled {
        crate::write_atomic(&path, b"")
    } else {
        match fs::remove_file(&path) {
            Ok(()) => crate::sync_parent_dir(&path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Detects overclock support on the running device by reading Device Tree once
/// and, when supported, inspecting `GIZLETBOOT` read-only once.
#[cfg(all(target_os = "linux", unix))]
pub fn detect_on_device() -> Option<OverclockState> {
    let mut state = read_dt_overclock(Path::new(DT_OVERCLOCK_DIR))?;
    if !crate::bootfs::should_mount_bootfs() {
        return None;
    }
    if let Ok(guard) = crate::bootfs::BootfsMountGuard::mount("ro") {
        apply_boot_flags(&mut state, guard.path());
    }
    Some(state)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn detect_on_device() -> Option<OverclockState> {
    None
}

/// Persists a single overclock marker file on `GIZLETBOOT`.
#[cfg(all(target_os = "linux", unix))]
pub fn set_on_device(target: OverclockTarget, enabled: bool) -> io::Result<()> {
    if !crate::bootfs::should_mount_bootfs() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GIZLETBOOT mount is unavailable",
        ));
    }
    let guard = crate::bootfs::BootfsMountGuard::mount("rw")?;
    write_boot_flag(guard.path(), target, enabled)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn set_on_device(_target: OverclockTarget, _enabled: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "GIZLETBOOT mount is only available on Gizlet OS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gizlet-overclock-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_be32(dir: &Path, name: &str, val: u32) {
        fs::write(dir.join(name), val.to_be_bytes()).unwrap();
    }

    #[test]
    fn parses_device_tree_overclock_node_and_rejects_invalid_values() {
        let missing = temp_dir("missing").join("nope");
        assert_eq!(read_dt_overclock(&missing), None);

        let dt = temp_dir("valid");
        write_be32(&dt, "cpu-default-mhz", 1296);
        write_be32(&dt, "cpu-overclock-mhz", 1416);
        write_be32(&dt, "cpu-active", 1);
        write_be32(&dt, "gpu-default-mhz", 480);
        write_be32(&dt, "gpu-overclock-mhz", 560);
        write_be32(&dt, "gpu-active", 0);

        let state = read_dt_overclock(&dt).expect("valid DT overclock");
        assert_eq!(
            state.cpu,
            Some(OverclockOption {
                default_mhz: 1296,
                max_mhz: 1416,
                enabled: true,
                active: true,
            })
        );
        assert_eq!(
            state.gpu,
            Some(OverclockOption {
                default_mhz: 480,
                max_mhz: 560,
                enabled: false,
                active: false,
            })
        );
        assert!(!state.needs_reboot());

        // Invalid frequency range (max <= default) is ignored while the valid domain remains.
        let partial = temp_dir("partial");
        write_be32(&partial, "cpu-default-mhz", 1200);
        write_be32(&partial, "cpu-overclock-mhz", 1200);
        write_be32(&partial, "gpu-default-mhz", 480);
        write_be32(&partial, "gpu-overclock-mhz", 560);
        let p_state = read_dt_overclock(&partial).expect("gpu-only DT overclock");
        assert_eq!(p_state.cpu, None);
        assert_eq!(
            p_state.gpu,
            Some(OverclockOption {
                default_mhz: 480,
                max_mhz: 560,
                enabled: false,
                active: false,
            })
        );

        let _ = fs::remove_dir_all(dt);
        let _ = fs::remove_dir_all(partial);
    }

    #[test]
    fn writes_reads_and_removes_boot_flags_and_tracks_reboot_state() {
        let dt = temp_dir("dt-flags");
        write_be32(&dt, "cpu-default-mhz", 1008);
        write_be32(&dt, "cpu-overclock-mhz", 1200);
        write_be32(&dt, "cpu-active", 0);
        write_be32(&dt, "gpu-default-mhz", 480);
        write_be32(&dt, "gpu-overclock-mhz", 560);
        write_be32(&dt, "gpu-active", 0);

        let boot = temp_dir("boot-flags");
        let mut state = read_dt_overclock(&dt).unwrap();
        apply_boot_flags(&mut state, &boot);
        assert!(!state.needs_reboot());
        assert!(!state.cpu.unwrap().enabled);
        assert!(!state.gpu.unwrap().enabled);

        write_boot_flag(&boot, OverclockTarget::Cpu, true).unwrap();
        assert!(boot.join(CPU_FLAG_FILE).is_file());
        apply_boot_flags(&mut state, &boot);
        assert!(state.cpu.unwrap().enabled);
        assert!(!state.cpu.unwrap().active);
        assert!(state.needs_reboot());

        // Disabling removes the marker and clears needs_reboot; deleting again is idempotent.
        write_boot_flag(&boot, OverclockTarget::Cpu, false).unwrap();
        assert!(!boot.join(CPU_FLAG_FILE).exists());
        write_boot_flag(&boot, OverclockTarget::Cpu, false).unwrap();
        apply_boot_flags(&mut state, &boot);
        assert!(!state.cpu.unwrap().enabled);
        assert!(!state.needs_reboot());

        // Reconciling active=1 with absent flag (e.g. turned off after booting overclocked) requires reboot.
        let mut active_state = OverclockState {
            cpu: Some(OverclockOption {
                default_mhz: 1296,
                max_mhz: 1416,
                enabled: true,
                active: true,
            }),
            gpu: None,
        };
        apply_boot_flags(&mut active_state, &boot);
        assert!(!active_state.cpu.unwrap().enabled);
        assert!(active_state.needs_reboot());

        let _ = fs::remove_dir_all(dt);
        let _ = fs::remove_dir_all(boot);
    }
}
