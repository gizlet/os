"""Build the opt-in G31 Mesa libraries on arm64."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")

def _g31_driver_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".tar")
    inputs = {
        ctx.file._archive: "mesa.tar.xz",
        ctx.file._script: "build.sh",
        ctx.file._patch: "g31-batch.patch",
    }
    if ctx.attr.profile == "image":
        inputs[ctx.file._size_patch] = "g31-size.patch"
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [out],
        command = ["/bin/sh", "/in/build.sh", out.basename, ctx.attr.profile],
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
        "profile": attr.string(mandatory = True, values = ["image", "o3"]),
        "_archive": attr.label(default = Label("@mesa//:mesa-26.2.8.tar.xz"), allow_single_file = True),
        "_patch": attr.label(default = Label(":patches/g31-batch.patch"), allow_single_file = True),
        "_size_patch": attr.label(default = Label(":patches/g31-size.patch"), allow_single_file = True),
        "_rootfs": attr.label(default = Label(":build_root"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":build.sh"), allow_single_file = True),
    },
)
