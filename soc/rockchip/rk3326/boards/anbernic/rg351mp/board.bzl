"""Anbernic RG351MP (manual selection only) image inputs."""

BOARD = struct(
    path = "anbernic/rg351mp",
    name = "rg351mp",
    label = "Anbernic RG351MP",
    hint = {
        "en": "Manual select · community profile (3.5\" 640x480 horizontal · dual sticks)",
        "zh-CN": "手动选择 · 社区适配（3.5 寸 640×480 横版 · 双摇杆）",
        "zh-TW": "手動選擇 · 社群適配（3.5 吋 640×480 橫版 · 雙搖桿）",
        "ja": "手動選択・コミュニティ対応（3.5インチ 640×480 横型・デュアルスティック）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "rg351mp.dtb",
    dts = "gizlet-rg351mp.dts",
    panels = ["rg351mp-panel-nv3051d.dtsi"],
    bases = ["rk3326-device-group-r36.dtsi", "rk3326-gameconsole-r36s.dts", "rk3326-gameconsole-r3xs.dtsi"],
    patches = [],
    disk_rules = ["90-r36-rg351mp-disks.rules"],
)
