"""R36S V30 image inputs and boot identification."""

VARIANT = struct(
    name = "r36s-v30",
    detect = {"hwrev": "r33s"},
    root = "PARTUUID=36335030-02",
    dtb = "r36s.dtb",
    dts = "gizlet-r36s-v30.dts",
    panels = ["panels/r36s-v30-panel.dtsi"],
    bases = ["rk3326-device-group-r36.dtsi", "rk3326-gameconsole-r36s.dts", "rk3326-gameconsole-r3xs.dtsi"],
    patches = [],
    disk_rules = ["90-r36s-v30-disks.rules"],
)
