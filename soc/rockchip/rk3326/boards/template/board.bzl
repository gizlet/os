"""Copy this definition into boards/<brand>/<model>/ and fill in its measured values."""

BOARD = struct(
    path = "example-brand/example-model",
    name = "example-model",
    label = "Example Model",
    hint = {
        "en": "Short distinguishing hardware note",
        "zh-CN": "简短硬件特征说明",
        "zh-TW": "簡短硬體特徵說明",
        "ja": "ハードウェアの特徴",
    },
    detect = {"hwrev": "replace-with-observed-hwrev"},
    root = "PARTUUID=36335030-02",
    dtb = "example-model.dtb",
    dts = "board.dts",
    panels = [],
    bases = [],
    patches = [],
    disk_rules = [],
)
