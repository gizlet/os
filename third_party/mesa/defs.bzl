"""Build the opt-in G31 Mesa libraries on arm64."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")

def _g31_driver_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".tar")
    inputs = {
        ctx.file._archive: "mesa.tar.xz",
        ctx.file._script: "build.sh",
        ctx.file._app_profile: "01-zenith-panfrost.conf",
        ctx.file._credits: "CREDITS.md",
    }
    for patch in ctx.files.patches:
        inputs[patch] = "patches/" + patch.basename
    pgo = "off"
    lto = "0"
    if ctx.attr.profile == "image":
        inputs[ctx.file._size_patch] = "g31-size.patch"
    else:
        pgo = ctx.var.get("gizlet_g31_pgo", "off")
        lto = ctx.var.get("gizlet_g31_lto", "0")
        if pgo not in ["off", "generate", "use"] or lto not in ["0", "1"]:
            fail("Use gizlet_g31_pgo=off|generate|use and gizlet_g31_lto=0|1")
        if pgo == "use" and not ctx.files.training:
            fail("Missing local .gcda counters. See third_party/mesa/README.md")
        for counter in ctx.files.training:
            inputs[counter] = counter.short_path.removeprefix(ctx.label.package + "/")
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [out],
        command = ["/bin/sh", "/in/build.sh", out.basename, ctx.attr.profile, pgo, lto],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": "1704067200", "TZ": "UTC", "PYTHONHASHSEED": "0"},
        cpus = 6,
        mem = 6144,
        mnemonic = "MesaPanfrost",
        progress_message = "Building the Mali-G31 Mesa driver %{output}",
    )
    return [DefaultInfo(files = depset([out]))]

g31_driver = rule(
    implementation = _g31_driver_impl,
    attrs = KRUN_ATTRS | {
        "patches": attr.label_list(mandatory = True, allow_empty = False, allow_files = [".patch"]),
        "training": attr.label_list(allow_files = [".gcda"]),
        "profile": attr.string(mandatory = True, values = ["image", "o3"]),
        "_archive": attr.label(default = Label("@mesa//:mesa-26.3.2.tar.xz"), allow_single_file = True),
        "_app_profile": attr.label(default = Label(":patches/zenith/01-zenith-panfrost.conf"), allow_single_file = True),
        "_credits": attr.label(default = Label(":patches/zenith/CREDITS.md"), allow_single_file = True),
        "_size_patch": attr.label(default = Label(":patches/g31-size.patch"), allow_single_file = True),
        "_rootfs": attr.label(default = Label(":build_root"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":build.sh"), allow_single_file = True),
    },
)

def _test_support_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".tar")
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {ctx.file._archive: "mesa.tar.xz", ctx.file._script: "test_support.sh"},
        outputs = [out],
        command = ["/bin/sh", "/in/test_support.sh", out.basename],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": "1704067200", "TZ": "UTC", "PYTHONHASHSEED": "0"},
        mnemonic = "MesaTestSupport",
    )
    return [DefaultInfo(files = depset([out]))]

mesa_test_support = rule(
    implementation = _test_support_impl,
    attrs = KRUN_ATTRS | {
        "_archive": attr.label(default = Label("@mesa//:mesa-26.3.2.tar.xz"), allow_single_file = True),
        "_rootfs": attr.label(default = Label(":build_root"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":test_support.sh"), allow_single_file = True),
    },
)
