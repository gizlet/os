"""XRadio XR829 SDIO Wi-Fi module (fifteenhex/xradio + XR829 HT40) and Wi-Fi/BT firmware for Allwinner A133."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")
load(
    ":firmware.bzl",
    "XR829_FIRMWARE_COMMIT",
    "XR829_FIRMWARE_LICENSE_SHA256",
    "XR829_FIRMWARE_SHA256",
)

_FW_BASE = "https://raw.githubusercontent.com/REG-Linux/xr829-firmware/%s/" % XR829_FIRMWARE_COMMIT

_ALL_FILES = {
    "xradio.tar.gz": [
        "https://codeload.github.com/fifteenhex/xradio/tar.gz/9e52a6c33a0e265d962fc12760c567ee4ca9d190",
        "32558cd79e6dbd2b28693e1242928d327f6f778cbaa80acbd70e6fe14a658e3c",
    ],
    "LICENSE.xr829-firmware": [
        _FW_BASE + "LICENSE",
        XR829_FIRMWARE_LICENSE_SHA256,
    ],
} | {
    name: [_FW_BASE + name, sha256]
    for name, sha256 in XR829_FIRMWARE_SHA256.items()
}

xr829 = pinned_files_extension(
    name = "xr829",
    files = _ALL_FILES,
    doc = "Provides the mainline-mac80211 XRadio SDIO Wi-Fi driver and pinned XR829 firmware.",
    max_parallel = 2,
)
