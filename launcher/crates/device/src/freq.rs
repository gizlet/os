//! Board-declared CPU, GPU, and RAM (DMC) OPP tables and user-selected `[min, max]`
//! frequency ranges persisted in `GIZLETBOOT/freq.txt` and applied before Linux
//! boots by U-Boot's `gizlet_freq` command via `/gizlet-freq`.
//!
//! Each board declares its own available OPP steps (`*-opps-mhz`), safest
//! default range (`*-default-{min,max}-mhz`), and rated stock ceiling
//! (`*-stock-max-mhz`) in Device Tree. Deleting `freq.txt` (via Launcher,
//! Gizlet Desktop, OTA system updates, or card updates) restores the board's
//! default safest state.

use std::fs;
use std::io;
use std::path::Path;

/// Device Tree node exposed by board DTBs describing available OPP ranges.
pub const DT_FREQ_DIR: &str = "/proc/device-tree/gizlet-freq";

/// Plain-text `key=value` configuration file on `GIZLETBOOT`.
pub const FREQ_CONFIG_FILE: &str = "freq.txt";

/// Maximum OPP entries accepted per domain (matches U-Boot's `GIZLET_FREQ_MAX_OPPS`).
pub const MAX_OPPS: usize = 32;

/// Legacy marker files cleaned up whenever clock settings are written or reset.
pub const LEGACY_BOOT_FLAGS: &[&str] = &[
    "overclock-cpu",
    "overclock-gpu",
    "cpu-freq-dynamic",
    "cpu-freq-overclock",
    "gpu-freq-dynamic",
    "gpu-freq-overclock",
    "diag-safe",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreqDomain {
    Cpu,
    Gpu,
    Ram,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreqBound {
    Min,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreqRange {
    pub min_mhz: u32,
    pub max_mhz: u32,
}

/// Optional per-domain frequency ranges applied atomically in one save.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreqRanges {
    pub cpu: Option<FreqRange>,
    pub gpu: Option<FreqRange>,
    pub ram: Option<FreqRange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreqDomainState {
    /// Board-declared OPP frequencies in MHz, strictly ascending.
    pub opps_mhz: Vec<u32>,
    /// Board-declared safest initial range (applied when `freq.txt` is absent).
    pub default_range: FreqRange,
    /// Rated stock maximum MHz; ranges above this are shown as overclock.
    pub stock_max_mhz: u32,
    /// Configured range persisted on `GIZLETBOOT` (applies on next boot).
    pub configured: FreqRange,
    /// Active range for the current boot injected into DT by U-Boot's `gizlet_freq`.
    /// `None` when the active bootloader did not manage this domain (older U-Boot or
    /// unmanaged custom DTB), in which case editing is disabled and never triggers reboot.
    pub active: Option<FreqRange>,
}

impl FreqDomainState {
    pub fn is_supported(&self) -> bool {
        self.active.is_some()
    }

    pub fn needs_reboot(&self) -> bool {
        self.active.is_some_and(|active| self.configured != active)
    }

    pub fn is_default(&self) -> bool {
        !self.is_supported() || self.configured == self.default_range
    }

    pub fn is_valid_range(&self, range: FreqRange) -> bool {
        range.min_mhz <= range.max_mhz
            && self.opps_mhz.contains(&range.min_mhz)
            && self.opps_mhz.contains(&range.max_mhz)
    }

    pub fn is_overclock(&self, range: FreqRange) -> bool {
        range.max_mhz > self.stock_max_mhz
    }

    /// Moves either endpoint (`Min` or `Max`) by `delta` steps along `opps_mhz`,
    /// keeping `min_mhz <= max_mhz`. When `wrap` is `false` (Left/Right slider
    /// movement), clamps at both ends and returns `None` if unchanged. When
    /// `wrap` is `true` (A button cycling), wraps around cleanly.
    pub fn step_bound(
        &self,
        current: FreqRange,
        bound: FreqBound,
        delta: i32,
        wrap: bool,
    ) -> Option<FreqRange> {
        let n = self.opps_mhz.len();
        if n < 2 {
            return None;
        }
        let cur_val = match bound {
            FreqBound::Min => current.min_mhz,
            FreqBound::Max => current.max_mhz,
        };
        let idx = self.opps_mhz.iter().position(|&v| v == cur_val).unwrap_or(0) as i32;
        let next_idx = if wrap {
            (idx + delta).rem_euclid(n as i32) as usize
        } else {
            (idx + delta).clamp(0, n as i32 - 1) as usize
        };
        let next_val = self.opps_mhz[next_idx];
        let next = match bound {
            FreqBound::Min => FreqRange {
                min_mhz: next_val,
                max_mhz: current.max_mhz.max(next_val),
            },
            FreqBound::Max => FreqRange {
                min_mhz: current.min_mhz.min(next_val),
                max_mhz: next_val,
            },
        };
        (next != current).then_some(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FreqState {
    pub cpu: Option<FreqDomainState>,
    pub gpu: Option<FreqDomainState>,
    pub ram: Option<FreqDomainState>,
}

impl FreqState {
    pub fn has_any(&self) -> bool {
        self.cpu.is_some() || self.gpu.is_some() || self.ram.is_some()
    }

    pub fn has_any_supported(&self) -> bool {
        self.cpu.as_ref().is_some_and(FreqDomainState::is_supported)
            || self.gpu.as_ref().is_some_and(FreqDomainState::is_supported)
            || self.ram.as_ref().is_some_and(FreqDomainState::is_supported)
    }

    pub fn has_any_unsupported(&self) -> bool {
        self.cpu.as_ref().is_some_and(|d| !d.is_supported())
            || self.gpu.as_ref().is_some_and(|d| !d.is_supported())
            || self.ram.as_ref().is_some_and(|d| !d.is_supported())
    }

    pub fn needs_reboot(&self) -> bool {
        self.cpu.as_ref().is_some_and(FreqDomainState::needs_reboot)
            || self.gpu.as_ref().is_some_and(FreqDomainState::needs_reboot)
            || self.ram.as_ref().is_some_and(FreqDomainState::needs_reboot)
    }

    pub fn is_default(&self) -> bool {
        self.cpu.as_ref().is_none_or(FreqDomainState::is_default)
            && self.gpu.as_ref().is_none_or(FreqDomainState::is_default)
            && self.ram.as_ref().is_none_or(FreqDomainState::is_default)
    }

    /// True when any configured supported domain exceeds its board's rated `stock_max_mhz`.
    pub fn any_configured_overclock(&self) -> bool {
        self.cpu.as_ref().is_some_and(|d| d.is_supported() && d.is_overclock(d.configured))
            || self.gpu.as_ref().is_some_and(|d| d.is_supported() && d.is_overclock(d.configured))
            || self.ram.as_ref().is_some_and(|d| d.is_supported() && d.is_overclock(d.configured))
    }

    /// True when any active (current-boot) domain exceeds its board's rated `stock_max_mhz`.
    pub fn any_active_overclock(&self) -> bool {
        self.cpu.as_ref().is_some_and(|d| d.active.is_some_and(|a| d.is_overclock(a)))
            || self.gpu.as_ref().is_some_and(|d| d.active.is_some_and(|a| d.is_overclock(a)))
            || self.ram.as_ref().is_some_and(|d| d.active.is_some_and(|a| d.is_overclock(a)))
    }

    pub fn domain(&self, domain: FreqDomain) -> Option<&FreqDomainState> {
        match domain {
            FreqDomain::Cpu => self.cpu.as_ref(),
            FreqDomain::Gpu => self.gpu.as_ref(),
            FreqDomain::Ram => self.ram.as_ref(),
        }
    }

    pub fn set_configured(&mut self, domain: FreqDomain, range: FreqRange) -> bool {
        let slot = match domain {
            FreqDomain::Cpu => &mut self.cpu,
            FreqDomain::Gpu => &mut self.gpu,
            FreqDomain::Ram => &mut self.ram,
        };
        if let Some(d) = slot.as_mut() {
            if !d.is_supported() || !d.is_valid_range(range) {
                return false;
            }
            d.configured = range;
            true
        } else {
            false
        }
    }

    /// Validates and applies a batch of domain ranges atomically. Leaves
    /// `self` unchanged and returns `false` if any supplied range is invalid
    /// or targets an unavailable domain.
    pub fn apply_configured(&mut self, ranges: FreqRanges) -> bool {
        let mut next = self.clone();
        if let Some(r) = ranges.cpu {
            if !next.set_configured(FreqDomain::Cpu, r) {
                return false;
            }
        }
        if let Some(r) = ranges.gpu {
            if !next.set_configured(FreqDomain::Gpu, r) {
                return false;
            }
        }
        if let Some(r) = ranges.ram {
            if !next.set_configured(FreqDomain::Ram, r) {
                return false;
            }
        }
        *self = next;
        true
    }

    pub fn reset_to_default(&mut self) {
        if let Some(cpu) = self.cpu.as_mut() {
            cpu.configured = cpu.default_range;
        }
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.configured = gpu.default_range;
        }
        if let Some(ram) = self.ram.as_mut() {
            ram.configured = ram.default_range;
        }
    }
}

/// Parsed values from `GIZLETBOOT/freq.txt`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreqConfigFile {
    pub cpu_min: Option<u32>,
    pub cpu_max: Option<u32>,
    pub gpu_min: Option<u32>,
    pub gpu_max: Option<u32>,
    pub ram_min: Option<u32>,
    pub ram_max: Option<u32>,
}

impl FreqConfigFile {
    pub fn cpu_range(self) -> Option<FreqRange> {
        Some(FreqRange {
            min_mhz: self.cpu_min?,
            max_mhz: self.cpu_max?,
        })
    }

    pub fn gpu_range(self) -> Option<FreqRange> {
        Some(FreqRange {
            min_mhz: self.gpu_min?,
            max_mhz: self.gpu_max?,
        })
    }

    pub fn ram_range(self) -> Option<FreqRange> {
        Some(FreqRange {
            min_mhz: self.ram_min?,
            max_mhz: self.ram_max?,
        })
    }
}

fn parse_u32_mhz(raw: &str) -> Option<u32> {
    if raw.is_empty() || raw.len() > 5 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u32 = raw.parse().ok()?;
    (val > 0).then_some(val)
}

/// Parses `GIZLETBOOT/freq.txt` matching U-Boot's `gizlet_parse_freq_cfg`.
pub fn parse_freq_cfg(text: &str) -> FreqConfigFile {
    let mut cfg = FreqConfigFile::default();
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = parse_u32_mhz(v.trim());
        match key.as_str() {
            "cpu_min" => cfg.cpu_min = val,
            "cpu_max" => cfg.cpu_max = val,
            "gpu_min" => cfg.gpu_min = val,
            "gpu_max" => cfg.gpu_max = val,
            "ram_min" => cfg.ram_min = val,
            "ram_max" => cfg.ram_max = val,
            _ => {}
        }
    }
    cfg
}

/// Formats `state`'s configured ranges into `GIZLETBOOT/freq.txt` contents,
/// omitting domains unsupported by the active bootloader.
pub fn format_freq_cfg(state: &FreqState) -> String {
    let mut out = String::new();
    if let Some(cpu) = state.cpu.as_ref().filter(|d| d.is_supported()) {
        out.push_str(&format!(
            "cpu_min={}\ncpu_max={}\n",
            cpu.configured.min_mhz, cpu.configured.max_mhz
        ));
    }
    if let Some(gpu) = state.gpu.as_ref().filter(|d| d.is_supported()) {
        out.push_str(&format!(
            "gpu_min={}\ngpu_max={}\n",
            gpu.configured.min_mhz, gpu.configured.max_mhz
        ));
    }
    if let Some(ram) = state.ram.as_ref().filter(|d| d.is_supported()) {
        out.push_str(&format!(
            "ram_min={}\nram_max={}\n",
            ram.configured.min_mhz, ram.configured.max_mhz
        ));
    }
    out
}

fn read_dt_u32(dir: &Path, prop: &str) -> Option<u32> {
    let bytes = fs::read(dir.join(prop)).ok()?;
    let arr: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn read_dt_u32_list(dir: &Path, prop: &str) -> Option<Vec<u32>> {
    let bytes = fs::read(dir.join(prop)).ok()?;
    if bytes.is_empty() || bytes.len() % 4 != 0 || bytes.len() / 4 > MAX_OPPS {
        return None;
    }
    let vals: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    if vals.len() < 2 || vals[0] == 0 || !vals.windows(2).all(|w| w[0] < w[1]) {
        return None;
    }
    Some(vals)
}

fn read_dt_domain(dir: &Path, prefix: &str) -> Option<FreqDomainState> {
    let opps_mhz = read_dt_u32_list(dir, &format!("{prefix}-opps-mhz"))?;
    let def_min = read_dt_u32(dir, &format!("{prefix}-default-min-mhz"))?;
    let def_max = read_dt_u32(dir, &format!("{prefix}-default-max-mhz"))?;
    if def_min > def_max || !opps_mhz.contains(&def_min) || !opps_mhz.contains(&def_max) {
        return None;
    }
    let default_range = FreqRange {
        min_mhz: def_min,
        max_mhz: def_max,
    };
    let stock_max_mhz = read_dt_u32(dir, &format!("{prefix}-stock-max-mhz"))
        .filter(|m| opps_mhz.contains(m) && *m >= def_max)
        .unwrap_or(*opps_mhz.last().unwrap());
    let active = match (
        read_dt_u32(dir, &format!("{prefix}-active-min-mhz")),
        read_dt_u32(dir, &format!("{prefix}-active-max-mhz")),
    ) {
        (Some(min_mhz), Some(max_mhz))
            if min_mhz <= max_mhz && opps_mhz.contains(&min_mhz) && opps_mhz.contains(&max_mhz) =>
        {
            Some(FreqRange { min_mhz, max_mhz })
        }
        _ => None,
    };
    Some(FreqDomainState {
        opps_mhz,
        default_range,
        stock_max_mhz,
        configured: active.unwrap_or(default_range),
        active,
    })
}

/// Reads the board's OPP tables, defaults, and active boot ranges from a
/// `/proc/device-tree/gizlet-freq`-shaped directory.
pub fn read_dt_freq(dt_dir: &Path) -> Option<FreqState> {
    if !dt_dir.is_dir() {
        return None;
    }
    let state = FreqState {
        cpu: read_dt_domain(dt_dir, "cpu"),
        gpu: read_dt_domain(dt_dir, "gpu"),
        ram: read_dt_domain(dt_dir, "ram"),
    };
    state.has_any().then_some(state)
}

/// Updates `configured` ranges from `boot_dir/freq.txt` (falling back to each
/// domain's board default when the file or domain entry is absent/invalid, or
/// when the active bootloader does not manage that domain).
pub fn apply_boot_config(state: &mut FreqState, boot_dir: &Path) {
    let cfg = fs::read_to_string(boot_dir.join(FREQ_CONFIG_FILE))
        .ok()
        .map(|raw| parse_freq_cfg(&raw))
        .unwrap_or_default();
    if let Some(cpu) = state.cpu.as_mut() {
        cpu.configured = if cpu.is_supported() {
            cfg.cpu_range()
                .filter(|&r| cpu.is_valid_range(r))
                .unwrap_or(cpu.default_range)
        } else {
            cpu.default_range
        };
    }
    if let Some(gpu) = state.gpu.as_mut() {
        gpu.configured = if gpu.is_supported() {
            cfg.gpu_range()
                .filter(|&r| gpu.is_valid_range(r))
                .unwrap_or(gpu.default_range)
        } else {
            gpu.default_range
        };
    }
    if let Some(ram) = state.ram.as_mut() {
        ram.configured = if ram.is_supported() {
            cfg.ram_range()
                .filter(|&r| ram.is_valid_range(r))
                .unwrap_or(ram.default_range)
        } else {
            ram.default_range
        };
    }
}

fn remove_if_present(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Persists `state`'s configured CPU/GPU ranges to `boot_dir/freq.txt` (or
/// deletes `freq.txt` when all domains match defaults), removing any legacy
/// frequency / `diag-safe` marker files as well.
pub fn write_boot_config(boot_dir: &Path, state: &FreqState) -> io::Result<()> {
    for legacy in LEGACY_BOOT_FLAGS {
        remove_if_present(&boot_dir.join(legacy))?;
    }
    let cfg_path = boot_dir.join(FREQ_CONFIG_FILE);
    if state.is_default() {
        remove_if_present(&cfg_path)?;
    } else {
        gizlet_base::write_atomic(&cfg_path, format_freq_cfg(state).as_bytes())?;
    }
    gizlet_base::sync_dir(boot_dir)
}

/// Returns `true` if `freq.txt` or any legacy clock / `diag-safe` file exists.
pub fn has_any_boot_config(boot_dir: &Path) -> bool {
    boot_dir.join(FREQ_CONFIG_FILE).exists()
        || LEGACY_BOOT_FLAGS.iter().any(|name| boot_dir.join(name).exists())
}

/// Removes `freq.txt` and all legacy clock / `diag-safe` files from `boot_dir`.
/// Returns `Ok(true)` if at least one file was removed.
pub fn reset_boot_config(boot_dir: &Path) -> io::Result<bool> {
    let mut removed = remove_if_present(&boot_dir.join(FREQ_CONFIG_FILE))?;
    for name in LEGACY_BOOT_FLAGS {
        if remove_if_present(&boot_dir.join(name))? {
            removed = true;
        }
    }
    if removed {
        gizlet_base::sync_dir(boot_dir)?;
    }
    Ok(removed)
}

/// Detects clock-range support on the running device by reading Device Tree
/// once and, when supported, inspecting `GIZLETBOOT` read-only once.
#[cfg(all(target_os = "linux", unix))]
pub fn detect_on_device() -> Option<FreqState> {
    let mut state = read_dt_freq(Path::new(DT_FREQ_DIR))?;
    if !gizlet_base::bootfs::should_mount_bootfs() {
        return None;
    }
    if let Ok(guard) = gizlet_base::bootfs::BootfsMountGuard::mount("ro") {
        apply_boot_config(&mut state, guard.path());
    }
    Some(state)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn detect_on_device() -> Option<FreqState> {
    None
}

/// Re-reads `GIZLETBOOT` read-only to refresh configured ranges (for example
/// after an OTA system update clears `freq.txt`).
#[cfg(all(target_os = "linux", unix))]
pub fn refresh_on_device(state: &mut FreqState) -> io::Result<()> {
    if !gizlet_base::bootfs::should_mount_bootfs() {
        return Ok(());
    }
    let guard = gizlet_base::bootfs::BootfsMountGuard::mount("ro")?;
    apply_boot_config(state, guard.path());
    Ok(())
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn refresh_on_device(_state: &mut FreqState) -> io::Result<()> {
    Ok(())
}

/// Persists `state`'s configured frequency ranges onto `GIZLETBOOT`.
#[cfg(all(target_os = "linux", unix))]
pub fn save_on_device(state: &FreqState) -> io::Result<()> {
    if !gizlet_base::bootfs::should_mount_bootfs() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GIZLETBOOT mount is unavailable",
        ));
    }
    let guard = gizlet_base::bootfs::BootfsMountGuard::mount("rw")?;
    write_boot_config(guard.path(), state)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn save_on_device(_state: &FreqState) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "GIZLETBOOT mount is only available on Gizlet OS",
    ))
}

/// Clears `freq.txt` and any legacy flags on `GIZLETBOOT` back to board
/// defaults. Checks read-only first so devices already at defaults avoid a
/// read-write FAT16 mount.
#[cfg(all(target_os = "linux", unix))]
pub fn reset_on_device() -> io::Result<bool> {
    if !gizlet_base::bootfs::should_mount_bootfs() {
        return Ok(false);
    }
    {
        let ro = gizlet_base::bootfs::BootfsMountGuard::mount("ro")?;
        if !has_any_boot_config(ro.path()) {
            return Ok(false);
        }
    }
    let rw = gizlet_base::bootfs::BootfsMountGuard::mount("rw")?;
    reset_boot_config(rw.path())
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

    fn write_be32_list(dir: &Path, name: &str, vals: &[u32]) {
        let mut bytes = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            bytes.extend_from_slice(&v.to_be_bytes());
        }
        fs::write(dir.join(name), bytes).unwrap();
    }

    fn write_rk3326_dt(dir: &Path, cpu_active: FreqRange, gpu_active: FreqRange, ram_active: FreqRange) {
        write_be32_list(dir, "cpu-opps-mhz", &[600, 816, 1008, 1200, 1296, 1416]);
        write_be32(dir, "cpu-default-min-mhz", 1008);
        write_be32(dir, "cpu-default-max-mhz", 1008);
        write_be32(dir, "cpu-stock-max-mhz", 1296);
        write_be32(dir, "cpu-active-min-mhz", cpu_active.min_mhz);
        write_be32(dir, "cpu-active-max-mhz", cpu_active.max_mhz);
        write_be32_list(dir, "gpu-opps-mhz", &[200, 300, 400, 480, 560, 600]);
        write_be32(dir, "gpu-default-min-mhz", 480);
        write_be32(dir, "gpu-default-max-mhz", 480);
        write_be32(dir, "gpu-stock-max-mhz", 480);
        write_be32(dir, "gpu-active-min-mhz", gpu_active.min_mhz);
        write_be32(dir, "gpu-active-max-mhz", gpu_active.max_mhz);
        write_be32_list(dir, "ram-opps-mhz", &[328, 450, 528, 666, 768]);
        write_be32(dir, "ram-default-min-mhz", 328);
        write_be32(dir, "ram-default-max-mhz", 328);
        write_be32(dir, "ram-stock-max-mhz", 666);
        write_be32(dir, "ram-active-min-mhz", ram_active.min_mhz);
        write_be32(dir, "ram-active-max-mhz", ram_active.max_mhz);
    }

    #[test]
    fn parses_dt_opp_lists_and_rejects_invalid_domains() {
        let missing = temp_dir("missing").join("nope");
        assert_eq!(read_dt_freq(&missing), None);

        let dt = temp_dir("valid");
        write_rk3326_dt(
            &dt,
            FreqRange { min_mhz: 816, max_mhz: 1296 },
            FreqRange { min_mhz: 480, max_mhz: 600 },
            FreqRange { min_mhz: 328, max_mhz: 768 },
        );
        let state = read_dt_freq(&dt).expect("valid DT freq state");
        let cpu = state.cpu.as_ref().unwrap();
        assert_eq!(cpu.opps_mhz, vec![600, 816, 1008, 1200, 1296, 1416]);
        assert_eq!(cpu.default_range, FreqRange { min_mhz: 1008, max_mhz: 1008 });
        assert_eq!(cpu.stock_max_mhz, 1296);
        assert_eq!(cpu.active, Some(FreqRange { min_mhz: 816, max_mhz: 1296 }));
        assert!(cpu.is_supported());
        let gpu = state.gpu.as_ref().unwrap();
        assert_eq!(gpu.opps_mhz, vec![200, 300, 400, 480, 560, 600]);
        assert_eq!(gpu.stock_max_mhz, 480);
        assert!(gpu.is_overclock(gpu.active.unwrap()));
        let ram = state.ram.as_ref().unwrap();
        assert_eq!(ram.opps_mhz, vec![328, 450, 528, 666, 768]);
        assert_eq!(ram.default_range, FreqRange { min_mhz: 328, max_mhz: 328 });
        assert_eq!(ram.stock_max_mhz, 666);
        assert_eq!(ram.active, Some(FreqRange { min_mhz: 328, max_mhz: 768 }));
        assert!(ram.is_overclock(ram.active.unwrap()));
        assert!(state.has_any_supported());
        assert!(!state.has_any_unsupported());
        assert!(!state.needs_reboot());

        // Non-monotonic OPP list is rejected while valid GPU domain remains (unsupported without active-*).
        let partial = temp_dir("partial");
        write_be32_list(&partial, "cpu-opps-mhz", &[1008, 816]);
        write_be32(&partial, "cpu-default-min-mhz", 816);
        write_be32(&partial, "cpu-default-max-mhz", 1008);
        write_be32_list(&partial, "gpu-opps-mhz", &[200, 480]);
        write_be32(&partial, "gpu-default-min-mhz", 480);
        write_be32(&partial, "gpu-default-max-mhz", 480);
        let p_state = read_dt_freq(&partial).expect("gpu-only DT");
        assert_eq!(p_state.cpu, None);
        assert_eq!(p_state.gpu.as_ref().unwrap().stock_max_mhz, 480);
        assert_eq!(p_state.gpu.as_ref().unwrap().active, None);
        assert!(!p_state.gpu.as_ref().unwrap().is_supported());
        assert!(!p_state.has_any_supported());
        assert!(p_state.has_any_unsupported());
        assert_eq!(p_state.ram, None);

        let _ = fs::remove_dir_all(dt);
        let _ = fs::remove_dir_all(partial);
    }

    #[test]
    fn detects_old_uboot_missing_active_properties_and_avoids_reboot_loop() {
        // Case 1: v0.17–v0.31 U-Boot manages CPU and GPU, but lacks RAM (ram-active-* absent).
        let dt_partial = temp_dir("old-uboot-ram");
        write_be32_list(&dt_partial, "cpu-opps-mhz", &[600, 816, 1008, 1200, 1296, 1416]);
        write_be32(&dt_partial, "cpu-default-min-mhz", 1008);
        write_be32(&dt_partial, "cpu-default-max-mhz", 1008);
        write_be32(&dt_partial, "cpu-stock-max-mhz", 1296);
        write_be32(&dt_partial, "cpu-active-min-mhz", 1296);
        write_be32(&dt_partial, "cpu-active-max-mhz", 1296);
        write_be32_list(&dt_partial, "gpu-opps-mhz", &[200, 300, 400, 480, 560, 600]);
        write_be32(&dt_partial, "gpu-default-min-mhz", 480);
        write_be32(&dt_partial, "gpu-default-max-mhz", 480);
        write_be32(&dt_partial, "gpu-stock-max-mhz", 480);
        write_be32(&dt_partial, "gpu-active-min-mhz", 480);
        write_be32(&dt_partial, "gpu-active-max-mhz", 560);
        write_be32_list(&dt_partial, "ram-opps-mhz", &[328, 450, 528, 666, 768]);
        write_be32(&dt_partial, "ram-default-min-mhz", 328);
        write_be32(&dt_partial, "ram-default-max-mhz", 328);
        write_be32(&dt_partial, "ram-stock-max-mhz", 666);

        let boot = temp_dir("old-uboot-boot");
        // Stale freq.txt with RAM overclock saved before update must NOT cause pending reboot.
        fs::write(
            boot.join(FREQ_CONFIG_FILE),
            "cpu_min=1296\ncpu_max=1296\ngpu_min=480\ngpu_max=560\nram_min=328\nram_max=768\n",
        )
        .unwrap();

        let mut state = read_dt_freq(&dt_partial).unwrap();
        apply_boot_config(&mut state, &boot);
        assert!(state.cpu.as_ref().unwrap().is_supported());
        assert!(state.gpu.as_ref().unwrap().is_supported());
        assert!(!state.ram.as_ref().unwrap().is_supported());
        assert!(state.has_any_supported());
        assert!(state.has_any_unsupported());
        assert_eq!(state.ram.as_ref().unwrap().configured, FreqRange { min_mhz: 328, max_mhz: 328 });
        assert!(!state.needs_reboot(), "stale ram_* on old U-Boot must never trigger pending reboot");
        assert!(!state.set_configured(FreqDomain::Ram, FreqRange { min_mhz: 328, max_mhz: 666 }));
        assert!(!state.apply_configured(FreqRanges {
            cpu: Some(FreqRange { min_mhz: 1008, max_mhz: 1296 }),
            gpu: None,
            ram: Some(FreqRange { min_mhz: 328, max_mhz: 666 }),
        }));
        assert!(state.apply_configured(FreqRanges {
            cpu: Some(FreqRange { min_mhz: 1008, max_mhz: 1296 }),
            gpu: Some(FreqRange { min_mhz: 480, max_mhz: 560 }),
            ram: None,
        }));
        let formatted = format_freq_cfg(&state);
        assert!(formatted.contains("cpu_min=1008\ncpu_max=1296\n"));
        assert!(formatted.contains("gpu_min=480\ngpu_max=560\n"));
        assert!(!formatted.contains("ram_min="), "unsupported RAM must be omitted from freq.txt: {formatted}");

        // Case 2: pre-v0.16 U-Boot lacks gizlet_freq completely (no *-active-* properties at all).
        let dt_ancient = temp_dir("ancient-uboot");
        write_be32_list(&dt_ancient, "cpu-opps-mhz", &[600, 816, 1008, 1200, 1296, 1416]);
        write_be32(&dt_ancient, "cpu-default-min-mhz", 1008);
        write_be32(&dt_ancient, "cpu-default-max-mhz", 1008);
        write_be32(&dt_ancient, "cpu-stock-max-mhz", 1296);
        let mut ancient = read_dt_freq(&dt_ancient).unwrap();
        apply_boot_config(&mut ancient, &boot);
        assert!(ancient.has_any());
        assert!(!ancient.has_any_supported());
        assert!(ancient.has_any_unsupported());
        assert!(!ancient.needs_reboot());
        assert!(ancient.is_default());
        assert!(!ancient.any_configured_overclock());
        assert!(!ancient.any_active_overclock());
        assert_eq!(format_freq_cfg(&ancient), "");

        let _ = fs::remove_dir_all(dt_partial);
        let _ = fs::remove_dir_all(dt_ancient);
        let _ = fs::remove_dir_all(boot);
    }

    #[test]
    fn steps_bounds_clamped_and_wrapped_preserving_min_le_max() {
        let domain = FreqDomainState {
            opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
            default_range: FreqRange { min_mhz: 1008, max_mhz: 1008 },
            stock_max_mhz: 1296,
            configured: FreqRange { min_mhz: 1008, max_mhz: 1008 },
            active: Some(FreqRange { min_mhz: 1008, max_mhz: 1008 }),
        };
        let r0 = FreqRange { min_mhz: 1008, max_mhz: 1008 };
        // Pushing min right when min == max pulls max up together.
        assert_eq!(
            domain.step_bound(r0, FreqBound::Min, 1, false),
            Some(FreqRange { min_mhz: 1200, max_mhz: 1200 })
        );
        // Pulling max left when min == max pulls min down together.
        assert_eq!(
            domain.step_bound(r0, FreqBound::Max, -1, false),
            Some(FreqRange { min_mhz: 816, max_mhz: 816 })
        );
        // Expanding min left widens range without moving max.
        let r1 = domain.step_bound(r0, FreqBound::Min, -1, false).unwrap();
        assert_eq!(r1, FreqRange { min_mhz: 816, max_mhz: 1008 });
        let r2 = domain.step_bound(r1, FreqBound::Max, 2, false).unwrap();
        assert_eq!(r2, FreqRange { min_mhz: 816, max_mhz: 1296 });
        assert!(!domain.is_overclock(r2));
        let r3 = domain.step_bound(r2, FreqBound::Max, 1, false).unwrap();
        assert_eq!(r3, FreqRange { min_mhz: 816, max_mhz: 1416 });
        assert!(domain.is_overclock(r3));
        // Clamped mode returns None at boundaries.
        assert_eq!(domain.step_bound(r3, FreqBound::Max, 1, false), None);
        // Wrap mode cycles from top back to lowest OPP (pulling min down too).
        assert_eq!(
            domain.step_bound(r3, FreqBound::Max, 1, true),
            Some(FreqRange { min_mhz: 600, max_mhz: 600 })
        );
    }

    #[test]
    fn writes_reads_and_resets_freq_txt_and_legacy_flags() {
        let dt = temp_dir("dt-cfg");
        write_rk3326_dt(
            &dt,
            FreqRange { min_mhz: 1008, max_mhz: 1008 },
            FreqRange { min_mhz: 480, max_mhz: 480 },
            FreqRange { min_mhz: 328, max_mhz: 328 },
        );
        let boot = temp_dir("boot-cfg");
        let mut state = read_dt_freq(&dt).unwrap();
        apply_boot_config(&mut state, &boot);
        assert!(state.is_default());
        assert!(!state.needs_reboot());
        assert!(!has_any_boot_config(&boot));

        // Legacy flags are detected by has_any_boot_config and removed on save.
        fs::write(boot.join("overclock-cpu"), b"").unwrap();
        fs::write(boot.join("diag-safe"), b"").unwrap();
        assert!(has_any_boot_config(&boot));

        assert!(state.set_configured(FreqDomain::Cpu, FreqRange { min_mhz: 816, max_mhz: 1296 }));
        assert!(state.set_configured(FreqDomain::Gpu, FreqRange { min_mhz: 480, max_mhz: 600 }));
        assert!(state.set_configured(FreqDomain::Ram, FreqRange { min_mhz: 328, max_mhz: 768 }));
        assert!(!state.set_configured(FreqDomain::Ram, FreqRange { min_mhz: 666, max_mhz: 450 }));
        assert!(!state.set_configured(FreqDomain::Ram, FreqRange { min_mhz: 194, max_mhz: 666 }));
        assert!(!state.set_configured(FreqDomain::Cpu, FreqRange { min_mhz: 1296, max_mhz: 816 }));
        assert!(!state.set_configured(FreqDomain::Cpu, FreqRange { min_mhz: 999, max_mhz: 1296 }));
        // Batch apply is atomic: one invalid domain leaves all domains untouched.
        let before_invalid = state.clone();
        assert!(!state.apply_configured(FreqRanges {
            cpu: Some(FreqRange { min_mhz: 600, max_mhz: 1416 }),
            gpu: Some(FreqRange { min_mhz: 200, max_mhz: 480 }),
            ram: Some(FreqRange { min_mhz: 999, max_mhz: 999 }),
        }));
        assert_eq!(state, before_invalid);
        assert!(state.apply_configured(FreqRanges {
            cpu: Some(FreqRange { min_mhz: 600, max_mhz: 1416 }),
            gpu: Some(FreqRange { min_mhz: 300, max_mhz: 560 }),
            ram: Some(FreqRange { min_mhz: 328, max_mhz: 666 }),
        }));
        assert_eq!(state.cpu.as_ref().unwrap().configured, FreqRange { min_mhz: 600, max_mhz: 1416 });
        assert_eq!(state.gpu.as_ref().unwrap().configured, FreqRange { min_mhz: 300, max_mhz: 560 });
        assert_eq!(state.ram.as_ref().unwrap().configured, FreqRange { min_mhz: 328, max_mhz: 666 });
        // Restore expected values for the rest of the persistence assertions.
        assert!(state.apply_configured(FreqRanges {
            cpu: Some(FreqRange { min_mhz: 816, max_mhz: 1296 }),
            gpu: Some(FreqRange { min_mhz: 480, max_mhz: 600 }),
            ram: Some(FreqRange { min_mhz: 328, max_mhz: 768 }),
        }));
        write_boot_config(&boot, &state).unwrap();
        assert!(boot.join(FREQ_CONFIG_FILE).is_file());
        assert!(!boot.join("overclock-cpu").exists());
        assert!(!boot.join("diag-safe").exists());

        let mut reread = read_dt_freq(&dt).unwrap();
        apply_boot_config(&mut reread, &boot);
        assert_eq!(reread.cpu.as_ref().unwrap().configured, FreqRange { min_mhz: 816, max_mhz: 1296 });
        assert_eq!(reread.gpu.as_ref().unwrap().configured, FreqRange { min_mhz: 480, max_mhz: 600 });
        assert_eq!(reread.ram.as_ref().unwrap().configured, FreqRange { min_mhz: 328, max_mhz: 768 });
        assert!(reread.needs_reboot());
        assert!(reread.any_configured_overclock());
        assert!(!reread.any_active_overclock());

        // Legacy freq.txt without ram_min/ram_max keeps RAM at its default safely.
        fs::write(boot.join(FREQ_CONFIG_FILE), "cpu_min=816\ncpu_max=1296\ngpu_min=480\ngpu_max=560\n").unwrap();
        apply_boot_config(&mut reread, &boot);
        assert_eq!(reread.ram.as_ref().unwrap().configured, FreqRange { min_mhz: 328, max_mhz: 328 });

        // Returning to defaults deletes freq.txt cleanly.
        reread.reset_to_default();
        write_boot_config(&boot, &reread).unwrap();
        assert!(!boot.join(FREQ_CONFIG_FILE).exists());
        assert!(!has_any_boot_config(&boot));

        // reset_boot_config removes freq.txt + legacy flags idempotently.
        fs::write(boot.join(FREQ_CONFIG_FILE), "cpu_min=600\ncpu_max=1416\n").unwrap();
        fs::write(boot.join("overclock-gpu"), b"").unwrap();
        assert!(reset_boot_config(&boot).unwrap());
        assert!(!has_any_boot_config(&boot));
        assert!(!reset_boot_config(&boot).unwrap());

        let _ = fs::remove_dir_all(dt);
        let _ = fs::remove_dir_all(boot);
    }
}
