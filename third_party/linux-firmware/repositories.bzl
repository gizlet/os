"""Individual files from the linux-firmware repository, tag 20261019."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")
load(":firmware.bzl", "FIRMWARE_SHA256", "LICENSE_SHA256", "LINUX_FIRMWARE_TAG")

_GITLAB = "https://gitlab.com/kernel-firmware/linux-firmware/-/raw/%s/" % LINUX_FIRMWARE_TAG

_KERNEL_ORG = "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/"

def _urls(upstream_path, sha256):
    return [
        _KERNEL_ORG + upstream_path + "?h=" + LINUX_FIRMWARE_TAG,
        _GITLAB + upstream_path,
        sha256,
    ]

_ALL_FILES = {
    path: _urls(path, sha256)
    for path, sha256 in FIRMWARE_SHA256.items()
} | {
    "LICENSES/" + name: _urls("LICENSES/" + name, sha256)
    for name, sha256 in LICENSE_SHA256.items()
}

linux_firmware = pinned_files_extension(
    name = "linux_firmware",
    files = _ALL_FILES,
    doc = "Provides pinned linux-firmware files and license notices.",
    max_parallel = 2,
)
