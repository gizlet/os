//! A fixed report for computers and `GIZLET_FAKE_DEVICES=1`.

use std::collections::BTreeMap;
use std::time::SystemTime;

use crate::diagnostics::format_utc_timestamp;

use super::model::{
    AdcDeviceInfo, BacklightInfo, BlockDeviceInfo, BoardSection, ComputeSection, ConnectivitySection, CpuPolicyInfo,
    DevfreqInfo, DisplaySection, DrmConnectorInfo, HardwareReport, I2cDeviceInfo, InputDeviceDiag, LedDiag, MmcIosInfo,
    NetInterfaceDiag, PeripheralsSection, PowerSection, PowerSupplyInfo, ReportMeta, RfkillDiag, SleepSection,
    StorageSection, ThermalInfo, UBootSection, UsbDeviceDiag, WakeupDeviceInfo, REPORT_SCHEMA_VERSION,
};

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
    services.insert("ssh.service".into(), "active".into());
    services.insert("systemd-resolved.service".into(), "active".into());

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
            ip_addrs: vec!["2: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> inet 192.168.1.42/24".into()],
            ip_routes: vec!["default via 192.168.1.1 dev wlan0 proto dhcp src 192.168.1.42".into()],
            ip_neigh: vec!["192.168.1.1 dev wlan0 lladdr [REDACTED_MAC] REACHABLE".into()],
            listening_ports: vec!["LISTEN 0 128 0.0.0.0:22 0.0.0.0:*".into()],
            resolved_status: Vec::new(),
            wifi_station: vec![
                "[wlan0]".into(),
                "State                 connected".into(),
                "Connected network     [REDACTED]".into(),
            ],
            services,
            failed_units: Vec::new(),
            network_journal: Vec::new(),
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
