"""Tests of a Gizlet OS SoC card image. All run in the build VM."""

load("//devops/bazel/krun:defs.bzl", "vm_test")

def gizlet_rootfs_test(name, image, booter, flash, data_uuid, licenses, disk_rules, **kwargs):
    """Checks the root and data filesystems, the installed Booter and license notices.

    `flash` is the card writer whose offline growth of the data filesystem is checked.
    """
    vm_test(
        name = name,
        src = Label(":rootfs_test.py"),
        data = [image, booter, flash, Label(":card.py"), Label(":flash_card.sh"), Label("//launcher:src/ota/release_vectors.json")] + disk_rules.keys(),
        guest_args = [
            "$(rootpath %s)" % image,
            "$(rootpath %s)" % booter,
            json.encode({"data_uuid": data_uuid, "licenses": licenses, "disk_rules": disk_rules.values()}),
            "$(rootpath %s)" % flash,
            "$(rootpath %s)" % Label(":flash_card.sh"),
        ] + ["$(rootpath %s)" % src for src in disk_rules],
        **kwargs
    )

def gizlet_qemu_test(name, image, flash, kernel = "Image", ota = False, printing = False, inbox = False, **kwargs):
    """Boots the card on QEMU virt: recovery, installation, persistence, invalid entries and ssh.

    The card is written as `flash`, the card writer, writes it. `ota` runs the
    system update scenarios instead, `printing` the printing scenarios, and
    `inbox` the changes a computer leaves in device/inbox/.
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
        ] + (["$(rootpath %s)" % Label(":ota_fixture.sh")] if ota else []) + (["print"] if printing else []) + (["inbox"] if inbox else []),
        **kwargs
    )

def soc_card_test(name, image, bl31, trust_checksum, boot_command, card, validators, diag_parser_test = None, diag_patch = None, **kwargs):
    """Checks a legacy-boot Rockchip card image in the build VM.

    `card` is a dict with `disk_signature`, `size_mib`, `partitions`,
    `idbloader`, `boot_files`, and board profiles; see card_test.py.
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
        data = [image, bl31, trust_checksum, boot_command] + validators + extra_data,
        guest_args = [
            "$(rootpath %s)" % image,
            "$(rootpath %s)" % bl31,
            "$(rootpath %s)" % trust_checksum,
            "$(rootpath %s)" % boot_command,
            json.encode(card),
        ] + extra_args + ["$(rootpath %s)" % src for src in validators],
        **kwargs
    )
