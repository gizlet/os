"""R36MAX2 image inputs and boot identification."""

VARIANT = struct(
    name = "r36-max2",
    detect = {"hwrev": "rg351v"},
    root = "/dev/mmcblk1p2",
    dtb = "r36max-1024.dtb",
    dts = "gizlet-r36max-1024.dts",
    panels = ["panels/r36-max2-panel.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    disk_rules = ["90-r36-max2-disks.rules"],
)
