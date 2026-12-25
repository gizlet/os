"""Facts about the Allwinner A133 / A133P card that sunxi_card_test checks."""

load(":boards/registry.bzl", "BOARDS")

A133_CONSOLE = "ttyS0,115200n8"

A133_CARD = {
    "disk_signature": "41313333",
    "size_mib": 464,
    "console": A133_CONSOLE,
    "extra_bootargs": "powervr.exp_hw_support=1",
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
A133_DATA_UUID = "cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f"
