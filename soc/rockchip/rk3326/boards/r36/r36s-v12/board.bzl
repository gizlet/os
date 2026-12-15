"""R36S-V12 (Clone Type 2 With Amplifier, 8 GB eMMC) image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36s-v12",
    name = "r36s-v12",
    label = "R36S V12",
    hint = {
        "en": "Clone Type 2 · 8 GB eMMC · external speaker amp",
        "zh-CN": "Clone Type 2 · 8 GB 内置 eMMC · 外置功放",
        "zh-TW": "Clone Type 2 · 8 GB 內建 eMMC · 外置功放",
        "ja": "Clone Type 2 · 8 GB eMMC · 外付けアンプ",
    },
    detect = {"hwrev": "rg351v", "gizlet_emmc": "yes", "gizlet_emmc_size": "8g", "gizlet_lcd_rst": "d3"},
    root = "PARTUUID=36335030-02",
    dtb = "r36s-v12.dtb",
    dts = "gizlet-r36s-v12.dts",
    panels = ["r36s-v12-panel8-st7703.dtsi", "r36s-v12-panel9-nv3051d.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    executables = {"route-audio": "usr/lib/gizlet/audio-jack.d/R36SV12"},
    disk_rules = ["90-r36-v12-disks.rules"],
)
