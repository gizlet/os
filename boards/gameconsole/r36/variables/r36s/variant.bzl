"""R36S image inputs and boot identification."""

VARIANT = struct(
    name = "r36s",
    hwrev = "r33s",
    root = "PARTUUID=36335030-02",
    dtb = "r36s.dtb",
    dts = "gizlet-r36s.dts",
    panels = ["panels/r36s-panel0.dtsi", "panels/r36s-v30-panel4.dtsi"],
    bases = ["rk3326-device-group-r36.dtsi", "rk3326-gameconsole-r36s.dts", "rk3326-gameconsole-r3xs.dtsi"],
    patches = ["r36s-display-probe.patch"],
    disk_rules = ["90-r36s-disks.rules"],
)
