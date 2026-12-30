"""XiFan DC35V, manual selection until a unique boot signature is known."""

BOARD = struct(
    path = "xifan/dc35v",
    name = "dc35v",
    label = "XiFan DC35V",
    hint = {
        "en": "Manual · experimental · 640×480 · SDIO Wi-Fi",
        "zh-CN": "手动选择 · 实验性适配 · 640×480 · SDIO 无线网卡",
        "zh-TW": "手動選擇 · 實驗性適配 · 640×480 · SDIO 無線網卡",
        "ja": "手動選択・試験対応・640×480・SDIO Wi-Fi",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "dc35v.dtb",
    dts = "gizlet-dc35v.dts",
    panels = ["dc35v-panel.dtsi"],
    bases = ["rk3326-xifan-dc35v.dts", "rk3326-power-leds.dtsi"],
    patches = [],
    executables = {"route-audio": "usr/lib/gizlet/audio-jack.d/DC35V"},
    disk_rules = ["90-dc35v-disks.rules"],
)
