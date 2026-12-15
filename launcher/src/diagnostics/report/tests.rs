use super::*;
use std::fs;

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
