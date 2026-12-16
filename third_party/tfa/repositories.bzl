"""Trusted Firmware-A (TF-A) v2.16.0 source archive for Allwinner ARMv8 SoCs."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

_VERSION = "v2.16.0"

tfa = pinned_files_extension(
    name = "tfa",
    files = {
        "trusted-firmware-a-%s.tar.gz" % _VERSION: [
            "https://github.com/TrustedFirmware-A/trusted-firmware-a/archive/refs/tags/%s.tar.gz" % _VERSION,
            "d6973fd46089aade8673ad1f0c121d7e08647496bf405595d491290afd415bbe",
        ],
        "dtc-v1.7.2.tar.gz": [
            "https://github.com/dgibson/dtc/archive/refs/tags/v1.7.2.tar.gz",
            "8f1486962f093f28a2f79f01c1fd82f144ef640ceabe555536d43362212ceb7c",
        ],
    },
    doc = "Provides the pinned Trusted Firmware-A source archive.",
)
