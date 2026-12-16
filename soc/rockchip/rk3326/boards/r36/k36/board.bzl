"""Kinhank K36 (Clone Type 1 With Amplifier, manual selection only) image inputs."""

BOARD = struct(
    path = "r36/k36",
    name = "k36",
    label = "Kinhank K36",
    hint = {
        "en": "Manual select · community profile (Clone Type 1 · external speaker amp)",
        "zh-CN": "手动选择 · 社区适配（Clone Type 1 · 外置功放）",
        "zh-TW": "手動選擇 · 社群適配（Clone Type 1 · 外置功放）",
        "ja": "手動選択・コミュニティ対応（Clone Type 1・外付けアンプ）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "k36.dtb",
    dts = "gizlet-k36.dts",
    panels = ["k36-panel8-st7703.dtsi", "k36-panel9-nv3051d.dtsi"],
    bases = ["rk3326-gameconsole-eeclone.dts"],
    patches = [],
    disk_rules = ["90-r36-k36-disks.rules"],
    overclock = {
        "cpu": {"opp": "/opp-table-0/opp-1416000000", "default_mhz": 1296, "max_mhz": 1416},
        "gpu": {"opp": "/opp-table-1/opp-560000000", "default_mhz": 480, "max_mhz": 560},
    },
)
