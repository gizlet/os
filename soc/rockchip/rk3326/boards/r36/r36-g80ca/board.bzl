"""G80C / G80CA (Clone Type 2) image inputs and boot identification."""

BOARD = struct(
    path = "r36/r36-g80ca",
    name = "g80c",
    detect = {"hwrev": "rg351v", "gizlet_emmc": "no", "gizlet_lcd_rst": "d3"},
    root = "PARTUUID=36335030-02",
    dtb = "g80c.dtb",
    dts = "gizlet-g80c.dts",
    panels = ["g80c-panel8-st7703.dtsi", "g80c-panel9-nv3051d.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    disk_rules = ["90-r36-g80c-disks.rules"],
)
