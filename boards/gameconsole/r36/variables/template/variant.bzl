"""Copy this definition into the new model's directory and fill in its measured values."""

VARIANT = struct(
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
