"""Allwinner A133 / A133P board profiles packaged into the shared A133 image."""

_ROOT = "PARTUUID=41313333-02"

BOARDS = [
    struct(
        path = "trimui/brick-pro",
        name = "trimui-brick-pro",
        label = "TRIMUI Brick Pro",
        hint = {
            "en": "4.0\" 1024x768 vertical · TG4040 (A133P)",
            "zh-CN": "4.0 寸 1024x768 竖版 · TG4040（A133P）",
            "zh-TW": "4.0 吋 1024x768 豎版 · TG4040（A133P）",
            "ja": "4.0インチ 1024x768 縦型 · TG4040（A133P）",
        },
        root = _ROOT,
        dtb = "sun50i-a133-trimui-brick-pro.dtb",
        dts = "sun50i-a133-trimui-brick-pro.dts",
        model = "TRIMUI Brick Pro",
        disk_rules = ["90-a133-disks.rules"],
    ),
]

def board_file(profile, filename):
    return "boards/%s/%s" % (profile.path, filename)

def board_paths(field):
    return {}

DISK_RULES = {
    "//soc/allwinner/a133:boards/trimui/brick-pro/90-a133-disks.rules": "usr/lib/udev/rules.d/90-a133-disks.rules",
}
