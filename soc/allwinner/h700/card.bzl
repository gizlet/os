"""Facts about the Allwinner H700 cards (LPDDR4 and LPDDR3) that sunxi_card_test checks."""

load(
    ":boards/registry.bzl",
    "BOARDS",
    "H700_DISK_SIGNATURE",
    "H700_LPDDR3_DISK_SIGNATURE",
    "LPDDR3_BOARDS",
)

H700_CONSOLE = "ttyS0,115200n8"

def _h700_card(disk_signature, boards):
    return {
        "disk_signature": disk_signature,
        "size_mib": 464,
        "console": H700_CONSOLE,
        "partitions": [
            [0x80, 0x0e, 32768, 131072],
            [0x00, 0x83, 163840, 524288],
            [0x00, 0x83, 688128, 262144],
        ],
        "boot_files": {
            "script": "boot.scr",
            "kernel": "Image",
            "dtb": "dtbs/" + boards[0].dtb,
            "selection": "dtbs/selection.txt",
            "boards_json": "dtbs/boards.json",
        },
        "boot_features": ["card-inbox", "card-install", "storage-v2", "os-ota-ab"],
        "profiles": [
            {
                "name": p.name,
                "label": p.label,
                "hint": p.hint,
                "dtb": "dtbs/" + p.dtb,
                "dtb_name": p.dtb,
                "root": p.root,
            }
            for p in boards
        ],
    }

H700_CARD = _h700_card(H700_DISK_SIGNATURE, BOARDS)

H700_LPDDR3_CARD = _h700_card(H700_LPDDR3_DISK_SIGNATURE, LPDDR3_BOARDS)

# Shared Gizlet data filesystem UUID checked by gizlet-mount-data.
H700_DATA_UUID = "cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f"
