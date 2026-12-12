"""Hardware profiles included in the R36 image, with the fallback first."""

load(":variables/g80c/variant.bzl", G80C = "VARIANT")
load(":variables/r36-max2/variant.bzl", MAX2 = "VARIANT")
load(":variables/r36s-v12/variant.bzl", V12 = "VARIANT")
load(":variables/r36s-v20/variant.bzl", V20 = "VARIANT")
load(":variables/r36s-v30/variant.bzl", V30 = "VARIANT")

def _registered(profiles):
    for field in ["name", "dtb"]:
        values = [getattr(profile, field) for profile in profiles]
        if len(values) != len(depset(values).to_list()):
            fail("Duplicate R36 profile " + field)
    earlier = []
    for profile in profiles:
        if not profile.detect:
            fail("Missing boot detection for " + profile.name)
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
            fail("R36 profiles need distinct " + field + " paths")
    return profiles

VARIANTS = _registered([V30, MAX2, V12, G80C, V20])

def variant_file(profile, filename):
    return "variables/%s/%s" % (profile.name, filename)

def variant_paths(field):
    return {
        "//boards/gameconsole/r36:" + variant_file(profile, name): destination
        for profile in VARIANTS
        for name, destination in getattr(profile, field, {}).items()
    }

DISK_RULES = {
    "//boards/gameconsole/r36:" + variant_file(profile, filename): "usr/lib/udev/rules.d/" + filename
    for profile in VARIANTS
    for filename in profile.disk_rules
}
