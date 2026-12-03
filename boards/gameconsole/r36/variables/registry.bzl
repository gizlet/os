"""Hardware profiles included in the R36 image, with the fallback first."""

load(":variables/r36-max2/variant.bzl", MAX2 = "VARIANT")
load(":variables/r36s-v30/variant.bzl", V30 = "VARIANT")

def _registered(profiles):
    for field in ["name", "hwrev", "dtb"]:
        values = [getattr(profile, field) for profile in profiles]
        if len(values) != len(depset(values).to_list()):
            fail("Duplicate R36 profile " + field)
    for field in ["panels", "disk_rules"]:
        paths = [path for profile in profiles for path in getattr(profile, field)]
        if len(paths) != len(depset(paths).to_list()):
            fail("R36 profiles need distinct " + field + " paths")
    return profiles

VARIANTS = _registered([V30, MAX2])

def variant_file(profile, filename):
    return "variables/%s/%s" % (profile.name, filename)

DISK_RULES = {
    "//boards/gameconsole/r36:" + variant_file(profile, filename): "usr/lib/udev/rules.d/" + filename
    for profile in VARIANTS
    for filename in profile.disk_rules
}
