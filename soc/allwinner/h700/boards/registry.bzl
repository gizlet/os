"""Anbernic Allwinner H700 board profiles packaged into the shared H700 image.

The default profile (RG35XX Plus) is first. Select any profile or panel
revision via `dtbs/selection.txt` on GIZLETBOOT (legacy empty
`force-<dtb-stem>` root files remain supported for compatibility).
"""

H700_DISK_SIGNATURE = "48373030"
H700_LPDDR3_DISK_SIGNATURE = "48373033"

_ROOT = "PARTUUID=" + H700_DISK_SIGNATURE + "-02"
_LPDDR3_ROOT = "PARTUUID=" + H700_LPDDR3_DISK_SIGNATURE + "-02"

def _board(name, dtb, model, label, hint, root = _ROOT, upstream = False, local_dts = False):
    return struct(
        path = "anbernic/h700",
        name = name,
        label = label,
        hint = hint,
        root = root,
        dtb = dtb,
        model = model,
        upstream = upstream,
        local_dts = local_dts,
        disk_rules = ["90-h700-disks.rules"] if name == "rg35xx-plus" else [],
    )

def _hint(en, zh_cn, zh_tw, ja):
    return {
        "en": en,
        "zh-CN": zh_cn,
        "zh-TW": zh_tw,
        "ja": ja,
    }

BOARDS = [
    _board(
        "rg35xx-plus",
        "sun50i-h700-anbernic-rg35xx-plus.dtb",
        "Anbernic RG35XX Plus",
        "Anbernic RG35XX Plus",
        _hint(
            "3.5\" 640x480 vertical · standard panel",
            "3.5 寸 640x480 竖版 · 标准屏幕",
            "3.5 吋 640x480 豎版 · 標準螢幕",
            "3.5インチ 640x480 縦型 · 標準パネル",
        ),
        upstream = True,
    ),
    _board(
        "rg35xx-plus-rev6",
        "sun50i-h700-anbernic-rg35xx-plus-rev6-panel.dtb",
        "Anbernic RG35XX Plus",
        "Anbernic RG35XX Plus (Rev6 Panel)",
        _hint(
            "3.5\" 640x480 vertical · Rev6 panel revision",
            "3.5 寸 640x480 竖版 · Rev6 屏幕版本",
            "3.5 吋 640x480 豎版 · Rev6 螢幕版本",
            "3.5インチ 640x480 縦型 · Rev6 パネル",
        ),
    ),
    _board(
        "rg35xx-h",
        "sun50i-h700-anbernic-rg35xx-h.dtb",
        "Anbernic RG35XX H",
        "Anbernic RG35XX H",
        _hint(
            "3.5\" 640x480 horizontal · standard panel",
            "3.5 寸 640x480 横版 · 标准屏幕",
            "3.5 吋 640x480 橫版 · 標準螢幕",
            "3.5インチ 640x480 横型 · 標準パネル",
        ),
        upstream = True,
    ),
    _board(
        "rg35xx-h-rev6",
        "sun50i-h700-anbernic-rg35xx-h-rev6-panel.dtb",
        "Anbernic RG35XX H",
        "Anbernic RG35XX H (Rev6 Panel)",
        _hint(
            "3.5\" 640x480 horizontal · Rev6 panel revision",
            "3.5 寸 640x480 横版 · Rev6 屏幕版本",
            "3.5 吋 640x480 橫版 · Rev6 螢幕版本",
            "3.5インチ 640x480 横型 · Rev6 パネル",
        ),
    ),
    _board(
        "rg35xx-sp",
        "sun50i-h700-anbernic-rg35xx-sp.dtb",
        "Anbernic RG35XX SP",
        "Anbernic RG35XX SP",
        _hint(
            "3.5\" 640x480 clamshell · standard panel",
            "3.5 寸 640x480 翻盖 · 标准屏幕",
            "3.5 吋 640x480 翻蓋 · 標準螢幕",
            "3.5インチ 640x480 折りたたみ · 標準パネル",
        ),
        upstream = True,
    ),
    _board(
        "rg35xx-sp-v2",
        "sun50i-h700-anbernic-rg35xx-sp-v2-panel.dtb",
        "Anbernic RG35XX SP",
        "Anbernic RG35XX SP (V2 Panel)",
        _hint(
            "3.5\" 640x480 clamshell · V2 panel revision",
            "3.5 寸 640x480 翻盖 · V2 屏幕版本",
            "3.5 吋 640x480 翻蓋 · V2 螢幕版本",
            "3.5インチ 640x480 折りたたみ · V2 パネル",
        ),
    ),
    _board(
        "rg35xx-2024",
        "sun50i-h700-anbernic-rg35xx-2024.dtb",
        "Anbernic RG35XX 2024",
        "Anbernic RG35XX 2024",
        _hint(
            "3.5\" 640x480 vertical (no Wi-Fi) · standard panel",
            "3.5 寸 640x480 竖版（无 Wi-Fi）· 标准屏幕",
            "3.5 吋 640x480 豎版（無 Wi-Fi）· 標準螢幕",
            "3.5インチ 640x480 縦型（Wi-Fiなし）· 標準パネル",
        ),
        upstream = True,
    ),
    _board(
        "rg35xx-2024-rev6",
        "sun50i-h700-anbernic-rg35xx-2024-rev6-panel.dtb",
        "Anbernic RG35XX 2024",
        "Anbernic RG35XX 2024 (Rev6 Panel)",
        _hint(
            "3.5\" 640x480 vertical (no Wi-Fi) · Rev6 panel revision",
            "3.5 寸 640x480 竖版（无 Wi-Fi）· Rev6 屏幕版本",
            "3.5 吋 640x480 豎版（無 Wi-Fi）· Rev6 螢幕版本",
            "3.5インチ 640x480 縦型（Wi-Fiなし）· Rev6 パネル",
        ),
    ),
    _board(
        "rg35xx-pro",
        "sun50i-h700-anbernic-rg35xx-pro.dtb",
        "Anbernic RG35XX Pro",
        "Anbernic RG35XX Pro",
        _hint(
            "3.5\" 640x480 vertical · dual sticks",
            "3.5 寸 640x480 竖版 · 双摇杆",
            "3.5 吋 640x480 豎版 · 雙搖桿",
            "3.5インチ 640x480 縦型 · デュアルスティック",
        ),
    ),
    _board(
        "rg40xx-h",
        "sun50i-h700-anbernic-rg40xx-h.dtb",
        "Anbernic RG40XX H",
        "Anbernic RG40XX H",
        _hint(
            "4.0\" 640x480 horizontal · standard panel",
            "4.0 寸 640x480 横版 · 标准屏幕",
            "4.0 吋 640x480 橫版 · 標準螢幕",
            "4.0インチ 640x480 横型 · 標準パネル",
        ),
        local_dts = True,
    ),
    _board(
        "rg40xx-h-v2",
        "sun50i-h700-anbernic-rg40xx-h-v2-panel.dtb",
        "Anbernic RG40XX H",
        "Anbernic RG40XX H (V2 Panel)",
        _hint(
            "4.0\" 640x480 horizontal · V2 panel revision",
            "4.0 寸 640x480 横版 · V2 屏幕版本",
            "4.0 吋 640x480 橫版 · V2 螢幕版本",
            "4.0インチ 640x480 横型 · V2 パネル",
        ),
    ),
    _board(
        "rg40xx-v",
        "sun50i-h700-anbernic-rg40xx-v.dtb",
        "Anbernic RG40XX V",
        "Anbernic RG40XX V",
        _hint(
            "4.0\" 640x480 vertical · standard panel",
            "4.0 寸 640x480 竖版 · 标准屏幕",
            "4.0 吋 640x480 豎版 · 標準螢幕",
            "4.0インチ 640x480 縦型 · 標準パネル",
        ),
        local_dts = True,
    ),
    _board(
        "rg40xx-v-v2",
        "sun50i-h700-anbernic-rg40xx-v-v2-panel.dtb",
        "Anbernic RG40XX V",
        "Anbernic RG40XX V (V2 Panel)",
        _hint(
            "4.0\" 640x480 vertical · V2 panel revision",
            "4.0 寸 640x480 竖版 · V2 屏幕版本",
            "4.0 吋 640x480 豎版 · V2 螢幕版本",
            "4.0インチ 640x480 縦型 · V2 パネル",
        ),
    ),
    _board(
        "rgcubexx",
        "sun50i-h700-anbernic-rgcubexx.dtb",
        "Anbernic RG CubeXX",
        "Anbernic RG CubeXX",
        _hint(
            "3.95\" 720x720 square · horizontal",
            "3.95 寸 720x720 方屏 · 横版",
            "3.95 吋 720x720 方螢幕 · 橫版",
            "3.95インチ 720x720 正方形 · 横型",
        ),
        local_dts = True,
    ),
    _board(
        "rg34xx",
        "sun50i-h700-anbernic-rg34xx.dtb",
        "Anbernic RG34XX",
        "Anbernic RG34XX",
        _hint(
            "3.4\" 720x480 3:2 · horizontal",
            "3.4 寸 720x480 3:2 · 横版",
            "3.4 吋 720x480 3:2 · 橫版",
            "3.4インチ 720x480 3:2 · 横型",
        ),
    ),
    _board(
        "rg34xx-sp",
        "sun50i-h700-anbernic-rg34xx-sp.dtb",
        "Anbernic RG34XX-SP",
        "Anbernic RG34XX-SP",
        _hint(
            "3.4\" 720x480 3:2 clamshell · standard panel",
            "3.4 寸 720x480 3:2 翻盖 · 标准屏幕",
            "3.4 吋 720x480 3:2 翻蓋 · 標準螢幕",
            "3.4インチ 720x480 3:2 折りたたみ · 標準パネル",
        ),
    ),
    _board(
        "rg34xx-sp-v2",
        "sun50i-h700-anbernic-rg34xx-sp-v2-panel.dtb",
        "Anbernic RG34XX-SP",
        "Anbernic RG34XX-SP (V2 Panel)",
        _hint(
            "3.4\" 720x480 3:2 clamshell · V2 panel revision",
            "3.4 寸 720x480 3:2 翻盖 · V2 屏幕版本",
            "3.4 吋 720x480 3:2 翻蓋 · V2 螢幕版本",
            "3.4インチ 720x480 3:2 折りたたみ · V2 パネル",
        ),
    ),
    _board(
        "rg28xx",
        "sun50i-h700-anbernic-rg28xx.dtb",
        "Anbernic RG28XX",
        "Anbernic RG28XX",
        _hint(
            "2.83\" 640x480 compact · horizontal",
            "2.83 寸 640x480 迷你 · 横版",
            "2.83 吋 640x480 迷你 · 橫版",
            "2.83インチ 640x480 コンパクト · 横型",
        ),
    ),
]

LPDDR3_BOARDS = [
    _board(
        p.name,
        p.dtb,
        p.model,
        p.label,
        p.hint,
        root = _LPDDR3_ROOT,
        upstream = p.upstream,
        local_dts = p.local_dts,
    )
    for p in BOARDS
]

def board_file(profile, filename):
    return "boards/%s/%s" % (profile.path, filename)

def board_paths(field):
    return {}

DISK_RULES = {
    "//soc/allwinner/h700:boards/anbernic/h700/90-h700-disks.rules": "usr/lib/udev/rules.d/90-h700-disks.rules",
}
