"""R36MAX2 image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36-max2",
    name = "r36-max2",
    label = "R36MAX2",
    hint = {
        "en": "1024x768 screen · 4 GB eMMC · onboard Wi-Fi",
        "zh-CN": "1024×768 屏 · 4 GB 内置 eMMC · 板载 Wi-Fi",
        "zh-TW": "1024×768 螢幕 · 4 GB 內建 eMMC · 板載 Wi-Fi",
        "ja": "1024×768 画面 · 4 GB eMMC · 内蔵Wi-Fi",
    },
    detect = {"hwrev": "rg351v", "gizlet_emmc": "yes", "gizlet_emmc_size": "4g", "gizlet_lcd_rst": "d3"},
    root = "/dev/mmcblk1p2",
    dtb = "r36max-1024.dtb",
    dts = "gizlet-r36max-1024.dts",
    panels = ["r36-max2-panel.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    builtin_sources = {"usb-route.c": "drivers/usb/misc/r36max2-usb-route.c"},
    files = {"iwd-route.conf": "usr/lib/systemd/system/iwd.service.d/r36max2-route.conf"},
    executables = {"route-audio": "usr/lib/gizlet/audio-jack.d/R36MAX2"},
    disk_rules = ["90-r36-max2-disks.rules"],
    overclock = {
        "cpu": {"opp": "/opp-table-0/opp-1416000000", "default_mhz": 1296, "max_mhz": 1416},
        "gpu": {"opp": "/opp-table-1/opp-560000000", "default_mhz": 480, "max_mhz": 560},
    },
)
