"""Build rules for ARM64 SoC kernels, bootloaders, and SD card images.

Each stage runs in the libkrun / namespace build root. See README.md.
Derived from GizOS tools/bazel/native/rockchip at 0ac3bfdc2bafa78bfc89965931b5ce22faeff795 (Apache-2.0, see LICENSE).
"""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")

_NATIVE = KRUN_ATTRS | {
    "source_date_epoch": attr.int(mandatory = True, doc = "Fixed Unix timestamp for the image tools."),
    "_runner": attr.label(default = Label(":runner.sh"), allow_single_file = True),
    "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
}
_SOURCE = {
    "archive": attr.label(mandatory = True, allow_single_file = True, doc = "Pinned source tarball with one leading directory."),
    "patches": attr.label_list(allow_files = True, doc = "Ordered patches applied with GNU patch -p1."),
    "patch_fuzz": attr.int(default = 0, doc = "GNU patch --fuzz. Zero requires exact context; 2 matches plain `patch`."),
}
_KBUILD = {
    "build_host": attr.string(default = "builder"),
    "build_user": attr.string(default = "builder"),
}

# Guest resources per stage: (vCPUs, MiB). The tmpfs holding the source tree
# and build directory uses most of the guest memory.
_RESOURCES = {
    "ATF": (4, 2048),
    "Kernel": (8, 8192),
    "LegacyUBoot": (4, 4096),
    "PatchedArchive": (4, 8192),
    "RockchipUBoot": (4, 4096),
    "SDImage": (2, 2048),
    "SunxiUBoot": (4, 4096),
}

PatchedArchiveInfo = provider(
    doc = "Metadata carried by a patched_archive output tarball.",
    fields = {
        "patches": "Ordered list of repo-relative patch paths applied to produce this archive.",
    },
)

def _params_line(fields):
    for field in fields:
        if "\t" in field or "\n" in field:
            fail("Runner parameters cannot hold tabs or newlines: %r" % field)
    return "\t".join(fields) + "\n"

def _stage(ctx, stage, inputs, outputs, params, mnemonic_prefix = "Soc"):
    """Runs one runner stage in the build VM.

    `params` is a list of [key, value...] entries, written one per line with
    tab-separated fields for runner.sh. Inputs appear under /in at their
    execroot paths, which is the runner's working directory. Outputs are
    written under /out at their package paths.
    """
    if ctx.attr.source_date_epoch < 0:
        fail("source_date_epoch must be nonnegative")
    out_root = ctx.bin_dir.path + "/" + ctx.label.package + "/"
    params = params + [["output", "/out/" + output.path.removeprefix(out_root)] for output in outputs]
    params_file = ctx.actions.declare_file(ctx.attr.name + ".soc-params")
    ctx.actions.write(params_file, "".join([_params_line(entry) for entry in params]))
    cpus, mem = _RESOURCES[stage]
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {f: f.path for f in [ctx.file._runner, params_file] + inputs},
        outputs = outputs,
        command = ["/bin/sh", "-c", 'cd /in && exec /bin/sh "$@"', "runner", ctx.file._runner.path, stage, params_file.path],
        env = {
            "HOME": "/tmp",
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
        },
        cpus = cpus,
        mem = mem,
        mnemonic = mnemonic_prefix + stage,
        progress_message = "%s %s stage for %%{label}" % (mnemonic_prefix, stage),
    )
    return [DefaultInfo(files = depset(outputs))]

def _source(ctx):
    return [["archive", ctx.file.archive.path]] + [["patch", f.path] for f in ctx.files.patches] + [
        ["patch_fuzz", str(ctx.attr.patch_fuzz)],
    ]

def _kbuild(ctx):
    return [["build_user", ctx.attr.build_user], ["build_host", ctx.attr.build_host]]

def _mapping(key, targets):
    entries = []
    for target, destination in targets.items():
        files = target.files.to_list()
        if len(files) != 1 or files[0].is_directory:
            fail("%s must provide exactly one file for %s" % (target.label, destination))
        entries.append([key, files[0].path, destination])
    return entries

def _patched_archive(ctx):
    base = ctx.attr.archive[PatchedArchiveInfo].patches if PatchedArchiveInfo in ctx.attr.archive else []
    applied = base + [f.short_path for f in ctx.files.patches]
    providers = _stage(
        ctx,
        "PatchedArchive",
        [ctx.file.archive] + ctx.files.patches,
        [ctx.outputs.out],
        _source(ctx),
        mnemonic_prefix = "Source",
    )
    return providers + [PatchedArchiveInfo(patches = applied)]

patched_archive = rule(
    implementation = _patched_archive,
    doc = "Unpack a single-root source archive inside the case-sensitive build VM, apply ordered patches, and repack a deterministic .tar.gz.",
    attrs = _NATIVE | _SOURCE | {
        "out": attr.output(mandatory = True, doc = "Deterministic gzip-compressed patched source tarball."),
        "source_date_epoch": attr.int(default = 1704067200, doc = "Fixed Unix timestamp for the repacked tarball."),
    },
)

def _kernel(ctx):
    params = _source(ctx) + _kbuild(ctx) + [["config", ctx.file.config.path]] + _mapping("dts", ctx.attr.dts_files) + [
        ["dts", f.path, directory + "/" + f.basename]
        for target, directory in ctx.attr.dts_dirs.items()
        for f in target.files.to_list()
    ] + [["dtb_target", target] for target in [ctx.attr.dtb_target] + ctx.attr.extra_dtb_targets] + _mapping("builtin", ctx.attr.builtin_sources)
    if len(ctx.attr.extra_dtb_targets) != len(ctx.outputs.extra_dtbs):
        fail("extra_dtb_targets and extra_dtbs must have the same length")
    inputs = [ctx.file.archive, ctx.file.config] + ctx.files.patches + ctx.files.dts_files + ctx.files.dts_dirs + ctx.files.builtin_sources
    if ctx.file.initramfs:
        inputs.append(ctx.file.initramfs)
        params.append(["initramfs", ctx.file.initramfs.path])
    outputs = [ctx.outputs.image, ctx.outputs.dtb] + ctx.outputs.extra_dtbs
    if ctx.outputs.modules_tar or ctx.files.module_archives or ctx.files.module_packagers:
        if not ctx.outputs.modules_tar:
            fail("Set modules_tar when building kernel modules")
        if len(ctx.files.module_archives) != len(ctx.files.module_packagers):
            fail("module_archives and module_packagers must have the same length")
        inputs += ctx.files.module_archives + ctx.files.module_packagers
        params.append(["build_modules", "1"])
        for packager, archive in zip(ctx.files.module_packagers, ctx.files.module_archives):
            params.append(["extra_module", packager.path, archive.path])
        outputs.append(ctx.outputs.modules_tar)
    return _stage(ctx, "Kernel", inputs, outputs, params)

soc_linux_kernel = rule(
    implementation = _kernel,
    doc = "Build an ARM64 Linux Image and selected Kbuild DTBs from a source archive.",
    attrs = _NATIVE | _SOURCE | _KBUILD | {
        "config": attr.label(mandatory = True, allow_single_file = True, doc = "Base .config for olddefconfig."),
        "dts_files": attr.label_keyed_string_dict(allow_files = True, doc = "Optional source labels mapped to paths under arch/arm64/boot/dts/."),
        "dts_dirs": attr.label_keyed_string_dict(allow_files = True, doc = "Labels whose files are installed by name into a directory under arch/arm64/boot/dts/."),
        "dtb_target": attr.string(mandatory = True, doc = "Kbuild DTB target relative to arch/arm64/boot/dts/."),
        "extra_dtb_targets": attr.string_list(doc = "Further Kbuild DTB or `.dtbo` overlay targets, built into `extra_dtbs` in order. DTBs keep their symbols for overlays."),
        "builtin_sources": attr.label_keyed_string_dict(allow_files = True, doc = "C sources, headers and firmware files mapped to source-tree paths. C files are linked into their directory as obj-y; files under firmware/ can be named in CONFIG_EXTRA_FIRMWARE with CONFIG_EXTRA_FIRMWARE_DIR=\"firmware\"."),
        "image": attr.output(mandatory = True),
        "initramfs": attr.label(allow_single_file = [".cpio"], doc = "Optional cpio archive staged as gizlet-initramfs.cpio in the kernel tree for CONFIG_INITRAMFS_SOURCE."),
        "dtb": attr.output(mandatory = True),
        "extra_dtbs": attr.output_list(),
        "module_archives": attr.label_list(allow_files = True, doc = "Out-of-tree module source archives, paired in order with module_packagers."),
        "module_packagers": attr.label_list(allow_files = True, doc = "Packager scripts called as `packager archive stage_root kernel_release jobs`."),
        "modules_tar": attr.output(),
    },
)

def _rockchip_legacy_uboot(ctx):
    outputs = [ctx.outputs.idbloader, ctx.outputs.uboot, ctx.outputs.trust, ctx.outputs.script]
    inputs = [ctx.file.archive, ctx.file.defconfig, ctx.file.ddr, ctx.file.miniloader, ctx.file.bl31, ctx.file.trust_ini, ctx.file.boot_command]
    if ctx.file.trust_checksum:
        inputs.append(ctx.file.trust_checksum)
    params = _source(ctx) + _kbuild(ctx) + [
        ["defconfig", ctx.file.defconfig.path],
        ["ddr", ctx.file.ddr.path],
        ["miniloader", ctx.file.miniloader.path],
        ["bl31", ctx.file.bl31.path],
        ["trust_ini", ctx.file.trust_ini.path],
        ["boot_command", ctx.file.boot_command.path],
        ["script_name", ctx.attr.script_name],
        ["mkimage_soc", ctx.attr.mkimage_soc],
        ["load_address", ctx.attr.load_address],
    ]
    if ctx.file.trust_checksum:
        params.append(["trust_checksum", ctx.file.trust_checksum.path])
    return _stage(ctx, "LegacyUBoot", inputs + ctx.files.patches, outputs, params, mnemonic_prefix = "Rockchip")

rockchip_legacy_uboot = rule(
    implementation = _rockchip_legacy_uboot,
    doc = "Build the Hardkernel-style AArch64 U-Boot, rksd DDR/miniloader, BL3X trust and legacy boot script.",
    attrs = _NATIVE | _SOURCE | _KBUILD | {
        "defconfig": attr.label(mandatory = True, allow_single_file = True),
        "ddr": attr.label(mandatory = True, allow_single_file = True),
        "miniloader": attr.label(mandatory = True, allow_single_file = True),
        "bl31": attr.label(mandatory = True, allow_single_file = True),
        "trust_ini": attr.label(mandatory = True, allow_single_file = True, doc = "trust_merger input using bl31.elf and output trust.img."),
        "trust_checksum": attr.label(allow_single_file = True, doc = "Optional expected SHA-256 for the complete trust.img."),
        "boot_command": attr.label(mandatory = True, allow_single_file = True),
        "script_name": attr.string(mandatory = True, doc = "Image name in the legacy script header (up to 32 ASCII bytes)."),
        "mkimage_soc": attr.string(mandatory = True, doc = "mkimage -n chip identifier for the rksd ID block."),
        "load_address": attr.string(mandatory = True, doc = "32-bit hex U-Boot payload address for loaderimage."),
        "idbloader": attr.output(mandatory = True),
        "uboot": attr.output(mandatory = True),
        "trust": attr.output(mandatory = True),
        "script": attr.output(mandatory = True),
    },
)

def _arm_trusted_firmware(ctx):
    inputs = [ctx.file.archive] + ctx.files.patches
    params = _source(ctx) + _kbuild(ctx) + [["plat", ctx.attr.plat]] + [
        ["make_arg", arg]
        for arg in ctx.attr.make_args
    ]
    if ctx.file.dtc_archive:
        inputs.append(ctx.file.dtc_archive)
        params.append(["dtc_archive", ctx.file.dtc_archive.path])
    return _stage(
        ctx,
        "ATF",
        inputs,
        [ctx.outputs.bl31],
        params,
        mnemonic_prefix = "ATF",
    )

arm_trusted_firmware = rule(
    implementation = _arm_trusted_firmware,
    doc = "Build ARM Trusted Firmware-A BL31 binary for an ARMv8 SoC platform.",
    attrs = _NATIVE | _SOURCE | _KBUILD | {
        "plat": attr.string(mandatory = True, doc = "TF-A PLAT= target name, e.g. sun50i_h616 or sun50i_a133."),
        "dtc_archive": attr.label(allow_single_file = True, doc = "Optional dtc source archive unpacked into contrib/dtc for TF-A libfdt."),
        "make_args": attr.string_list(doc = "Extra KEY=VALUE arguments passed to TF-A make."),
        "bl31": attr.output(mandatory = True),
    },
)

def _sunxi_mainline_uboot(ctx):
    outputs = [ctx.outputs.uboot, ctx.outputs.script]
    inputs = [ctx.file.archive, ctx.file.defconfig, ctx.file.bl31, ctx.file.boot_command] + ctx.files.patches + ctx.files.dts_files
    params = _source(ctx) + _kbuild(ctx) + [
        ["defconfig", ctx.file.defconfig.path],
        ["bl31", ctx.file.bl31.path],
        ["boot_command", ctx.file.boot_command.path],
        ["script_name", ctx.attr.script_name],
    ] + _mapping("dts", ctx.attr.dts_files)
    return _stage(ctx, "SunxiUBoot", inputs, outputs, params, mnemonic_prefix = "Sunxi")

sunxi_mainline_uboot = rule(
    implementation = _sunxi_mainline_uboot,
    doc = "Build mainline Allwinner U-Boot with SPL + BL31 FIT (u-boot-sunxi-with-spl.bin) and boot.scr.",
    attrs = _NATIVE | _SOURCE | _KBUILD | {
        "defconfig": attr.label(mandatory = True, allow_single_file = True),
        "bl31": attr.label(mandatory = True, allow_single_file = True),
        "boot_command": attr.label(mandatory = True, allow_single_file = True),
        "script_name": attr.string(mandatory = True, doc = "Image name in the boot script header (up to 32 ASCII bytes)."),
        "dts_files": attr.label_keyed_string_dict(allow_files = True, doc = "Optional board DTS files mapped to paths inside the U-Boot source tree."),
        "uboot": attr.output(mandatory = True),
        "script": attr.output(mandatory = True),
    },
)

def _rockchip_mainline_uboot(ctx):
    outputs = [ctx.outputs.uboot, ctx.outputs.script]
    inputs = [ctx.file.archive, ctx.file.defconfig, ctx.file.bl31, ctx.file.tpl, ctx.file.boot_command] + ctx.files.patches + ctx.files.dts_files
    params = _source(ctx) + _kbuild(ctx) + [
        ["defconfig", ctx.file.defconfig.path],
        ["bl31", ctx.file.bl31.path],
        ["tpl", ctx.file.tpl.path],
        ["boot_command", ctx.file.boot_command.path],
        ["script_name", ctx.attr.script_name],
    ] + _mapping("dts", ctx.attr.dts_files)
    return _stage(ctx, "RockchipUBoot", inputs, outputs, params, mnemonic_prefix = "Rockchip")

rockchip_mainline_uboot = rule(
    implementation = _rockchip_mainline_uboot,
    doc = "Build mainline Rockchip U-Boot with TPL + SPL + BL31 FIT (u-boot-rockchip.bin) and boot.scr.",
    attrs = _NATIVE | _SOURCE | _KBUILD | {
        "defconfig": attr.label(mandatory = True, allow_single_file = True),
        "bl31": attr.label(mandatory = True, allow_single_file = True),
        "tpl": attr.label(mandatory = True, allow_single_file = True, doc = "Rockchip DDR init blob passed as ROCKCHIP_TPL."),
        "boot_command": attr.label(mandatory = True, allow_single_file = True),
        "script_name": attr.string(mandatory = True, doc = "Image name in the boot script header (up to 32 ASCII bytes)."),
        "dts_files": attr.label_keyed_string_dict(allow_files = True, doc = "Optional board DTS files mapped to paths inside the U-Boot source tree."),
        "uboot": attr.output(mandatory = True),
        "script": attr.output(mandatory = True),
    },
)

def _disk(ctx):
    params = [["layout", ctx.file.layout.path], ["layout_image", ctx.attr.layout_image]] + _mapping("input", ctx.attr.inputs)
    return _stage(ctx, "SDImage", [ctx.file.layout] + ctx.files.inputs, [ctx.outputs.out], params)

soc_sd_image = rule(
    implementation = _disk,
    doc = "Assemble a raw card file using an explicit genimage layout and named input payloads.",
    attrs = _NATIVE | {
        "layout": attr.label(mandatory = True, allow_single_file = True),
        "inputs": attr.label_keyed_string_dict(allow_files = True, doc = "Single-file labels mapped to paths in genimage's input directory."),
        "layout_image": attr.string(mandatory = True, doc = "Name of the final image entry in the layout."),
        "out": attr.output(mandatory = True),
    },
)
