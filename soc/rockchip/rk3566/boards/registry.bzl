"""Anbernic Rockchip RK3566 (RG353 family) board profiles packaged into the shared RK3566 image.

The default profile (Anbernic RG353V) is first. Select any RG353 model via
`dtbs/selection.txt` on GIZLETBOOT (legacy empty `force-<dtb-stem>` root files
remain supported for compatibility). Mainline U-Boot (`anbernic-rgxx3-rk3566`)
auto-detects the MIPI DSI panel revision (v1 NV3051D vs v2 ST7703) at boot and
patches `/dsi@fe060000/panel@0` in `ft_board_setup()`.
"""

_ROOT = "PARTUUID=33353636-02"

def _board(name, dtb, dts, model, label, hint):
    return struct(
        path = "anbernic/rg353",
        name = name,
        label = label,
        hint = hint,
        root = _ROOT,
        dtb = dtb,
        dts = dts,
        model = model,
        disk_rules = ["90-rk3566-disks.rules"] if name == "rg353v" else [],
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
        "rg353v",
        "rg353v.dtb",
        "gizlet-rg353v.dts",
        "Anbernic RG353V",
        "Anbernic RG353V",
        _hint(
            "3.5\" 640x480 vertical · 2 GB RAM, touch, eMMC",
            "3.5 寸 640x480 竖版 · 2 GB 内存、触屏、eMMC",
            "3.5 吋 640x480 豎版 · 2 GB 記憶體、觸控、eMMC",
            "3.5インチ 640x480 縦型 · 2 GB RAM・タッチ・eMMC",
        ),
    ),
    _board(
        "rg353vs",
        "rg353vs.dtb",
        "gizlet-rg353vs.dts",
        "Anbernic RG353VS",
        "Anbernic RG353VS",
        _hint(
            "3.5\" 640x480 vertical · 1 GB RAM, Linux-only",
            "3.5 寸 640x480 竖版 · 1 GB 内存、纯 Linux 版",
            "3.5 吋 640x480 豎版 · 1 GB 記憶體、純 Linux 版",
            "3.5インチ 640x480 縦型 · 1 GB RAM・Linux専用",
        ),
    ),
    _board(
        "rg353m",
        "rg353m.dtb",
        "gizlet-rg353m.dts",
        "Anbernic RG353M",
        "Anbernic RG353M",
        _hint(
            "3.5\" 640x480 horizontal · metal shell, 2 GB RAM, touch",
            "3.5 寸 640x480 横版 · 金属机身、2 GB 内存、触屏",
            "3.5 吋 640x480 橫版 · 金屬機身、2 GB 記憶體、觸控",
            "3.5インチ 640x480 横型 · メタル筐体・2 GB RAM・タッチ",
        ),
    ),
    _board(
        "rg353p",
        "rg353p.dtb",
        "gizlet-rg353p.dts",
        "Anbernic RG353P",
        "Anbernic RG353P",
        _hint(
            "3.5\" 640x480 horizontal · SNES-style, 2 GB RAM, touch",
            "3.5 寸 640x480 横版 · SFC 造型、2 GB 内存、触屏",
            "3.5 吋 640x480 橫版 · SFC 造型、2 GB 記憶體、觸控",
            "3.5インチ 640x480 横型 · 2 GB RAM・タッチ・eMMC",
        ),
    ),
    _board(
        "rg353ps",
        "rg353ps.dtb",
        "gizlet-rg353ps.dts",
        "Anbernic RG353PS",
        "Anbernic RG353PS",
        _hint(
            "3.5\" 640x480 horizontal · SNES-style, 1 GB RAM, Linux-only",
            "3.5 寸 640x480 横版 · SFC 造型、1 GB 内存、纯 Linux 版",
            "3.5 吋 640x480 橫版 · SFC 造型、1 GB 記憶體、純 Linux 版",
            "3.5インチ 640x480 横型 · 1 GB RAM・Linux専用",
        ),
    ),
]

def board_file(profile, filename):
    return "boards/%s/%s" % (profile.path, filename)

def board_paths(field):
    return {}

DISK_RULES = {
    "//soc/rockchip/rk3566:boards/anbernic/rg353/90-rk3566-disks.rules": "usr/lib/udev/rules.d/90-rk3566-disks.rules",
}
