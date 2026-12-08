"""Facts about the R36S card that the image tests check."""

load(":variables/registry.bzl", "VARIANTS")

# The legacy U-Boot reads a board revision from SARADC channel 0 during
# board_init and loads a kernel device tree of the matching name from the FAT
# partition (cmd/hwrev.c). Without it, U-Boot writes error.log and halts in an
# LED loop before running boot.scr. The card carries the R36S tree under every
# name the revision check can choose.
R36_UBOOT_DTB_NAMES = [
    "rk3326-odroidgo2-linux-v11.dtb",
    "rk3326-odroidgo2-linux.dtb",
    "rk3326-odroidgo3-linux.dtb",
    "rk3326-anbernic-rg351v.dtb",
    "rk3326-gameconsole-r33s.dtb",
    "rk3326-magicx-xu10.dtb",
    "rk3326-gameforce-chi.dtb",
]

# Layout and boot chain, matching sdcard.cfg and the pinned ROCKNIX 20261101-a IDB.
R36_CARD = {
    "disk_signature": "36335030",
    "size_mib": 464,
    # [boot flag, MBR type, first sector, sectors]
    "partitions": [
        [0x80, 0x0e, 32768, 131072],
        [0x00, 0x83, 163840, 524288],
        [0x00, 0x83, 688128, 262144],
    ],
    # LBA 64 through the last byte of the pinned miniloader.
    "idbloader": {"sha256": "2fc42ada721b84d8bd40a9a3486abde92d869a5124cad14789743205b1168384", "size": 176452},
    "boot_files": {"script": "boot.scr", "kernel": "Image", "dtb": VARIANTS[0].dtb},
    # The boot partition's features file: what desktop Launchers may do with the card.
    # card-inbox: device/inbox/ (v0.5.0); card-install: apps installed directly and device/inbox-stars (v0.5.2).
    "boot_features": ["card-inbox", "card-install"],
    "dtb_copies": R36_UBOOT_DTB_NAMES,
    "profiles": [{"name": p.name, "detect": p.detect, "dtb": p.dtb, "root": p.root, "legacy_models": getattr(p, "legacy_models", [])} for p in VARIANTS],
}

# Filesystem UUID of the data partition, set in sdcard.cfg and checked by rcS.
R36_DATA_UUID = "cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f"
