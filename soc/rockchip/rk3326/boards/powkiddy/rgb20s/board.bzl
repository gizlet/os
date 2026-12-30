"""Powkiddy RGB20S (manual selection only) image inputs."""

BOARD = struct(
    path = "powkiddy/rgb20s",
    name = "rgb20s",
    label = "Powkiddy RGB20S",
    hint = {
        "en": "Manual select · community profile (3.5\" 640x480 vertical · dual sticks · NV3051D & ST7703)",
        "zh-CN": "手动选择 · 社区适配（3.5 寸 640×480 竖版 · 双摇杆 · 兼容 NV3051D/ST7703 屏）",
        "zh-TW": "手動選擇 · 社群適配（3.5 吋 640×480 豎版 · 雙搖桿 · 相容 NV3051D/ST7703 螢幕）",
        "ja": "手動選択・コミュニティ対応（3.5インチ 640×480 縦型・デュアルスティック・NV3051D/ST7703）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "rgb20s.dtb",
    dts = "gizlet-rgb20s.dts",
    panels = ["rgb20s-panel-nv3051d.dtsi", "rgb20s-panel-st7703.dtsi"],
    bases = ["rk3326-odroid-go.dtsi", "rk3326-powkiddy-rgb20s.dts"],
    patches = [],
    disk_rules = ["90-r36-rgb20s-disks.rules"],
)
