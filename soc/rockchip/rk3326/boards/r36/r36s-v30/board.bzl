"""R36S V30 image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36s-v30",
    name = "r36s-v30",
    label = "R36S / R36S V30",
    hint = {
        "en": "Original Panel 0 & Panel 4 / V30 (dual RAM / onboard Wi-Fi)",
        "zh-CN": "原版 Panel 0 & Panel 4 / V30（双内存颗粒 / 板载 Wi-Fi）",
        "zh-TW": "原版 Panel 0 & Panel 4 / V30（雙記憶體顆粒 / 板載 Wi-Fi）",
        "ja": "オリジナル Panel 0 & Panel 4 / V30（デュアルRAM / 内蔵Wi-Fi）",
    },
    detect = {"hwrev": "r33s"},
    root = "PARTUUID=36335030-02",
    dtb = "r36s-v30.dtb",
    dts = "gizlet-r36s-v30.dts",
    panels = ["r36s-v30-panel.dtsi", "r36s-panel0-st7703.dtsi"],
    bases = ["rk3326-device-group-r36.dtsi", "rk3326-gameconsole-r36s.dts", "rk3326-gameconsole-r3xs.dtsi"],
    patches = [],
    builtin_sources = {"wifi-power.c": "drivers/usb/misc/r36s-v30-wifi-power.c"},
    files = {"iwd-route.conf": "usr/lib/systemd/system/iwd.service.d/r36v30-route.conf"},
    disk_rules = ["90-r36s-v30-disks.rules"],
    overclock = {
        "cpu": {"opp": "/opp-table-0/opp-1416000000", "default_mhz": 1296, "max_mhz": 1416},
        "gpu": {"opp": "/opp-table-1/opp-560000000", "default_mhz": 480, "max_mhz": 560},
    },
    legacy_models = ["Game Console R36S"],
)
