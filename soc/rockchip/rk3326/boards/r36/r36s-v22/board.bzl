"""R36S V22 (manual selection only) image inputs."""

BOARD = struct(
    path = "r36/r36s-v22",
    name = "r36s-v22",
    label = "R36S V22",
    hint = {
        "en": "Manual select · GPIO0_PB7 OTG 5V (incl. 1a40:0101 hub batch · Panel 4 & 0)",
        "zh-CN": "手动选择 · GPIO0_PB7 OTG 5V 供电（含板载 1a40:0101 Hub 批次 · Panel 4/0）",
        "zh-TW": "手動選擇 · GPIO0_PB7 OTG 5V 供電（含內建 1a40:0101 Hub 批次 · Panel 4/0）",
        "ja": "手動選択・GPIO0_PB7 OTG 5V 給電（1a40:0101 ハブ搭載ロット含む・Panel 4/0）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "r36s-v22.dtb",
    dts = "gizlet-r36s-v22.dts",
    panels = [],
    bases = ["rk3326-device-group-r36.dtsi", "rk3326-gameconsole-r36s.dts", "rk3326-gameconsole-r3xs.dtsi"],
    patches = [],
    disk_rules = ["90-r36s-v22-disks.rules"],
)
