"""Allwinner A133 / A133P board profiles packaged into the shared A133 image."""

_ROOT = "PARTUUID=41313333-02"

BOARDS = [
    struct(
        path = "trimui/brick-pro",
        name = "trimui-brick-pro",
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
