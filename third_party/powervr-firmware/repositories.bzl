"""Pinned Imagination PowerVR firmware files from gitlab.freedesktop.org/imagination/linux-firmware."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")
load(":firmware.bzl", "POWERVR_FIRMWARE_COMMIT", "POWERVR_FIRMWARE_SHA256", "POWERVR_LICENSE_SHA256")

_BASE = "https://gitlab.freedesktop.org/imagination/linux-firmware/-/raw/%s/" % POWERVR_FIRMWARE_COMMIT

_ALL_FILES = {
    path: [_BASE + path, sha256]
    for path, sha256 in POWERVR_FIRMWARE_SHA256.items()
} | {
    "LICENSE.powervr": [_BASE + "LICENSE.powervr", POWERVR_LICENSE_SHA256],
}

powervr_firmware = pinned_files_extension(
    name = "powervr_firmware",
    files = _ALL_FILES,
    doc = "Provides pinned PowerVR Rogue GE8300 firmware binaries and license.",
    max_parallel = 2,
)
