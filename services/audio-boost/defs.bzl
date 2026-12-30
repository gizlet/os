"""Builds the speaker boost's LADSPA plugin in the build VM."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")

def _ladspa_plugin_impl(ctx):
    out = ctx.outputs.out
    sources = [f for f in ctx.files.srcs if f.extension == "c"]
    if not sources:
        fail("srcs must contain at least one C file")
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {f: f.basename for f in ctx.files.srcs},
        outputs = [out],
        command = [
            "gcc",
            "-std=c11",
            "-shared",
            "-fPIC",
            "-DPIC",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fvisibility=hidden",
            "-ffile-prefix-map=/in/=",
            "-Wl,-soname," + out.basename,
            "-Wl,--as-needed",
            "-static-libgcc",
            "-s",
            "-o",
            "/out/" + out.path.removeprefix(ctx.bin_dir.path + "/" + ctx.label.package + "/"),
        ] + ["/in/" + f.basename for f in sources],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch), "TZ": "UTC"},
        cpus = 2,
        mem = 1024,
        mnemonic = "LadspaPlugin",
        progress_message = "Building LADSPA plugin %{output} in the build VM",
    )
    return [DefaultInfo(files = depset([out]))]

ladspa_plugin = rule(
    implementation = _ladspa_plugin_impl,
    doc = "Compiles an AArch64 Linux LADSPA v1.1 plugin shared library in the build VM.",
    attrs = KRUN_ATTRS | {
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "srcs": attr.label_list(mandatory = True, allow_files = [".c", ".h"]),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
    },
)
