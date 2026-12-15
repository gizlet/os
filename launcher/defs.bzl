"""Builds the launcher for Gizlet OS in the build VM."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")

def _repo_relative(f):
    """The file's path inside its repository."""
    root = f.owner.workspace_root
    return f.path.removeprefix(f.root.path + "/").removeprefix(root + "/") if root else f.short_path

def _gizlet_launcher_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.name)
    inputs = {ctx.file._script: "build_card.sh"}
    for f in ctx.files.srcs:
        inputs[f] = "launcher/" + f.short_path.removeprefix(ctx.label.package + "/")
    for f in ctx.files._crates:
        inputs[f] = _repo_relative(f)
    for f in ctx.files._rust:
        inputs[f] = "rust/" + _repo_relative(f)
    if ctx.file.g31_pin:
        if not ctx.attr.testonly or ctx.file.raylib.extension != "a":
            fail("the G31 Launcher requires its private static raylib and a test-only target")
        inputs[ctx.file.g31_pin] = "graphics.sha256"
        inputs[ctx.file.raylib] = "raylib/libraylib.a"
    else:
        inputs[ctx.file.raylib] = "raylib/libraylib.so"
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [out, ctx.outputs.cli],
        command = ["/bin/sh", "/in/build_card.sh", out.basename, ctx.outputs.cli.basename],
        env = {
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
            "HOME": "/tmp",
            "GIZLET_RELEASE_VERSION": ctx.var.get("gizlet_release_version", ""),
        },
        cpus = 4,
        mem = 6144,
        mnemonic = "LauncherCargo",
        progress_message = "Building the launcher %{output} in the build VM",
    )
    return [DefaultInfo(files = depset([out]), executable = out)]

gizlet_launcher = rule(
    implementation = _gizlet_launcher_impl,
    doc = "Builds the launcher and its CLI for AArch64 Gizlet OS.",
    attrs = KRUN_ATTRS | {
        "cli": attr.output(mandatory = True),
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_crates": attr.label(default = Label("@launcher_crates//:vendor")),
        "raylib": attr.label(default = Label("//runtime:raylib"), allow_single_file = True),
        "g31_pin": attr.label(allow_single_file = [".sha256"]),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_rust": attr.label(default = Label("@rust_aarch64_linux//:toolchain")),
        "_script": attr.label(default = Label(":build_card.sh"), allow_single_file = True),
    },
)
