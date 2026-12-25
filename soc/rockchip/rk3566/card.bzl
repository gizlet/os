"""Facts about the Rockchip RK3566 card that rockchip_mainline_card_test checks."""

load(":boards/registry.bzl", "BOARDS")

RK3566_CONSOLE = "ttyS2,1500000n8"

RK3566_CARD = {
    "disk_signature": "33353636",
    "size_mib": 464,
    "console": RK3566_CONSOLE,
    "partitions": [
        [0x80, 0x0e, 32768, 131072],
        [0x00, 0x83, 163840, 524288],
        [0x00, 0x83, 688128, 262144],
    ],
    "boot_files": {
        "script": "boot.scr",
        "kernel": "Image",
        "dtb": "dtbs/" + BOARDS[0].dtb,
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
        for p in BOARDS
    ],
}

# Shared Gizlet data filesystem UUID checked by gizlet-mount-data.
RK3566_DATA_UUID = "cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f"
