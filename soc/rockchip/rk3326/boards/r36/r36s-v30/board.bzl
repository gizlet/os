"""R36S V30 image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36s-v30",
    name = "r36s-v30",
    label = "R36S / R36S V30",
    hint = {
        "en": "Original dual-RAM (incl. R36S-V12) & V30 (Panel 0 & 4 / onboard Wi-Fi)",
        "zh-CN": "原版双内存（含原版 R36S-V12）与 V30（Panel 0 & 4 / 板载 Wi-Fi）",
        "zh-TW": "原版雙記憶體（含原版 R36S-V12）與 V30（Panel 0 & 4 / 內建 Wi-Fi）",
        "ja": "初代デュアルRAM（初代 R36S-V12 含む）& V30（Panel 0 & 4 / 内蔵Wi-Fi）",
    },
    detect = {"hwrev": "r33s"},
    root = "PARTUUID=36335030-02",
    dtb = "r36s-v30.dtb",
    dts = "gizlet-r36s-v30.dts",
    panels = ["r36s-v30-panel.dtsi", "r36s-panel0-st7703.dtsi"],
    bases = ["rk3326-device-group-r36.dtsi", "rk3326-gameconsole-r36s.dts", "rk3326-gameconsole-r3xs.dtsi"],
    patches = [],
    builtin_sources = {"wifi-power.c": "drivers/usb/misc/r36s-v30-wifi-power.c"},
    disk_rules = ["90-r36s-v30-disks.rules"],
    legacy_models = ["Game Console R36S"],
)
