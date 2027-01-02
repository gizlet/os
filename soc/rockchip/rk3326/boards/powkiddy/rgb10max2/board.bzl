"""Powkiddy RGB10Max2 (manual selection only) image inputs."""

BOARD = struct(
    path = "powkiddy/rgb10max2",
    name = "rgb10max2",
    label = "Powkiddy RGB10Max2",
    hint = {
        "en": "Manual select · community profile (5\" 854x480 rotated ST7701S 2-lane DSI · dual sticks · onboard Wi-Fi/BT)",
        "zh-CN": "手动选择 · 社区适配（5 寸 854×480 竖屏横装 ST7701S 双通道屏 · 双摇杆 · 板载 Wi-Fi/蓝牙）",
        "zh-TW": "手動選擇 · 社群適配（5 吋 854×480 豎螢幕橫裝 ST7701S 雙通道螢幕 · 雙搖桿 · 板載 Wi-Fi/藍牙）",
        "ja": "手動選択・コミュニティ対応（5インチ 854×480 回転ST7701S 2-lane DSI・デュアルスティック・内蔵Wi-Fi/BT）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "rgb10max2.dtb",
    dts = "gizlet-rgb10max2.dts",
    panels = ["rgb10max2-panel-st7701s.dtsi"],
    bases = [
        "rk3326-odroid-go.dtsi",
        "retrogame_joypad_s2_f1.dtsi",
    ],
    patches = [],
    disk_rules = [],
)
