"""Tests of a Gizlet OS SoC card image. All run in the build VM."""

load("//devops/bazel/krun:defs.bzl", "vm_test")

def gizlet_rootfs_test(name, image, booter, flash, data_uuid, licenses, disk_rules, soc_checks, **kwargs):
    """Checks the root and data filesystems, the installed Booter and license notices.

    `flash` is the card writer whose offline growth of the data filesystem is checked.
    `soc_checks` is the SoC's rootfs_checks.py, followed by the modules it imports.
    """
    vm_test(
        name = name,
        src = Label(":rootfs_test.py"),
        data = [
            image,
            booter,
            flash,
            Label(":card.py"),
            Label(":flash_card.sh"),
            Label(":rootfs.py"),
            Label(":usb_storage_test.py"),
            Label("//launcher:crates/packages/src/ota/release_vectors.json"),
        ] + soc_checks + disk_rules.keys(),
        guest_args = [
            "$(rootpath %s)" % image,
            "$(rootpath %s)" % booter,
            json.encode({"data_uuid": data_uuid, "licenses": licenses, "disk_rules": disk_rules.values()}),
            "$(rootpath %s)" % flash,
            "$(rootpath %s)" % Label(":flash_card.sh"),
            "$(rootpath %s)" % soc_checks[0],
        ] + ["$(rootpath %s)" % src for src in disk_rules],
        **kwargs
    )

def gizlet_qemu_test(name, image, flash, kernel = "Image", ota = False, os_ota = False, printing = False, inbox = False, migrate_v2 = False, **kwargs):
    """Boots the card on QEMU virt: recovery, installation, persistence, invalid entries and ssh.

    The card is written as `flash`, the card writer, writes it. `ota` runs the
    system update scenarios instead, `os_ota` runs whole-system A/B OS OTA
    scenarios, `printing` the printing scenarios, `inbox` the changes a
    computer leaves in device/inbox/, and `migrate_v2` the 4-partition
    first-boot, offline 3->4 migration, and crash recovery suite.
    """
    vm_test(
        name = name,
        src = Label(":qemu_test.py"),
        data = [
            image,
            flash,
            Label("@bun//:bun"),
            Label(":card.py"),
            Label(":flash_card.sh"),
            Label(":qemu"),
            Label("//launcher:pack_release.sh"),
        ] + ([Label(":ota_fixture.sh")] if ota else []) + ([
            Label(":ipp_printer.py"),
            Label("//examples/print-worksheet:manifest.json"),
            Label("//examples/print-worksheet:worksheet.js"),
        ] if printing else []),
        guest_args = [
            "$(rootpath %s)" % image,
            kernel,
            "$(rootpath %s)" % flash,
            "$(rootpath %s)" % Label(":flash_card.sh"),
            "$(rootpath %s)" % Label("//launcher:pack_release.sh"),
            "--bun",
            "$(rootpath @bun//:bun)",
        ] + (["$(rootpath %s)" % Label(":ota_fixture.sh")] if ota else []) + (["os_ota"] if os_ota else []) + (["print"] if printing else []) + (["inbox"] if inbox else []) + (["migrate_v2"] if migrate_v2 else []),
        **kwargs
    )

def soc_card_test(name, image, bl31, trust_checksum, boot_command, card, validators, board_checks = [], diag_parser_test = None, diag_patch = None, **kwargs):
    """Checks a legacy-boot Rockchip card image in the build VM.

    `card` is a dict with `disk_signature`, `size_mib`, `partitions`,
    `idbloader`, `boot_files`, and board profiles; see card_test.py.
    `validators` are the boards' verify.py, `board_checks` the modules in
    boards/common/ that they import.
    """
    extra_data = []
    extra_args = []
    if diag_parser_test and diag_patch:
        extra_data = [diag_parser_test, diag_patch]
        extra_args = [
            "--diag-test",
            "$(rootpath %s)" % diag_parser_test,
            "--diag-patch",
            "$(rootpath %s)" % diag_patch,
        ]
    vm_test(
        name = name,
        src = Label(":card_test.py"),
        data = [image, bl31, trust_checksum, boot_command, Label(":card_checks")] + validators + board_checks + extra_data,
        guest_args = [
            "$(rootpath %s)" % image,
            "$(rootpath %s)" % bl31,
            "$(rootpath %s)" % trust_checksum,
            "$(rootpath %s)" % boot_command,
            json.encode(card),
        ] + extra_args + ["$(rootpath %s)" % src for src in validators],
        **kwargs
    )

def sunxi_card_test(name, image, uboot_bin, boot_command, card, validators, board_checks = [], **kwargs):
    """Checks an Allwinner sunxi mainline-boot card image in the build VM."""
    unique_validators = depset(validators).to_list()
    vm_test(
        name = name,
        src = Label(":sunxi_card_test.py"),
        data = [image, uboot_bin, boot_command, Label(":card_checks")] + unique_validators + board_checks,
        guest_args = [
            "$(rootpath %s)" % image,
            "$(rootpath %s)" % uboot_bin,
            "$(rootpath %s)" % boot_command,
            json.encode(card),
        ] + ["$(rootpath %s)" % src for src in validators],
        **kwargs
    )

def rockchip_mainline_card_test(name, image, uboot_bin, boot_command, card, validators, board_checks = [], **kwargs):
    """Checks a Rockchip mainline-boot (u-boot-rockchip.bin at 32 KiB) card image in the build VM."""
    unique_validators = depset(validators).to_list()
    vm_test(
        name = name,
        src = Label(":rockchip_mainline_card_test.py"),
        data = [image, uboot_bin, boot_command, Label(":card_checks")] + unique_validators + board_checks,
        guest_args = [
            "$(rootpath %s)" % image,
            "$(rootpath %s)" % uboot_bin,
            "$(rootpath %s)" % boot_command,
            json.encode(card),
        ] + ["$(rootpath %s)" % src for src in validators],
        **kwargs
    )
