use super::*;
use std::fs;

#[test]
fn redacts_secrets_macs_public_ips_and_ipv6_while_keeping_private_ipv4_and_hw_fields() {
    let raw = "\
os_version=Gizlet OS v0.12.10 (Linux 7.1.2)
usb.1-1 id=0bda:0179 prod=802.11n NIC
net wlx112233445566 addr=192.168.1.42/24 gw=10.0.0.1 ll=169.254.1.2 dns=127.0.0.53 lan=100.64.0.1 corp=172.16.0.5 bind=0.0.0.0:22
public wan=203.0.113.5 dns2=8.8.8.8 out_of_range=172.32.0.1 cgnat_out=100.128.0.1
inet6 fe80::1a2b:3c4d:5e6f:7890%wlx112233445566/64 and 2001:db8::1 and [::]:22
mac=aa:bb:cc:dd:ee:ff
iwctl --passphrase supersecret connect HomeWiFi
            Connected network     My Home Mesh 5G
Connected network: OfficeCorp
ssid=MyHomeNet psk=hunter2, ok=1
password=\"one two three\" ssid=\"My Home WiFi\" ok=2
ssid=Coffee Shop 5G psk=pass word! ok=3
iwd[301]: event: connect-info, ssid: My Home Mesh 5G, bss: aa:bb:cc:dd:ee:ff, signal: -58
iwd[301]: event: connect-info, ssid: My Home:Mesh, bssid: 11:22:33:44:55:66
";
    let out = redact_text(raw);
    assert!(out.contains("v0.12.10 (Linux 7.1.2)"));
    assert!(out.contains("0bda:0179"));
    assert!(out.contains("wlx[REDACTED]"));
    // Private / local IPv4 addresses are preserved for LAN/Mesh debugging.
    assert!(out.contains("192.168.1.42/24"));
    assert!(out.contains("10.0.0.1"));
    assert!(out.contains("169.254.1.2"));
    assert!(out.contains("127.0.0.53"));
    assert!(out.contains("100.64.0.1"));
    assert!(out.contains("172.16.0.5"));
    assert!(out.contains("0.0.0.0:22"));
    assert!(out.contains("[::]:22"));
    // Public IPv4, IPv6, MACs, SSIDs, and secrets are redacted.
    assert!(out.contains("wan=[REDACTED_IP]"));
    assert!(out.contains("dns2=[REDACTED_IP]"));
    assert!(out.contains("out_of_range=[REDACTED_IP]"));
    assert!(out.contains("cgnat_out=[REDACTED_IP]"));
    assert!(out.contains("[REDACTED_IPV6]"));
    assert!(out.contains("[REDACTED_MAC]"));
    assert!(out.contains("Connected network     [REDACTED]"));
    assert!(out.contains("Connected network: [REDACTED]"));
    assert!(out.contains("event: connect-info, ssid: [REDACTED], bss: [REDACTED_MAC], signal: -58"));
    assert!(out.contains("event: connect-info, ssid: [REDACTED], bssid: [REDACTED_MAC]"));
    assert!(out.contains("ok=1"));
    assert!(out.contains("ok=2"));
    assert!(out.contains("ok=3"));
    // Redaction must be idempotent across repeated passes.
    assert_eq!(redact_text(&out), out);
    for leaked in [
        "112233445566",
        "203.0.113.5",
        "8.8.8.8",
        "172.32.0.1",
        "100.128.0.1",
        "fe80::1a2b",
        "2001:db8::1",
        "aa:bb:cc:dd:ee:ff",
        "11:22:33:44:55:66",
        "supersecret",
        "My Home Mesh 5G",
        "My Home:Mesh",
        "OfficeCorp",
        "MyHomeNet",
        "hunter2",
        "one two",
        "three",
        "Home WiFi",
        "Coffee",
        "Shop",
        "word!",
    ] {
        assert!(!out.contains(leaked), "leaked {leaked} in:\n{out}");
    }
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
    fs::write(dir.join("boot/freq.txt"), "cpu_min=816\ncpu_max=1296\ngpu_min=200\ngpu_max=600\nram_min=328\nram_max=768\n").unwrap();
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
        network_journal_override: Some(
            "iwd[301]: Roamed to aa:bb:cc:dd:ee:ff addr=192.168.1.42 wan=203.0.113.9\n".into(),
        ),
        run_commands: false,
        ..ReportPaths::for_prefix(&dir.join("prefix"))
    };

    let report = collect_from(&paths);
    assert_eq!(report.board.detected, "R36S V30");
    assert_eq!(report.uboot.hwrev.as_deref(), Some("r33s"));
    assert_eq!(report.uboot.gizlet_select_mode.as_deref(), Some("manual"));
    assert_eq!(report.uboot.gizlet_select_file.as_deref(), Some("r36s-v30.dtb"));
    assert_eq!(report.uboot.gizlet_dtb.as_deref(), Some("dtbs/r36s-v30.dtb"));
    assert_eq!(
        report.uboot.active_overrides,
        vec![
            "dtbs/selection.txt=r36s-v30.dtb",
            "freq.txt(cpu=816-1296,gpu=200-600,ram=328-768)",
        ]
    );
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
    assert!(text.contains("-- network & ssh journal"));
    assert!(text.contains("192.168.1.42"));
    assert!(text.contains("wan=[REDACTED_IP]"));
    assert!(!text.contains("203.0.113.9"));
    assert!(!text.contains("aa:bb:cc:dd:ee:ff"));
    assert!(text.contains("display ID fe 52 02"));
    assert!(text.contains("gizlet_dtb=dtbs/r36s-v30.dtb"));
    assert!(!text.contains("001122334455"));

    let boot_diag = dir.join("boot/diagnostics");
    fs::create_dir_all(&boot_diag).unwrap();
    fs::write(boot_diag.join("hw-20261201-000000.txt"), "legacy").unwrap();
    fs::write(boot_diag.join("compat-20261201-000000.log"), "legacy").unwrap();

    // Writing only hw-report.txt must prune legacy hw-*.txt while preserving unrelated legacy compat-*.log.
    let saved = save_snapshot(&report, &dir.join("prefix"), Some(&dir.join("boot"))).unwrap();
    assert!(saved.data_path.is_file());
    assert_eq!(
        saved.boot_path.as_deref(),
        Some(std::path::Path::new("GIZLETBOOT/diagnostics/hw-report.txt"))
    );
    let mut created: Vec<String> = fs::read_dir(&boot_diag)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    created.sort();
    assert_eq!(created, vec!["compat-20261201-000000.log", "hw-report.txt"]);

    // Writing compatibility-test.log prunes legacy compat-*.log while preserving hw-report.txt.
    write_boot_file(crate::compatibility::BOOT_LOG_NAME, b"log", Some(&dir.join("boot"))).unwrap();
    let mut after_compat: Vec<String> = fs::read_dir(&boot_diag)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    after_compat.sort();
    assert_eq!(after_compat, vec!["compatibility-test.log", "hw-report.txt"]);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn command_timeout_kills_stalled_probe_and_returns_none() {
    use std::time::{Duration, Instant};

    let ok = super::probes::run_command_bounded_timeout("sh", &["-c", "printf 'ok\\n'"], 1024, Duration::from_secs(2));
    assert_eq!(ok.as_deref(), Some("ok\n"));

    let start = Instant::now();
    let timed_out =
        super::probes::run_command_bounded_timeout("sh", &["-c", "sleep 5"], 1024, Duration::from_millis(150));
    assert_eq!(timed_out, None);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "timed-out command took too long: {:?}",
        start.elapsed()
    );
}

#[test]
fn select_mixer_card_prefers_onboard_codec_over_hdmi_and_usb() {
    let dir = std::env::temp_dir().join(format!("gizlet-mixer-card-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);

    // Case 1: RK3566 layout (card0 HDMI, card1 rk817ext).
    let rk3566 = dir.join("rk3566");
    fs::create_dir_all(rk3566.join("card0/pcm0p")).unwrap();
    fs::create_dir_all(rk3566.join("card1/pcm0p")).unwrap();
    fs::write(rk3566.join("card0/id"), "rockchiphdmi0\n").unwrap();
    fs::write(rk3566.join("card1/id"), "rk817ext\n").unwrap();
    assert_eq!(super::probes::select_mixer_card(&rk3566).as_deref(), Some("1"));

    // Case 2: USB DAC (card0) + HDMI (card1) + onboard codec (card2).
    let usb_first = dir.join("usb_first");
    fs::create_dir_all(usb_first.join("card0/pcm0p")).unwrap();
    fs::create_dir_all(usb_first.join("card1/pcm0p")).unwrap();
    fs::create_dir_all(usb_first.join("card2/pcm0p")).unwrap();
    fs::write(usb_first.join("card0/id"), "Audio\n").unwrap();
    fs::write(usb_first.join("card0/usbid"), "3302:29e3\n").unwrap();
    fs::write(usb_first.join("card1/id"), "rockchiphdmi0\n").unwrap();
    fs::write(usb_first.join("card2/id"), "rk817ext\n").unwrap();
    assert_eq!(super::probes::select_mixer_card(&usb_first).as_deref(), Some("2"));

    // Case 3: USB-only fallback still returns card0 instead of None.
    let usb_only = dir.join("usb_only");
    fs::create_dir_all(usb_only.join("card0")).unwrap();
    fs::write(usb_only.join("card0/id"), "Audio\n").unwrap();
    fs::write(usb_only.join("card0/usbid"), "3302:29e3\n").unwrap();
    assert_eq!(super::probes::select_mixer_card(&usb_only).as_deref(), Some("0"));

    let _ = fs::remove_dir_all(&dir);
}
