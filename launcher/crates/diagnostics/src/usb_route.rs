//! USB route and OTG VBUS power diagnostics across R36 boards.
//!
//! Reads Device Tree compatibles, `r36-usb-route` / `r36-wifi-power` platform
//! nodes, `/sys/kernel/debug/gpio` (`select` / `GPIO0_A7`), `vcc_host` regulator
//! state, attached USB peripherals (`a69c:88dc` AIC8800DC, `0bda:0179` RTL8188EU,
//! `303a:4002` ESP32-S31, etc.), and `iwd` service activity.

use std::fs;
use std::path::{Path, PathBuf};

use gizlet_device::usb::{self, UsbDevice};

use super::{
    detect_board_model_from, find_gpio_by_label, find_gpio_pin, parse_debug_gpio,
    read_optional_trimmed, BoardModel, DebugGpioPin, DEBUG_GPIO_PATH, DT_COMPATIBLE_PATH,
    DT_MODEL_PATH,
};

/// Onboard AIC8800DC Wi-Fi/BT USB VID:PID behind the R36MAX2 USB mux.
pub const AIC8800DC_VID_PID: (&str, &str) = ("a69c", "88dc");
/// Onboard RTL8188EU Wi-Fi USB VID:PID on R36S V30.
pub const RTL8188EU_VID_PID: (&str, &str) = ("0bda", "0179");
/// ESP32-S31 OTG Wi-Fi/BLE dongle USB VID:PID.
pub const ESP32_S31_VID_PID: (&str, &str) = ("303a", "4002");

/// Sysfs / debugfs path overrides used by [`probe_with`].
#[derive(Debug, Clone)]
pub struct UsbRoutePaths {
    pub compatible: PathBuf,
    pub model: PathBuf,
    pub usb_route_bus: PathBuf,
    pub usb_route_platform: PathBuf,
    pub wifi_power_bus: PathBuf,
    pub wifi_power_platform: PathBuf,
    pub debug_gpio: PathBuf,
    pub regulator_class: PathBuf,
    pub regulator_summary: PathBuf,
    pub usb_devices: PathBuf,
    pub usb_modes_dir: PathBuf,
    pub dt_usb_ports: PathBuf,
    /// Optional explicit `iwd` state for deterministic unit tests; `None` queries `systemctl`.
    pub iwd_active_override: Option<bool>,
}

impl Default for UsbRoutePaths {
    fn default() -> Self {
        Self {
            compatible: PathBuf::from(DT_COMPATIBLE_PATH),
            model: PathBuf::from(DT_MODEL_PATH),
            usb_route_bus: PathBuf::from("/sys/bus/platform/devices/r36-usb-route"),
            usb_route_platform: PathBuf::from("/sys/devices/platform/r36-usb-route"),
            wifi_power_bus: PathBuf::from("/sys/bus/platform/devices/r36-wifi-power"),
            wifi_power_platform: PathBuf::from("/sys/devices/platform/r36-wifi-power"),
            debug_gpio: PathBuf::from(DEBUG_GPIO_PATH),
            regulator_class: PathBuf::from("/sys/class/regulator"),
            regulator_summary: PathBuf::from("/sys/kernel/debug/regulator/regulator_summary"),
            usb_devices: PathBuf::from("/sys/bus/usb/devices"),
            usb_modes_dir: PathBuf::from("/run/gizlet/usb-modes"),
            dt_usb_ports: PathBuf::from("/sys/firmware/devicetree/base/gizlet-usb-ports"),
            iwd_active_override: None,
        }
    }
}

/// Active physical USB host destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbRouteTarget {
    /// Mux switched to external USB Type-C OTG port (`GPIO0_A7` high, VBUS enabled).
    ExternalOtg,
    /// External OTG port switched to USB Device mode (CDC-NCM computer link, VBUS disabled).
    ExternalDevice,
    /// External OTG port explicitly disabled (VBUS off, no host or device session).
    Disabled,
    /// Mux switched to internal Wi-Fi chip (`GPIO0_A7` low, VBUS disabled).
    InternalWifi,
    /// Single USB bus shared between internal Wi-Fi regulator and OTG port (R36S V30).
    SharedOtgBus,
    /// Board without an internal USB Wi-Fi mux; OTG port is directly wired.
    DirectOtg,
    /// Route state cannot be read (e.g. non-Linux host or restricted debugfs).
    Unknown,
}

/// Status of the OTG host VBUS regulator (`vcc_host`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RegulatorStatus {
    pub found: bool,
    pub name: String,
    pub state: Option<String>,
    pub enabled: Option<bool>,
    pub microvolts: Option<u64>,
    pub num_users: Option<u32>,
}

/// Compact descriptor of an attached USB device relevant to route status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedUsbSummary {
    pub bus_path: String,
    pub vid_pid: String,
    pub product: String,
    pub driver: String,
}

impl AttachedUsbSummary {
    fn from_device(dev: &UsbDevice) -> Self {
        Self {
            bus_path: dev.bus_path.clone(),
            vid_pid: format!("{}:{}", dev.vendor_id, dev.product_id),
            product: dev
                .product
                .as_deref()
                .filter(|s| !s.is_empty())
                .or(dev.manufacturer.as_deref())
                .unwrap_or("")
                .to_string(),
            driver: dev.drivers.join(", "),
        }
    }
}

/// Complete USB routing, OTG VBUS, and attached-device probe result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbRouteReport {
    pub board: BoardModel,
    pub has_usb_route_driver: bool,
    pub has_wifi_power_driver: bool,
    pub internal_wifi_forced: Option<bool>,
    pub route_target: UsbRouteTarget,
    pub select_gpio: Option<DebugGpioPin>,
    pub vbus: RegulatorStatus,
    pub internal_wifi_usb: Option<AttachedUsbSummary>,
    pub external_otg_devices: Vec<AttachedUsbSummary>,
    pub iwd_active: Option<bool>,
}

impl UsbRouteReport {
    /// Short localized label for the `Settings → USB` route status value.
    pub fn route_value(&self, zh: bool) -> String {
        match self.route_target {
            UsbRouteTarget::ExternalOtg => {
                if self.has_usb_route_driver {
                    if zh {
                        "外部 OTG (GPIO0_A7=高)".to_string()
                    } else {
                        "External OTG (GPIO0_A7=HI)".to_string()
                    }
                } else if zh {
                    "外部 OTG (主机模式)".to_string()
                } else {
                    "External OTG (Host)".to_string()
                }
            }
            UsbRouteTarget::ExternalDevice => {
                if zh {
                    "USB 连接电脑 (Device · VBUS 关)".to_string()
                } else {
                    "USB Computer Mode (Device · VBUS OFF)".to_string()
                }
            }
            UsbRouteTarget::Disabled => {
                if zh {
                    "外部 OTG 已禁用 (VBUS 关)".to_string()
                } else {
                    "External OTG Disabled (VBUS OFF)".to_string()
                }
            }
            UsbRouteTarget::InternalWifi => {
                if zh {
                    "内置 Wi-Fi (AIC8800DC)".to_string()
                } else {
                    "Internal Wi-Fi (AIC8800DC)".to_string()
                }
            }
            UsbRouteTarget::SharedOtgBus => {
                if zh {
                    "共享 OTG 总线".to_string()
                } else {
                    "Shared OTG Bus".to_string()
                }
            }
            UsbRouteTarget::DirectOtg => {
                if zh {
                    "直连 OTG".to_string()
                } else {
                    "Direct OTG".to_string()
                }
            }
            UsbRouteTarget::Unknown => {
                if zh {
                    "未知".to_string()
                } else {
                    "Unknown".to_string()
                }
            }
        }
    }

    /// Short localized label for the `Settings → USB` VBUS / device line.
    pub fn vbus_value(&self, zh: bool) -> String {
        let state = match self.vbus.enabled {
            Some(true) => {
                if zh {
                    "开启"
                } else {
                    "ON"
                }
            }
            Some(false) => {
                if zh {
                    "关闭"
                } else {
                    "OFF"
                }
            }
            None => {
                self.vbus
                    .state
                    .as_deref()
                    .unwrap_or(if zh { "未读取" } else { "Unavailable" })
            }
        };

        let mut parts = vec![state.to_string()];
        if let Some(uv) = self.vbus.microvolts {
            parts.push(format!("{:.1}V", (uv as f64) / 1_000_000.0));
        }
        if let Some(users) = self.vbus.num_users {
            parts.push(if zh {
                format!("{users} 个占用")
            } else {
                format!("{users} users")
            });
        }
        if let Some(wifi) = &self.internal_wifi_usb {
            parts.push(format!("Wi-Fi {}", wifi.vid_pid));
        } else if let Some(ext) = self.external_otg_devices.first() {
            parts.push(format!("OTG {}", ext.vid_pid));
        }
        if let Some(active) = self.iwd_active {
            parts.push(format!("iwd:{}", if active { "on" } else { "off" }));
        }
        parts.join(" · ")
    }
}

/// Probes USB routing and OTG VBUS status from live Linux sysfs/debugfs.
pub fn probe() -> UsbRouteReport {
    probe_with(&UsbRoutePaths::default())
}

/// Probes USB routing and OTG VBUS status from caller-supplied paths (test-friendly).
pub fn probe_with(paths: &UsbRoutePaths) -> UsbRouteReport {
    let board = detect_board_model_from(&paths.compatible, &paths.model);

    let usb_route_dir = existing_dir(&paths.usb_route_bus, &paths.usb_route_platform);
    let wifi_power_dir = existing_dir(&paths.wifi_power_bus, &paths.wifi_power_platform);
    let has_usb_route_driver = usb_route_dir.is_some();
    let has_wifi_power_driver = wifi_power_dir.is_some();

    let usb_route_mode = usb_route_dir
        .as_deref()
        .or(wifi_power_dir.as_deref())
        .and_then(|dir| read_optional_trimmed(&dir.join("mode")));
    let wifi_power_onboard = wifi_power_dir
        .as_deref()
        .and_then(|dir| read_optional_trimmed(&dir.join("onboard_device")));

    let internal_wifi_forced = match usb_route_mode.as_deref() {
        Some("disabled" | "internal_wifi") => Some(true),
        Some("host" | "device" | "off" | "external_host" | "external_device") => Some(false),
        _ => usb_route_dir
            .as_deref()
            .or(wifi_power_dir.as_deref())
            .and_then(|dir| read_optional_trimmed(&dir.join("internal_wifi")))
            .and_then(|v| match v.as_str() {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            }),
    };

    let select_gpio = read_optional_trimmed(&paths.debug_gpio).and_then(|raw| {
        let pins = parse_debug_gpio(&raw);
        find_gpio_pin(&pins, 0, 7)
            .or_else(|| find_gpio_by_label(&pins, "select"))
            .cloned()
    });

    let vbus = read_vcc_host_status(&paths.regulator_class, &paths.regulator_summary);

    let devices = usb::read_from(&paths.usb_devices);
    let mut internal_wifi_usb = None;
    let mut external_otg_devices = Vec::new();
    for dev in &devices {
        let is_internal_wifi = matches_vid_pid(dev, AIC8800DC_VID_PID)
            || (has_wifi_power_driver
                && is_v30_onboard_wifi(
                    dev,
                    usb_route_mode.as_deref(),
                    wifi_power_onboard.as_deref(),
                ))
            || (!has_wifi_power_driver && matches_vid_pid(dev, RTL8188EU_VID_PID));
        let summary = AttachedUsbSummary::from_device(dev);
        if is_internal_wifi {
            internal_wifi_usb = Some(summary);
        } else {
            external_otg_devices.push(summary);
        }
    }

    let iwd_active = paths.iwd_active_override.or_else(query_iwd_active);

    let (any_port_device, all_ports_disabled) = read_runtime_usb_modes(&paths.usb_modes_dir);
    let usb_device_active = any_port_device
        || matches!(usb_route_mode.as_deref(), Some("device" | "external_device"));

    let route_target = classify_route_target(
        &board,
        has_usb_route_driver,
        has_wifi_power_driver,
        internal_wifi_forced,
        usb_route_mode.as_deref(),
        wifi_power_onboard.as_deref(),
        usb_device_active,
        all_ports_disabled,
        paths.dt_usb_ports.is_dir(),
        select_gpio.as_ref(),
        vbus.enabled,
        internal_wifi_usb.as_ref(),
        &external_otg_devices,
    );

    UsbRouteReport {
        board,
        has_usb_route_driver,
        has_wifi_power_driver,
        internal_wifi_forced,
        route_target,
        select_gpio,
        vbus,
        internal_wifi_usb,
        external_otg_devices,
        iwd_active,
    }
}

fn read_runtime_usb_modes(modes_dir: &Path) -> (bool, bool) {
    let Ok(entries) = fs::read_dir(modes_dir) else {
        return (false, false);
    };
    let mut count = 0usize;
    let mut any_device = false;
    let mut all_disabled = true;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("mode") {
            continue;
        }
        let Some(mode) = read_optional_trimmed(&path) else {
            continue;
        };
        count += 1;
        if mode == "device" {
            any_device = true;
        }
        if mode != "disabled" {
            all_disabled = false;
        }
    }
    (any_device, count > 0 && all_disabled)
}

#[allow(clippy::too_many_arguments)]
fn classify_route_target(
    board: &BoardModel,
    has_usb_route_driver: bool,
    has_wifi_power_driver: bool,
    internal_wifi_forced: Option<bool>,
    usb_route_mode: Option<&str>,
    wifi_power_onboard: Option<&str>,
    usb_device_active: bool,
    all_ports_disabled: bool,
    has_dt_usb_ports: bool,
    select_gpio: Option<&DebugGpioPin>,
    vbus_enabled: Option<bool>,
    internal_wifi_usb: Option<&AttachedUsbSummary>,
    external_otg_devices: &[AttachedUsbSummary],
) -> UsbRouteTarget {
    if usb_device_active {
        return UsbRouteTarget::ExternalDevice;
    }
    if *board == BoardModel::R36Max2 || has_usb_route_driver {
        match usb_route_mode {
            Some("device" | "external_device") => return UsbRouteTarget::ExternalDevice,
            Some("host" | "external_host") => return UsbRouteTarget::ExternalOtg,
            Some("disabled" | "internal_wifi") => return UsbRouteTarget::InternalWifi,
            _ => {}
        }
        if let Some(high) = select_gpio.and_then(|pin| pin.level_high) {
            return if high {
                UsbRouteTarget::ExternalOtg
            } else {
                UsbRouteTarget::InternalWifi
            };
        }
        if let Some(forced) = internal_wifi_forced {
            return if forced {
                UsbRouteTarget::InternalWifi
            } else {
                UsbRouteTarget::ExternalOtg
            };
        }
        if internal_wifi_usb.is_some() {
            return UsbRouteTarget::InternalWifi;
        }
        return match vbus_enabled {
            Some(true) => UsbRouteTarget::ExternalOtg,
            Some(false) => UsbRouteTarget::InternalWifi,
            None => UsbRouteTarget::Unknown,
        };
    }

    if *board == BoardModel::R36sV30 || has_wifi_power_driver {
        return match usb_route_mode {
            Some("device" | "external_device") => UsbRouteTarget::ExternalDevice,
            Some("host" | "off") => UsbRouteTarget::ExternalOtg,
            _ if wifi_power_onboard == Some("none") => UsbRouteTarget::Disabled,
            _ => UsbRouteTarget::SharedOtgBus,
        };
    }

    if all_ports_disabled {
        return UsbRouteTarget::Disabled;
    }

    if board.is_r36_family() || has_dt_usb_ports {
        return UsbRouteTarget::DirectOtg;
    }

    if !external_otg_devices.is_empty() || vbus_enabled == Some(true) {
        return UsbRouteTarget::DirectOtg;
    }

    UsbRouteTarget::Unknown
}

fn existing_dir(primary: &Path, fallback: &Path) -> Option<PathBuf> {
    if primary.exists() {
        Some(primary.to_path_buf())
    } else if fallback.exists() {
        Some(fallback.to_path_buf())
    } else {
        None
    }
}

fn matches_vid_pid(dev: &UsbDevice, pair: (&str, &str)) -> bool {
    dev.vendor_id.eq_ignore_ascii_case(pair.0) && dev.product_id.eq_ignore_ascii_case(pair.1)
}

fn is_v30_onboard_wifi(
    dev: &UsbDevice,
    usb_route_mode: Option<&str>,
    onboard_hint: Option<&str>,
) -> bool {
    if matches!(
        usb_route_mode,
        Some("host" | "off" | "device" | "external_device")
    ) {
        return false;
    }
    match onboard_hint {
        Some("none") => return false,
        Some(hint) if hint.starts_with("rtl8xxxu ") => {
            let vid_pid = format!("{}:{}", dev.vendor_id, dev.product_id);
            return vid_pid.eq_ignore_ascii_case(hint.trim_start_matches("rtl8xxxu ").trim());
        }
        Some(hint) if hint.starts_with("hub ") || hint.starts_with("unsupported ") => {
            return false;
        }
        _ => {}
    }
    matches_vid_pid(dev, RTL8188EU_VID_PID)
        || (dev.vendor_id.eq_ignore_ascii_case("0bda")
            && dev.drivers.iter().any(|d| {
                d.eq_ignore_ascii_case("rtl8xxxu")
                    || d.eq_ignore_ascii_case("r8188eu")
                    || d.to_ascii_lowercase().starts_with("rtw88")
            }))
}

fn is_otg_vbus_regulator(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "vcc_host" | "vcc-host" | "otg_switch" | "otg-switch" | "usb0_vbus" | "usb0-vbus"
    )
}

fn read_vcc_host_status(class_dir: &Path, summary_path: &Path) -> RegulatorStatus {
    if let Ok(entries) = fs::read_dir(class_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(name) = read_optional_trimmed(&dir.join("name")) else {
                continue;
            };
            if is_otg_vbus_regulator(&name) {
                let state = read_optional_trimmed(&dir.join("state"));
                let enabled =
                    state
                        .as_deref()
                        .and_then(|s| match s.to_ascii_lowercase().as_str() {
                            "enabled" => Some(true),
                            "disabled" => Some(false),
                            _ => None,
                        });
                let microvolts =
                    read_optional_trimmed(&dir.join("microvolts")).and_then(|s| s.parse().ok());
                let num_users =
                    read_optional_trimmed(&dir.join("num_users")).and_then(|s| s.parse().ok());
                return RegulatorStatus {
                    found: true,
                    name,
                    state,
                    enabled,
                    microvolts,
                    num_users,
                };
            }
        }
    }

    if let Some(status) = read_optional_trimmed(summary_path)
        .as_deref()
        .and_then(parse_regulator_summary_vcc_host)
    {
        return status;
    }

    RegulatorStatus::default()
}

/// Extracts `vcc_host` entry from `/sys/kernel/debug/regulator/regulator_summary`.
pub fn parse_regulator_summary_vcc_host(summary: &str) -> Option<RegulatorStatus> {
    for line in summary.lines() {
        let trimmed = line.trim();
        let mut cols = trimmed.split_whitespace();
        let Some(name) = cols.next() else {
            continue;
        };
        if !is_otg_vbus_regulator(name) {
            continue;
        }
        // Columns in regulator_summary:
        // name  use  bypass  ena  min_uV  max_uV  load_uA
        // Note: formats vary slightly by kernel; parse defensively.
        let use_cnt = cols.next().and_then(|s| s.parse::<u32>().ok());
        let _bypass = cols.next();
        let ena = cols.next().and_then(|s| match s {
            "Y" | "1" | "enabled" => Some(true),
            "N" | "0" | "disabled" => Some(false),
            _ => None,
        });
        let microvolts = cols.next().and_then(|s| {
            let trimmed = s.trim_end_matches("uV");
            trimmed.parse::<u64>().ok()
        });
        return Some(RegulatorStatus {
            found: true,
            name: name.to_string(),
            state: ena.map(|on| if on { "enabled" } else { "disabled" }.to_string()),
            enabled: ena,
            microvolts,
            num_users: use_cnt,
        });
    }
    None
}

#[cfg(target_os = "linux")]
fn query_iwd_active() -> Option<bool> {
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["is-active", "--quiet", "iwd"]);
    let out = gizlet_base::process::isolate_child(&mut cmd)
        .output()
        .ok()?;
    Some(out.status.success())
}

#[cfg(not(target_os = "linux"))]
fn query_iwd_active() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempTree {
        root: PathBuf,
    }

    impl TempTree {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("gizlet-usb-route-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn paths(&self) -> UsbRoutePaths {
            UsbRoutePaths {
                compatible: self.root.join("dt/compatible"),
                model: self.root.join("dt/model"),
                usb_route_bus: self.root.join("bus/r36-usb-route"),
                usb_route_platform: self.root.join("platform/r36-usb-route"),
                wifi_power_bus: self.root.join("bus/r36-wifi-power"),
                wifi_power_platform: self.root.join("platform/r36-wifi-power"),
                debug_gpio: self.root.join("debug/gpio"),
                regulator_class: self.root.join("class/regulator"),
                regulator_summary: self.root.join("debug/regulator_summary"),
                usb_devices: self.root.join("usb/devices"),
                usb_modes_dir: self.root.join("run/usb-modes"),
                dt_usb_ports: self.root.join("dt/gizlet-usb-ports"),
                iwd_active_override: Some(false),
            }
        }

        fn write(&self, rel: &str, bytes: &[u8]) {
            let p = self.root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write_mock_usb(
        tree: &TempTree,
        dev: &str,
        vid: &str,
        pid: &str,
        product: &str,
        driver: &str,
    ) {
        tree.write(&format!("usb/devices/{dev}/idVendor"), vid.as_bytes());
        tree.write(&format!("usb/devices/{dev}/idProduct"), pid.as_bytes());
        tree.write(&format!("usb/devices/{dev}/product"), product.as_bytes());
        tree.write(&format!("usb/devices/{dev}/speed"), b"480");
        if !driver.is_empty() {
            tree.write(
                &format!("usb/devices/{dev}/{dev}:1.0/driver/{driver}/uevent"),
                b"",
            );
        }
    }

    #[test]
    fn probes_max2_internal_wifi_vs_external_otg() {
        let tree = TempTree::new("max2");
        tree.write(
            "dt/compatible",
            b"gameconsole,r36max-1024\0gameconsole,eeclone\0rockchip,rk3326\0",
        );
        tree.write("dt/model", b"R36MAX2 (1024x768)\0");
        tree.write("bus/r36-usb-route/mode", b"disabled\n");
        tree.write(
            "debug/gpio",
            b"gpiochip0: GPIOs 512-543, parent: platform/ff240000.gpio, gpio0:\n gpio-519 (                    |select              ) out lo \n",
        );
        tree.write("class/regulator/regulator.5/name", b"vcc_host\n");
        tree.write("class/regulator/regulator.5/state", b"disabled\n");
        tree.write("class/regulator/regulator.5/microvolts", b"5000000\n");
        tree.write("class/regulator/regulator.5/num_users", b"0\n");
        write_mock_usb(&tree, "1-1", "a69c", "88dc", "AIC8800DC", "aic8800");

        let mut paths = tree.paths();
        paths.iwd_active_override = Some(true);
        let rep = probe_with(&paths);
        assert_eq!(rep.board, BoardModel::R36Max2);
        assert!(rep.has_usb_route_driver);
        assert_eq!(rep.internal_wifi_forced, Some(true));
        assert_eq!(rep.route_target, UsbRouteTarget::InternalWifi);
        assert_eq!(rep.vbus.enabled, Some(false));
        assert_eq!(rep.vbus.microvolts, Some(5_000_000));
        assert_eq!(
            rep.internal_wifi_usb.as_ref().map(|d| d.vid_pid.as_str()),
            Some("a69c:88dc")
        );
        assert!(rep.route_value(false).contains("Internal Wi-Fi"));
        assert!(rep.vbus_value(true).contains("关闭"));

        // Switch mux to External OTG with ESP32-S31 plugged in.
        tree.write("bus/r36-usb-route/mode", b"host\n");
        tree.write(
            "debug/gpio",
            b"gpiochip0: GPIOs 512-543, gpio0:\n gpio-519 (|select) out hi\n",
        );
        tree.write("class/regulator/regulator.5/state", b"enabled\n");
        tree.write("class/regulator/regulator.5/num_users", b"1\n");
        let _ = fs::remove_dir_all(tree.root.join("usb/devices/1-1"));
        write_mock_usb(&tree, "1-1", "303a", "4002", "ESP32-S31", "cdc_acm");

        let rep2 = probe_with(&paths);
        assert_eq!(rep2.route_target, UsbRouteTarget::ExternalOtg);
        assert_eq!(rep2.route_value(true), "外部 OTG (GPIO0_A7=高)");
        assert_eq!(rep2.route_value(false), "External OTG (GPIO0_A7=HI)");
        assert_eq!(rep2.vbus.enabled, Some(true));
        assert_eq!(rep2.external_otg_devices[0].vid_pid, "303a:4002");
        assert!(rep2.vbus_value(false).contains("OTG 303a:4002"));

        // Switch mux to External Device mode (GPIO0_A7 high, VBUS OFF).
        tree.write("bus/r36-usb-route/mode", b"device\n");
        tree.write("class/regulator/regulator.5/state", b"disabled\n");
        tree.write("class/regulator/regulator.5/num_users", b"0\n");
        let rep3 = probe_with(&paths);
        assert_eq!(rep3.route_target, UsbRouteTarget::ExternalDevice);
        assert_eq!(rep3.vbus.enabled, Some(false));
        assert!(rep3.route_value(true).contains("USB 连接电脑"));
    }

    #[test]
    fn probes_r36s_v30_shared_bus_and_regulator_summary_fallback() {
        let tree = TempTree::new("v30");
        tree.write(
            "dt/compatible",
            b"gameconsole,r36s-v30\0gameconsole,r36s\0rockchip,rk3326\0",
        );
        tree.write("dt/model", b"Game Console R36S V30\0");
        tree.write("bus/r36-wifi-power/mode", b"disabled\n");
        tree.write(
            "debug/regulator_summary",
            b"   vcc5v0_sys                  2    0  Y   5000000 5000000\n   otg_switch                  0    0  N   5000000 5000000\n",
        );
        write_mock_usb(&tree, "1-1", "0bda", "0179", "RTL8188EU", "r8188eu");

        let rep = probe_with(&tree.paths());
        assert_eq!(rep.board, BoardModel::R36sV30);
        assert!(rep.has_wifi_power_driver);
        assert_eq!(rep.route_target, UsbRouteTarget::SharedOtgBus);
        assert!(rep.vbus.found);
        assert_eq!(rep.vbus.enabled, Some(false));
        assert_eq!(rep.vbus.num_users, Some(0));
        assert_eq!(
            rep.internal_wifi_usb.as_ref().map(|d| d.vid_pid.as_str()),
            Some("0bda:0179")
        );

        // Quiesced onboard RTL8188EU in USB Device mode (LDO9 kept on, mode=device).
        tree.write("bus/r36-wifi-power/mode", b"device\n");
        let _ = fs::remove_dir_all(tree.root.join("usb/devices/1-1"));
        let rep_dev = probe_with(&tree.paths());
        assert_eq!(rep_dev.route_target, UsbRouteTarget::ExternalDevice);
        assert_eq!(rep_dev.internal_wifi_forced, Some(false));
        assert!(rep_dev.internal_wifi_usb.is_none());

        // Host mode on V30 (LDO9 off, otg_switch 5V ON; no GPIO0_A7 mux).
        tree.write("bus/r36-wifi-power/mode", b"host\n");
        let rep_host = probe_with(&tree.paths());
        assert_eq!(rep_host.route_target, UsbRouteTarget::ExternalOtg);
        assert_eq!(rep_host.route_value(true), "外部 OTG (主机模式)");
        assert_eq!(rep_host.route_value(false), "External OTG (Host)");
        assert!(!rep_host.route_value(true).contains("GPIO0_A7"));
        assert!(!rep_host.route_value(false).contains("GPIO0_A7"));
        assert_eq!(rep_host.internal_wifi_forced, Some(false));

        // Alternate Realtek rtl8xxxu onboard chip (0bda:8179) recognized via onboard_device/driver.
        tree.write("bus/r36-wifi-power/mode", b"disabled\n");
        tree.write("bus/r36-wifi-power/onboard_device", b"rtl8xxxu 0bda:8179\n");
        write_mock_usb(&tree, "1-1", "0bda", "8179", "802.11n NIC", "rtl8xxxu");
        let rep_8179 = probe_with(&tree.paths());
        assert_eq!(rep_8179.route_target, UsbRouteTarget::SharedOtgBus);
        assert_eq!(
            rep_8179.internal_wifi_usb.as_ref().map(|d| d.vid_pid.as_str()),
            Some("0bda:8179")
        );

        // Wi-Fi-less board sharing r36s-v30.dtb (onboard_device=none) reports Disabled cleanly.
        let _ = fs::remove_dir_all(tree.root.join("usb/devices/1-1"));
        tree.write("bus/r36-wifi-power/onboard_device", b"none\n");
        let rep_none = probe_with(&tree.paths());
        assert_eq!(rep_none.route_target, UsbRouteTarget::Disabled);
        assert!(rep_none.internal_wifi_usb.is_none());

        // External Realtek dongle attached in Host mode on a Wi-Fi-less board must be classified
        // as an external OTG peripheral rather than onboard Wi-Fi.
        tree.write("bus/r36-wifi-power/mode", b"host\n");
        write_mock_usb(&tree, "1-1", "0bda", "8179", "802.11n NIC", "rtl8xxxu");
        let rep_ext_rtl = probe_with(&tree.paths());
        assert_eq!(rep_ext_rtl.route_target, UsbRouteTarget::ExternalOtg);
        assert!(rep_ext_rtl.internal_wifi_usb.is_none());
        assert_eq!(rep_ext_rtl.external_otg_devices.len(), 1);
        assert_eq!(rep_ext_rtl.external_otg_devices[0].vid_pid, "0bda:8179");
    }

    #[test]
    fn probes_r36s_v22_direct_otg_disabled_and_host() {
        let tree = TempTree::new("v22");
        tree.write(
            "dt/compatible",
            b"gameconsole,r36s-v22\0gameconsole,r35s\0gameconsole,r36s\0rockchip,rk3326\0",
        );
        tree.write("dt/model", b"Game Console R36S V22\0");
        tree.write("dt/gizlet-usb-ports/port-otg/label", b"otg\0");
        tree.write("run/usb-modes/port-otg.mode", b"disabled\n");
        tree.write("class/regulator/regulator.5/name", b"vcc_host\n");
        tree.write("class/regulator/regulator.5/state", b"disabled\n");
        tree.write("class/regulator/regulator.5/microvolts", b"5000000\n");
        tree.write("class/regulator/regulator.5/num_users", b"0\n");

        let rep_disabled = probe_with(&tree.paths());
        assert_eq!(
            rep_disabled.board,
            BoardModel::Other("Game Console R36S V22".to_string())
        );
        assert!(!rep_disabled.has_usb_route_driver);
        assert!(!rep_disabled.has_wifi_power_driver);
        assert_eq!(rep_disabled.route_target, UsbRouteTarget::Disabled);
        assert_eq!(rep_disabled.vbus.name, "vcc_host");
        assert_eq!(rep_disabled.vbus.enabled, Some(false));

        // Switch OTG port to Host mode (vcc_host 5 V enabled via GPIO0_PB7).
        tree.write("run/usb-modes/port-otg.mode", b"host\n");
        tree.write("class/regulator/regulator.5/state", b"enabled\n");
        tree.write("class/regulator/regulator.5/num_users", b"1\n");
        write_mock_usb(&tree, "1-1", "1a40", "0101", "USB 2.0 Hub", "hub");

        let rep_host = probe_with(&tree.paths());
        assert_eq!(rep_host.route_target, UsbRouteTarget::DirectOtg);
        assert_eq!(rep_host.route_value(true), "直连 OTG");
        assert_eq!(rep_host.route_value(false), "Direct OTG");
        assert_eq!(rep_host.vbus.enabled, Some(true));
        assert_eq!(rep_host.external_otg_devices.len(), 1);
        assert_eq!(rep_host.external_otg_devices[0].vid_pid, "1a40:0101");
    }
}
