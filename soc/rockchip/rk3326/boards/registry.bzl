"""Hardware board profiles included in the RK3326 image, with the fallback first."""

load(":boards/anbernic/rg351mp/board.bzl", RG351MP = "BOARD")
load(":boards/anbernic/rg351v/board.bzl", RG351V = "BOARD")
load(":boards/kinhank/k36/board.bzl", K36 = "BOARD")
load(":boards/powkiddy/rgb10max1/board.bzl", RGB10MAX1 = "BOARD")
load(":boards/powkiddy/rgb10max2/board.bzl", RGB10MAX2 = "BOARD")
load(":boards/powkiddy/rgb10x/board.bzl", RGB10X = "BOARD")
load(":boards/powkiddy/rgb20s/board.bzl", RGB20S = "BOARD")
load(":boards/r36/r36-g80ca/board.bzl", G80CA = "BOARD")
load(":boards/r36/r36-max2/board.bzl", MAX2 = "BOARD")
load(":boards/r36/r36s-v12/board.bzl", V12 = "BOARD")
load(":boards/r36/r36s-v20/board.bzl", V20 = "BOARD")
load(":boards/r36/r36s-v22/board.bzl", V22 = "BOARD")
load(":boards/r36/r36s-v30/board.bzl", V30 = "BOARD")
load(":boards/xifan/dc35v/board.bzl", DC35V = "BOARD")

def _registered(profiles):
    for field in ["path", "name", "dtb"]:
        values = [getattr(profile, field) for profile in profiles]
        if len(values) != len(depset(values).to_list()):
            fail("Duplicate RK3326 board profile " + field)
    earlier = []
    for idx, profile in enumerate(profiles):
        if not profile.path or profile.path.startswith("/") or ".." in profile.path.split("/"):
            fail("Invalid board path for %s: %s" % (profile.name, profile.path))
        if not profile.dtb.endswith(".dtb") or "/" in profile.dtb or ".." in profile.dtb or profile.dtb != profile.dtb.lower():
            fail("Invalid lowercase single-segment DTB filename for %s: %s" % (profile.name, profile.dtb))
        if not getattr(profile, "label", ""):
            fail("Missing display label for " + profile.name)
        hint = getattr(profile, "hint", None)
        if not hint or any([not hint.get(loc) for loc in ["en", "zh-CN", "zh-TW", "ja"]]):
            fail("Missing localized hint (en, zh-CN, zh-TW, ja) for " + profile.name)
        if profile.detect == None:
            if idx == 0:
                fail("Fallback RK3326 board profile %s must define boot detection" % profile.name)
        else:
            if not profile.detect:
                fail("Empty boot detection for %s; use None for manual-only selection" % profile.name)
            for key, value in profile.detect.items():
                if key not in ["hwrev", "dtb_name", "gizlet_emmc", "gizlet_emmc_mb", "gizlet_emmc_size", "gizlet_lcd_rst"] or not value or "'" in value or "\n" in value:
                    fail("Invalid U-Boot detection field or value for %s: %s" % (profile.name, key))
            for previous in earlier:
                if all([profile.detect.get(key) == value for key, value in previous.detect.items()]):
                    fail("%s would always match before %s" % (previous.name, profile.name))
            earlier.append(profile)
    for field in ["panels", "disk_rules"]:
        paths = [path for profile in profiles for path in getattr(profile, field)]
        if len(paths) != len(depset(paths).to_list()):
            fail("RK3326 board profiles need distinct " + field + " paths")
    return profiles

BOARDS = _registered([V30, MAX2, V12, G80CA, V20, V22, K36, RG351V, RG351MP, RGB20S, RGB10X, RGB10MAX1, RGB10MAX2, DC35V])

def board_file(profile, filename):
    return "boards/%s/%s" % (profile.path, filename)

def board_paths(field):
    return {
        "//soc/rockchip/rk3326:" + board_file(profile, name): destination
        for profile in BOARDS
        for name, destination in getattr(profile, field, {}).items()
    }

DISK_RULES = {
    "//soc/rockchip/rk3326:" + board_file(profile, filename): "usr/lib/udev/rules.d/" + filename
    for profile in BOARDS
    for filename in profile.disk_rules
}
