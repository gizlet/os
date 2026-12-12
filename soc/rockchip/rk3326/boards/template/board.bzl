"""Copy this definition into boards/<series>/<model>/ and fill in its measured values."""

BOARD = struct(
    path = "r36/example-model",
    name = "example-model",
    detect = {"hwrev": "replace-with-observed-hwrev"},
    root = "PARTUUID=36335030-02",
    dtb = "example-model.dtb",
    dts = "board.dts",
    panels = [],
    bases = [],
    patches = [],
    disk_rules = [],
)
