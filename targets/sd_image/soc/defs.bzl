"""Macro composing a Gizlet OS SoC SD card image and its test suite."""

load("//devops/bazel/debian:defs.bzl", "debian_base", "debian_overlay")
load("//devops/bazel/soc:defs.bzl", "soc_sd_image")
load("//devops/bazel/soc/tests:defs.bzl", "gizlet_qemu_test", "gizlet_rootfs_test", "rockchip_mainline_card_test", "soc_card_test", "sunxi_card_test")
load(
    "//rootfs:rootfs.bzl",
    "ROOTFS_ACCOUNTS",
    "ROOTFS_ARCHIVES",
    "ROOTFS_CLI_EXECUTABLES",
    "ROOTFS_DEBS",
    "ROOTFS_DIRECTORIES",
    "ROOTFS_DISABLE",
    "ROOTFS_ENABLE",
    "ROOTFS_EXECUTABLES",
    "ROOTFS_FILES",
    "ROOTFS_LAUNCHER_EXECUTABLES",
    "ROOTFS_LICENSES",
    "ROOTFS_MASK",
    "ROOTFS_SUITE",
    "ROOTFS_SYMLINKS",
)
load("//third_party/linux-firmware:firmware.bzl", "FIRMWARE_FILES", "FIRMWARE_LICENSES", "FIRMWARE_LICENSE_NAMES", "FIRMWARE_SYMLINKS")

def gizlet_soc_image(
        image_name,
        soc_pkg,
        target_compatible_with,
        boards,
        board_file,
        board_paths,
        disk_rules,
        card,
        data_uuid,
        source_date_epoch,
        rootfs_checks,
        board_checks = [],
        extra_enable = [],
        extra_executables = {},
        extra_files = {},
        extra_symlinks = {},
        extra_licenses = [],
        boot_kind = "rockchip",
        boot_inputs = {},
        uboot_dtb_aliases = [],
        uboot_bin = None,
        bl31 = None,
        boot_command = None,
        trust_checksum = None,
        diag_parser_test = None,
        diag_patch = None):
    """Defines rootfs, card image, compressed release artifact, and full test suite for one SoC.

    `rootfs_checks` is the SoC's rootfs_checks.py, followed by the modules it imports;
    `board_checks` are the modules in boards/common/ that the boards' verify.py import.
    """
    # Stage 1: Debian packages, kernel modules, services and board config.
    # Launcher binaries are layered separately so launcher edits reuse this
    # mmdebstrap output directly from Bazel's disk cache.
    debian_base(
        name = "base_rootfs",
        out = "parts/base-rootfs.sqfs",
        accounts = ROOTFS_ACCOUNTS,
        archives = ROOTFS_ARCHIVES,
        debs = ROOTFS_DEBS,
        kernel_modules = soc_pkg + "parts/kernel-modules.tar",
        directories = ROOTFS_DIRECTORIES,
        disable = ROOTFS_DISABLE,
        enable = ROOTFS_ENABLE + extra_enable,
        executables = ROOTFS_EXECUTABLES | board_paths("executables") | extra_executables,
        files = ROOTFS_FILES | disk_rules | board_paths("files") | FIRMWARE_FILES | FIRMWARE_LICENSES | extra_files,
        mask = ROOTFS_MASK,
        source_date_epoch = source_date_epoch,
        suite = ROOTFS_SUITE,
        symlinks = ROOTFS_SYMLINKS | FIRMWARE_SYMLINKS | extra_symlinks,
        target_compatible_with = target_compatible_with,
    )

    dtb_pairs = [
        ("dtbs/" + p.dtb, soc_pkg + p.dtb)
        for p in boards
    ] + [
        ("dtbs/boards.json", soc_pkg + "boot/boards.json"),
        ("features", "//targets/sd_image/soc:features"),
    ]
    native.genrule(
        name = "dtbs_tar",
        srcs = [src for _, src in dtb_pairs],
        outs = ["parts/dtbs.tar"],
        tools = ["//targets/sd_image/soc:pack_os_meta.py"],
        cmd = "python3 $(location //targets/sd_image/soc:pack_os_meta.py) dtbs %d $@ %s" % (
            source_date_epoch,
            " ".join(["%s=$(location %s)" % (dest, src) for dest, src in dtb_pairs]),
        ),
        target_compatible_with = target_compatible_with,
    )

    # Content-addressed OS-base identifier covering kernel, boot script, DTBs and
    # base rootfs (excluding the overlaid Launcher/CLI so Launcher-only releases
    # skip downloading the ~120 MiB OS-base OTA artifacts).
    native.genrule(
        name = "os_base_id",
        srcs = [
            soc_pkg + "Image",
            soc_pkg + "boot.scr",
            ":parts/dtbs.tar",
            ":parts/base-rootfs.sqfs",
        ],
        outs = ["parts/os-base-id"],
        tools = ["//targets/sd_image/soc:pack_os_meta.py"],
        cmd = "python3 $(location //targets/sd_image/soc:pack_os_meta.py) id $@ $(location %sImage) $(location %sboot.scr) $(location :parts/dtbs.tar) $(location :parts/base-rootfs.sqfs)" % (soc_pkg, soc_pkg),
        target_compatible_with = target_compatible_with,
    )

    debian_overlay(
        name = "rootfs",
        base = ":parts/base-rootfs.sqfs",
        out = "parts/rootfs.sqfs",
        files = {":parts/os-base-id": "usr/lib/gizlet/os-base-id"},
        executables = ROOTFS_LAUNCHER_EXECUTABLES,
        source_date_epoch = source_date_epoch,
        target_compatible_with = target_compatible_with,
    )

    debian_overlay(
        name = "cli_rootfs",
        base = ":parts/base-rootfs.sqfs",
        out = "parts/cli-rootfs.sqfs",
        files = {":parts/os-base-id": "usr/lib/gizlet/os-base-id"},
        executables = ROOTFS_CLI_EXECUTABLES,
        source_date_epoch = source_date_epoch,
        target_compatible_with = target_compatible_with,
    )

    for dtb_name in uboot_dtb_aliases:
        native.genrule(
            name = "uboot_" + dtb_name.removesuffix(".dtb"),
            srcs = [soc_pkg + boards[0].dtb],
            outs = ["parts/" + dtb_name],
            cmd = "cp $< $@",
            target_compatible_with = target_compatible_with,
        )

    common_card_files = boot_inputs | {
        "//targets/sd_image/soc:ota_att.flg": "ota_att.flg",
        "//targets/sd_image/soc:features": "features",
        soc_pkg + "boot/update-models": "update-models",
        soc_pkg + "boot.scr": "boot.scr",
        soc_pkg + "Image": "Image",
        "//runtime:gizlet-runtime-1": "gizlet-runtime-1.sqfs",
    } | {soc_pkg + p.dtb: p.dtb for p in boards} | {
        ":parts/" + dtb_name: dtb_name
        for dtb_name in uboot_dtb_aliases
    }

    soc_sd_image(
        name = image_name,
        out = image_name + ".img",
        inputs = common_card_files | {":parts/rootfs.sqfs": "rootfs.sqfs"},
        layout = soc_pkg + "sdcard.cfg",
        layout_image = "sdcard.img",
        source_date_epoch = source_date_epoch,
        target_compatible_with = target_compatible_with,
    )

    # Test-only card image carrying gizlet-cli without gizlet-launcher for
    # CLI-only QEMU suites (print_test, migrate_v2_test).
    cli_image_name = image_name + "-cli"
    soc_sd_image(
        name = cli_image_name,
        out = cli_image_name + ".img",
        inputs = common_card_files | {":parts/cli-rootfs.sqfs": "rootfs.sqfs"},
        layout = soc_pkg + "sdcard.cfg",
        layout_image = "sdcard.img",
        source_date_epoch = source_date_epoch,
        target_compatible_with = target_compatible_with,
    )

    if boot_kind == "sunxi":
        sunxi_card_test(
            name = "image_test",
            uboot_bin = uboot_bin,
            boot_command = boot_command,
            card = card,
            validators = [soc_pkg + board_file(p, "verify.py") for p in boards],
            board_checks = board_checks,
            image = ":" + image_name,
            tags = ["manual"],
            target_compatible_with = target_compatible_with,
        )
    elif boot_kind == "rockchip_mainline":
        rockchip_mainline_card_test(
            name = "image_test",
            uboot_bin = uboot_bin,
            boot_command = boot_command,
            card = card,
            validators = [soc_pkg + board_file(p, "verify.py") for p in boards],
            board_checks = board_checks,
            image = ":" + image_name,
            tags = ["manual"],
            target_compatible_with = target_compatible_with,
        )
    else:
        soc_card_test(
            name = "image_test",
            bl31 = bl31,
            boot_command = boot_command,
            card = card,
            diag_parser_test = diag_parser_test,
            diag_patch = diag_patch,
            validators = [soc_pkg + board_file(p, "verify.py") for p in boards],
            board_checks = board_checks,
            image = ":" + image_name,
            tags = ["manual"],
            target_compatible_with = target_compatible_with,
            trust_checksum = trust_checksum,
        )

    gizlet_rootfs_test(
        name = "rootfs_test",
        booter = "//services/session:booter",
        data_uuid = data_uuid,
        disk_rules = disk_rules,
        flash = "//devops/scripts:flash.sh",
        image = ":" + image_name,
        licenses = ROOTFS_LICENSES + FIRMWARE_LICENSE_NAMES + extra_licenses,
        soc_checks = rootfs_checks,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    gizlet_qemu_test(
        name = "boot_test",
        size = "medium",
        timeout = "eternal",
        flash = "//devops/scripts:flash.sh",
        image = ":" + image_name,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    gizlet_qemu_test(
        name = "print_test",
        size = "medium",
        timeout = "eternal",
        flash = "//devops/scripts:flash.sh",
        image = ":" + cli_image_name,
        printing = True,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    gizlet_qemu_test(
        name = "ota_test",
        size = "medium",
        timeout = "eternal",
        flash = "//devops/scripts:flash.sh",
        image = ":" + image_name,
        ota = True,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    gizlet_qemu_test(
        name = "os_ota_test",
        size = "medium",
        timeout = "eternal",
        flash = "//devops/scripts:flash.sh",
        image = ":" + image_name,
        os_ota = True,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    gizlet_qemu_test(
        name = "inbox_test",
        size = "medium",
        timeout = "eternal",
        flash = "//devops/scripts:flash.sh",
        image = ":" + image_name,
        inbox = True,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    gizlet_qemu_test(
        name = "migrate_v2_test",
        size = "medium",
        timeout = "eternal",
        flash = "//devops/scripts:flash.sh",
        image = ":" + cli_image_name,
        migrate_v2 = True,
        tags = ["manual"],
        target_compatible_with = target_compatible_with,
    )

    native.genrule(
        name = image_name + "_gz",
        srcs = [":" + image_name],
        outs = ["release/" + image_name + ".img.gz"],
        cmd = "gzip -9 -n -c $< > $@",
        target_compatible_with = target_compatible_with,
    )

    native.genrule(
        name = "release",
        srcs = [":" + image_name + "_gz"],
        outs = ["release/SHA256SUMS"],
        cmd = "(cd $$(dirname $<) && shasum -a 256 $$(basename $<)) > $@",
        target_compatible_with = target_compatible_with,
    )
