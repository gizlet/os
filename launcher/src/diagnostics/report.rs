//! Comprehensive live hardware, boot, and sleep/wakeup diagnostics collector.
//!
//! Designed to run purely from the OTA-updatable Launcher/CLI (without modifying
//! the read-only base rootfs) and produce a privacy-redacted structured report
//! plus a human-readable text snapshot suitable for:
//! - On-device viewing in `Settings -> System -> Hardware Diagnostics`
//! - One-click snapshot export to `/data/device/diagnostics/` and
//!   `GIZLETBOOT/diagnostics/` (automatically picked up by Gizlet Desktop)
//! - Remote Connection Web UI (`/api/diagnostics`)
//! - CLI (`gizlet diag [--json]`, `gizlet diag save`)

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use serde::Serialize;

use super::leds::{list_leds_from, LedInfo, LEDS_CLASS_PATH};
use super::usb_route::{self, UsbRoutePaths};
use super::{
    detect_board_model_from, format_utc_timestamp, read_compatible_list, read_optional_trimmed,
    read_thermal_zones, sorted_dir_entries, ThermalZoneInfo, DEBUG_GPIO_PATH, DT_COMPATIBLE_PATH,
    DT_MODEL_PATH,
};

/// Report schema version for JSON consumers.
pub const REPORT_SCHEMA_VERSION: u32 = 1;
/// Maximum bytes read from `GIZLETBOOT/uboot.log`.
const MAX_UBOOT_LOG_BYTES: usize = 128 * 1024;
/// Maximum bytes read from any single command output (`dmesg`, `journalctl`, etc.).
const MAX_CMD_OUTPUT_BYTES: usize = 512 * 1024;
/// Maximum retained timestamped snapshots under `GIZLETBOOT/diagnostics/`.
const MAX_BOOT_SNAPSHOTS: usize = 8;
/// Lock file shared with `/usr/lib/gizlet/save-boot-log` and `gizlet-mount-boot`.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_LOCK_PATH: &str = "/run/gizlet-bootfs.lock";
/// Mount directory shared with `/usr/lib/gizlet/save-boot-log`.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_MOUNT_DIR: &str = "/run/gizlet-bootfs";
/// Base-system helper that runs fsck.fat if needed and mounts partition 1.
#[cfg(all(target_os = "linux", unix))]
const BOOTFS_MOUNT_HELPER: &str = "/usr/lib/gizlet/gizlet-mount-boot";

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
    /// When false, skips invoking host commands (`dmesg`, `journalctl`, `systemctl`, `amixer`, `mount`).
    pub run_commands: bool,
}

impl Default for ReportPaths {
    fn default() -> Self {
        Self::for_prefix(Path::new("/data"))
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
    pub services: BTreeMap<String, String>,
    pub failed_units: Vec<String>,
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

/// Tabs for the on-device Launcher hardware/sleep inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportTab {
    Overview,
    Sleep,
    Hardware,
    Boot,
}

impl ReportTab {
    pub const ALL: &'static [Self] = &[Self::Overview, Self::Sleep, Self::Hardware, Self::Boot];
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

    let (launcher_tag, runtime_tag) = crate::ota::running_tags();
    let launcher_version = launcher_tag
        .or_else(crate::ota::launcher_release_tag)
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
            .unwrap_or_else(crate::machine::kernel)
    } else {
        crate::machine::kernel()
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

/// Builds a deterministic simulated hardware & sleep report for desktop / `GIZLET_FAKE_DEVICES=1`.
pub fn simulated_report() -> HardwareReport {
    let mut suspend_stats = BTreeMap::new();
    suspend_stats.insert("success".into(), "2".into());
    suspend_stats.insert("fail".into(), "1".into());
    suspend_stats.insert("failed_suspend".into(), "1".into());
    suspend_stats.insert("last_failed_dev".into(), "ff380000.mmc".into());
    suspend_stats.insert("last_failed_errno".into(), "-16".into());
    suspend_stats.insert("last_failed_step".into(), "suspend".into());

    let mut services = BTreeMap::new();
    services.insert("gizlet-power.service".into(), "active".into());
    services.insert("iwd.service".into(), "active".into());

    HardwareReport {
        meta: ReportMeta {
            schema: REPORT_SCHEMA_VERSION,
            captured_at_utc: format_utc_timestamp(SystemTime::now()),
            os_version: Some("Gizlet OS simulated".into()),
            launcher_version: "development".into(),
            runtime_version: "local".into(),
            kernel: "Linux 7.1.2-simulated".into(),
            cmdline: Some("console=ttyS2,1500000n8 root=PARTUUID=36335030-02 ro".into()),
            uptime_s: Some(184),
        },
        board: BoardSection {
            detected: "R36S V30".into(),
            dt_model: Some("Game Console R36S V30 (Simulated)".into()),
            dt_compatible: vec!["gameconsole,r36s-v30".into(), "rockchip,rk3326".into()],
            soc_id: Some("px30".into()),
            soc_family: Some("Rockchip".into()),
            soc_revision: None,
            soc_machine: None,
            cpu_summary: Some("4 cores · Cortex-A35".into()),
            mem_total_kb: Some(1_003_520),
            mem_available_kb: Some(742_400),
        },
        uboot: UBootSection {
            source: "simulated".into(),
            hwrev: Some("r33s".into()),
            dtb_name: Some("rk3326-r36s.dtb".into()),
            gizlet_select_mode: Some("auto".into()),
            gizlet_select_file: None,
            gizlet_selection: Some("r36s-v30".into()),
            gizlet_dtb: Some("dtbs/r36s-v30.dtb".into()),
            gizlet_stage: Some("booti".into()),
            gizlet_emmc: Some("skipped".into()),
            gizlet_emmc_size: None,
            gizlet_lcd_rst: Some("skipped".into()),
            gizlet_diag: Some("adc0=165 adc2=1020".into()),
            active_overrides: Vec::new(),
            boot_files: vec!["uboot.log (4096 B)".into(), "gizlet.log (24576 B)".into()],
            raw: Some("# GIZLET UBOOT LOG v2\nhwrev=r33s\ngizlet_dtb=dtbs/r36s-v30.dtb\n".into()),
        },
        sleep: SleepSection {
            power_states: Some("freeze mem".into()),
            mem_sleep: Some("s2idle [deep]".into()),
            active_wakeup_sources: 0,
            total_wakeup_events: 3,
            total_wakeup_aborts: 1,
            power_config: Some("sleep_after = 300\nsleep_after_charging = 0".into()),
            power_service_state: Some("active".into()),
            suspend_stats,
            wakeup_devices: vec![WakeupDeviceInfo {
                id: "wakeup0".into(),
                name: "ff380000.mmc".into(),
                device: Some("ff380000.mmc".into()),
                active_count: 3,
                event_count: 3,
                wakeup_count: 1,
                expire_count: 0,
                active_time_ms: 0,
                total_time_ms: 15000,
                max_time_ms: 5000,
                prevent_suspend_time_ms: 0,
            }],
            enabled_wake_attrs: vec!["i2c/0-0020".into(), "platform/ff380000.mmc".into()],
            debugfs_wakeup_sources: vec![
                "name\tactive_count\tevent_count\twakeup_count\texpire_count\tactive_since\ttotal_time\tmax_time\tlast_change\tprevent_suspend_time".into(),
                "mmc0\t3\t3\t1\t0\t0\t15000\t5000\t120000\t0".into(),
            ],
            power_journal: vec![
                "gizlet-power: screen off".into(),
                "gizlet-power: sleep cancelled by a wakeup".into(),
                "gizlet-power: screen on".into(),
            ],
            pm_dmesg: vec!["PM: suspend entry (deep)".into(), "PM: Some devices failed to suspend, or early wake event detected".into()],
            interrupts: Vec::new(),
        },
        compute: ComputeSection {
            cpufreq: vec![CpuPolicyInfo {
                policy: "policy0".into(),
                cur_mhz: Some(816),
                min_mhz: Some(600),
                max_mhz: Some(1296),
                governor: Some("schedutil".into()),
                available_mhz: vec![600, 816, 1008, 1200, 1296],
            }],
            devfreq: vec![DevfreqInfo {
                name: "ff400000.gpu".into(),
                cur_mhz: Some(200),
                min_mhz: Some(200),
                max_mhz: Some(480),
                governor: Some("simple_ondemand".into()),
                available_mhz: vec![200, 300, 400, 480],
            }],
            thermals: vec![ThermalInfo {
                name: "soc-thermal".into(),
                temp_c: 41.2,
            }],
            iio_adc: vec![AdcDeviceInfo {
                name: "ff288000.saradc".into(),
                scale: Some("1.757812500".into()),
                channels: BTreeMap::from([
                    ("in_voltage0_raw".into(), "165".into()),
                    ("in_voltage2_raw".into(), "1020".into()),
                ]),
            }],
        },
        display: DisplaySection {
            dsi_probe: vec!["display ID fe 52 02 (04=3 da..dc=0)".into()],
            drm_connectors: vec![DrmConnectorInfo {
                name: "card0-DSI-1".into(),
                status: Some("connected".into()),
                enabled: Some("enabled".into()),
                dpms: Some("On".into()),
                modes: vec!["640x480".into()],
            }],
            backlights: vec![BacklightInfo {
                name: "backlight".into(),
                brightness: Some("128".into()),
                actual_brightness: Some("128".into()),
                max_brightness: Some("255".into()),
                bl_power: Some("0".into()),
            }],
        },
        power: PowerSection {
            supplies: vec![PowerSupplyInfo {
                name: "rk817-battery".into(),
                supply_type: Some("Battery".into()),
                scope: None,
                status: Some("Discharging".into()),
                online: None,
                present: Some("1".into()),
                capacity_pct: Some("82".into()),
                capacity_level: Some("Normal".into()),
                voltage_mv: Some(3980),
                current_ma: Some(-390),
                power_mw: Some(1552),
                charge_full_mah: Some(3000),
                charge_full_design_mah: Some(3400),
                charge_now_mah: Some(2460),
            }],
            i2c_devices: vec![I2cDeviceInfo {
                addr: "0-0020".into(),
                name: "rk817".into(),
                driver: Some("rk808".into()),
            }],
            pmic_id: Some("8175".into()),
            pmic_registers: Vec::new(),
            regulators: Vec::new(),
            regulator_summary: Vec::new(),
        },
        storage: StorageSection {
            blocks: vec![BlockDeviceInfo {
                name: "mmcblk0".into(),
                size_mib: Some(61056),
                dev_type: Some("SD".into()),
                hw_name: Some("SD64G".into()),
                manfid: Some("0x00001b".into()),
                oemid: Some("0x534d".into()),
            }],
            mmc_ios: vec![MmcIosInfo {
                host: "mmc0".into(),
                summary: "clock=50000000 Hz, vdd=21 (3.3 ~ 3.4 V), bus width=2 (4 bits), timing=sd high-speed".into(),
            }],
            sdio_devices: Vec::new(),
            mounts: vec!["/dev/mmcblk0p2 / squashfs ro".into(), "/dev/mmcblk0p3 /data ext4 rw".into()],
        },
        connectivity: ConnectivitySection {
            usb_route_summary: "SharedOtgBus (R36S V30)".into(),
            usb_devices: vec![UsbDeviceDiag {
                bus_path: "1-1".into(),
                vid_pid: "0bda:0179".into(),
                speed: Some("480".into()),
                device_class: Some("00".into()),
                manufacturer: Some("Realtek".into()),
                product: Some("802.11n NIC".into()),
                drivers: vec!["rtl8xxxu".into()],
                power_wakeup: Some("disabled".into()),
                power_control: Some("on".into()),
                runtime_status: Some("active".into()),
            }],
            net_interfaces: vec![NetInterfaceDiag {
                name: "wlan0".into(),
                kind: "wifi".into(),
                driver: Some("rtl8xxxu".into()),
                operstate: Some("up".into()),
                carrier: Some("1".into()),
                modalias: Some("usb:v0BDAp0179".into()),
            }],
            rfkill: vec![RfkillDiag {
                name: "phy0".into(),
                rfkill_type: Some("wlan".into()),
                soft: Some("0".into()),
                hard: Some("0".into()),
            }],
            bluetooth: Vec::new(),
            services,
            failed_units: Vec::new(),
        },
        peripherals: PeripheralsSection {
            audio_cards: vec!["0 [rk817_int]: rk817_int".into()],
            audio_mixer: vec!["Playback Mux=SPK".into(), "Master=80%".into()],
            input_devices: vec![InputDeviceDiag {
                name: "r36s_Gamepad".into(),
                bus_id: Some("Bus=0019 Vendor=0001 Product=1188".into()),
                handlers: Some("event0 js0".into()),
            }],
            leds: vec![LedDiag {
                name: "blue:status".into(),
                brightness: 0,
                max_brightness: 255,
                trigger: Some("heartbeat".into()),
            }],
            gpio_debug: Vec::new(),
        },
        dmesg_tail: vec!["[    1.234567] simulated dmesg tail".into()],
    }
}

impl HardwareReport {
    /// Short human-readable sleep health line (for cards / top headers).
    pub fn sleep_summary_line(&self) -> String {
        let succ = self
            .sleep
            .suspend_stats
            .get("success")
            .map(String::as_str)
            .unwrap_or("0");
        let fail = self
            .sleep
            .suspend_stats
            .get("fail")
            .map(String::as_str)
            .unwrap_or("0");
        let last_dev = self
            .sleep
            .suspend_stats
            .get("last_failed_dev")
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let last_err = self
            .sleep
            .suspend_stats
            .get("last_failed_errno")
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "0");
        let mut s = format!("ok={succ} fail={fail}");
        if let Some(dev) = last_dev {
            let _ = write!(s, " last_fail={dev}");
            if let Some(err) = last_err {
                let _ = write!(s, "({err})");
            }
        }
        if let Some(top) = self
            .sleep
            .wakeup_devices
            .iter()
            .find(|w| w.wakeup_count > 0 || w.event_count > 0)
        {
            let _ = write!(s, " top_wake={}(w={} e={})", top.name, top.wakeup_count, top.event_count);
        }
        s
    }

    /// Key-value display lines grouped by tab for the handheld Launcher inspector.
    pub fn tab_lines(&self, tab: ReportTab) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let push = |rows: &mut Vec<(String, String)>, k: &str, v: String| {
            if !v.is_empty() {
                rows.push((k.to_string(), v));
            }
        };
        match tab {
            ReportTab::Overview => {
                push(&mut rows, "Board", self.board.detected.clone());
                if let Some(m) = &self.board.dt_model {
                    push(&mut rows, "DT Model", m.clone());
                }
                if !self.board.dt_compatible.is_empty() {
                    push(&mut rows, "Compatible", self.board.dt_compatible.join(", "));
                }
                if let Some(dtb) = &self.uboot.gizlet_dtb {
                    let sel = self.uboot.gizlet_selection.as_deref().unwrap_or("?");
                    let hwrev = self.uboot.hwrev.as_deref().unwrap_or("?");
                    push(&mut rows, "U-Boot DTB", format!("{dtb} ({sel}, hwrev={hwrev})"));
                }
                if let Some(soc) = self
                    .board
                    .soc_id
                    .as_deref()
                    .or(self.board.soc_family.as_deref())
                {
                    let rev = self
                        .board
                        .soc_revision
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    push(&mut rows, "SoC", format!("{soc}{rev}"));
                }
                if let Some(kb) = self.board.mem_total_kb {
                    let avail = self
                        .board
                        .mem_available_kb
                        .map(|a| format!(" (free {} MiB)", a / 1024))
                        .unwrap_or_default();
                    push(&mut rows, "Memory", format!("{} MiB{avail}", kb / 1024));
                }
                push(&mut rows, "Kernel", self.meta.kernel.clone());
                push(
                    &mut rows,
                    "Versions",
                    format!(
                        "Launcher {} · Runtime {}",
                        self.meta.launcher_version, self.meta.runtime_version
                    ),
                );
                if let Some(os) = &self.meta.os_version {
                    push(&mut rows, "OS", os.clone());
                }
                if let Some(dsi) = self.display.dsi_probe.first() {
                    push(&mut rows, "Panel DSI", dsi.clone());
                }
                if !self.display.drm_connectors.is_empty() {
                    let s = self
                        .display
                        .drm_connectors
                        .iter()
                        .map(|c| {
                            let mode = c.modes.first().map(String::as_str).unwrap_or("-");
                            format!("{}:{} {}", c.name, c.status.as_deref().unwrap_or("?"), mode)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    push(&mut rows, "DRM", s);
                }
                if let Some(pmic) = &self.power.pmic_id {
                    push(&mut rows, "PMIC ID", pmic.clone());
                }
                if let Some(bat) = self
                    .power
                    .supplies
                    .iter()
                    .find(|s| s.supply_type.as_deref() == Some("Battery") && s.scope.as_deref() != Some("Device"))
                {
                    let cap = bat.capacity_pct.as_deref().unwrap_or("?");
                    let mv = bat.voltage_mv.map(|v| format!(" {v}mV")).unwrap_or_default();
                    let ma = bat.current_ma.map(|c| format!(" {c:+}mA")).unwrap_or_default();
                    let st = bat.status.as_deref().unwrap_or("?");
                    push(&mut rows, "Battery", format!("{cap}%{mv}{ma} ({st})"));
                }
                push(&mut rows, "Sleep", self.sleep_summary_line());
                let failed = if self.connectivity.failed_units.is_empty() {
                    "none".into()
                } else {
                    self.connectivity.failed_units.join(", ")
                };
                push(&mut rows, "Failed Units", failed);
            }
            ReportTab::Sleep => {
                push(
                    &mut rows,
                    "Power State",
                    format!(
                        "states={} · mem_sleep={}",
                        self.sleep.power_states.as_deref().unwrap_or("-"),
                        self.sleep.mem_sleep.as_deref().unwrap_or("-")
                    ),
                );
                push(
                    &mut rows,
                    "Wakeup Totals",
                    format!(
                        "active={} events={} wakeups={}",
                        self.sleep.active_wakeup_sources,
                        self.sleep.total_wakeup_events,
                        self.sleep.total_wakeup_aborts
                    ),
                );
                if let Some(st) = &self.sleep.power_service_state {
                    push(&mut rows, "gizlet-power", st.clone());
                }
                if self.sleep.suspend_stats.is_empty() {
                    push(&mut rows, "suspend_stats", "unavailable".into());
                } else {
                    for (k, v) in &self.sleep.suspend_stats {
                        if !v.is_empty() && v != "0" || matches!(k.as_str(), "success" | "fail") {
                            push(&mut rows, &format!("stat.{k}"), v.clone());
                        }
                    }
                }
                if !self.sleep.enabled_wake_attrs.is_empty() {
                    push(&mut rows, "Wake Enabled", self.sleep.enabled_wake_attrs.join(", "));
                }
                for w in self.sleep.wakeup_devices.iter().take(12) {
                    let dev = w.device.as_deref().unwrap_or("-");
                    push(
                        &mut rows,
                        &format!("wake:{}", w.name),
                        format!(
                            "wake={} evt={} act={} prevent={}ms ({})",
                            w.wakeup_count, w.event_count, w.active_count, w.prevent_suspend_time_ms, dev
                        ),
                    );
                }
                for line in self.sleep.power_journal.iter().rev().take(12).rev() {
                    push(&mut rows, "power.log", line.clone());
                }
                for line in self.sleep.pm_dmesg.iter().rev().take(12).rev() {
                    push(&mut rows, "pm.dmesg", line.clone());
                }
            }
            ReportTab::Hardware => {
                for p in &self.compute.cpufreq {
                    let avail = p
                        .available_mhz
                        .iter()
                        .map(|m| m.to_string())
                        .collect::<Vec<_>>()
                        .join("/");
                    push(
                        &mut rows,
                        &format!("CPU {}", p.policy),
                        format!(
                            "{} MHz [{}] ({})",
                            p.cur_mhz.unwrap_or(0),
                            p.governor.as_deref().unwrap_or("?"),
                            avail
                        ),
                    );
                }
                for g in &self.compute.devfreq {
                    push(
                        &mut rows,
                        &format!("GPU {}", g.name),
                        format!(
                            "{} MHz [{}]",
                            g.cur_mhz.unwrap_or(0),
                            g.governor.as_deref().unwrap_or("?")
                        ),
                    );
                }
                for adc in &self.compute.iio_adc {
                    let ch = adc
                        .channels
                        .iter()
                        .map(|(k, v)| format!("{}={v}", k.trim_start_matches("in_voltage").trim_end_matches("_raw")))
                        .collect::<Vec<_>>()
                        .join(" ");
                    push(&mut rows, &format!("ADC {}", adc.name), ch);
                }
                for blk in &self.storage.blocks {
                    push(
                        &mut rows,
                        &format!("Disk {}", blk.name),
                        format!(
                            "{} {} MiB ({})",
                            blk.dev_type.as_deref().unwrap_or("?"),
                            blk.size_mib.unwrap_or(0),
                            blk.hw_name.as_deref().unwrap_or("-")
                        ),
                    );
                }
                for ios in &self.storage.mmc_ios {
                    push(&mut rows, &format!("MMC {}", ios.host), ios.summary.clone());
                }
                for s in &self.storage.sdio_devices {
                    push(
                        &mut rows,
                        &format!("SDIO {}", s.id),
                        format!(
                            "{}:{} drv={}",
                            s.vendor.as_deref().unwrap_or("?"),
                            s.device.as_deref().unwrap_or("?"),
                            s.driver.as_deref().unwrap_or("none")
                        ),
                    );
                }
                push(&mut rows, "USB Route", self.connectivity.usb_route_summary.clone());
                for u in &self.connectivity.usb_devices {
                    let drv = if u.drivers.is_empty() {
                        "no-drv".into()
                    } else {
                        u.drivers.join(",")
                    };
                    let prod = u.product.as_deref().or(u.manufacturer.as_deref()).unwrap_or("");
                    let wk = u.power_wakeup.as_deref().unwrap_or("-");
                    push(
                        &mut rows,
                        &format!("USB {}", u.bus_path),
                        format!("{} {prod} [{drv}] wake={wk}", u.vid_pid),
                    );
                }
                for n in &self.connectivity.net_interfaces {
                    push(
                        &mut rows,
                        &format!("Net {}", n.name),
                        format!(
                            "{} drv={} state={}",
                            n.kind,
                            n.driver.as_deref().unwrap_or("-"),
                            n.operstate.as_deref().unwrap_or("?")
                        ),
                    );
                }
                if !self.connectivity.bluetooth.is_empty() {
                    push(&mut rows, "Bluetooth", self.connectivity.bluetooth.join(", "));
                }
                for i2c in &self.power.i2c_devices {
                    push(
                        &mut rows,
                        &format!("I2C {}", i2c.addr),
                        format!("{} ({})", i2c.name, i2c.driver.as_deref().unwrap_or("unbound")),
                    );
                }
                for card in &self.peripherals.audio_cards {
                    push(&mut rows, "Audio", card.clone());
                }
                for inp in &self.peripherals.input_devices {
                    push(
                        &mut rows,
                        "Input",
                        format!("{} ({})", inp.name, inp.handlers.as_deref().unwrap_or("-")),
                    );
                }
            }
            ReportTab::Boot => {
                push(&mut rows, "Source", self.uboot.source.clone());
                if let Some(v) = &self.uboot.hwrev {
                    push(&mut rows, "hwrev", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_select_mode {
                    let file = self
                        .uboot
                        .gizlet_select_file
                        .as_deref()
                        .map(|f| format!(" ({f})"))
                        .unwrap_or_default();
                    push(&mut rows, "select_mode", format!("{v}{file}"));
                }
                if let Some(v) = &self.uboot.gizlet_selection {
                    push(&mut rows, "selection", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_dtb {
                    push(&mut rows, "gizlet_dtb", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_emmc {
                    let sz = self
                        .uboot
                        .gizlet_emmc_size
                        .as_deref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    push(&mut rows, "gizlet_emmc", format!("{v}{sz}"));
                }
                if let Some(v) = &self.uboot.gizlet_lcd_rst {
                    push(&mut rows, "lcd_rst", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_diag {
                    push(&mut rows, "gizlet_diag", v.clone());
                }
                if !self.uboot.active_overrides.is_empty() {
                    push(&mut rows, "Overrides", self.uboot.active_overrides.join(", "));
                }
                if !self.uboot.boot_files.is_empty() {
                    push(&mut rows, "Boot Files", self.uboot.boot_files.join(", "));
                }
                if let Some(raw) = &self.uboot.raw {
                    for line in raw.lines().take(48) {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            push(&mut rows, "uboot.log", trimmed.to_string());
                        }
                    }
                }
            }
        }
        rows
    }

    /// Formats the complete lossless, privacy-redacted plain-text diagnostic report.
    pub fn render_text(&self) -> String {
        let mut out = String::with_capacity(16 * 1024);
        let _ = writeln!(out, "# GIZLET HARDWARE & SLEEP DIAGNOSTICS v{}", self.meta.schema);
        let _ = writeln!(out, "captured_at_utc={}", self.meta.captured_at_utc);
        let _ = writeln!(out, "os_version={}", self.meta.os_version.as_deref().unwrap_or("unknown"));
        let _ = writeln!(out, "launcher_version={}", self.meta.launcher_version);
        let _ = writeln!(out, "runtime_version={}", self.meta.runtime_version);
        let _ = writeln!(out, "kernel={}", self.meta.kernel);
        if let Some(u) = self.meta.uptime_s {
            let _ = writeln!(out, "uptime_s={u}");
        }
        if let Some(c) = &self.meta.cmdline {
            let _ = writeln!(out, "cmdline={c}");
        }

        let _ = writeln!(out, "\n== Board & SoC");
        let _ = writeln!(out, "detected_board={}", self.board.detected);
        let _ = writeln!(out, "dt_model={}", self.board.dt_model.as_deref().unwrap_or("unknown"));
        let _ = writeln!(out, "dt_compatible={}", self.board.dt_compatible.join(","));
        if let Some(v) = &self.board.soc_id {
            let _ = writeln!(out, "soc_id={v}");
        }
        if let Some(v) = &self.board.soc_family {
            let _ = writeln!(out, "soc_family={v}");
        }
        if let Some(v) = &self.board.soc_revision {
            let _ = writeln!(out, "soc_revision={v}");
        }
        if let Some(v) = &self.board.soc_machine {
            let _ = writeln!(out, "soc_machine={v}");
        }
        if let Some(v) = &self.board.cpu_summary {
            let _ = writeln!(out, "cpu={v}");
        }
        if let Some(kb) = self.board.mem_total_kb {
            let _ = writeln!(
                out,
                "mem_kb=total:{kb} available:{}",
                self.board.mem_available_kb.map(|a| a.to_string()).unwrap_or_else(|| "?".into())
            );
        }

        let _ = writeln!(out, "\n== Sleep & Wakeup");
        let _ = writeln!(out, "summary={}", self.sleep_summary_line());
        let _ = writeln!(out, "power_states={}", self.sleep.power_states.as_deref().unwrap_or("unavailable"));
        let _ = writeln!(out, "mem_sleep={}", self.sleep.mem_sleep.as_deref().unwrap_or("unavailable"));
        let _ = writeln!(
            out,
            "wakeup_totals=active:{} events:{} wakeups:{}",
            self.sleep.active_wakeup_sources,
            self.sleep.total_wakeup_events,
            self.sleep.total_wakeup_aborts
        );
        let _ = writeln!(out, "gizlet_power_service={}", self.sleep.power_service_state.as_deref().unwrap_or("unknown"));
        if let Some(cfg) = &self.sleep.power_config {
            let _ = writeln!(out, "power_ini={}", cfg.replace('\n', "; "));
        }
        if !self.sleep.suspend_stats.is_empty() {
            let _ = writeln!(out, "-- suspend_stats");
            for (k, v) in &self.sleep.suspend_stats {
                let _ = writeln!(out, "{k}={v}");
            }
        }
        if !self.sleep.enabled_wake_attrs.is_empty() {
            let _ = writeln!(out, "-- power/wakeup enabled");
            for d in &self.sleep.enabled_wake_attrs {
                let _ = writeln!(out, "  {d}");
            }
        }
        if !self.sleep.wakeup_devices.is_empty() {
            let _ = writeln!(out, "-- /sys/class/wakeup (sorted by wakeup/event activity)");
            for w in &self.sleep.wakeup_devices {
                let _ = writeln!(
                    out,
                    "  {} name={} dev={} active={} events={} wakeups={} expire={} active_ms={} total_ms={} max_ms={} prevent_ms={}",
                    w.id,
                    w.name,
                    w.device.as_deref().unwrap_or("-"),
                    w.active_count,
                    w.event_count,
                    w.wakeup_count,
                    w.expire_count,
                    w.active_time_ms,
                    w.total_time_ms,
                    w.max_time_ms,
                    w.prevent_suspend_time_ms,
                );
            }
        }
        if !self.sleep.debugfs_wakeup_sources.is_empty() {
            let _ = writeln!(out, "-- debugfs wakeup_sources (non-zero)");
            for line in &self.sleep.debugfs_wakeup_sources {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.sleep.power_journal.is_empty() {
            let _ = writeln!(out, "-- journalctl -b -u gizlet-power");
            for line in &self.sleep.power_journal {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.sleep.pm_dmesg.is_empty() {
            let _ = writeln!(out, "-- PM / DSI / MMC / USB / Wi-Fi dmesg");
            for line in &self.sleep.pm_dmesg {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.sleep.interrupts.is_empty() {
            let _ = writeln!(out, "-- /proc/interrupts");
            for line in &self.sleep.interrupts {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Display & Backlight");
        if self.display.dsi_probe.is_empty() {
            let _ = writeln!(out, "dsi_probe=none");
        } else {
            for line in &self.display.dsi_probe {
                let _ = writeln!(out, "dsi_probe={line}");
            }
        }
        for c in &self.display.drm_connectors {
            let _ = writeln!(
                out,
                "drm={} status={} enabled={} dpms={} modes={}",
                c.name,
                c.status.as_deref().unwrap_or("?"),
                c.enabled.as_deref().unwrap_or("?"),
                c.dpms.as_deref().unwrap_or("?"),
                c.modes.join(",")
            );
        }
        for b in &self.display.backlights {
            let _ = writeln!(
                out,
                "backlight={} cur={} actual={} max={} bl_power={}",
                b.name,
                b.brightness.as_deref().unwrap_or("?"),
                b.actual_brightness.as_deref().unwrap_or("?"),
                b.max_brightness.as_deref().unwrap_or("?"),
                b.bl_power.as_deref().unwrap_or("?")
            );
        }

        let _ = writeln!(out, "\n== Compute, Thermal & SARADC");
        for p in &self.compute.cpufreq {
            let avail = p
                .available_mhz
                .iter()
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let _ = writeln!(
                out,
                "cpufreq.{} cur={}MHz min={}MHz max={}MHz gov={} opp=[{}]",
                p.policy,
                p.cur_mhz.unwrap_or(0),
                p.min_mhz.unwrap_or(0),
                p.max_mhz.unwrap_or(0),
                p.governor.as_deref().unwrap_or("?"),
                avail
            );
        }
        for d in &self.compute.devfreq {
            let avail = d
                .available_mhz
                .iter()
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let _ = writeln!(
                out,
                "devfreq.{} cur={}MHz min={}MHz max={}MHz gov={} opp=[{}]",
                d.name,
                d.cur_mhz.unwrap_or(0),
                d.min_mhz.unwrap_or(0),
                d.max_mhz.unwrap_or(0),
                d.governor.as_deref().unwrap_or("?"),
                avail
            );
        }
        for t in &self.compute.thermals {
            let _ = writeln!(out, "thermal.{}={:.1}C", t.name, t.temp_c);
        }
        for adc in &self.compute.iio_adc {
            let ch = adc
                .channels
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                out,
                "adc.{} scale={} {ch}",
                adc.name,
                adc.scale.as_deref().unwrap_or("?")
            );
        }

        let _ = writeln!(out, "\n== Power, PMIC, I2C & Regulators");
        if let Some(pid) = &self.power.pmic_id {
            let _ = writeln!(out, "pmic_id={pid}");
        }
        for s in &self.power.supplies {
            let _ = writeln!(
                out,
                "supply.{} type={} scope={} status={} online={} present={} cap={}% level={} v={}mV i={}mA p={}mW full={}mAh design={}mAh now={}mAh",
                s.name,
                s.supply_type.as_deref().unwrap_or("?"),
                s.scope.as_deref().unwrap_or("-"),
                s.status.as_deref().unwrap_or("?"),
                s.online.as_deref().unwrap_or("-"),
                s.present.as_deref().unwrap_or("-"),
                s.capacity_pct.as_deref().unwrap_or("?"),
                s.capacity_level.as_deref().unwrap_or("-"),
                s.voltage_mv.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.current_ma.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.power_mw.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.charge_full_mah.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.charge_full_design_mah.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.charge_now_mah.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
            );
        }
        for i2c in &self.power.i2c_devices {
            let _ = writeln!(
                out,
                "i2c.{} name={} driver={}",
                i2c.addr,
                i2c.name,
                i2c.driver.as_deref().unwrap_or("none")
            );
        }
        for r in &self.power.regulators {
            let _ = writeln!(
                out,
                "regulator.{} state={} uV={} users={}",
                r.name,
                r.state.as_deref().unwrap_or("?"),
                r.microvolts.as_deref().unwrap_or("?"),
                r.num_users.as_deref().unwrap_or("?")
            );
        }
        if !self.power.regulator_summary.is_empty() {
            let _ = writeln!(out, "-- regulator_summary");
            for line in &self.power.regulator_summary {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.power.pmic_registers.is_empty() {
            let _ = writeln!(out, "-- pmic_registers (0-0020)");
            for line in &self.power.pmic_registers {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Storage & SDIO");
        for b in &self.storage.blocks {
            let _ = writeln!(
                out,
                "block.{} type={} size_mib={} name={} manfid={} oemid={}",
                b.name,
                b.dev_type.as_deref().unwrap_or("?"),
                b.size_mib.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                b.hw_name.as_deref().unwrap_or("-"),
                b.manfid.as_deref().unwrap_or("-"),
                b.oemid.as_deref().unwrap_or("-")
            );
        }
        for ios in &self.storage.mmc_ios {
            let _ = writeln!(out, "mmc_ios.{}={}", ios.host, ios.summary);
        }
        for s in &self.storage.sdio_devices {
            let _ = writeln!(
                out,
                "sdio.{} vendor={} device={} class={} driver={}",
                s.id,
                s.vendor.as_deref().unwrap_or("?"),
                s.device.as_deref().unwrap_or("?"),
                s.class.as_deref().unwrap_or("?"),
                s.driver.as_deref().unwrap_or("none")
            );
        }
        for m in &self.storage.mounts {
            let _ = writeln!(out, "mount={m}");
        }

        let _ = writeln!(out, "\n== USB, Wi-Fi, Bluetooth & Services");
        let _ = writeln!(out, "usb_route={}", self.connectivity.usb_route_summary);
        for u in &self.connectivity.usb_devices {
            let _ = writeln!(
                out,
                "usb.{} id={} speed={} class={} mfg={} prod={} drivers={} wakeup={} control={} runtime={}",
                u.bus_path,
                u.vid_pid,
                u.speed.as_deref().unwrap_or("?"),
                u.device_class.as_deref().unwrap_or("?"),
                u.manufacturer.as_deref().unwrap_or("-"),
                u.product.as_deref().unwrap_or("-"),
                if u.drivers.is_empty() { "none".into() } else { u.drivers.join(",") },
                u.power_wakeup.as_deref().unwrap_or("-"),
                u.power_control.as_deref().unwrap_or("-"),
                u.runtime_status.as_deref().unwrap_or("-")
            );
        }
        for n in &self.connectivity.net_interfaces {
            let _ = writeln!(
                out,
                "net.{} kind={} driver={} operstate={} carrier={} modalias={}",
                n.name,
                n.kind,
                n.driver.as_deref().unwrap_or("none"),
                n.operstate.as_deref().unwrap_or("?"),
                n.carrier.as_deref().unwrap_or("?"),
                n.modalias.as_deref().unwrap_or("-")
            );
        }
        for rf in &self.connectivity.rfkill {
            let _ = writeln!(
                out,
                "rfkill.{} type={} soft={} hard={}",
                rf.name,
                rf.rfkill_type.as_deref().unwrap_or("?"),
                rf.soft.as_deref().unwrap_or("?"),
                rf.hard.as_deref().unwrap_or("?")
            );
        }
        let _ = writeln!(
            out,
            "bluetooth={}",
            if self.connectivity.bluetooth.is_empty() {
                "none".into()
            } else {
                self.connectivity.bluetooth.join(",")
            }
        );
        for (svc, st) in &self.connectivity.services {
            let _ = writeln!(out, "service.{svc}={st}");
        }
        let _ = writeln!(
            out,
            "failed_units={}",
            if self.connectivity.failed_units.is_empty() {
                "none".into()
            } else {
                self.connectivity.failed_units.join(",")
            }
        );

        let _ = writeln!(out, "\n== Audio, Input, LEDs & GPIO");
        for c in &self.peripherals.audio_cards {
            let _ = writeln!(out, "audio={c}");
        }
        if !self.peripherals.audio_mixer.is_empty() {
            let _ = writeln!(out, "mixer={}", self.peripherals.audio_mixer.join(", "));
        }
        for inp in &self.peripherals.input_devices {
            let _ = writeln!(
                out,
                "input={} id={} handlers={}",
                inp.name,
                inp.bus_id.as_deref().unwrap_or("-"),
                inp.handlers.as_deref().unwrap_or("-")
            );
        }
        for led in &self.peripherals.leds {
            let _ = writeln!(
                out,
                "led.{} brightness={}/{} trigger={}",
                led.name,
                led.brightness,
                led.max_brightness,
                led.trigger.as_deref().unwrap_or("none")
            );
        }
        if !self.peripherals.gpio_debug.is_empty() {
            let _ = writeln!(out, "-- /sys/kernel/debug/gpio");
            for line in &self.peripherals.gpio_debug {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Boot Partition & U-Boot Log");
        let _ = writeln!(out, "source={}", self.uboot.source);
        if let Some(v) = &self.uboot.hwrev {
            let _ = writeln!(out, "hwrev={v}");
        }
        if let Some(v) = &self.uboot.gizlet_select_mode {
            let _ = writeln!(out, "gizlet_select_mode={v}");
        }
        if let Some(v) = &self.uboot.gizlet_select_file {
            let _ = writeln!(out, "gizlet_select_file={v}");
        }
        if let Some(v) = &self.uboot.gizlet_selection {
            let _ = writeln!(out, "gizlet_selection={v}");
        }
        if let Some(v) = &self.uboot.gizlet_dtb {
            let _ = writeln!(out, "gizlet_dtb={v}");
        }
        if let Some(v) = &self.uboot.gizlet_stage {
            let _ = writeln!(out, "gizlet_stage={v}");
        }
        if let Some(v) = &self.uboot.gizlet_emmc {
            let _ = writeln!(out, "gizlet_emmc={v}");
        }
        if let Some(v) = &self.uboot.gizlet_emmc_size {
            let _ = writeln!(out, "gizlet_emmc_size={v}");
        }
        if let Some(v) = &self.uboot.gizlet_lcd_rst {
            let _ = writeln!(out, "gizlet_lcd_rst={v}");
        }
        if let Some(v) = &self.uboot.gizlet_diag {
            let _ = writeln!(out, "gizlet_diag={v}");
        }
        if !self.uboot.active_overrides.is_empty() {
            let _ = writeln!(out, "overrides={}", self.uboot.active_overrides.join(","));
        }
        if !self.uboot.boot_files.is_empty() {
            let _ = writeln!(out, "boot_files={}", self.uboot.boot_files.join(", "));
        }
        if let Some(raw) = &self.uboot.raw {
            let _ = writeln!(out, "-- uboot.log");
            out.push_str(raw);
            if !raw.ends_with('\n') {
                out.push('\n');
            }
        }

        if !self.dmesg_tail.is_empty() {
            let _ = writeln!(out, "\n== dmesg tail");
            for line in &self.dmesg_tail {
                let _ = writeln!(out, "{line}");
            }
        }

        out
    }
}

/// Saves a rendered report to `<prefix>/device/diagnostics/hw-report-latest.txt`
/// and, when on Gizlet OS (or when `boot_dir_override` is set), atomically writes
/// a timestamped copy under `GIZLETBOOT/diagnostics/hw-YYYYMMDD-HHMMSS.txt`.
pub fn save_snapshot(
    report: &HardwareReport,
    prefix: &Path,
    boot_dir_override: Option<&Path>,
) -> io::Result<SavedSnapshot> {
    let text = report.render_text();
    let bytes = text.len();

    let data_dir = prefix.join("device/diagnostics");
    fs::create_dir_all(&data_dir)?;
    let data_path = data_dir.join("hw-report-latest.txt");
    write_atomic(&data_path, text.as_bytes())?;

    let stamp = compact_timestamp(&report.meta.captured_at_utc);
    let filename = format!("hw-{stamp}.txt");

    let (boot_path, boot_warning) = if let Some(boot_dir) = boot_dir_override {
        match write_boot_snapshot(boot_dir, &filename, text.as_bytes()) {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else if should_mount_bootfs() {
        match save_to_gizletboot(&filename, text.as_bytes()) {
            Ok(p) => (Some(p), None),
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

fn compact_timestamp(iso_utc: &str) -> String {
    let digits: String = iso_utc.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 14 {
        format!("{}-{}", &digits[0..8], &digits[8..14])
    } else {
        "snapshot".into()
    }
}

fn write_atomic(dest: &Path, content: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("diag");
    let tmp = dest.with_file_name(format!(".{fname}.{}-{seq}.new", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn write_boot_snapshot(boot_dir: &Path, filename: &str, content: &[u8]) -> io::Result<PathBuf> {
    let diag_dir = boot_dir.join("diagnostics");
    fs::create_dir_all(&diag_dir)?;
    let dest = diag_dir.join(filename);
    write_atomic(&dest, content)?;
    prune_old_boot_snapshots(&diag_dir, MAX_BOOT_SNAPSHOTS);
    Ok(PathBuf::from("GIZLETBOOT/diagnostics").join(filename))
}

fn prune_old_boot_snapshots(diag_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(diag_dir) else {
        return;
    };
    let mut names: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_file() {
                return None;
            }
            let name = e.file_name().to_str()?.to_string();
            if name.starts_with("hw-") && name.ends_with(".txt") {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    // Timestamped names sort chronologically; keep the newest `keep`.
    names.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in names.into_iter().skip(keep) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(all(target_os = "linux", unix))]
fn should_mount_bootfs() -> bool {
    Path::new(BOOTFS_MOUNT_HELPER).is_file() && crate::accounts::is_root()
}

#[cfg(not(all(target_os = "linux", unix)))]
fn should_mount_bootfs() -> bool {
    false
}

#[cfg(all(target_os = "linux", unix))]
struct BootfsMountGuard {
    _lock: File,
    mount_dir: PathBuf,
    rw: bool,
    mounted: bool,
}

#[cfg(all(target_os = "linux", unix))]
impl BootfsMountGuard {
    fn mount(mode: &str) -> io::Result<Self> {
        use std::fs::OpenOptions;
        use std::os::fd::AsRawFd;

        if let Some(parent) = Path::new(BOOTFS_LOCK_PATH).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(BOOTFS_LOCK_PATH)?;
        loop {
            let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }

        let mount_dir = PathBuf::from(BOOTFS_MOUNT_DIR);
        fs::create_dir_all(&mount_dir)?;

        let out = Command::new(BOOTFS_MOUNT_HELPER)
            .arg(&mount_dir)
            .arg(mode)
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if detail.is_empty() {
                format!("gizlet-mount-boot {mode} exited with {}", out.status)
            } else {
                format!("gizlet-mount-boot {mode} exited with {}: {detail}", out.status)
            };
            return Err(io::Error::new(io::ErrorKind::Other, msg));
        }
        Ok(Self {
            _lock: lock,
            mount_dir,
            rw: mode == "rw",
            mounted: true,
        })
    }

    fn path(&self) -> &Path {
        &self.mount_dir
    }
}

#[cfg(all(target_os = "linux", unix))]
impl Drop for BootfsMountGuard {
    fn drop(&mut self) {
        if self.mounted {
            if self.rw {
                let _ = Command::new("sync")
                    .arg("-f")
                    .arg(&self.mount_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let ok = Command::new("umount")
                .arg(&self.mount_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                let _ = Command::new("umount")
                    .args(["-l"])
                    .arg(&self.mount_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            self.mounted = false;
        }
    }
}

#[cfg(all(target_os = "linux", unix))]
fn save_to_gizletboot(filename: &str, content: &[u8]) -> io::Result<PathBuf> {
    let guard = BootfsMountGuard::mount("rw")?;
    write_boot_snapshot(guard.path(), filename, content)
}

#[cfg(not(all(target_os = "linux", unix)))]
fn save_to_gizletboot(_filename: &str, _content: &[u8]) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "GIZLETBOOT mount is only available on Gizlet OS",
    ))
}

#[cfg(target_os = "linux")]
fn ensure_debugfs_mounted(debug_dir: &Path) {
    if debug_dir.join("wakeup_sources").exists() || debug_dir.join("gpio").exists() {
        return;
    }
    if debug_dir == Path::new("/sys/kernel/debug") && crate::accounts::is_root() {
        let _ = Command::new("mount")
            .args(["-t", "debugfs", "debugfs", "/sys/kernel/debug"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(target_os = "linux"))]
fn ensure_debugfs_mounted(_debug_dir: &Path) {}

fn run_command_bounded(program: &str, args: &[&str], limit: usize) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    if out.stdout.len() <= limit {
        return Some(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    // Preserve both early boot lines (e.g. MIPI DSI display ID) and recent tail lines.
    let head_len = limit / 4;
    let tail_len = limit.saturating_sub(head_len);
    let head = String::from_utf8_lossy(&out.stdout[..head_len]);
    let tail = String::from_utf8_lossy(&out.stdout[out.stdout.len() - tail_len..]);
    let head_cut = head.rfind('\n').map_or(head.as_ref(), |idx| &head[..idx]);
    let tail_cut = tail.find('\n').map_or(tail.as_ref(), |idx| &tail[idx + 1..]);
    Some(format!("{head_cut}\n... [truncated] ...\n{tail_cut}"))
}

fn read_bounded(path: &Path, limit: usize) -> Option<String> {
    let f = File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(limit as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn read_os_version(factory_path: &Path, os_release_path: &Path) -> Option<String> {
    let fver = read_optional_trimmed(factory_path).map(|v| format!("Gizlet OS v{v}"));
    let pretty = fs::read_to_string(os_release_path).ok().and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("PRETTY_NAME="))
            .map(|v| v.trim().trim_matches('"').to_string())
            .filter(|v| !v.is_empty())
    });
    match (fver, pretty) {
        (Some(f), Some(p)) => Some(format!("{f} ({p})")),
        (Some(f), None) => Some(f),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

fn read_meminfo(path: &Path) -> (Option<u64>, Option<u64>) {
    let Ok(text) = fs::read_to_string(path) else {
        return (None, None);
    };
    let mut total = None;
    let mut avail = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total = rest.split_whitespace().next().and_then(|n| n.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail = rest.split_whitespace().next().and_then(|n| n.parse().ok());
        }
    }
    (total, avail)
}

fn read_cpuinfo_summary(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mut cores = 0usize;
    let mut hardware = None;
    let mut model = None;
    let mut part = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        match k {
            "processor" => cores += 1,
            "Hardware" if hardware.is_none() && !v.is_empty() => hardware = Some(v.to_string()),
            "model name" | "Model" if model.is_none() && !v.is_empty() => model = Some(v.to_string()),
            "CPU part" if part.is_none() && !v.is_empty() => part = Some(v.to_string()),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if cores > 0 {
        parts.push(format!("{cores} cores"));
    }
    if let Some(hw) = hardware {
        parts.push(hw);
    }
    if let Some(m) = model {
        parts.push(m);
    }
    if let Some(p) = part {
        parts.push(format!("part={p}"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn collect_uboot(paths: &ReportPaths) -> UBootSection {
    if let Some(dir) = &paths.boot_dir_override {
        return read_uboot_from_dir(dir, "GIZLETBOOT/uboot.log (override)");
    }
    #[cfg(all(target_os = "linux", unix))]
    if paths.run_commands && should_mount_bootfs() {
        if let Ok(guard) = BootfsMountGuard::mount("ro") {
            return read_uboot_from_dir(guard.path(), "GIZLETBOOT/uboot.log");
        }
    }
    UBootSection {
        source: "unavailable".into(),
        ..Default::default()
    }
}

fn is_sensitive_boot_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || matches!(
            lower.as_str(),
            "setup.ini" | "authorized_keys" | "image" | "boot.scr"
        )
        || lower.ends_with(".key")
        || lower.ends_with(".pem")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
}

fn read_uboot_from_dir(dir: &Path, source_label: &str) -> UBootSection {
    let mut sec = UBootSection {
        source: source_label.into(),
        ..Default::default()
    };

    if let Ok(entries) = fs::read_dir(dir) {
        let mut files = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if lower == "diag-safe" {
                sec.active_overrides.push(name.clone());
            }
            if is_sensitive_boot_file(&name) {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(e.path()) {
                if meta.file_type().is_file() {
                    files.push(format!("{name} ({} B)", meta.len()));
                }
            }
        }
        let dtbs_dir = dir.join("dtbs");
        if let Ok(dtbs_entries) = fs::read_dir(&dtbs_dir) {
            for e in dtbs_entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = fs::symlink_metadata(e.path()) {
                    if meta.file_type().is_file() {
                        files.push(format!("dtbs/{name} ({} B)", meta.len()));
                    }
                }
            }
        }
        if let Some(sel_raw) = read_bounded(&dtbs_dir.join("selection.txt"), 512) {
            let trimmed = sel_raw.trim_start_matches('\u{feff}');
            if let Some(line) = trimmed
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
            {
                if !line.eq_ignore_ascii_case("auto") {
                    sec.active_overrides.push(format!("dtbs/selection.txt={line}"));
                }
            }
        }
        files.sort();
        sec.active_overrides.sort();
        sec.boot_files = files;
    }

    let uboot_path = dir.join("uboot.log");
    if let Some(raw) = read_bounded(&uboot_path, MAX_UBOOT_LOG_BYTES) {
        let redacted = redact_text(&raw);
        parse_uboot_fields(&redacted, &mut sec);
        sec.raw = Some(redacted);
    } else {
        sec.source = format!("{source_label} (missing)");
    }

    sec
}

fn parse_uboot_fields(text: &str, sec: &mut UBootSection) {
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_section = true;
            continue;
        }
        if in_section {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let v = v.trim().to_string();
        if v.is_empty() {
            continue;
        }
        match k.trim() {
            "hwrev" => sec.hwrev = Some(v),
            "dtb_name" => sec.dtb_name = Some(v),
            "gizlet_select_mode" => sec.gizlet_select_mode = Some(v),
            "gizlet_select_file" => sec.gizlet_select_file = Some(v),
            "gizlet_selection" => sec.gizlet_selection = Some(v),
            "gizlet_dtb" => sec.gizlet_dtb = Some(v),
            "gizlet_stage" => sec.gizlet_stage = Some(v),
            "gizlet_emmc" => sec.gizlet_emmc = Some(v),
            "gizlet_emmc_size" => sec.gizlet_emmc_size = Some(v),
            "gizlet_lcd_rst" => sec.gizlet_lcd_rst = Some(v),
            "gizlet_diag" => sec.gizlet_diag = Some(v),
            _ => {}
        }
    }
}

fn collect_sleep(paths: &ReportPaths, dmesg_lines: &[String]) -> SleepSection {
    // Intentionally do NOT read `/sys/power/wakeup_count`: the kernel blocks
    // reads of that file while any wakeup event is in progress, which would hang
    // diagnostics whenever a driver holds a wakeup source active. Non-blocking
    // per-source counters come from `/sys/class/wakeup/*` and debugfs below.
    let mut sec = SleepSection {
        power_states: read_optional_trimmed(&paths.power_dir.join("state")),
        mem_sleep: read_optional_trimmed(&paths.power_dir.join("mem_sleep")),
        power_config: read_optional_trimmed(&paths.power_config).map(|s| redact_text(&s)),
        ..Default::default()
    };

    // /sys/power/suspend_stats/*
    let stats_dir = paths.power_dir.join("suspend_stats");
    for entry in sorted_dir_entries(&stats_dir) {
        if !entry.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(val) = read_optional_trimmed(&entry) {
            sec.suspend_stats.insert(name.to_string(), redact_text(&val));
        }
    }

    // /sys/class/wakeup/wakeup*
    let mut wakeup_devices = Vec::new();
    for entry in sorted_dir_entries(&paths.wakeup_class_dir) {
        let Some(id) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !id.starts_with("wakeup") {
            continue;
        }
        let name = read_optional_trimmed(&entry.join("name")).unwrap_or_else(|| id.to_string());
        let device = fs::read_link(entry.join("device"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        let u64_field = |f: &str| {
            read_optional_trimmed(&entry.join(f))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        wakeup_devices.push(WakeupDeviceInfo {
            id: id.to_string(),
            name: redact_text(&name),
            device: device.map(|d| redact_text(&d)),
            active_count: u64_field("active_count"),
            event_count: u64_field("event_count"),
            wakeup_count: u64_field("wakeup_count"),
            expire_count: u64_field("expire_count"),
            active_time_ms: u64_field("active_time_ms"),
            total_time_ms: u64_field("total_time_ms"),
            max_time_ms: u64_field("max_time_ms"),
            prevent_suspend_time_ms: u64_field("prevent_suspend_time_ms"),
        });
    }
    sec.active_wakeup_sources = wakeup_devices.iter().filter(|w| w.active_time_ms > 0).count();
    sec.total_wakeup_events = wakeup_devices.iter().map(|w| w.event_count).sum();
    sec.total_wakeup_aborts = wakeup_devices.iter().map(|w| w.wakeup_count).sum();

    wakeup_devices.sort_by(|a, b| {
        (
            b.wakeup_count,
            b.prevent_suspend_time_ms,
            b.event_count,
            b.active_count,
            b.total_time_ms,
        )
            .cmp(&(
                a.wakeup_count,
                a.prevent_suspend_time_ms,
                a.event_count,
                a.active_count,
                a.total_time_ms,
            ))
            .then_with(|| a.name.cmp(&b.name))
    });
    // Keep all active/eventful sources plus up to 24 total so the report stays focused.
    let mut kept = Vec::new();
    for w in wakeup_devices {
        if w.wakeup_count > 0
            || w.event_count > 0
            || w.active_count > 0
            || w.prevent_suspend_time_ms > 0
            || kept.len() < 16
        {
            kept.push(w);
        }
        if kept.len() >= 64 {
            break;
        }
    }
    sec.wakeup_devices = kept;

    // Enabled power/wakeup attributes on major buses.
    for bus in ["platform", "i2c", "usb", "mmc", "sdio"] {
        let dev_dir = paths.bus_dir.join(bus).join("devices");
        for dev in sorted_dir_entries(&dev_dir) {
            if read_optional_trimmed(&dev.join("power/wakeup")).as_deref() == Some("enabled") {
                if let Some(name) = dev.file_name().and_then(|n| n.to_str()) {
                    sec.enabled_wake_attrs.push(format!("{bus}/{}", redact_text(name)));
                }
            }
        }
    }

    // /sys/kernel/debug/wakeup_sources (header + non-zero rows).
    if let Some(raw) = read_bounded(&paths.debug_dir.join("wakeup_sources"), 128 * 1024) {
        let mut lines = raw.lines();
        if let Some(header) = lines.next() {
            sec.debugfs_wakeup_sources.push(header.trim().to_string());
            for line in lines {
                let cols: Vec<&str> = line.split_whitespace().collect();
                // Columns: name active_count event_count wakeup_count expire_count active_since total_time max_time last_change prevent_suspend_time
                let interesting = cols.get(1..=5).is_some_and(|s| s.iter().any(|v| *v != "0"))
                    || cols.get(9).is_some_and(|v| *v != "0");
                if interesting {
                    sec.debugfs_wakeup_sources.push(redact_text(line.trim()));
                    if sec.debugfs_wakeup_sources.len() >= 120 {
                        break;
                    }
                }
            }
        }
    }

    // gizlet-power service state & journal.
    if paths.run_commands {
        sec.power_service_state = run_command_bounded("systemctl", &["is-active", "gizlet-power"], 256)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    let power_journal_raw = match &paths.power_journal_override {
        Some(text) => Some(text.clone()),
        None if paths.run_commands => run_command_bounded(
            "journalctl",
            &["-b", "-u", "gizlet-power", "--no-pager", "-o", "short-monotonic", "-n", "60"],
            64 * 1024,
        ),
        None => None,
    };
    if let Some(text) = power_journal_raw {
        sec.power_journal = redact_text(&text)
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect();
    }

    // Filter PM / suspend / wakeup / DSI / MMC / USB / Wi-Fi lines from dmesg.
    let pm_matches: Vec<String> = dmesg_lines
        .iter()
        .filter(|line| is_diag_dmesg_line(line))
        .cloned()
        .collect();
    let pm_start = pm_matches.len().saturating_sub(200);
    sec.pm_dmesg = pm_matches[pm_start..].to_vec();

    // /proc/interrupts (header + lines with non-zero counts, capped).
    if let Some(raw) = read_bounded(&paths.proc_interrupts, 64 * 1024) {
        let mut lines = raw.lines();
        if let Some(header) = lines.next() {
            sec.interrupts.push(header.trim_end().to_string());
            for line in lines {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let has_nonzero = trimmed
                    .split_whitespace()
                    .skip(1)
                    .take(4)
                    .any(|tok| tok.parse::<u64>().is_ok_and(|n| n > 0));
                if has_nonzero || trimmed.contains("mmc") || trimmed.contains("rk8") || trimmed.contains("gpio") {
                    sec.interrupts.push(trimmed.to_string());
                    if sec.interrupts.len() >= 100 {
                        break;
                    }
                }
            }
        }
    }

    sec
}

fn is_diag_dmesg_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "pm: ",
        "suspend",
        "resume",
        "wakeup",
        "wake ",
        "ebusy",
        "abort",
        "display id",
        "panel-generic-dsi",
        "dw-mipi-dsi",
        "dphy",
        "mmc",
        "sdio",
        "rk8",
        "regulator",
        "cpufreq",
        "usb ",
        "dwc2",
        "ehci",
        "ohci",
        "wlan",
        "wifi",
        "rtl",
        "rtw",
        "aic88",
        "brcm",
        "esp32",
        "bluetooth",
    ];
    NEEDLES.iter().any(|n| lower.contains(n))
}

fn collect_compute(paths: &ReportPaths) -> ComputeSection {
    let mut cpufreq = Vec::new();
    for entry in sorted_dir_entries(&paths.cpufreq_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("policy") {
            continue;
        }
        let mhz = |f: &str| {
            read_optional_trimmed(&entry.join(f))
                .and_then(|s| s.parse::<u64>().ok())
                .map(|khz| (khz / 1000) as u32)
        };
        let available_mhz = read_optional_trimmed(&entry.join("scaling_available_frequencies"))
            .map(|s| {
                s.split_whitespace()
                    .filter_map(|t| t.parse::<u64>().ok().map(|khz| (khz / 1000) as u32))
                    .collect()
            })
            .unwrap_or_default();
        cpufreq.push(CpuPolicyInfo {
            policy: name.to_string(),
            cur_mhz: mhz("scaling_cur_freq"),
            min_mhz: mhz("scaling_min_freq"),
            max_mhz: mhz("scaling_max_freq"),
            governor: read_optional_trimmed(&entry.join("scaling_governor")),
            available_mhz,
        });
    }

    let mut devfreq = Vec::new();
    for entry in sorted_dir_entries(&paths.devfreq_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let mhz = |f: &str| {
            read_optional_trimmed(&entry.join(f))
                .and_then(|s| s.parse::<u64>().ok())
                .map(|hz| (hz / 1_000_000) as u32)
        };
        let available_mhz = read_optional_trimmed(&entry.join("available_frequencies"))
            .map(|s| {
                s.split_whitespace()
                    .filter_map(|t| t.parse::<u64>().ok().map(|hz| (hz / 1_000_000) as u32))
                    .collect()
            })
            .unwrap_or_default();
        devfreq.push(DevfreqInfo {
            name: name.to_string(),
            cur_mhz: mhz("cur_freq"),
            min_mhz: mhz("min_freq"),
            max_mhz: mhz("max_freq"),
            governor: read_optional_trimmed(&entry.join("governor")),
            available_mhz,
        });
    }

    let thermals = read_thermal_zones(&paths.thermal_dir)
        .into_iter()
        .map(|ThermalZoneInfo { name, temp_c }| ThermalInfo { name, temp_c })
        .collect();

    let mut iio_adc = Vec::new();
    for entry in sorted_dir_entries(&paths.iio_dir) {
        let Some(fname) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.starts_with("iio:device") {
            continue;
        }
        let name = read_optional_trimmed(&entry.join("name")).unwrap_or_else(|| fname.to_string());
        let scale = read_optional_trimmed(&entry.join("in_voltage_scale"));
        let mut channels = BTreeMap::new();
        for ch in sorted_dir_entries(&entry) {
            let Some(ch_name) = ch.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if ch_name.starts_with("in_voltage") && ch_name.ends_with("_raw") {
                if let Some(val) = read_optional_trimmed(&ch) {
                    channels.insert(ch_name.to_string(), val);
                }
            }
        }
        if !channels.is_empty() {
            iio_adc.push(AdcDeviceInfo {
                name,
                scale,
                channels,
            });
        }
    }

    ComputeSection {
        cpufreq,
        devfreq,
        thermals,
        iio_adc,
    }
}

fn collect_display(paths: &ReportPaths, dmesg_lines: &[String]) -> DisplaySection {
    let dsi_probe = dmesg_lines
        .iter()
        .filter(|line| {
            let l = line.to_ascii_lowercase();
            l.contains("display id") || l.contains("panel-generic-dsi") || l.contains("dw-mipi-dsi")
        })
        .take(20)
        .cloned()
        .collect();

    let mut drm_connectors = Vec::new();
    for entry in sorted_dir_entries(&paths.drm_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("card") || !name.contains('-') {
            continue;
        }
        let modes = fs::read_to_string(entry.join("modes"))
            .ok()
            .map(|s| {
                s.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(8)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        drm_connectors.push(DrmConnectorInfo {
            name: name.to_string(),
            status: read_optional_trimmed(&entry.join("status")),
            enabled: read_optional_trimmed(&entry.join("enabled")),
            dpms: read_optional_trimmed(&entry.join("dpms")),
            modes,
        });
    }

    let mut backlights = Vec::new();
    for entry in sorted_dir_entries(&paths.backlight_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !entry.join("brightness").exists() {
            continue;
        }
        backlights.push(BacklightInfo {
            name: name.to_string(),
            brightness: read_optional_trimmed(&entry.join("brightness")),
            actual_brightness: read_optional_trimmed(&entry.join("actual_brightness")),
            max_brightness: read_optional_trimmed(&entry.join("max_brightness")),
            bl_power: read_optional_trimmed(&entry.join("bl_power")),
        });
    }

    DisplaySection {
        dsi_probe,
        drm_connectors,
        backlights,
    }
}

fn collect_power(paths: &ReportPaths) -> PowerSection {
    let mut supplies = Vec::new();
    for entry in sorted_dir_entries(&paths.power_supply_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let num = |f: &str| read_optional_trimmed(&entry.join(f)).and_then(|s| s.parse::<i64>().ok());
        let first_num = |fs: &[&str]| fs.iter().find_map(|f| num(f));
        supplies.push(PowerSupplyInfo {
            name: name.to_string(),
            supply_type: read_optional_trimmed(&entry.join("type")),
            scope: read_optional_trimmed(&entry.join("scope")),
            status: read_optional_trimmed(&entry.join("status")),
            online: read_optional_trimmed(&entry.join("online")),
            present: read_optional_trimmed(&entry.join("present")),
            capacity_pct: read_optional_trimmed(&entry.join("capacity")),
            capacity_level: read_optional_trimmed(&entry.join("capacity_level")),
            voltage_mv: first_num(&["voltage_now", "voltage_avg", "voltage_ocv"]).map(|v| v / 1000),
            current_ma: first_num(&["current_now", "current_avg"]).map(|v| v / 1000),
            power_mw: first_num(&["power_now", "power_avg"]).map(|v| v / 1000),
            charge_full_mah: num("charge_full").map(|v| v / 1000),
            charge_full_design_mah: num("charge_full_design").map(|v| v / 1000),
            charge_now_mah: num("charge_now").map(|v| v / 1000),
        });
    }

    let mut i2c_devices = Vec::new();
    for entry in sorted_dir_entries(&paths.i2c_devices_dir) {
        let Some(addr) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !addr.contains('-') || addr.starts_with("i2c-") {
            continue;
        }
        let Some(name) = read_optional_trimmed(&entry.join("name")) else {
            continue;
        };
        let driver = fs::read_link(entry.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        i2c_devices.push(I2cDeviceInfo {
            addr: addr.to_string(),
            name,
            driver,
        });
    }

    // Read RK817/RK809 PMIC chip ID and key codec/PMIC registers from regmap if available.
    let mut pmic_id = None;
    let mut pmic_registers = Vec::new();
    let regmap_candidates = [
        paths.debug_dir.join("regmap/0-0020/registers"),
        paths.debug_dir.join("regmap/0-0020-rk808/registers"),
    ];
    if let Some(raw) = regmap_candidates
        .iter()
        .find_map(|p| read_bounded(p, 64 * 1024))
    {
        let mut hi = None;
        let mut lo = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            let Some((reg_s, val_s)) = trimmed.split_once(':') else {
                continue;
            };
            let Ok(reg) = u32::from_str_radix(reg_s.trim().trim_start_matches("0x"), 16) else {
                continue;
            };
            let val = val_s.trim();
            if reg == 0xed {
                hi = Some(val.to_string());
            } else if reg == 0xee {
                lo = Some(val.to_string());
            }
            if (0x12..=0x4f).contains(&reg) || (0xed..=0xf6).contains(&reg) {
                pmic_registers.push(format!("{reg:02x}: {val}"));
            }
        }
        if let (Some(h), Some(l)) = (hi, lo) {
            pmic_id = Some(format!("{h}{l}"));
        }
    }

    let mut regulators = Vec::new();
    for entry in sorted_dir_entries(&paths.regulator_dir) {
        let Some(fname) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.starts_with("regulator.") {
            continue;
        }
        let name = read_optional_trimmed(&entry.join("name")).unwrap_or_else(|| fname.to_string());
        regulators.push(RegulatorEntry {
            name,
            state: read_optional_trimmed(&entry.join("state")),
            microvolts: read_optional_trimmed(&entry.join("microvolts")),
            num_users: read_optional_trimmed(&entry.join("num_users")),
        });
    }

    let regulator_summary = read_bounded(&paths.debug_dir.join("regulator/regulator_summary"), 64 * 1024)
        .map(|s| {
            s.lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .take(120)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    PowerSection {
        supplies,
        i2c_devices,
        pmic_id,
        pmic_registers,
        regulators,
        regulator_summary,
    }
}

fn collect_storage(paths: &ReportPaths) -> StorageSection {
    let mut blocks = Vec::new();
    for entry in sorted_dir_entries(&paths.block_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !(name.starts_with("mmcblk") || name.starts_with("sd") || name.starts_with("nvme")) {
            continue;
        }
        let size_mib = read_optional_trimmed(&entry.join("size"))
            .and_then(|s| s.parse::<u64>().ok())
            .map(|sectors| sectors / 2048);
        let dev = entry.join("device");
        blocks.push(BlockDeviceInfo {
            name: name.to_string(),
            size_mib,
            dev_type: read_optional_trimmed(&dev.join("type")),
            hw_name: read_optional_trimmed(&dev.join("name")),
            manfid: read_optional_trimmed(&dev.join("manfid")),
            oemid: read_optional_trimmed(&dev.join("oemid")),
        });
    }

    let mut mmc_ios = Vec::new();
    for entry in sorted_dir_entries(&paths.debug_dir) {
        let Some(host) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !host.starts_with("mmc") {
            continue;
        }
        if let Some(raw) = read_bounded(&entry.join("ios"), 4096) {
            let mut parts = Vec::new();
            for line in raw.lines() {
                let l = line.trim();
                if l.starts_with("clock:")
                    || l.starts_with("actual clock:")
                    || l.starts_with("vdd:")
                    || l.starts_with("bus width:")
                    || l.starts_with("timing spec:")
                    || l.starts_with("signal voltage:")
                {
                    parts.push(l.replace('\t', " "));
                }
            }
            if !parts.is_empty() {
                mmc_ios.push(MmcIosInfo {
                    host: host.to_string(),
                    summary: parts.join(", "),
                });
            }
        }
    }

    let mut sdio_devices = Vec::new();
    for entry in sorted_dir_entries(&paths.sdio_devices_dir) {
        let Some(id) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let driver = fs::read_link(entry.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        sdio_devices.push(SdioDeviceInfo {
            id: id.to_string(),
            vendor: read_optional_trimmed(&entry.join("vendor")),
            device: read_optional_trimmed(&entry.join("device")),
            class: read_optional_trimmed(&entry.join("class")),
            driver,
        });
    }

    let mounts = fs::read_to_string(&paths.proc_mounts)
        .ok()
        .map(|s| {
            s.lines()
                .filter_map(|line| {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    let mp = *cols.get(1)?;
                    if mp == "/"
                        || mp == "/data"
                        || mp == "/home"
                        || mp.starts_with("/media/")
                        || mp.starts_with("/boot")
                        || mp.starts_with("/run/gizlet")
                    {
                        Some(format!("{} {} {}", cols[0], mp, cols.get(2).copied().unwrap_or("")))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    StorageSection {
        blocks,
        mmc_ios,
        sdio_devices,
        mounts,
    }
}

fn collect_connectivity(paths: &ReportPaths) -> ConnectivitySection {
    let route_paths = UsbRoutePaths {
        compatible: paths.compatible.clone(),
        model: paths.model.clone(),
        debug_gpio: paths.debug_dir.join("gpio"),
        regulator_class: paths.regulator_dir.clone(),
        regulator_summary: paths.debug_dir.join("regulator/regulator_summary"),
        usb_devices: paths.usb_devices_dir.clone(),
        iwd_active_override: if paths.run_commands { None } else { Some(false) },
        ..UsbRoutePaths::default()
    };
    let route = usb_route::probe_with(&route_paths);
    let usb_route_summary = format!(
        "{:?} (board={}, vbus_on={:?}, wifi_forced={:?})",
        route.route_target,
        route.board.short_name(),
        route.vbus.enabled,
        route.internal_wifi_forced
    );

    let mut usb_devices = Vec::new();
    for entry in sorted_dir_entries(&paths.usb_devices_dir) {
        let Some(bus_path) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if bus_path.contains(':') {
            continue;
        }
        let (Some(vid), Some(pid)) = (
            read_optional_trimmed(&entry.join("idVendor")),
            read_optional_trimmed(&entry.join("idProduct")),
        ) else {
            continue;
        };
        let mut drivers = Vec::new();
        let prefix = format!("{bus_path}:");
        for iface in sorted_dir_entries(&entry) {
            let Some(iname) = iface.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !iname.starts_with(&prefix) {
                continue;
            }
            if let Ok(target) = fs::read_link(iface.join("driver")) {
                if let Some(drv) = target.file_name().and_then(|n| n.to_str()) {
                    if !drivers.iter().any(|d| d == drv) {
                        drivers.push(drv.to_string());
                    }
                }
            }
        }
        usb_devices.push(UsbDeviceDiag {
            bus_path: bus_path.to_string(),
            vid_pid: format!("{vid}:{pid}"),
            speed: read_optional_trimmed(&entry.join("speed")),
            device_class: read_optional_trimmed(&entry.join("bDeviceClass")),
            manufacturer: read_optional_trimmed(&entry.join("manufacturer")).map(|s| redact_text(&s)),
            product: read_optional_trimmed(&entry.join("product")).map(|s| redact_text(&s)),
            drivers,
            power_wakeup: read_optional_trimmed(&entry.join("power/wakeup")),
            power_control: read_optional_trimmed(&entry.join("power/control")),
            runtime_status: read_optional_trimmed(&entry.join("power/runtime_status")),
        });
    }

    let mut net_interfaces = Vec::new();
    for entry in sorted_dir_entries(&paths.net_dir) {
        let Some(raw_name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if raw_name == "lo" {
            continue;
        }
        let kind = if entry.join("wireless").is_dir() || entry.join("phy80211").is_dir() {
            "wifi"
        } else if raw_name.starts_with("usb") || raw_name.starts_with("enx") {
            "usb-net"
        } else {
            "net"
        };
        let driver = fs::read_link(entry.join("device/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        net_interfaces.push(NetInterfaceDiag {
            name: redact_net_ifname(raw_name),
            kind: kind.to_string(),
            driver,
            operstate: read_optional_trimmed(&entry.join("operstate")),
            carrier: read_optional_trimmed(&entry.join("carrier")),
            modalias: read_optional_trimmed(&entry.join("device/modalias")),
        });
    }

    let mut rfkill = Vec::new();
    for entry in sorted_dir_entries(&paths.rfkill_dir) {
        let Some(fname) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.starts_with("rfkill") {
            continue;
        }
        rfkill.push(RfkillDiag {
            name: read_optional_trimmed(&entry.join("name")).unwrap_or_else(|| fname.to_string()),
            rfkill_type: read_optional_trimmed(&entry.join("type")),
            soft: read_optional_trimmed(&entry.join("soft")),
            hard: read_optional_trimmed(&entry.join("hard")),
        });
    }

    let mut bluetooth = Vec::new();
    for entry in sorted_dir_entries(&paths.bluetooth_dir) {
        let Some(fname) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.starts_with("hci") {
            continue;
        }
        let htype = read_optional_trimmed(&entry.join("type")).unwrap_or_default();
        if htype.is_empty() {
            bluetooth.push(fname.to_string());
        } else {
            bluetooth.push(format!("{fname}:{htype}"));
        }
    }

    let mut services = BTreeMap::new();
    let mut failed_units = Vec::new();
    if paths.run_commands {
        for svc in [
            "gizlet-power.service",
            "iwd.service",
            "bluetooth.service",
            "systemd-networkd.service",
            "gizlet-remote.service",
            "gizlet-audio-jack.service",
        ] {
            if let Some(st) = run_command_bounded("systemctl", &["is-active", svc], 256) {
                let trimmed = st.trim();
                if !trimmed.is_empty() {
                    services.insert(svc.to_string(), trimmed.to_string());
                }
            }
        }
        if let Some(raw) =
            run_command_bounded("systemctl", &["--failed", "--no-legend", "--plain"], 16 * 1024)
        {
            for line in raw.lines() {
                if let Some(unit) = line.split_whitespace().next() {
                    if !unit.is_empty() {
                        failed_units.push(unit.to_string());
                    }
                }
            }
        }
    }

    ConnectivitySection {
        usb_route_summary,
        usb_devices,
        net_interfaces,
        rfkill,
        bluetooth,
        services,
        failed_units,
    }
}

fn collect_peripherals(paths: &ReportPaths) -> PeripheralsSection {
    let mut audio_cards = Vec::new();
    let mut first_card_idx = None;
    for entry in sorted_dir_entries(&paths.proc_asound) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(idx) = name.strip_prefix("card") else {
            continue;
        };
        if idx.is_empty() || !idx.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Some(cid) = read_optional_trimmed(&entry.join("id")) {
            audio_cards.push(format!("{name}: {cid}"));
            if first_card_idx.is_none() {
                first_card_idx = Some(idx.to_string());
            }
        }
    }
    if let Some(pcm) = read_bounded(&paths.proc_asound.join("pcm"), 8192) {
        for line in pcm.lines().map(str::trim).filter(|l| !l.is_empty()).take(16) {
            audio_cards.push(format!("pcm: {line}"));
        }
    }

    let mut audio_mixer = Vec::new();
    if paths.run_commands {
        if let Some(card) = first_card_idx {
            if let Some(raw) = run_command_bounded("amixer", &["-c", &card, "scontents"], 32 * 1024) {
                audio_mixer = summarize_amixer(&raw);
            }
        }
    }

    let input_devices = read_bounded(&paths.proc_input_devices, 64 * 1024)
        .map(|s| parse_input_devices(&s))
        .unwrap_or_default();

    let leds = list_leds_from(&paths.leds_dir)
        .unwrap_or_default()
        .into_iter()
        .map(|LedInfo { name, brightness, max_brightness, active_trigger, .. }| LedDiag {
            name,
            brightness,
            max_brightness,
            trigger: active_trigger,
        })
        .collect();

    let gpio_path = if paths.debug_dir == Path::new("/sys/kernel/debug") {
        PathBuf::from(DEBUG_GPIO_PATH)
    } else {
        paths.debug_dir.join("gpio")
    };
    let gpio_debug = read_bounded(&gpio_path, 64 * 1024)
        .map(|s| {
            s.lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .take(200)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    PeripheralsSection {
        audio_cards,
        audio_mixer,
        input_devices,
        leds,
        gpio_debug,
    }
}

fn summarize_amixer(raw: &str) -> Vec<String> {
    const KEEP: &[&str] = &[
        "Playback Mux",
        "Playback Path",
        "Internal Speakers",
        "Speaker",
        "Master",
        "DAC",
    ];
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let mut got = false;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Simple mixer control '") {
            let name = rest.split('\'').next().unwrap_or("");
            current = if KEEP.contains(&name) {
                Some(name.to_string())
            } else {
                None
            };
            got = false;
            continue;
        }
        if got {
            continue;
        }
        let Some(ctrl) = current.as_deref() else {
            continue;
        };
        if let Some(rest) = line.split("Item0: '").nth(1) {
            let val = rest.split('\'').next().unwrap_or("");
            out.push(format!("{ctrl}={val}"));
            got = true;
        } else if let Some(pct_start) = line.find('[') {
            if let Some(pct_end) = line[pct_start..].find("%]") {
                let pct = &line[pct_start + 1..pct_start + pct_end + 1];
                let off = if line.contains("[off]") { "(off)" } else { "" };
                out.push(format!("{ctrl}={pct}{off}"));
                got = true;
            } else if line.contains("Playback [on]") {
                out.push(format!("{ctrl}=on"));
                got = true;
            } else if line.contains("Playback [off]") {
                out.push(format!("{ctrl}=off"));
                got = true;
            }
        }
    }
    out
}

fn parse_input_devices(raw: &str) -> Vec<InputDeviceDiag> {
    let mut out = Vec::new();
    let mut name: Option<String> = None;
    let mut bus_id: Option<String> = None;
    let mut handlers: Option<String> = None;
    for line in raw.lines().chain(std::iter::once("")) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some(n) = name.take() {
                out.push(InputDeviceDiag {
                    name: n,
                    bus_id: bus_id.take(),
                    handlers: handlers.take(),
                });
            }
            bus_id = None;
            handlers = None;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("I: ") {
            bus_id = Some(rest.to_string());
        } else if let Some(rest) = trimmed.strip_prefix("N: Name=") {
            name = Some(rest.trim_matches('"').to_string());
        } else if let Some(rest) = trimmed.strip_prefix("H: Handlers=") {
            handlers = Some(rest.trim().to_string());
        }
    }
    out
}

fn redact_net_ifname(name: &str) -> String {
    if (name.starts_with("wlx") || name.starts_with("enx"))
        && name.len() == 15
        && name[3..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        format!("{}[REDACTED]", &name[..3])
    } else {
        name.to_string()
    }
}

/// Redacts Wi-Fi passphrases, SSIDs, passwords, tokens, MAC addresses,
/// MAC-derived interface names (`wlx`/`enx`), and IPv4 addresses.
pub fn redact_text(input: &str) -> String {
    input
        .split('\n')
        .map(redact_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn redact_line(line: &str) -> String {
    let mut s = line.to_string();
    for flag in ["--passphrase", "--password", "ssh-password"] {
        s = redact_after_ci(&s, flag, " [REDACTED]");
    }
    for prefix in ["wpa_passphrase ", "Connected network: ", "Connected network : "] {
        s = redact_after_ci(&s, prefix, "[REDACTED]");
    }
    for key in [
        "passphrase=",
        "password=",
        "passwd=",
        "psk=",
        "wifi_pass=",
        "secret=",
        "token=",
        "ssid=",
        "essid=",
        "network_name=",
    ] {
        s = redact_kv_ci(&s, key);
    }
    s = redact_mac_ifnames(&s);
    s = redact_mac_addresses(&s);
    s = redact_ipv4_addresses(&s);
    s
}

fn redact_after_ci(line: &str, needle: &str, replacement: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let Some(pos) = lower.find(&needle_lower) else {
        return line.to_string();
    };
    let end = pos + needle.len();
    format!("{}{}", &line[..end], replacement)
}

fn redact_kv_ci(line: &str, key_eq: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let key_lower = key_eq.to_ascii_lowercase();
    while let Some(pos) = rest.to_ascii_lowercase().find(&key_lower) {
        let boundary_ok =
            pos == 0 || !(rest.as_bytes()[pos - 1].is_ascii_alphanumeric() || rest.as_bytes()[pos - 1] == b'_');
        let after_key = pos + key_eq.len();
        if !boundary_ok {
            out.push_str(&rest[..after_key]);
            rest = &rest[after_key..];
            continue;
        }
        out.push_str(&rest[..after_key]);
        let tail = &rest[after_key..];
        let bytes = tail.as_bytes();
        if let Some(&quote) = bytes.first().filter(|&&b| b == b'"' || b == b'\'') {
            // Quoted value (e.g. ssid="My Home WiFi", password="one two three"):
            // scan through the matching unescaped closing quote (or end of line).
            let mut i = 1;
            let mut escaped = false;
            while i < bytes.len() {
                let b = bytes[i];
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(quote as char);
            out.push_str("[REDACTED]");
            if i <= bytes.len() && bytes.get(i.saturating_sub(1)) == Some(&quote) && i > 1 {
                out.push(quote as char);
            }
            rest = &tail[i..];
        } else {
            // Unquoted value: conservatively redact through `,` / `;` / `)` / `]`
            // or whitespace followed by the next `key=` token (or end of line),
            // so spaces/punctuation inside SSIDs or passwords are never leaked.
            out.push_str("[REDACTED]");
            let val_end = find_unquoted_secret_end(tail);
            rest = &tail[val_end..];
        }
    }
    out.push_str(rest);
    out
}

fn find_unquoted_secret_end(tail: &str) -> usize {
    let bytes = tail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b')' || b == b']' {
            return i;
        }
        if b == b',' || b == b';' || b.is_ascii_whitespace() {
            let mut j = i + usize::from(b == b',' || b == b';');
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Stop before a subsequent `key=value` pair (or end-of-line punctuation).
            let mut k = j;
            while k < bytes.len()
                && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_' || bytes[k] == b'-')
            {
                k += 1;
            }
            if (k > j && bytes.get(k) == Some(&b'=')) || ((b == b',' || b == b';') && j == bytes.len()) {
                return i;
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    bytes.len()
}

fn redact_mac_ifnames(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary
            && i + 15 <= bytes.len()
            && (&bytes[i..i + 3] == b"wlx" || &bytes[i..i + 3] == b"enx")
            && bytes[i + 3..i + 15].iter().all(|b| b.is_ascii_hexdigit())
            && (i + 15 == bytes.len()
                || !(bytes[i + 15].is_ascii_alphanumeric() || bytes[i + 15] == b'_'))
        {
            out.push_str(&line[i..i + 3]);
            out.push_str("[REDACTED]");
            i += 15;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_mac_addresses(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 17 <= bytes.len() && is_mac_at(bytes, i) {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_hexdigit() || bytes[i - 1] == b':');
            let next_ok =
                i + 17 == bytes.len() || !(bytes[i + 17].is_ascii_hexdigit() || bytes[i + 17] == b':');
            if prev_ok && next_ok {
                out.push_str("[REDACTED_MAC]");
                i += 17;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_mac_at(b: &[u8], i: usize) -> bool {
    let sep = b[i + 2];
    if sep != b':' && sep != b'-' {
        return false;
    }
    for group in 0..6 {
        let g = i + group * 3;
        if !b[g].is_ascii_hexdigit() || !b[g + 1].is_ascii_hexdigit() {
            return false;
        }
        if group < 5 && b[g + 2] != sep {
            return false;
        }
    }
    true
}

fn redact_ipv4_addresses(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.');
        if prev_ok && bytes[i].is_ascii_digit() {
            if let Some(len) = match_ipv4_at(bytes, i) {
                out.push_str("[REDACTED_IP]");
                i += len;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_ipv4_at(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    for oct in 0..4 {
        let num_start = i;
        while i < b.len() && b[i].is_ascii_digit() && i - num_start < 3 {
            i += 1;
        }
        if i == num_start {
            return None;
        }
        let val: u16 = std::str::from_utf8(&b[num_start..i]).ok()?.parse().ok()?;
        if val > 255 {
            return None;
        }
        if oct < 3 {
            if i >= b.len() || b[i] != b'.' {
                return None;
            }
            i += 1;
        }
    }
    // Optional CIDR suffix like /24
    if i < b.len() && b[i] == b'/' {
        let cidr_start = i + 1;
        let mut j = cidr_start;
        while j < b.len() && b[j].is_ascii_digit() && j - cidr_start < 2 {
            j += 1;
        }
        if j > cidr_start {
            if let Ok(prefix) = std::str::from_utf8(&b[cidr_start..j])
                .ok()
                .and_then(|s| s.parse::<u8>().ok())
                .ok_or(())
            {
                if prefix <= 32 {
                    i = j;
                }
            }
        }
    }
    if i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        return None;
    }
    Some(i - start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_macs_and_ips_while_keeping_versions_and_usb_ids() {
        let raw = "\
os_version=Gizlet OS v0.12.10 (Linux 7.1.2)
usb.1-1 id=0bda:0179 prod=802.11n NIC
net wlx112233445566 addr=192.168.1.42/24 mac=aa:bb:cc:dd:ee:ff
iwctl --passphrase supersecret connect HomeWiFi
ssid=MyHomeNet psk=hunter2, ok=1
password=\"one two three\" ssid=\"My Home WiFi\" ok=2
ssid=Coffee Shop 5G psk=pass word! ok=3
";
        let out = redact_text(raw);
        assert!(out.contains("v0.12.10 (Linux 7.1.2)"));
        assert!(out.contains("0bda:0179"));
        assert!(out.contains("wlx[REDACTED]"));
        assert!(out.contains("[REDACTED_IP]"));
        assert!(out.contains("[REDACTED_MAC]"));
        assert!(out.contains("ok=1"));
        assert!(out.contains("ok=2"));
        assert!(out.contains("ok=3"));
        assert!(!out.contains("112233445566"));
        assert!(!out.contains("192.168.1.42"));
        assert!(!out.contains("aa:bb:cc:dd:ee:ff"));
        assert!(!out.contains("supersecret"));
        assert!(!out.contains("MyHomeNet"));
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("one two"));
        assert!(!out.contains("three"));
        assert!(!out.contains("Home WiFi"));
        assert!(!out.contains("Coffee"));
        assert!(!out.contains("Shop"));
        assert!(!out.contains("word!"));
    }

    #[test]
    fn collects_hardware_sleep_and_uboot_from_mock_sysfs_and_saves_snapshot() {
        let dir = std::env::temp_dir().join(format!("gizlet-hw-report-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dt")).unwrap();
        fs::create_dir_all(dir.join("power/suspend_stats")).unwrap();
        fs::create_dir_all(dir.join("wakeup/wakeup0")).unwrap();
        fs::create_dir_all(dir.join("wakeup/wakeup1")).unwrap();
        fs::create_dir_all(dir.join("bus/platform/devices/ff380000.mmc/power")).unwrap();
        fs::create_dir_all(dir.join("cpufreq/policy0")).unwrap();
        fs::create_dir_all(dir.join("iio/iio:device0")).unwrap();
        fs::create_dir_all(dir.join("drm/card0-DSI-1")).unwrap();
        fs::create_dir_all(dir.join("backlight/backlight")).unwrap();
        fs::create_dir_all(dir.join("power_supply/rk817-battery")).unwrap();
        fs::create_dir_all(dir.join("i2c/0-0020")).unwrap();
        fs::create_dir_all(dir.join("block/mmcblk0/device")).unwrap();
        fs::create_dir_all(dir.join("sdio/mmc1:0001:1")).unwrap();
        fs::create_dir_all(dir.join("usb/1-1/power")).unwrap();
        fs::create_dir_all(dir.join("net/wlx001122334455/wireless")).unwrap();
        fs::create_dir_all(dir.join("debug/regmap/0-0020")).unwrap();
        fs::create_dir_all(dir.join("debug/mmc0")).unwrap();
        fs::create_dir_all(dir.join("boot")).unwrap();

        fs::write(dir.join("dt/model"), "Game Console R36S V30\0").unwrap();
        fs::write(dir.join("dt/compatible"), b"gameconsole,r36s-v30\0rockchip,rk3326\0").unwrap();
        fs::write(dir.join("power/state"), "freeze mem\n").unwrap();
        fs::write(dir.join("power/mem_sleep"), "s2idle [deep]\n").unwrap();
        fs::write(dir.join("power/suspend_stats/success"), "0\n").unwrap();
        fs::write(dir.join("power/suspend_stats/fail"), "3\n").unwrap();
        fs::write(dir.join("power/suspend_stats/last_failed_dev"), "ff380000.mmc\n").unwrap();
        fs::write(dir.join("power/suspend_stats/last_failed_errno"), "-16\n").unwrap();
        fs::write(dir.join("power/suspend_stats/last_failed_step"), "suspend\n").unwrap();

        fs::write(dir.join("wakeup/wakeup0/name"), "mmc0\n").unwrap();
        fs::write(dir.join("wakeup/wakeup0/active_count"), "4\n").unwrap();
        fs::write(dir.join("wakeup/wakeup0/event_count"), "4\n").unwrap();
        fs::write(dir.join("wakeup/wakeup0/wakeup_count"), "3\n").unwrap();
        fs::write(dir.join("wakeup/wakeup1/name"), "alarmtimer\n").unwrap();
        fs::write(dir.join("wakeup/wakeup1/wakeup_count"), "0\n").unwrap();
        fs::write(dir.join("bus/platform/devices/ff380000.mmc/power/wakeup"), "enabled\n").unwrap();

        fs::write(dir.join("cpufreq/policy0/scaling_cur_freq"), "816000\n").unwrap();
        fs::write(dir.join("cpufreq/policy0/scaling_available_frequencies"), "600000 816000 1200000\n").unwrap();
        fs::write(dir.join("iio/iio:device0/name"), "ff288000.saradc\n").unwrap();
        fs::write(dir.join("iio/iio:device0/in_voltage0_raw"), "165\n").unwrap();
        fs::write(dir.join("drm/card0-DSI-1/status"), "connected\n").unwrap();
        fs::write(dir.join("drm/card0-DSI-1/modes"), "640x480\n").unwrap();
        fs::write(dir.join("backlight/backlight/brightness"), "128\n").unwrap();
        fs::write(dir.join("backlight/backlight/max_brightness"), "255\n").unwrap();
        fs::write(dir.join("power_supply/rk817-battery/type"), "Battery\n").unwrap();
        fs::write(dir.join("power_supply/rk817-battery/capacity"), "77\n").unwrap();
        fs::write(dir.join("power_supply/rk817-battery/voltage_avg"), "3920000\n").unwrap();
        fs::write(dir.join("i2c/0-0020/name"), "rk817\n").unwrap();
        fs::write(dir.join("debug/regmap/0-0020/registers"), "ed: 81\nee: 75\n").unwrap();
        fs::write(dir.join("debug/mmc0/ios"), "clock:\t50000000 Hz\nvdd:\t21 (3.3 ~ 3.4 V)\n").unwrap();
        fs::write(dir.join("block/mmcblk0/size"), "131072\n").unwrap();
        fs::write(dir.join("block/mmcblk0/device/type"), "SD\n").unwrap();
        fs::write(dir.join("sdio/mmc1:0001:1/vendor"), "0x024c\n").unwrap();
        fs::write(dir.join("sdio/mmc1:0001:1/device"), "0xb822\n").unwrap();
        fs::write(dir.join("usb/1-1/idVendor"), "0bda\n").unwrap();
        fs::write(dir.join("usb/1-1/idProduct"), "0179\n").unwrap();
        fs::write(dir.join("usb/1-1/power/wakeup"), "enabled\n").unwrap();
        fs::write(dir.join("net/wlx001122334455/operstate"), "up\n").unwrap();

        fs::create_dir_all(dir.join("boot/dtbs")).unwrap();
        fs::write(
            dir.join("boot/uboot.log"),
            "# GIZLET UBOOT LOG v2\nhwrev=r33s\ngizlet_select_mode=manual\ngizlet_select_file=r36s-v30.dtb\ngizlet_selection=manual-r36s-v30.dtb\ngizlet_dtb=dtbs/r36s-v30.dtb\ngizlet_diag=adc0=165\n[soc]\nchip=px30\n",
        )
        .unwrap();
        fs::write(dir.join("boot/setup.ini"), "ssid=TopSecret\n").unwrap();
        fs::write(dir.join("boot/dtbs/selection.txt"), "r36s-v30.dtb\n").unwrap();

        let paths = ReportPaths {
            compatible: dir.join("dt/compatible"),
            model: dir.join("dt/model"),
            power_dir: dir.join("power"),
            wakeup_class_dir: dir.join("wakeup"),
            bus_dir: dir.join("bus"),
            cpufreq_dir: dir.join("cpufreq"),
            iio_dir: dir.join("iio"),
            drm_dir: dir.join("drm"),
            backlight_dir: dir.join("backlight"),
            power_supply_dir: dir.join("power_supply"),
            i2c_devices_dir: dir.join("i2c"),
            block_dir: dir.join("block"),
            sdio_devices_dir: dir.join("sdio"),
            usb_devices_dir: dir.join("usb"),
            net_dir: dir.join("net"),
            debug_dir: dir.join("debug"),
            boot_dir_override: Some(dir.join("boot")),
            dmesg_override: Some(
                "[    2.1] panel-generic-dsi: display ID fe 52 02 (04=3)\n[   90.0] PM: suspend entry (deep)\n[   90.2] PM: Device ff380000.mmc failed to suspend: error -16\n"
                    .into(),
            ),
            power_journal_override: Some("gizlet-power: sleep cancelled by a wakeup\n".into()),
            run_commands: false,
            ..ReportPaths::for_prefix(&dir.join("prefix"))
        };

        let report = collect_from(&paths);
        assert_eq!(report.board.detected, "R36S V30");
        assert_eq!(report.uboot.hwrev.as_deref(), Some("r33s"));
        assert_eq!(report.uboot.gizlet_select_mode.as_deref(), Some("manual"));
        assert_eq!(report.uboot.gizlet_select_file.as_deref(), Some("r36s-v30.dtb"));
        assert_eq!(report.uboot.gizlet_dtb.as_deref(), Some("dtbs/r36s-v30.dtb"));
        assert_eq!(report.uboot.active_overrides, vec!["dtbs/selection.txt=r36s-v30.dtb"]);
        assert!(!report.uboot.boot_files.iter().any(|f| f.contains("setup.ini")));
        assert_eq!(report.power.pmic_id.as_deref(), Some("8175"));
        assert_eq!(report.sleep.wakeup_devices[0].name, "mmc0");
        assert_eq!(report.sleep.wakeup_devices[0].wakeup_count, 3);
        assert_eq!(report.sleep.total_wakeup_events, 4);
        assert_eq!(report.sleep.total_wakeup_aborts, 3);
        assert_eq!(report.connectivity.net_interfaces[0].name, "wlx[REDACTED]");
        assert_eq!(report.storage.sdio_devices[0].vendor.as_deref(), Some("0x024c"));

        let text = report.render_text();
        assert!(text.contains("last_failed_dev=ff380000.mmc"));
        assert!(text.contains("sleep cancelled by a wakeup"));
        assert!(text.contains("display ID fe 52 02"));
        assert!(text.contains("gizlet_dtb=dtbs/r36s-v30.dtb"));
        assert!(!text.contains("001122334455"));

        let saved = save_snapshot(&report, &dir.join("prefix"), Some(&dir.join("boot"))).unwrap();
        assert!(saved.data_path.is_file());
        assert!(saved.boot_path.is_some());
        let boot_diag = dir.join("boot/diagnostics");
        let created: Vec<_> = fs::read_dir(&boot_diag).unwrap().flatten().collect();
        assert_eq!(created.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
