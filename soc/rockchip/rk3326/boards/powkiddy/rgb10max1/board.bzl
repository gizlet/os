"""Powkiddy RGB10 Max 1 (manual selection only) image inputs."""

BOARD = struct(
    path = "powkiddy/rgb10max1",
    name = "rgb10max1",
    label = "Powkiddy RGB10 Max 1",
    hint = {
        "en": "Manual select · community profile (5\" 854x480 rotated ST7701 · dual sticks · single TF)",
        "zh-CN": "手动选择 · 社区适配（5 寸 854×480 竖屏横装 ST7701 · 双摇杆 · 单卡槽）",
        "zh-TW": "手動選擇 · 社群適配（5 吋 854×480 豎螢幕橫裝 ST7701 · 雙搖桿 · 單卡槽）",
        "ja": "手動選択・コミュニティ対応（5インチ 854×480 回転ST7701・デュアルスティック・単TF）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "rgb10max1.dtb",
    dts = "gizlet-rgb10max1.dts",
    panels = [],
    bases = [
        "rk3326-odroid-go.dtsi",
        "retrogame_joypad_s2_f1.dtsi",
    ],
    patches = [],
    disk_rules = [],
)
