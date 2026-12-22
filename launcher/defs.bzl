"""Builds and tests the launcher for Gizlet OS in the build VM."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action", "krun_test")

def _repo_relative(f):
    """The file's path inside its repository."""
    root = f.owner.workspace_root
    return f.path.removeprefix(f.root.path + "/").removeprefix(root + "/") if root else f.short_path

def _inputs(ctx, script):
    """The guest's /in, as card_env.sh expects it, with `script` in it."""
    inputs = {ctx.file._script: script, ctx.file._env: "card_env.sh"}
    for f in ctx.files.srcs:
        inputs[f] = "launcher/" + f.short_path.removeprefix(ctx.label.package + "/")
    for f in ctx.files._crates:
        inputs[f] = _repo_relative(f)
    for f in ctx.files._rust:
        inputs[f] = "rust/" + _repo_relative(f)
    inputs[ctx.file._raylib] = "raylib/libraylib.so"
    return inputs

def _gizlet_launcher_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.name)
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = _inputs(ctx, "build_card.sh"),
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

_ATTRS = KRUN_ATTRS | {
    "srcs": attr.label_list(mandatory = True, allow_files = True),
    "_crates": attr.label(default = Label("@launcher_crates//:vendor")),
    "_env": attr.label(default = Label(":card_env.sh"), allow_single_file = True),
    "_raylib": attr.label(default = Label("//runtime:raylib"), allow_single_file = True),
    "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
    "_rust": attr.label(default = Label("@rust_aarch64_linux//:toolchain")),
}

gizlet_launcher = rule(
    implementation = _gizlet_launcher_impl,
    doc = "Builds the launcher and its CLI for AArch64 Gizlet OS.",
    attrs = _ATTRS | {
        "cli": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_script": attr.label(default = Label(":build_card.sh"), allow_single_file = True),
    },
)

def _gizlet_launcher_test_impl(ctx):
    inputs = _inputs(ctx, "test_card.sh")
    inputs[ctx.file._zram_script] = "gizlet-zram"
    return krun_test(
        ctx,
        command = ["/bin/sh", "/in/test_card.sh"],
        inputs = inputs,
        env = {
            "LC_ALL": "C",
            "TZ": "UTC",
            "HOME": "/tmp",
            "GIZLET_ZRAM_SCRIPT": "/in/gizlet-zram",
        },
        cpus = 4,
        mem = 8192,
    )

gizlet_launcher_test = rule(
    implementation = _gizlet_launcher_test_impl,
    doc = """Runs the launcher's tests (`cargo test`) in the build VM.

They are built as the card's launcher is, with the same Rust, crates and
features and Gizlet runtime 1's raylib, but unoptimized, and run as nobody
(see test_card.sh).""",
    attrs = _ATTRS | {
        "_script": attr.label(default = Label(":test_card.sh"), allow_single_file = True),
        "_zram_script": attr.label(default = Label("//rootfs:usr/lib/gizlet/gizlet-zram"), allow_single_file = True),
    },
    test = True,
)
