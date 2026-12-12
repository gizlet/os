"""R36MAX2 image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36-max2",
    name = "r36-max2",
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
)
