"""Mainline U-Boot v2026.10 source archive for Allwinner H700 and A133 SoCs."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

_VERSION = "v2026.10"

mainline_uboot = pinned_files_extension(
    name = "mainline_uboot",
    files = {
        "u-boot-%s.tar.gz" % _VERSION: [
            "https://github.com/u-boot/u-boot/archive/refs/tags/%s.tar.gz" % _VERSION,
            "f943a88389c8fd70a6b0d061a88267465e143c7ca6ea2b75837ab20f5b60c739",
        ],
    },
    doc = "Provides the pinned mainline U-Boot source archive.",
)
