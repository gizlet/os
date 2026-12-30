//! Privileged hardware diagnostic backends and probe utilities.
//!
//! Covers ALSA/RK817/GPIO audio diagnostics, `/sys/class/leds/*` inspection and
//! restoration, and R36 USB OTG / Wi-Fi routing & VBUS regulator probes.
//! Kept free of `rayui` / graphics dependencies so tests and CLI helpers run headless.

gizlet_base::same_target!();

pub mod audio;
pub mod compatibility;
pub mod leds;
pub mod report;
pub mod usb_route;
pub mod video;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default Device Tree compatible node path.
pub const DT_COMPATIBLE_PATH: &str = "/proc/device-tree/compatible";
/// Default Device Tree model path.
pub const DT_MODEL_PATH: &str = "/proc/device-tree/model";
/// Default debugfs GPIO table path.
pub const DEBUG_GPIO_PATH: &str = "/sys/kernel/debug/gpio";

/// Reads a text file and trims surrounding whitespace and trailing NUL bytes.
pub fn read_trimmed(path: &Path) -> io::Result<String> {
    let raw = fs::read_to_string(path)?;
    Ok(raw
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .to_string())
}

/// Best-effort wrapper around [`read_trimmed`].
pub fn read_optional_trimmed(path: &Path) -> Option<String> {
    read_trimmed(path).ok().filter(|s| !s.is_empty())
}

/// Writes a string value to a sysfs/debugfs control file.
pub fn write_sysfs(path: &Path, value: &str) -> io::Result<()> {
    fs::write(path, value)
}

/// Reads NUL-delimited compatible strings from Device Tree (or comma/newline-delimited in tests).
pub fn read_compatible_list(path: &Path) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    text.split('\0')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Identified handheld board family used for hardware-specific diagnostic hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardModel {
    R36Max2,
    R36sV30,
    R36sV12,
    R36sV20,
    G80c,
    K36,
    Eeclone,
    Other(String),
}

impl BoardModel {
    /// Compact identifier suitable for logs and status summaries.
    pub fn short_name(&self) -> &str {
        match self {
            Self::R36Max2 => "R36MAX2",
            Self::R36sV30 => "R36S V30",
            Self::R36sV12 => "R36S V12",
            Self::R36sV20 => "R36S V20",
            Self::G80c => "G80C",
            Self::K36 => "Kinhank K36",
            Self::Eeclone => "EEClone RK3326",
            Self::Other(s) if !s.is_empty() => s.as_str(),
            Self::Other(_) => "Unknown",
        }
    }

    /// True if this board routes internal speaker audio through an external
    /// amplifier gated by `'Internal Speakers'` while keeping `Playback Mux` on `HP`.
    pub fn uses_external_speaker_amp(&self) -> bool {
        matches!(self, Self::R36Max2 | Self::R36sV12)
    }

    /// True if this board is any recognized R36/RK3326 handheld variant.
    pub fn is_r36_family(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

/// Detects the current board model from Linux Device Tree nodes.
pub fn detect_board_model() -> BoardModel {
    detect_board_model_from(Path::new(DT_COMPATIBLE_PATH), Path::new(DT_MODEL_PATH))
}

/// Detects the board model from explicit DT paths (test-friendly).
pub fn detect_board_model_from(compatible_path: &Path, model_path: &Path) -> BoardModel {
    let compatibles = read_compatible_list(compatible_path);
    for compat in &compatibles {
        if compat.starts_with("gameconsole,r36max") {
            return BoardModel::R36Max2;
        }
        if compat == "gameconsole,r36s-v30" {
            return BoardModel::R36sV30;
        }
        if compat == "gameconsole,r36s-v12" {
            return BoardModel::R36sV12;
        }
        if compat == "gameconsole,r36s-v20" {
            return BoardModel::R36sV20;
        }
        if compat == "gameconsole,g80c" {
            return BoardModel::G80c;
        }
        if compat == "kinhank,k36" {
            return BoardModel::K36;
        }
    }
    if compatibles.iter().any(|c| c == "gameconsole,eeclone") {
        return BoardModel::Eeclone;
    }

    if let Some(model) = read_optional_trimmed(model_path) {
        let lower = model.to_ascii_lowercase();
        if lower.contains("r36max2") || lower.contains("r36max-1024") {
            return BoardModel::R36Max2;
        }
        if lower.contains("r36s v30") {
            return BoardModel::R36sV30;
        }
        if lower.contains("r36s v12") {
            return BoardModel::R36sV12;
        }
        if lower.contains("r36s v20") {
            return BoardModel::R36sV20;
        }
        if lower.contains("g80c") {
            return BoardModel::G80c;
        }
        if lower.contains("kinhank k36") {
            return BoardModel::K36;
        }
        return BoardModel::Other(model);
    }

    BoardModel::Other(compatibles.first().cloned().unwrap_or_default())
}

/// Direction of a GPIO line reported by `/sys/kernel/debug/gpio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpioDirection {
    In,
    Out,
    Unknown,
}

impl GpioDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Unknown => "?",
        }
    }
}

/// Parsed GPIO pin entry from `/sys/kernel/debug/gpio`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugGpioPin {
    /// GPIO bank number (e.g. `2` for `gpiochip2` / `gpio2`).
    pub bank: Option<u32>,
    /// Line offset within the bank (`0..31` on Rockchip banks, computed via chip base).
    pub offset: Option<u32>,
    /// Linux global GPIO number (`gpio-<N>`).
    pub global: u32,
    /// Consumer or pin label, if present.
    pub label: String,
    /// Pin direction (`in` or `out`).
    pub direction: GpioDirection,
    /// Logic level (`Some(true)` = `hi`, `Some(false)` = `lo`).
    pub level_high: Option<bool>,
    /// Whether `ACTIVE LOW` flag is reported.
    pub active_low: bool,
    /// Raw trimmed line from debugfs for lossless diagnostics.
    pub raw_line: String,
}

impl DebugGpioPin {
    /// Formatted Rockchip bank/pin coordinate when bank and offset are known, e.g. `GPIO3_PA7`.
    pub fn rk_pin_name(&self) -> Option<String> {
        let bank = self.bank?;
        let offset = self.offset?;
        let port = match offset / 8 {
            0 => 'A',
            1 => 'B',
            2 => 'C',
            3 => 'D',
            _ => return None,
        };
        let pin = offset % 8;
        Some(format!("GPIO{bank}_P{port}{pin}"))
    }
}

#[derive(Debug, Clone, Copy)]
struct GpioChipSpan {
    bank: Option<u32>,
    base: u32,
    end: u32,
}

fn parse_gpiochip_header(line: &str) -> Option<GpioChipSpan> {
    let trimmed = line.trim();
    if !trimmed.starts_with("gpiochip") {
        return None;
    }
    let chip_part = trimmed.split(':').next()?.trim();
    let chip_idx = chip_part
        .strip_prefix("gpiochip")
        .and_then(|s| s.parse::<u32>().ok());

    let gpios_pos = trimmed.find("GPIOs ")?;
    let after_gpios = &trimmed[gpios_pos + "GPIOs ".len()..];
    let range_str = after_gpios.split([',', ' ']).next()?.trim();
    let (start_s, end_s) = range_str.split_once('-')?;
    let base = start_s.parse::<u32>().ok()?;
    let end = end_s.parse::<u32>().ok()?;

    // Prefer an explicit trailing `gpio<N>` label when present (Rockchip DT aliases).
    let label_bank = trimmed
        .split(',')
        .next_back()
        .map(|s| s.trim().trim_end_matches(':'))
        .and_then(|s| s.strip_prefix("gpio"))
        .and_then(|s| s.parse::<u32>().ok());

    Some(GpioChipSpan {
        bank: label_bank.or(chip_idx),
        base,
        end,
    })
}

fn parse_gpio_pin_line(line: &str, current_chip: Option<GpioChipSpan>) -> Option<DebugGpioPin> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("gpio-")?;
    let paren_open = rest.find('(')?;
    let global = rest[..paren_open].trim().parse::<u32>().ok()?;

    let after_open = &rest[paren_open + 1..];
    let paren_close = after_open.find(')')?;
    let label_raw = &after_open[..paren_close];
    let label = if let Some((_, consumer)) = label_raw.split_once('|') {
        let right = consumer.trim();
        if right.is_empty() {
            label_raw.trim().trim_end_matches('|').trim().to_string()
        } else {
            right.to_string()
        }
    } else {
        label_raw.trim().to_string()
    };

    let tail = &after_open[paren_close + 1..];
    let mut direction = GpioDirection::Unknown;
    let mut level_high = None;
    for tok in tail.split_whitespace() {
        match tok {
            "in" => direction = GpioDirection::In,
            "out" => direction = GpioDirection::Out,
            "hi" => level_high = Some(true),
            "lo" => level_high = Some(false),
            _ => {}
        }
    }
    let active_low = tail.contains("ACTIVE LOW");

    let (bank, offset) = match current_chip {
        Some(chip) if global >= chip.base && global <= chip.end => {
            (chip.bank, Some(global - chip.base))
        }
        _ => (None, None),
    };

    Some(DebugGpioPin {
        bank,
        offset,
        global,
        label,
        direction,
        level_high,
        active_low,
        raw_line: trimmed.to_string(),
    })
}

/// Parses `/sys/kernel/debug/gpio`, resolving per-bank offsets regardless of dynamic GPIO base.
pub fn parse_debug_gpio(raw: &str) -> Vec<DebugGpioPin> {
    let mut pins = Vec::new();
    let mut current_chip = None;
    for line in raw.lines() {
        if let Some(chip) = parse_gpiochip_header(line) {
            current_chip = Some(chip);
            continue;
        }
        if let Some(pin) = parse_gpio_pin_line(line, current_chip) {
            pins.push(pin);
        }
    }
    pins
}

/// Finds a GPIO pin matching Rockchip `(bank, offset)` (e.g. `GPIO3_PA7` = `(3, 7)`).
pub fn find_gpio_pin(pins: &[DebugGpioPin], bank: u32, offset: u32) -> Option<&DebugGpioPin> {
    pins.iter()
        .find(|p| p.bank == Some(bank) && p.offset == Some(offset))
}

/// Finds a GPIO pin whose consumer label matches `needle` case-insensitively.
pub fn find_gpio_by_label<'a>(pins: &'a [DebugGpioPin], needle: &str) -> Option<&'a DebugGpioPin> {
    let needle_lower = needle.to_ascii_lowercase();
    pins.iter()
        .find(|p| p.label.to_ascii_lowercase().contains(&needle_lower))
}

/// Converts `(bank, offset)` to a `/dev/gpiochip<bank>` path.
pub fn gpiochip_dev_path(bank: u32) -> String {
    format!("/dev/gpiochip{bank}")
}

/// Formats `SystemTime` as an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) without external crates.
pub fn format_utc_timestamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Thermal sensor reading from `/sys/class/thermal/thermal_zone*`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalZoneInfo {
    pub name: String,
    pub temp_c: f32,
}

/// Raw battery gauge telemetry from `/sys/class/power_supply/*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryDetail {
    pub capacity_pct: u8,
    pub status: String,
    pub voltage_mv: Option<i64>,
    pub current_ma: Option<i64>,
    pub power_mw: Option<i64>,
}

/// Paths used by [`probe_system_telemetry_from`] for deterministic unit tests.
#[derive(Debug, Clone)]
pub struct SystemTelemetryPaths {
    pub compatible: PathBuf,
    pub model: PathBuf,
    pub cpufreq_dir: PathBuf,
    pub thermal_dir: PathBuf,
    pub power_supply_dir: PathBuf,
}

impl Default for SystemTelemetryPaths {
    fn default() -> Self {
        Self {
            compatible: PathBuf::from(DT_COMPATIBLE_PATH),
            model: PathBuf::from(DT_MODEL_PATH),
            cpufreq_dir: PathBuf::from("/sys/devices/system/cpu/cpufreq"),
            thermal_dir: PathBuf::from("/sys/class/thermal"),
            power_supply_dir: PathBuf::from("/sys/class/power_supply"),
        }
    }
}

/// Hardware telemetry snapshot for `Page::Diagnostics`.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemHwTelemetry {
    pub board: BoardModel,
    pub model_raw: Option<String>,
    pub compatible: Vec<String>,
    pub kernel: String,
    pub cpu_freqs_mhz: Vec<u32>,
    pub thermals: Vec<ThermalZoneInfo>,
    pub battery: Option<BatteryDetail>,
}

/// Probes live board DT, kernel, CPU clocks, thermal sensors, and battery gauge telemetry.
pub fn probe_system_telemetry() -> SystemHwTelemetry {
    probe_system_telemetry_from(&SystemTelemetryPaths::default())
}

/// Probes hardware telemetry from explicit paths (test-friendly).
pub fn probe_system_telemetry_from(paths: &SystemTelemetryPaths) -> SystemHwTelemetry {
    let board = detect_board_model_from(&paths.compatible, &paths.model);
    let model_raw = read_optional_trimmed(&paths.model);
    let compatible = read_compatible_list(&paths.compatible);
    let kernel = gizlet_base::machine::kernel();
    let cpu_freqs_mhz = read_cpu_freqs_mhz(&paths.cpufreq_dir);
    let thermals = read_thermal_zones(&paths.thermal_dir);
    let battery = read_battery_detail(&paths.power_supply_dir);

    SystemHwTelemetry {
        board,
        model_raw,
        compatible,
        kernel,
        cpu_freqs_mhz,
        thermals,
        battery,
    }
}

pub(crate) fn sorted_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map(|it| it.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    entries.sort();
    entries
}

/// Reads per-policy current CPU frequencies in MHz from `/sys/devices/system/cpu/cpufreq`.
pub fn read_cpu_freqs_mhz(cpufreq_dir: &Path) -> Vec<u32> {
    let mut freqs = Vec::new();
    for entry in sorted_dir_entries(cpufreq_dir) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("policy") {
            continue;
        }
        if let Some(khz) = read_optional_trimmed(&entry.join("scaling_cur_freq"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            freqs.push((khz / 1000) as u32);
        }
    }
    freqs
}

/// Reads thermal zone temperatures from `/sys/class/thermal/thermal_zone*`.
pub fn read_thermal_zones(thermal_dir: &Path) -> Vec<ThermalZoneInfo> {
    let mut zones = Vec::new();
    for entry in sorted_dir_entries(thermal_dir) {
        let Some(fname) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.starts_with("thermal_zone") {
            continue;
        }
        let Some(mdeg) =
            read_optional_trimmed(&entry.join("temp")).and_then(|s| s.parse::<i64>().ok())
        else {
            continue;
        };
        let name = read_optional_trimmed(&entry.join("type")).unwrap_or_else(|| fname.to_string());
        zones.push(ThermalZoneInfo {
            name,
            temp_c: mdeg as f32 / 1000.0,
        });
    }
    zones
}

/// Reads battery capacity, status, voltage (mV), current (mA), and power (mW) from sysfs.
pub fn read_battery_detail(power_supply_dir: &Path) -> Option<BatteryDetail> {
    let mut battery_dir = None;
    for entry in sorted_dir_entries(power_supply_dir) {
        if read_optional_trimmed(&entry.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        if read_optional_trimmed(&entry.join("type")).as_deref() == Some("Battery")
            && entry.join("capacity").exists()
        {
            battery_dir = Some(entry);
            break;
        }
    }
    let dir = battery_dir?;
    let capacity_pct = read_optional_trimmed(&dir.join("capacity"))?
        .parse::<u16>()
        .ok()?
        .min(100) as u8;
    let status = read_optional_trimmed(&dir.join("status")).unwrap_or_default();
    let num = |f: &str| read_optional_trimmed(&dir.join(f)).and_then(|s| s.parse::<i64>().ok());
    let first = |names: &[&str]| names.iter().find_map(|n| num(n));
    let voltage_uv = first(&["voltage_now", "voltage_avg"]);
    let current_ua = first(&["current_now", "current_avg"]);
    let power_uw = first(&["power_now", "power_avg"]);

    Some(BatteryDetail {
        capacity_pct,
        status,
        voltage_mv: voltage_uv.map(|uv| uv / 1000),
        current_ma: current_ua.map(|ua| ua / 1000),
        power_mw: power_uw.map(|uw| uw / 1000),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_legacy_and_dynamic_gpio_bases() {
        let sample = "\
gpiochip0: GPIOs 512-543, parent: platform/ff240000.gpio, gpio0:
 gpio-519 (                    |select              ) out hi

gpiochip2: GPIOs 64-95, parent: platform/ff260000.gpio, gpio2:
 gpio-86  (                    |Headphones          ) in  lo IRQ

gpiochip3: GPIOs 608-639, parent: platform/ff270000.gpio, gpio3:
 gpio-615 (                    |Internal Speakers   ) out hi ACTIVE LOW
";
        let pins = parse_debug_gpio(sample);
        assert_eq!(pins.len(), 3);

        let p0 = find_gpio_pin(&pins, 0, 7).expect("GPIO0_PA7");
        assert_eq!(p0.global, 519);
        assert_eq!(p0.label, "select");
        assert_eq!(p0.direction, GpioDirection::Out);
        assert_eq!(p0.level_high, Some(true));
        assert_eq!(p0.rk_pin_name().as_deref(), Some("GPIO0_PA7"));

        let p2 = find_gpio_pin(&pins, 2, 22).expect("GPIO2_PC6");
        assert_eq!(p2.global, 86);
        assert_eq!(p2.label, "Headphones");
        assert_eq!(p2.direction, GpioDirection::In);
        assert_eq!(p2.level_high, Some(false));
        assert_eq!(p2.rk_pin_name().as_deref(), Some("GPIO2_PC6"));

        let p3 = find_gpio_pin(&pins, 3, 7).expect("GPIO3_PA7");
        assert_eq!(p3.global, 615);
        assert_eq!(p3.label, "Internal Speakers");
        assert_eq!(p3.direction, GpioDirection::Out);
        assert_eq!(p3.level_high, Some(true));
        assert!(p3.active_low);
        assert_eq!(p3.rk_pin_name().as_deref(), Some("GPIO3_PA7"));
    }

    #[test]
    fn detects_board_models_from_dt_files() {
        let dir =
            std::env::temp_dir().join(format!("gizlet-diag-board-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let compat = dir.join("compatible");
        let model = dir.join("model");
        fs::write(&compat, b"gameconsole,r36max-1024\0rockchip,rk3326\0").unwrap();
        fs::write(&model, "R36MAX2 (1024x768)\0").unwrap();
        assert_eq!(
            detect_board_model_from(&compat, &model),
            BoardModel::R36Max2
        );

        fs::write(&compat, b"gameconsole,r36s-v30\0rockchip,rk3326\0").unwrap();
        assert_eq!(
            detect_board_model_from(&compat, &model),
            BoardModel::R36sV30
        );

        fs::write(&compat, b"gameconsole,r36s-v12\0rockchip,rk3326\0").unwrap();
        assert_eq!(
            detect_board_model_from(&compat, &model),
            BoardModel::R36sV12
        );
        assert!(BoardModel::R36sV12.uses_external_speaker_amp());

        fs::write(&compat, b"gameconsole,r36s-v20\0rockchip,rk3326\0").unwrap();
        assert_eq!(
            detect_board_model_from(&compat, &model),
            BoardModel::R36sV20
        );

        fs::write(&compat, b"kinhank,k36\0gameconsole,eeclone\0rockchip,rk3326\0").unwrap();
        assert_eq!(detect_board_model_from(&compat, &model), BoardModel::K36);
        assert!(!BoardModel::K36.uses_external_speaker_amp());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let t = UNIX_EPOCH + Duration::from_secs(1_765_432_100);
        // 2025-12-11T05:48:20Z
        assert_eq!(format_utc_timestamp(t), "2025-12-11T05:48:20Z");
    }

    #[test]
    fn probes_system_hw_telemetry_from_mock_sysfs() {
        let dir =
            std::env::temp_dir().join(format!("gizlet-diag-telemetry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dt")).unwrap();
        fs::create_dir_all(dir.join("cpufreq/policy0")).unwrap();
        fs::create_dir_all(dir.join("thermal/thermal_zone0")).unwrap();
        fs::create_dir_all(dir.join("power_supply/device-pad")).unwrap();
        fs::create_dir_all(dir.join("power_supply/rk817-battery")).unwrap();

        fs::write(
            dir.join("dt/compatible"),
            b"gameconsole,r36max-1024\0rockchip,rk3326\0",
        )
        .unwrap();
        fs::write(dir.join("dt/model"), "R36MAX2 (1024x768)\0").unwrap();
        fs::write(dir.join("cpufreq/policy0/scaling_cur_freq"), "1296000\n").unwrap();
        fs::write(dir.join("thermal/thermal_zone0/type"), "soc-thermal\n").unwrap();
        fs::write(dir.join("thermal/thermal_zone0/temp"), "42500\n").unwrap();

        // Device-scoped battery must be skipped.
        fs::write(dir.join("power_supply/device-pad/type"), "Battery\n").unwrap();
        fs::write(dir.join("power_supply/device-pad/scope"), "Device\n").unwrap();
        fs::write(dir.join("power_supply/device-pad/capacity"), "25\n").unwrap();

        fs::write(dir.join("power_supply/rk817-battery/type"), "Battery\n").unwrap();
        fs::write(dir.join("power_supply/rk817-battery/capacity"), "84\n").unwrap();
        fs::write(
            dir.join("power_supply/rk817-battery/status"),
            "Discharging\n",
        )
        .unwrap();
        fs::write(
            dir.join("power_supply/rk817-battery/voltage_now"),
            "3945000\n",
        )
        .unwrap();
        fs::write(
            dir.join("power_supply/rk817-battery/current_now"),
            "-410000\n",
        )
        .unwrap();

        let paths = SystemTelemetryPaths {
            compatible: dir.join("dt/compatible"),
            model: dir.join("dt/model"),
            cpufreq_dir: dir.join("cpufreq"),
            thermal_dir: dir.join("thermal"),
            power_supply_dir: dir.join("power_supply"),
        };
        let tel = probe_system_telemetry_from(&paths);
        assert_eq!(tel.board, BoardModel::R36Max2);
        assert_eq!(tel.model_raw.as_deref(), Some("R36MAX2 (1024x768)"));
        assert_eq!(
            tel.compatible,
            vec!["gameconsole,r36max-1024", "rockchip,rk3326"]
        );
        assert_eq!(tel.cpu_freqs_mhz, vec![1296]);
        assert_eq!(tel.thermals.len(), 1);
        assert_eq!(tel.thermals[0].name, "soc-thermal");
        assert!((tel.thermals[0].temp_c - 42.5).abs() < 0.01);
        let bat = tel.battery.expect("battery detail");
        assert_eq!(bat.capacity_pct, 84);
        assert_eq!(bat.status, "Discharging");
        assert_eq!(bat.voltage_mv, Some(3945));
        assert_eq!(bat.current_ma, Some(-410));

        let _ = fs::remove_dir_all(&dir);
    }
}
