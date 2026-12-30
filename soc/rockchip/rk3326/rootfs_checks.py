"""What only the RK3326 card has in its root filesystem. rootfs_test.py uses this file."""

import hashlib

import rockchip_rootfs

# A choice of board on the boot partition, which an update keeps.
FORCED_BOARD = "force-r36max-1024"

# Boot logs that name the model of a card without an update marker. An update accepts these.
LEGACY_LOGS = (
    "[    0.000000] Machine model: Game Console R36S\n[    1.000000] display ID 38 21 1f matched st7703\n",
    "[    0.000000] Machine model: R36MAX2 (1024x768)\n",
)


def check(rootfs):
    rockchip_rootfs.check(rootfs, drop_in="r36s.conf")
    rootfs.has_disk_mounter("r36")
    rootfs.has_programs(
        "usr/lib/gizlet/r36-route-audio",
        "usr/lib/gizlet/audio-jack.d/R36MAX2",
        "usr/lib/gizlet/audio-jack.d/R36SV12",
    )
    assert "rk915.ko" in rootfs.modprobe("sdio:c00v0296d5348")
    # The two firmware files must match the working DC35V module pair.
    for name, digest in (
        ("rk915_fw.bin", "f2d3a67176eaf06bce02a50ffc292c89c5f02fe33ba66daf18dec3389377e9e4"),
        ("rk915_patch.bin", "d63f8d62e0ae0d7b21fd7b031a6e8360bcf90b722516c7e1278ed72c2e62c275"),
    ):
        assert hashlib.sha256((rootfs.path / "usr/lib/firmware" / name).read_bytes()).hexdigest() == digest, name
