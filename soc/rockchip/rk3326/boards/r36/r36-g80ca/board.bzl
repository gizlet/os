"""G80C / G80CA (Clone Type 2) image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36-g80ca",
    name = "g80c",
    label = "G80C / G80CA",
    hint = {
        "en": "Clone Type 2 · no eMMC (G80C / G80CA-MB V1.1–V1.3)",
        "zh-CN": "Clone Type 2 · 无内置存储（G80C / G80CA-MB V1.1–V1.3）",
        "zh-TW": "Clone Type 2 · 無內建儲存（G80C / G80CA-MB V1.1–V1.3）",
        "ja": "Clone Type 2 · eMMC なし（G80C / G80CA-MB V1.1–V1.3）",
    },
    detect = {"hwrev": "rg351v", "gizlet_emmc": "no", "gizlet_lcd_rst": "d3"},
    root = "PARTUUID=36335030-02",
    dtb = "g80c.dtb",
    dts = "gizlet-g80c.dts",
    panels = ["g80c-panel8-st7703.dtsi", "g80c-panel9-nv3051d.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    disk_rules = ["90-r36-g80c-disks.rules"],
    overclock = {
        "cpu": {"opp": "/opp-table-0/opp-1416000000", "default_mhz": 1296, "max_mhz": 1416},
        "gpu": {"opp": "/opp-table-1/opp-560000000", "default_mhz": 480, "max_mhz": 560},
    },
)
