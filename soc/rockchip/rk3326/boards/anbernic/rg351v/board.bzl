"""Anbernic RG351V (manual selection only) image inputs."""

BOARD = struct(
    path = "anbernic/rg351v",
    name = "rg351v",
    label = "Anbernic RG351V",
    hint = {
        "en": "Manual select · community profile (3.5\" 640x480 vertical · Panel 1 & 2 · onboard Wi-Fi)",
        "zh-CN": "手动选择 · 社区适配（3.5 寸 640×480 竖版 · 兼容 P1/P2 屏 · 板载 Wi-Fi）",
        "zh-TW": "手動選擇 · 社群適配（3.5 吋 640×480 豎版 · 相容 P1/P2 螢幕 · 板載 Wi-Fi）",
        "ja": "手動選択・コミュニティ対応（3.5インチ 640×480 縦型・Panel 1/2・内蔵Wi-Fi）",
    },
    detect = None,
    root = "PARTUUID=36335030-02",
    dtb = "rg351v.dtb",
    dts = "gizlet-rg351v.dts",
    panels = ["rg351v-panel1-nv3051d.dtsi", "rg351v-panel2-st7703.dtsi"],
    bases = ["rk3326-odroid-go.dtsi", "rk3326-anbernic-rg351v.dts"],
    patches = [],
    builtin_sources = {"oshpb-hid.c": "drivers/hid/hid-rg351v-oshpb.c"},
    disk_rules = ["90-r36-rg351v-disks.rules"],
)
