"""Pinned Imagination PowerVR Rogue GE8300 firmware for the mainline drm/imagination driver.

Sourced from Imagination's FreeDesktop linux-firmware staging branch (`powervr`),
which publishes the v1.1.OS@6976702 open-source-driver firmware binaries for
Series 8XE (GE8300) BVNC revisions under LICENSE.powervr.
"""

POWERVR_FIRMWARE_COMMIT = "8a58f81883f7be458daa34e418cc4079f995b279"

POWERVR_FIRMWARE_SHA256 = {
    "powervr/rogue_22.102.54.38_v1.fw": "b571cdd90312c20fe87f14aae43484f7279859921ae3abe58e935412040c7f98",
    "powervr/rogue_22.67.54.30_v1.fw": "cfe6f58db2ad604b1729349629510c5a3434b266c99ea886d2959887bff4fed8",
    "powervr/rogue_22.68.54.30_v1.fw": "8d6a98c499f238a33f5b716d5758977b73e3b189fb55d8e19cf2f4554216ed7d",
}

POWERVR_LICENSE_SHA256 = "1c9aa6bd6703a7ce1cdb879542fa1d8aca115a327bd819b193c971de9c53f402"

POWERVR_FIRMWARE_FILES = {
    "@powervr_firmware//:" + path: "usr/lib/firmware/" + path
    for path in POWERVR_FIRMWARE_SHA256
}

POWERVR_LICENSE_FILES = {
    "@powervr_firmware//:LICENSE.powervr": "usr/share/licenses/powervr-firmware/LICENSE.powervr",
}

POWERVR_LICENSE_NAMES = ["powervr-firmware/LICENSE.powervr"]
