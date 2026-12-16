"""R36S-V20 (Clone Type 1) image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36s-v20",
    name = "r36s-v20",
    label = "R36S V20",
    hint = {
        "en": "Clone Type 1 · no eMMC (R36S-V20 2025-05-18)",
        "zh-CN": "Clone Type 1 · 无内置存储（R36S-V20 2025-05-18）",
        "zh-TW": "Clone Type 1 · 無內建儲存（R36S-V20 2025-05-18）",
        "ja": "Clone Type 1 · eMMC なし（R36S-V20 2025-05-18）",
    },
    detect = {"hwrev": "rg351v", "gizlet_emmc": "no", "gizlet_lcd_rst": "b7"},
    root = "PARTUUID=36335030-02",
    dtb = "r36s-v20.dtb",
    dts = "gizlet-r36s-v20.dts",
    panels = ["r36s-v20-panel8-st7703.dtsi", "r36s-v20-panel9-nv3051d.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    disk_rules = ["90-r36-v20-disks.rules"],
    overclock = {
        "cpu": {"opp": "/opp-table-0/opp-1200000000", "default_mhz": 1008, "max_mhz": 1200},
        "gpu": {"opp": "/opp-table-1/opp-560000000", "default_mhz": 480, "max_mhz": 560},
    },
)
