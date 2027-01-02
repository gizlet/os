//! Reading the hardware, the boot partition and the logs: sysfs, procfs,
//! debugfs, `GIZLETBOOT/uboot.log`, the `dtbs/` board selection, and bounded
//! command output.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::leds::{list_leds_from, LedInfo};
use crate::usb_route::{self, UsbRoutePaths};
use crate::{read_optional_trimmed, read_thermal_zones, sorted_dir_entries, ThermalZoneInfo, DEBUG_GPIO_PATH};

use super::model::{
    AdcDeviceInfo, BacklightInfo, BlockDeviceInfo, ComputeSection, ConnectivitySection, CpuPolicyInfo, DevfreqInfo,
    DisplaySection, DrmConnectorInfo, I2cDeviceInfo, InputDeviceDiag, LedDiag, MmcIosInfo, NetInterfaceDiag,
    PeripheralsSection, PowerSection, PowerSupplyInfo, RegulatorEntry, ReportPaths, RfkillDiag, SdioDeviceInfo,
    SleepSection, StorageSection, ThermalInfo, UBootSection, UsbDeviceDiag, WakeupDeviceInfo,
};
use super::redact::{redact_net_ifname, redact_text};
#[cfg(all(target_os = "linux", unix))]
use gizlet_base::bootfs::{should_mount_bootfs, BootfsMountGuard};

/// Maximum bytes read from `GIZLETBOOT/uboot.log`.
const MAX_UBOOT_LOG_BYTES: usize = 128 * 1024;

/// Maximum bytes read from any single command output (`dmesg`, `journalctl`, etc.).
pub(super) const MAX_CMD_OUTPUT_BYTES: usize = 512 * 1024;

#[cfg(target_os = "linux")]
pub(super) fn ensure_debugfs_mounted(debug_dir: &Path) {
    if debug_dir.join("wakeup_sources").exists() || debug_dir.join("gpio").exists() {
        return;
    }
    if debug_dir == Path::new("/sys/kernel/debug") && gizlet_base::users::is_root() {
        let mut cmd = Command::new("mount");
        cmd.args(["-t", "debugfs", "debugfs", "/sys/kernel/debug"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = gizlet_base::process::isolate_child(&mut cmd).status();
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn ensure_debugfs_mounted(_debug_dir: &Path) {}

/// Default execution timeout for diagnostic shell commands.
const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(5);

/// Shorter timeout for D-Bus / daemon-backed network probes (`iwctl`, `resolvectl`).
const NET_PROBE_CMD_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn run_command_bounded(program: &str, args: &[&str], limit: usize) -> Option<String> {
    run_command_bounded_timeout(program, args, limit, DEFAULT_CMD_TIMEOUT)
}

pub(super) fn run_command_bounded_timeout(
    program: &str,
    args: &[&str],
    limit: usize,
    timeout: Duration,
) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = gizlet_base::process::isolate_scoped_child(&mut cmd).spawn().ok()?;
    let mut stdout_pipe = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    gizlet_base::process::kill_process_group(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                gizlet_base::process::kill_process_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    let stdout = reader.join().unwrap_or_default();
    if !status.success() && stdout.is_empty() {
        return None;
    }
    if stdout.len() <= limit {
        return Some(String::from_utf8_lossy(&stdout).into_owned());
    }
    // Preserve both early boot lines (e.g. MIPI DSI display ID) and recent tail lines.
    let head_len = limit / 4;
    let tail_len = limit.saturating_sub(head_len);
    let head = String::from_utf8_lossy(&stdout[..head_len]);
    let tail = String::from_utf8_lossy(&stdout[stdout.len() - tail_len..]);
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

pub(super) fn read_os_version(factory_path: &Path, os_release_path: &Path) -> Option<String> {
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

pub(super) fn read_meminfo(path: &Path) -> (Option<u64>, Option<u64>) {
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

pub(super) fn read_cpuinfo_summary(path: &Path) -> Option<String> {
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

pub(super) fn collect_uboot(paths: &ReportPaths) -> UBootSection {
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
            if lower == "freq.txt" {
                let summary = read_bounded(&e.path(), 512)
                    .map(|raw| {
                        let cfg = gizlet_device::freq::parse_freq_cfg(&raw);
                        let mut parts = Vec::new();
                        if let Some(r) = cfg.cpu_range() {
                            parts.push(format!("cpu={}-{}", r.min_mhz, r.max_mhz));
                        }
                        if let Some(r) = cfg.gpu_range() {
                            parts.push(format!("gpu={}-{}", r.min_mhz, r.max_mhz));
                        }
                        if let Some(r) = cfg.ram_range() {
                            parts.push(format!("ram={}-{}", r.min_mhz, r.max_mhz));
                        }
                        if parts.is_empty() {
                            name.clone()
                        } else {
                            format!("{name}({})", parts.join(","))
                        }
                    })
                    .unwrap_or_else(|| name.clone());
                sec.active_overrides.push(summary);
            } else if matches!(
                lower.as_str(),
                "diag-safe"
                    | "overclock-cpu"
                    | "overclock-gpu"
                    | "cpu-freq-dynamic"
                    | "cpu-freq-overclock"
                    | "gpu-freq-dynamic"
                    | "gpu-freq-overclock"
            ) {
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

pub(super) fn collect_sleep(paths: &ReportPaths, dmesg_lines: &[String]) -> SleepSection {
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

pub(super) fn collect_compute(paths: &ReportPaths) -> ComputeSection {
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

pub(super) fn collect_display(paths: &ReportPaths, dmesg_lines: &[String]) -> DisplaySection {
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

pub(super) fn collect_power(paths: &ReportPaths) -> PowerSection {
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

pub(super) fn collect_storage(paths: &ReportPaths) -> StorageSection {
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
                        || mp == "/var/lib/gizlet"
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

pub(super) fn collect_connectivity(paths: &ReportPaths) -> ConnectivitySection {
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
    let mut raw_wifi_ifaces = Vec::new();
    for entry in sorted_dir_entries(&paths.net_dir) {
        let Some(raw_name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if raw_name == "lo" {
            continue;
        }
        let kind = if entry.join("wireless").is_dir() || entry.join("phy80211").is_dir() {
            raw_wifi_ifaces.push(raw_name.to_string());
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
    let mut ip_addrs = Vec::new();
    let mut ip_routes = Vec::new();
    let mut ip_neigh = Vec::new();
    let mut listening_ports = Vec::new();
    let mut resolved_status = Vec::new();
    let mut wifi_station = Vec::new();

    if paths.run_commands {
        for svc in [
            "gizlet-power.service",
            "iwd.service",
            "ssh.service",
            "gizlet-ssh.service",
            "bluetooth.service",
            "pipewire.service",
            "wireplumber.service",
            "systemd-resolved.service",
            "systemd-networkd.service",
            "gizlet-remote.service",
            "gizlet-lan.service",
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
        ip_addrs = run_redacted_lines("ip", &["addr"], 32 * 1024, 120);
        ip_routes = run_redacted_lines("ip", &["route"], 16 * 1024, 60);
        ip_neigh = run_redacted_lines("ip", &["neigh"], 16 * 1024, 60);
        listening_ports = run_redacted_lines("ss", &["-tln"], 16 * 1024, 60);
        if services.get("systemd-resolved.service").map(String::as_str) == Some("active") {
            resolved_status =
                run_redacted_lines_timeout("resolvectl", &["status"], 32 * 1024, 100, NET_PROBE_CMD_TIMEOUT);
        }
        if services.get("iwd.service").map(String::as_str) == Some("active") {
            for iface in &raw_wifi_ifaces {
                let lines = run_redacted_lines_timeout(
                    "iwctl",
                    &["station", iface, "show"],
                    16 * 1024,
                    40,
                    NET_PROBE_CMD_TIMEOUT,
                );
                if !lines.is_empty() {
                    wifi_station.push(format!("[{}]", redact_net_ifname(iface)));
                    wifi_station.extend(lines);
                }
            }
        }
    }

    let network_journal_raw = match &paths.network_journal_override {
        Some(text) => Some(text.clone()),
        None if paths.run_commands => run_command_bounded(
            "journalctl",
            &[
                "-b",
                "--no-pager",
                "-o",
                "short-monotonic",
                "-n",
                "150",
                "-u",
                "iwd",
                "-u",
                "ssh",
                "-u",
                "gizlet-ssh",
                "-u",
                "systemd-resolved",
                "-u",
                "systemd-networkd",
                "-u",
                "gizlet-remote",
                "-u",
                "gizlet-lan",
            ],
            128 * 1024,
        ),
        None => None,
    };
    let network_journal = network_journal_raw
        .map(|text| {
            redact_text(&text)
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    ConnectivitySection {
        usb_route_summary,
        usb_devices,
        net_interfaces,
        rfkill,
        bluetooth,
        ip_addrs,
        ip_routes,
        ip_neigh,
        listening_ports,
        resolved_status,
        wifi_station,
        services,
        failed_units,
        network_journal,
    }
}

fn run_redacted_lines(program: &str, args: &[&str], limit: usize, max_lines: usize) -> Vec<String> {
    run_redacted_lines_timeout(program, args, limit, max_lines, DEFAULT_CMD_TIMEOUT)
}

fn run_redacted_lines_timeout(
    program: &str,
    args: &[&str],
    limit: usize,
    max_lines: usize,
    timeout: Duration,
) -> Vec<String> {
    run_command_bounded_timeout(program, args, limit, timeout)
        .map(|raw| {
            redact_text(&raw)
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .take(max_lines)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn select_mixer_card(proc_asound: &Path) -> Option<String> {
    if let Some(card) = gizlet_device::usb_audio::onboard_card_from(proc_asound) {
        return Some(card.to_string());
    }
    for entry in sorted_dir_entries(proc_asound) {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(idx) = name.strip_prefix("card") else {
            continue;
        };
        if !idx.is_empty()
            && idx.chars().all(|c| c.is_ascii_digit())
            && read_optional_trimmed(&entry.join("id")).is_some()
        {
            return Some(idx.to_string());
        }
    }
    None
}

pub(super) fn collect_peripherals(paths: &ReportPaths) -> PeripheralsSection {
    let mut audio_cards = Vec::new();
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
        }
    }
    if let Some(pcm) = read_bounded(&paths.proc_asound.join("pcm"), 8192) {
        for line in pcm.lines().map(str::trim).filter(|l| !l.is_empty()).take(16) {
            audio_cards.push(format!("pcm: {line}"));
        }
    }

    let mut audio_mixer = Vec::new();
    if paths.run_commands {
        if let Some(card) = select_mixer_card(&paths.proc_asound) {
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
