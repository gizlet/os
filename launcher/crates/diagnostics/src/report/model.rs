//! The report as data: where it is read from (`ReportPaths`), its sections,
//! and `collect_from`, which fills them from the probes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::leds::LEDS_CLASS_PATH;
use crate::{
    detect_board_model_from, format_utc_timestamp, read_compatible_list, read_optional_trimmed, DT_COMPATIBLE_PATH,
    DT_MODEL_PATH,
};

use super::probes::{
    collect_compute, collect_connectivity, collect_display, collect_peripherals, collect_power, collect_sleep,
    collect_storage, collect_uboot, ensure_debugfs_mounted, read_cpuinfo_summary, read_meminfo, read_os_version,
    run_command_bounded, MAX_CMD_OUTPUT_BYTES,
};
use super::redact::redact_text;

/// Report schema version for JSON consumers.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// Configurable filesystem and command overrides for deterministic unit tests.
#[derive(Debug, Clone)]
pub struct ReportPaths {
    pub compatible: PathBuf,
    pub model: PathBuf,
    pub factory_version: PathBuf,
    pub os_release: PathBuf,
    pub proc_cmdline: PathBuf,
    pub proc_uptime: PathBuf,
    pub proc_meminfo: PathBuf,
    pub proc_cpuinfo: PathBuf,
    pub proc_interrupts: PathBuf,
    pub proc_mounts: PathBuf,
    pub proc_asound: PathBuf,
    pub proc_input_devices: PathBuf,
    pub soc0_dir: PathBuf,
    pub cpufreq_dir: PathBuf,
    pub devfreq_dir: PathBuf,
    pub thermal_dir: PathBuf,
    pub iio_dir: PathBuf,
    pub power_dir: PathBuf,
    pub wakeup_class_dir: PathBuf,
    pub bus_dir: PathBuf,
    pub drm_dir: PathBuf,
    pub backlight_dir: PathBuf,
    pub power_supply_dir: PathBuf,
    pub i2c_devices_dir: PathBuf,
    pub regulator_dir: PathBuf,
    pub block_dir: PathBuf,
    pub sdio_devices_dir: PathBuf,
    pub usb_devices_dir: PathBuf,
    pub net_dir: PathBuf,
    pub rfkill_dir: PathBuf,
    pub bluetooth_dir: PathBuf,
    pub leds_dir: PathBuf,
    pub debug_dir: PathBuf,
    pub power_config: PathBuf,
    /// Optional explicit directory standing in for a mounted `GIZLETBOOT` volume (tests).
    pub boot_dir_override: Option<PathBuf>,
    /// Optional explicit `dmesg` text (tests).
    pub dmesg_override: Option<String>,
    /// Optional explicit `journalctl -b -u gizlet-power` text (tests).
    pub power_journal_override: Option<String>,
    /// Optional explicit network/SSH `journalctl` text (tests).
    pub network_journal_override: Option<String>,
    /// When false, skips invoking host commands (`dmesg`, `journalctl`, `systemctl`, `amixer`, `mount`).
    pub run_commands: bool,
}

impl Default for ReportPaths {
    fn default() -> Self {
        Self::for_prefix(Path::new(gizlet_base::paths::system_data_root()))
    }
}

impl ReportPaths {
    /// Builds default live Linux paths with `power.ini` resolved under `prefix`.
    pub fn for_prefix(prefix: &Path) -> Self {
        Self {
            compatible: PathBuf::from(DT_COMPATIBLE_PATH),
            model: PathBuf::from(DT_MODEL_PATH),
            factory_version: PathBuf::from("/run/gizlet-factory-version"),
            os_release: PathBuf::from("/etc/os-release"),
            proc_cmdline: PathBuf::from("/proc/cmdline"),
            proc_uptime: PathBuf::from("/proc/uptime"),
            proc_meminfo: PathBuf::from("/proc/meminfo"),
            proc_cpuinfo: PathBuf::from("/proc/cpuinfo"),
            proc_interrupts: PathBuf::from("/proc/interrupts"),
            proc_mounts: PathBuf::from("/proc/mounts"),
            proc_asound: PathBuf::from("/proc/asound"),
            proc_input_devices: PathBuf::from("/proc/bus/input/devices"),
            soc0_dir: PathBuf::from("/sys/devices/soc0"),
            cpufreq_dir: PathBuf::from("/sys/devices/system/cpu/cpufreq"),
            devfreq_dir: PathBuf::from("/sys/class/devfreq"),
            thermal_dir: PathBuf::from("/sys/class/thermal"),
            iio_dir: PathBuf::from("/sys/bus/iio/devices"),
            power_dir: PathBuf::from("/sys/power"),
            wakeup_class_dir: PathBuf::from("/sys/class/wakeup"),
            bus_dir: PathBuf::from("/sys/bus"),
            drm_dir: PathBuf::from("/sys/class/drm"),
            backlight_dir: PathBuf::from("/sys/class/backlight"),
            power_supply_dir: PathBuf::from("/sys/class/power_supply"),
            i2c_devices_dir: PathBuf::from("/sys/bus/i2c/devices"),
            regulator_dir: PathBuf::from("/sys/class/regulator"),
            block_dir: PathBuf::from("/sys/block"),
            sdio_devices_dir: PathBuf::from("/sys/bus/sdio/devices"),
            usb_devices_dir: PathBuf::from("/sys/bus/usb/devices"),
            net_dir: PathBuf::from("/sys/class/net"),
            rfkill_dir: PathBuf::from("/sys/class/rfkill"),
            bluetooth_dir: PathBuf::from("/sys/class/bluetooth"),
            leds_dir: PathBuf::from(LEDS_CLASS_PATH),
            debug_dir: PathBuf::from("/sys/kernel/debug"),
            power_config: prefix.join("device/settings/power.ini"),
            boot_dir_override: None,
            dmesg_override: None,
            power_journal_override: None,
            network_journal_override: None,
            run_commands: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReportMeta {
    pub schema: u32,
    pub captured_at_utc: String,
    pub os_version: Option<String>,
    pub launcher_version: String,
    pub runtime_version: String,
    pub kernel: String,
    pub cmdline: Option<String>,
    pub uptime_s: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BoardSection {
    pub detected: String,
    pub dt_model: Option<String>,
    pub dt_compatible: Vec<String>,
    pub soc_id: Option<String>,
    pub soc_family: Option<String>,
    pub soc_revision: Option<String>,
    pub soc_machine: Option<String>,
    pub cpu_summary: Option<String>,
    pub mem_total_kb: Option<u64>,
    pub mem_available_kb: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UBootSection {
    pub source: String,
    pub hwrev: Option<String>,
    pub dtb_name: Option<String>,
    pub gizlet_select_mode: Option<String>,
    pub gizlet_select_file: Option<String>,
    pub gizlet_selection: Option<String>,
    pub gizlet_dtb: Option<String>,
    pub gizlet_stage: Option<String>,
    pub gizlet_emmc: Option<String>,
    pub gizlet_emmc_size: Option<String>,
    pub gizlet_lcd_rst: Option<String>,
    pub gizlet_diag: Option<String>,
    pub active_overrides: Vec<String>,
    pub boot_files: Vec<String>,
    pub raw: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WakeupDeviceInfo {
    pub id: String,
    pub name: String,
    pub device: Option<String>,
    pub active_count: u64,
    pub event_count: u64,
    pub wakeup_count: u64,
    pub expire_count: u64,
    pub active_time_ms: u64,
    pub total_time_ms: u64,
    pub max_time_ms: u64,
    pub prevent_suspend_time_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SleepSection {
    pub power_states: Option<String>,
    pub mem_sleep: Option<String>,
    /// Number of `/sys/class/wakeup/*` sources currently reporting `active_time_ms > 0`.
    pub active_wakeup_sources: usize,
    /// Sum of `event_count` across all `/sys/class/wakeup/*` entries (non-blocking).
    pub total_wakeup_events: u64,
    /// Sum of `wakeup_count` across all `/sys/class/wakeup/*` entries (non-blocking).
    pub total_wakeup_aborts: u64,
    pub power_config: Option<String>,
    pub power_service_state: Option<String>,
    pub suspend_stats: BTreeMap<String, String>,
    pub wakeup_devices: Vec<WakeupDeviceInfo>,
    pub enabled_wake_attrs: Vec<String>,
    pub debugfs_wakeup_sources: Vec<String>,
    pub power_journal: Vec<String>,
    pub pm_dmesg: Vec<String>,
    pub interrupts: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuPolicyInfo {
    pub policy: String,
    pub cur_mhz: Option<u32>,
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
    pub governor: Option<String>,
    pub available_mhz: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevfreqInfo {
    pub name: String,
    pub cur_mhz: Option<u32>,
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
    pub governor: Option<String>,
    pub available_mhz: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThermalInfo {
    pub name: String,
    pub temp_c: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdcDeviceInfo {
    pub name: String,
    pub scale: Option<String>,
    pub channels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ComputeSection {
    pub cpufreq: Vec<CpuPolicyInfo>,
    pub devfreq: Vec<DevfreqInfo>,
    pub thermals: Vec<ThermalInfo>,
    pub iio_adc: Vec<AdcDeviceInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DrmConnectorInfo {
    pub name: String,
    pub status: Option<String>,
    pub enabled: Option<String>,
    pub dpms: Option<String>,
    pub modes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BacklightInfo {
    pub name: String,
    pub brightness: Option<String>,
    pub actual_brightness: Option<String>,
    pub max_brightness: Option<String>,
    pub bl_power: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DisplaySection {
    pub dsi_probe: Vec<String>,
    pub drm_connectors: Vec<DrmConnectorInfo>,
    pub backlights: Vec<BacklightInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PowerSupplyInfo {
    pub name: String,
    pub supply_type: Option<String>,
    pub scope: Option<String>,
    pub status: Option<String>,
    pub online: Option<String>,
    pub present: Option<String>,
    pub capacity_pct: Option<String>,
    pub capacity_level: Option<String>,
    pub voltage_mv: Option<i64>,
    pub current_ma: Option<i64>,
    pub power_mw: Option<i64>,
    pub charge_full_mah: Option<i64>,
    pub charge_full_design_mah: Option<i64>,
    pub charge_now_mah: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct I2cDeviceInfo {
    pub addr: String,
    pub name: String,
    pub driver: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegulatorEntry {
    pub name: String,
    pub state: Option<String>,
    pub microvolts: Option<String>,
    pub num_users: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PowerSection {
    pub supplies: Vec<PowerSupplyInfo>,
    pub i2c_devices: Vec<I2cDeviceInfo>,
    pub pmic_id: Option<String>,
    pub pmic_registers: Vec<String>,
    pub regulators: Vec<RegulatorEntry>,
    pub regulator_summary: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub size_mib: Option<u64>,
    pub dev_type: Option<String>,
    pub hw_name: Option<String>,
    pub manfid: Option<String>,
    pub oemid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MmcIosInfo {
    pub host: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SdioDeviceInfo {
    pub id: String,
    pub vendor: Option<String>,
    pub device: Option<String>,
    pub class: Option<String>,
    pub driver: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StorageSection {
    pub blocks: Vec<BlockDeviceInfo>,
    pub mmc_ios: Vec<MmcIosInfo>,
    pub sdio_devices: Vec<SdioDeviceInfo>,
    pub mounts: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsbDeviceDiag {
    pub bus_path: String,
    pub vid_pid: String,
    pub speed: Option<String>,
    pub device_class: Option<String>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub drivers: Vec<String>,
    pub power_wakeup: Option<String>,
    pub power_control: Option<String>,
    pub runtime_status: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetInterfaceDiag {
    pub name: String,
    pub kind: String,
    pub driver: Option<String>,
    pub operstate: Option<String>,
    pub carrier: Option<String>,
    pub modalias: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RfkillDiag {
    pub name: String,
    pub rfkill_type: Option<String>,
    pub soft: Option<String>,
    pub hard: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ConnectivitySection {
    pub usb_route_summary: String,
    pub usb_devices: Vec<UsbDeviceDiag>,
    pub net_interfaces: Vec<NetInterfaceDiag>,
    pub rfkill: Vec<RfkillDiag>,
    pub bluetooth: Vec<String>,
    pub ip_addrs: Vec<String>,
    pub ip_routes: Vec<String>,
    pub ip_neigh: Vec<String>,
    pub listening_ports: Vec<String>,
    pub resolved_status: Vec<String>,
    pub wifi_station: Vec<String>,
    pub services: BTreeMap<String, String>,
    pub failed_units: Vec<String>,
    pub network_journal: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InputDeviceDiag {
    pub name: String,
    pub bus_id: Option<String>,
    pub handlers: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LedDiag {
    pub name: String,
    pub brightness: u32,
    pub max_brightness: u32,
    pub trigger: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PeripheralsSection {
    pub audio_cards: Vec<String>,
    pub audio_mixer: Vec<String>,
    pub input_devices: Vec<InputDeviceDiag>,
    pub leds: Vec<LedDiag>,
    pub gpio_debug: Vec<String>,
}

/// Complete privacy-redacted hardware, boot, and sleep diagnostics snapshot.
#[derive(Debug, Clone, Serialize)]
pub struct HardwareReport {
    pub meta: ReportMeta,
    pub board: BoardSection,
    pub uboot: UBootSection,
    pub sleep: SleepSection,
    pub compute: ComputeSection,
    pub display: DisplaySection,
    pub power: PowerSection,
    pub storage: StorageSection,
    pub connectivity: ConnectivitySection,
    pub peripherals: PeripheralsSection,
    pub dmesg_tail: Vec<String>,
}

/// Result of saving a diagnostics snapshot to disk (and optionally `GIZLETBOOT/diagnostics/`).
#[derive(Debug, Clone, Serialize)]
pub struct SavedSnapshot {
    pub data_path: PathBuf,
    pub boot_path: Option<PathBuf>,
    pub bytes: usize,
    pub boot_warning: Option<String>,
}

/// Collects a full live hardware and sleep diagnostics report for `prefix`.
pub fn collect_live(prefix: &Path) -> HardwareReport {
    collect_from(&ReportPaths::for_prefix(prefix))
}

/// Collects a report from explicit filesystem paths (test-friendly).
pub fn collect_from(paths: &ReportPaths) -> HardwareReport {
    if paths.run_commands {
        ensure_debugfs_mounted(&paths.debug_dir);
    }

    let dmesg_raw = match &paths.dmesg_override {
        Some(text) => text.clone(),
        None if paths.run_commands => run_command_bounded("dmesg", &[], MAX_CMD_OUTPUT_BYTES).unwrap_or_default(),
        None => String::new(),
    };
    let dmesg_redacted = redact_text(&dmesg_raw);
    let dmesg_lines: Vec<String> = dmesg_redacted
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    let (launcher_tag, runtime_tag) = gizlet_packages::ota::running_tags();
    let launcher_version = launcher_tag
        .or_else(gizlet_base::version::launcher_release_tag)
        .unwrap_or_else(|| "development".into());
    let runtime_version = match runtime_tag {
        Some(tag) => tag,
        None if cfg!(feature = "gizlet-os") => "local".into(),
        None => "-".into(),
    };

    let os_version = read_os_version(&paths.factory_version, &paths.os_release);
    let kernel = if paths.run_commands {
        run_command_bounded("uname", &["-a"], 4096)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(gizlet_base::machine::kernel)
    } else {
        gizlet_base::machine::kernel()
    };
    let cmdline = read_optional_trimmed(&paths.proc_cmdline).map(|s| redact_text(&s));
    let uptime_s = read_optional_trimmed(&paths.proc_uptime)
        .and_then(|s| s.split_whitespace().next().map(ToOwned::to_owned))
        .and_then(|s| s.split('.').next().and_then(|n| n.parse::<u64>().ok()));

    let board_model = detect_board_model_from(&paths.compatible, &paths.model);
    let dt_model = read_optional_trimmed(&paths.model);
    let dt_compatible = read_compatible_list(&paths.compatible);
    let (mem_total_kb, mem_available_kb) = read_meminfo(&paths.proc_meminfo);

    let board = BoardSection {
        detected: board_model.short_name().to_string(),
        dt_model,
        dt_compatible,
        soc_id: read_optional_trimmed(&paths.soc0_dir.join("soc_id")),
        soc_family: read_optional_trimmed(&paths.soc0_dir.join("family")),
        soc_revision: read_optional_trimmed(&paths.soc0_dir.join("revision")),
        soc_machine: read_optional_trimmed(&paths.soc0_dir.join("machine")),
        cpu_summary: read_cpuinfo_summary(&paths.proc_cpuinfo),
        mem_total_kb,
        mem_available_kb,
    };

    let uboot = collect_uboot(paths);
    let sleep = collect_sleep(paths, &dmesg_lines);
    let compute = collect_compute(paths);
    let display = collect_display(paths, &dmesg_lines);
    let power = collect_power(paths);
    let storage = collect_storage(paths);
    let connectivity = collect_connectivity(paths);
    let peripherals = collect_peripherals(paths);

    let dmesg_tail_start = dmesg_lines.len().saturating_sub(150);
    let dmesg_tail = dmesg_lines[dmesg_tail_start..].to_vec();

    HardwareReport {
        meta: ReportMeta {
            schema: REPORT_SCHEMA_VERSION,
            captured_at_utc: format_utc_timestamp(SystemTime::now()),
            os_version,
            launcher_version,
            runtime_version,
            kernel,
            cmdline,
            uptime_s,
        },
        board,
        uboot,
        sleep,
        compute,
        display,
        power,
        storage,
        connectivity,
        peripherals,
        dmesg_tail,
    }
}
