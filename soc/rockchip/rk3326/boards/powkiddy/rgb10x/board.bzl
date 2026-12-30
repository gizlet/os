"""Powkiddy RGB10X (manual selection only) image inputs."""

BOARD = struct(
    path = "powkiddy/rgb10x",
    name = "rgb10x",
    label = "Powkiddy RGB10X",
    hint = {
        "en": "Manual select · community profile (3.5\" 640x480 horizontal · single stick · NV3051D & ST7703)",
        "zh-CN": "手动选择 · 社区适配（3.5 寸 640×480 横版 · 单摇杆 · 兼容 NV3051D/ST7703 屏）",
        "zh-TW": "手動選擇 · 社群適配（3.5 吋 640×480 橫版 · 單搖桿 · 相容 NV3051D/ST7703 螢幕）",
        "ja": "手動選択・コミュニティ対応（3.5インチ 640×480 横型・シングルスティック・NV3051D/ST7703）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "rgb10x.dtb",
    dts = "gizlet-rgb10x.dts",
    panels = ["rgb10x-panel-nv3051d.dtsi", "rgb10x-panel-st7703.dtsi"],
    bases = [
        "rk3326-odroid-go.dtsi",
        "retrogame_joypad_s2_f1.dtsi",
        "rk3326-device-group-r36.dtsi",
        "rk3326-powkiddy-rgb10x.dts",
    ],
    patches = [],
    disk_rules = ["90-r36-rgb10x-disks.rules"],
)
