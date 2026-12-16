"""Hardware board profiles included in the RK3326 image, with the fallback first."""

load(":boards/r36/k36/board.bzl", K36 = "BOARD")
load(":boards/r36/r36-g80ca/board.bzl", G80CA = "BOARD")
load(":boards/r36/r36-max2/board.bzl", MAX2 = "BOARD")
load(":boards/r36/r36s-v12/board.bzl", V12 = "BOARD")
load(":boards/r36/r36s-v20/board.bzl", V20 = "BOARD")
load(":boards/r36/r36s-v30/board.bzl", V30 = "BOARD")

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
        overclock = getattr(profile, "overclock", {})
        if type(overclock) != "dict":
            fail("Invalid overclock spec for %s" % profile.name)
        for kind, spec in overclock.items():
            if kind not in ["cpu", "gpu"] or type(spec) != "dict":
                fail("Invalid overclock domain for %s: %s" % (profile.name, kind))
            opp = spec.get("opp", "")
            default_mhz = spec.get("default_mhz", 0)
            max_mhz = spec.get("max_mhz", 0)
            if (type(opp) != "string" or not opp.startswith("/opp-table-") or
                any([ch not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/-_@." for ch in opp.elems()])):
                fail("Invalid overclock OPP path for %s.%s: %s" % (profile.name, kind, opp))
            if type(default_mhz) != "int" or type(max_mhz) != "int" or default_mhz <= 0 or max_mhz <= default_mhz:
                fail("Invalid overclock frequencies for %s.%s" % (profile.name, kind))
    for field in ["panels", "disk_rules"]:
        paths = [path for profile in profiles for path in getattr(profile, field)]
        if len(paths) != len(depset(paths).to_list()):
            fail("RK3326 board profiles need distinct " + field + " paths")
    return profiles

BOARDS = _registered([V30, MAX2, V12, G80CA, V20, K36])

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
