//! Board-declared CPU and GPU clock modes backed by `GIZLETBOOT` marker files
//! (`cpu-freq-dynamic`, `cpu-freq-overclock`, `gpu-freq-dynamic`,
//! `gpu-freq-overclock`) and the `/gizlet-freq` Device Tree node patched by
//! `boot.scr` before Linux boots.
//!
//! Each domain supports three modes:
//! - [`FreqMode::Fixed`] (default, no marker file): locks the domain to its
//!   safe constant OPP with zero runtime voltage transitions.
//! - [`FreqMode::Dynamic`] (`*-freq-dynamic`): enables stock dynamic scaling.
//! - [`FreqMode::Overclock`] (`*-freq-overclock`): enables dynamic scaling up
//!   to the board's opt-in overclock ceiling.
//!
//! System updates (both OTA and card-writer updates) clear all frequency flags
//! back to [`FreqMode::Fixed`].

use std::fs;
use std::io;
use std::path::Path;

/// Device Tree node exposed by RK3326 board DTBs describing clock modes.
pub const DT_FREQ_DIR: &str = "/proc/device-tree/gizlet-freq";

/// Empty marker file on `GIZLETBOOT` enabling the board's dynamic CPU scaling.
pub const CPU_DYNAMIC_FLAG: &str = "cpu-freq-dynamic";

/// Empty marker file on `GIZLETBOOT` enabling the board's CPU overclock scaling.
pub const CPU_OVERCLOCK_FLAG: &str = "cpu-freq-overclock";

/// Empty marker file on `GIZLETBOOT` enabling the board's dynamic GPU scaling.
pub const GPU_DYNAMIC_FLAG: &str = "gpu-freq-dynamic";

/// Empty marker file on `GIZLETBOOT` enabling the board's GPU overclock scaling.
pub const GPU_OVERCLOCK_FLAG: &str = "gpu-freq-overclock";

/// Legacy v0.16.0–v0.16.2 CPU overclock marker file, removed on writes/resets.
pub const LEGACY_CPU_OVERCLOCK_FLAG: &str = "overclock-cpu";

/// Legacy v0.16.0–v0.16.2 GPU overclock marker file, removed on writes/resets.
pub const LEGACY_GPU_OVERCLOCK_FLAG: &str = "overclock-gpu";

/// Every boot-partition clock marker file (current and legacy) cleared on reset.
pub const ALL_BOOT_FLAGS: &[&str] = &[
    CPU_DYNAMIC_FLAG,
    CPU_OVERCLOCK_FLAG,
    GPU_DYNAMIC_FLAG,
    GPU_OVERCLOCK_FLAG,
    LEGACY_CPU_OVERCLOCK_FLAG,
    LEGACY_GPU_OVERCLOCK_FLAG,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreqDomain {
    Cpu,
    Gpu,
}

impl FreqDomain {
    pub fn dynamic_flag(self) -> &'static str {
        match self {
            FreqDomain::Cpu => CPU_DYNAMIC_FLAG,
            FreqDomain::Gpu => GPU_DYNAMIC_FLAG,
        }
    }

    pub fn overclock_flag(self) -> &'static str {
        match self {
            FreqDomain::Cpu => CPU_OVERCLOCK_FLAG,
            FreqDomain::Gpu => GPU_OVERCLOCK_FLAG,
        }
    }

    pub fn legacy_flag(self) -> &'static str {
        match self {
            FreqDomain::Cpu => LEGACY_CPU_OVERCLOCK_FLAG,
            FreqDomain::Gpu => LEGACY_GPU_OVERCLOCK_FLAG,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FreqMode {
    #[default]
    Fixed,
    Dynamic,
    Overclock,
}

impl FreqMode {
    pub const ALL: [FreqMode; 3] = [FreqMode::Fixed, FreqMode::Dynamic, FreqMode::Overclock];

    pub fn from_dt_u32(value: u32) -> Self {
        match value {
            1 => FreqMode::Dynamic,
            2 => FreqMode::Overclock,
            _ => FreqMode::Fixed,
        }
    }

    pub fn step(self, delta: i32) -> Self {
        let idx = Self::ALL.iter().position(|&m| m == self).unwrap_or(0) as i32;
        Self::ALL[(idx + delta).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreqOption {
    /// Safe constant frequency in MHz used by default ([`FreqMode::Fixed`]).
    pub fixed_mhz: u32,
    /// Minimum frequency in MHz when dynamic or overclock scaling is enabled.
    pub min_mhz: u32,
    /// Stock upper ceiling in MHz for [`FreqMode::Dynamic`].
    pub dynamic_max_mhz: u32,
    /// Opt-in overclock ceiling in MHz for [`FreqMode::Overclock`].
    pub overclock_mhz: u32,
    /// Configured mode persisted on `GIZLETBOOT` (applies on next boot).
    pub configured: FreqMode,
    /// Active mode for the current boot, patched into DT by `boot.scr`.
    pub active: FreqMode,
}

impl FreqOption {
    pub fn needs_reboot(self) -> bool {
        self.configured != self.active
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FreqState {
    pub cpu: Option<FreqOption>,
    pub gpu: Option<FreqOption>,
}

impl FreqState {
    pub fn has_any(self) -> bool {
        self.cpu.is_some() || self.gpu.is_some()
    }

    pub fn needs_reboot(self) -> bool {
        self.cpu.is_some_and(FreqOption::needs_reboot)
            || self.gpu.is_some_and(FreqOption::needs_reboot)
    }

    pub fn option(self, domain: FreqDomain) -> Option<FreqOption> {
        match domain {
            FreqDomain::Cpu => self.cpu,
            FreqDomain::Gpu => self.gpu,
        }
    }

    pub fn set_configured(&mut self, domain: FreqDomain, mode: FreqMode) -> bool {
        let slot = match domain {
            FreqDomain::Cpu => &mut self.cpu,
            FreqDomain::Gpu => &mut self.gpu,
        };
        if let Some(opt) = slot.as_mut() {
            opt.configured = mode;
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

fn read_dt_option(dir: &Path, prefix: &str) -> Option<FreqOption> {
    let fixed_mhz = read_dt_u32(dir, &format!("{prefix}-fixed-mhz"))?;
    let min_mhz = read_dt_u32(dir, &format!("{prefix}-min-mhz"))?;
    let dynamic_max_mhz = read_dt_u32(dir, &format!("{prefix}-dynamic-max-mhz"))?;
    let overclock_mhz = read_dt_u32(dir, &format!("{prefix}-overclock-mhz"))?;
    if min_mhz == 0
        || min_mhz >= dynamic_max_mhz
        || fixed_mhz < min_mhz
        || fixed_mhz > dynamic_max_mhz
        || overclock_mhz <= dynamic_max_mhz
    {
        return None;
    }
    let active = FreqMode::from_dt_u32(
        read_dt_u32(dir, &format!("{prefix}-mode-active")).unwrap_or(0),
    );
    Some(FreqOption {
        fixed_mhz,
        min_mhz,
        dynamic_max_mhz,
        overclock_mhz,
        configured: active,
        active,
    })
}

/// Reads the board's clock-mode capability and active boot state from a
/// `/proc/device-tree/gizlet-freq`-shaped directory.
pub fn read_dt_freq(dt_dir: &Path) -> Option<FreqState> {
    if !dt_dir.is_dir() {
        return None;
    }
    let state = FreqState {
        cpu: read_dt_option(dt_dir, "cpu"),
        gpu: read_dt_option(dt_dir, "gpu"),
    };
    state.has_any().then_some(state)
}

fn read_boot_mode(boot_dir: &Path, domain: FreqDomain) -> FreqMode {
    if boot_dir.join(domain.overclock_flag()).is_file() {
        FreqMode::Overclock
    } else if boot_dir.join(domain.dynamic_flag()).is_file() {
        FreqMode::Dynamic
    } else {
        FreqMode::Fixed
    }
}

/// Updates `configured` modes from the marker files present in `boot_dir`,
/// matching `boot.scr` precedence (`overclock` > `dynamic` > `fixed`).
pub fn apply_boot_flags(state: &mut FreqState, boot_dir: &Path) {
    if let Some(cpu) = state.cpu.as_mut() {
        cpu.configured = read_boot_mode(boot_dir, FreqDomain::Cpu);
    }
    if let Some(gpu) = state.gpu.as_mut() {
        gpu.configured = read_boot_mode(boot_dir, FreqDomain::Gpu);
    }
}

fn remove_if_present(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Persists `mode` for `domain` inside `boot_dir`, clearing conflicting and
/// legacy marker files before syncing `boot_dir`.
pub fn write_boot_mode(boot_dir: &Path, domain: FreqDomain, mode: FreqMode) -> io::Result<()> {
    match mode {
        FreqMode::Fixed => {
            remove_if_present(&boot_dir.join(domain.overclock_flag()))?;
            remove_if_present(&boot_dir.join(domain.dynamic_flag()))?;
            remove_if_present(&boot_dir.join(domain.legacy_flag()))?;
        }
        FreqMode::Dynamic => {
            crate::write_atomic(&boot_dir.join(domain.dynamic_flag()), b"")?;
            remove_if_present(&boot_dir.join(domain.overclock_flag()))?;
            remove_if_present(&boot_dir.join(domain.legacy_flag()))?;
        }
        FreqMode::Overclock => {
            crate::write_atomic(&boot_dir.join(domain.overclock_flag()), b"")?;
            remove_if_present(&boot_dir.join(domain.dynamic_flag()))?;
            remove_if_present(&boot_dir.join(domain.legacy_flag()))?;
        }
    }
    crate::sync_dir(boot_dir)
}

/// Returns `true` if any current or legacy clock marker file exists in `boot_dir`.
pub fn has_any_boot_flag(boot_dir: &Path) -> bool {
    ALL_BOOT_FLAGS.iter().any(|name| boot_dir.join(name).exists())
}

/// Removes every current and legacy clock marker file from `boot_dir`.
/// Returns `Ok(true)` if at least one file was removed.
pub fn reset_boot_flags(boot_dir: &Path) -> io::Result<bool> {
    let mut removed = false;
    for name in ALL_BOOT_FLAGS {
        if remove_if_present(&boot_dir.join(name))? {
            removed = true;
        }
    }
    if removed {
        crate::sync_dir(boot_dir)?;
    }
    Ok(removed)
}

/// Detects clock-mode support on the running device by reading Device Tree once
/// and, when supported, inspecting `GIZLETBOOT` read-only once.
#[cfg(all(target_os = "linux", unix))]
pub fn detect_on_device() -> Option<FreqState> {
    let mut state = read_dt_freq(Path::new(DT_FREQ_DIR))?;
    if !crate::bootfs::should_mount_bootfs() {
        return None;
    }
    if let Ok(guard) = crate::bootfs::BootfsMountGuard::mount("ro") {
        apply_boot_flags(&mut state, guard.path());
    }
    Some(state)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn detect_on_device() -> Option<FreqState> {
    None
}

/// Re-reads `GIZLETBOOT` read-only to refresh configured modes (for example
/// after an OTA system update clears the boot flags back to Fixed).
#[cfg(all(target_os = "linux", unix))]
pub fn refresh_on_device(state: &mut FreqState) -> io::Result<()> {
    if !crate::bootfs::should_mount_bootfs() {
        return Ok(());
    }
    let guard = crate::bootfs::BootfsMountGuard::mount("ro")?;
    apply_boot_flags(state, guard.path());
    Ok(())
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn refresh_on_device(_state: &mut FreqState) -> io::Result<()> {
    Ok(())
}

/// Persists a single domain's clock mode on `GIZLETBOOT`.
#[cfg(all(target_os = "linux", unix))]
pub fn set_on_device(domain: FreqDomain, mode: FreqMode) -> io::Result<()> {
    if !crate::bootfs::should_mount_bootfs() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GIZLETBOOT mount is unavailable",
        ));
    }
    let guard = crate::bootfs::BootfsMountGuard::mount("rw")?;
    write_boot_mode(guard.path(), domain, mode)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn set_on_device(_domain: FreqDomain, _mode: FreqMode) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "GIZLETBOOT mount is only available on Gizlet OS",
    ))
}

/// Clears any clock marker files on `GIZLETBOOT` back to default Fixed mode.
/// Checks read-only first so devices already at defaults avoid a read-write
/// FAT16 mount.
#[cfg(all(target_os = "linux", unix))]
pub fn reset_on_device() -> io::Result<bool> {
    if !crate::bootfs::should_mount_bootfs() {
        return Ok(false);
    }
    {
        let ro = crate::bootfs::BootfsMountGuard::mount("ro")?;
        if !has_any_boot_flag(ro.path()) {
            return Ok(false);
        }
    }
    let rw = crate::bootfs::BootfsMountGuard::mount("rw")?;
    reset_boot_flags(rw.path())
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn reset_on_device() -> io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gizlet-freq-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_be32(dir: &Path, name: &str, val: u32) {
        fs::write(dir.join(name), val.to_be_bytes()).unwrap();
    }

    fn write_rk3326_dt(dir: &Path, cpu_active: u32, gpu_active: u32) {
        write_be32(dir, "cpu-fixed-mhz", 1008);
        write_be32(dir, "cpu-min-mhz", 600);
        write_be32(dir, "cpu-dynamic-max-mhz", 1296);
        write_be32(dir, "cpu-overclock-mhz", 1416);
        write_be32(dir, "cpu-mode-active", cpu_active);
        write_be32(dir, "gpu-fixed-mhz", 480);
        write_be32(dir, "gpu-min-mhz", 200);
        write_be32(dir, "gpu-dynamic-max-mhz", 480);
        write_be32(dir, "gpu-overclock-mhz", 560);
        write_be32(dir, "gpu-mode-active", gpu_active);
    }

    #[test]
    fn parses_device_tree_freq_node_and_rejects_invalid_ranges() {
        let missing = temp_dir("missing").join("nope");
        assert_eq!(read_dt_freq(&missing), None);

        let dt = temp_dir("valid");
        write_rk3326_dt(&dt, 1, 2);

        let state = read_dt_freq(&dt).expect("valid DT freq state");
        assert_eq!(
            state.cpu,
            Some(FreqOption {
                fixed_mhz: 1008,
                min_mhz: 600,
                dynamic_max_mhz: 1296,
                overclock_mhz: 1416,
                configured: FreqMode::Dynamic,
                active: FreqMode::Dynamic,
            })
        );
        // GPU has fixed_mhz == dynamic_max_mhz (480 MHz), which must be accepted.
        assert_eq!(
            state.gpu,
            Some(FreqOption {
                fixed_mhz: 480,
                min_mhz: 200,
                dynamic_max_mhz: 480,
                overclock_mhz: 560,
                configured: FreqMode::Overclock,
                active: FreqMode::Overclock,
            })
        );
        assert!(!state.needs_reboot());

        // Invalid CPU range (overclock <= dynamic_max) is ignored while GPU remains valid.
        let partial = temp_dir("partial");
        write_be32(&partial, "cpu-fixed-mhz", 1008);
        write_be32(&partial, "cpu-min-mhz", 600);
        write_be32(&partial, "cpu-dynamic-max-mhz", 1296);
        write_be32(&partial, "cpu-overclock-mhz", 1296);
        write_be32(&partial, "gpu-fixed-mhz", 480);
        write_be32(&partial, "gpu-min-mhz", 200);
        write_be32(&partial, "gpu-dynamic-max-mhz", 480);
        write_be32(&partial, "gpu-overclock-mhz", 560);
        let p_state = read_dt_freq(&partial).expect("gpu-only DT freq state");
        assert_eq!(p_state.cpu, None);
        assert!(p_state.gpu.is_some());

        let _ = fs::remove_dir_all(dt);
        let _ = fs::remove_dir_all(partial);
    }

    #[test]
    fn writes_transitions_resolves_precedence_and_resets_boot_flags() {
        let dt = temp_dir("dt-flags");
        write_rk3326_dt(&dt, 0, 0);

        let boot = temp_dir("boot-flags");
        let mut state = read_dt_freq(&dt).unwrap();
        apply_boot_flags(&mut state, &boot);
        assert_eq!(state.cpu.unwrap().configured, FreqMode::Fixed);
        assert_eq!(state.gpu.unwrap().configured, FreqMode::Fixed);
        assert!(!state.needs_reboot());
        assert!(!has_any_boot_flag(&boot));

        // Legacy v0.16.0 files are ignored when reading, and cleaned up on writes/resets.
        fs::write(boot.join(LEGACY_CPU_OVERCLOCK_FLAG), b"").unwrap();
        assert!(has_any_boot_flag(&boot));
        apply_boot_flags(&mut state, &boot);
        assert_eq!(state.cpu.unwrap().configured, FreqMode::Fixed);

        // Fixed -> Dynamic creates dynamic flag and removes legacy file.
        write_boot_mode(&boot, FreqDomain::Cpu, FreqMode::Dynamic).unwrap();
        assert!(boot.join(CPU_DYNAMIC_FLAG).is_file());
        assert!(!boot.join(CPU_OVERCLOCK_FLAG).exists());
        assert!(!boot.join(LEGACY_CPU_OVERCLOCK_FLAG).exists());
        apply_boot_flags(&mut state, &boot);
        assert_eq!(state.cpu.unwrap().configured, FreqMode::Dynamic);
        assert!(state.needs_reboot());

        // Dynamic -> Overclock creates overclock flag and removes dynamic flag.
        write_boot_mode(&boot, FreqDomain::Cpu, FreqMode::Overclock).unwrap();
        assert!(boot.join(CPU_OVERCLOCK_FLAG).is_file());
        assert!(!boot.join(CPU_DYNAMIC_FLAG).exists());
        apply_boot_flags(&mut state, &boot);
        assert_eq!(state.cpu.unwrap().configured, FreqMode::Overclock);

        // If both flags exist simultaneously on disk, Overclock takes precedence (matching boot.scr).
        fs::write(boot.join(CPU_DYNAMIC_FLAG), b"").unwrap();
        apply_boot_flags(&mut state, &boot);
        assert_eq!(state.cpu.unwrap().configured, FreqMode::Overclock);

        // Overclock -> Fixed removes both flags and clears needs_reboot.
        write_boot_mode(&boot, FreqDomain::Cpu, FreqMode::Fixed).unwrap();
        assert!(!boot.join(CPU_OVERCLOCK_FLAG).exists());
        assert!(!boot.join(CPU_DYNAMIC_FLAG).exists());
        apply_boot_flags(&mut state, &boot);
        assert_eq!(state.cpu.unwrap().configured, FreqMode::Fixed);
        assert!(!state.needs_reboot());

        // Reset removes all current + legacy flags idempotently (used on OTA update).
        write_boot_mode(&boot, FreqDomain::Cpu, FreqMode::Dynamic).unwrap();
        write_boot_mode(&boot, FreqDomain::Gpu, FreqMode::Overclock).unwrap();
        fs::write(boot.join(LEGACY_GPU_OVERCLOCK_FLAG), b"").unwrap();
        assert!(has_any_boot_flag(&boot));
        assert!(reset_boot_flags(&boot).unwrap());
        assert!(!has_any_boot_flag(&boot));
        assert!(!reset_boot_flags(&boot).unwrap(), "second reset is a no-op");

        // FreqMode::step wraps cleanly in both directions.
        assert_eq!(FreqMode::Fixed.step(1), FreqMode::Dynamic);
        assert_eq!(FreqMode::Dynamic.step(1), FreqMode::Overclock);
        assert_eq!(FreqMode::Overclock.step(1), FreqMode::Fixed);
        assert_eq!(FreqMode::Fixed.step(-1), FreqMode::Overclock);

        let _ = fs::remove_dir_all(dt);
        let _ = fs::remove_dir_all(boot);
    }
}
