"""Anbernic Allwinner H700 board profiles packaged into the shared H700 image.

The fallback profile (RG35XX Plus) is first. Any other profile or panel
revision is selected by creating an empty `force-<dtb-stem>` file on GIZLETBOOT.
"""

_ROOT = "PARTUUID=48373030-02"

def _board(name, dtb, model, upstream = False):
    return struct(
        path = "anbernic/h700",
        name = name,
        root = _ROOT,
        dtb = dtb,
        model = model,
        upstream = upstream,
        disk_rules = ["90-h700-disks.rules"] if name == "rg35xx-plus" else [],
    )

BOARDS = [
    _board("rg35xx-plus", "sun50i-h700-anbernic-rg35xx-plus.dtb", "Anbernic RG35XX Plus", upstream = True),
    _board("rg35xx-plus-rev6", "sun50i-h700-anbernic-rg35xx-plus-rev6-panel.dtb", "Anbernic RG35XX Plus"),
    _board("rg35xx-h", "sun50i-h700-anbernic-rg35xx-h.dtb", "Anbernic RG35XX H", upstream = True),
    _board("rg35xx-h-rev6", "sun50i-h700-anbernic-rg35xx-h-rev6-panel.dtb", "Anbernic RG35XX H"),
    _board("rg35xx-sp", "sun50i-h700-anbernic-rg35xx-sp.dtb", "Anbernic RG35XX SP", upstream = True),
    _board("rg35xx-sp-v2", "sun50i-h700-anbernic-rg35xx-sp-v2-panel.dtb", "Anbernic RG35XX SP"),
    _board("rg35xx-2024", "sun50i-h700-anbernic-rg35xx-2024.dtb", "Anbernic RG35XX 2024", upstream = True),
    _board("rg35xx-2024-rev6", "sun50i-h700-anbernic-rg35xx-2024-rev6-panel.dtb", "Anbernic RG35XX 2024"),
    _board("rg35xx-pro", "sun50i-h700-anbernic-rg35xx-pro.dtb", "Anbernic RG35XX Pro"),
    _board("rg40xx-h", "sun50i-h700-anbernic-rg40xx-h.dtb", "Anbernic RG40XX H"),
    _board("rg40xx-h-v2", "sun50i-h700-anbernic-rg40xx-h-v2-panel.dtb", "Anbernic RG40XX H"),
    _board("rg40xx-v", "sun50i-h700-anbernic-rg40xx-v.dtb", "Anbernic RG40XX V"),
    _board("rg40xx-v-v2", "sun50i-h700-anbernic-rg40xx-v-v2-panel.dtb", "Anbernic RG40XX V"),
    _board("rgcubexx", "sun50i-h700-anbernic-rgcubexx.dtb", "Anbernic RG CubeXX"),
    _board("rg34xx", "sun50i-h700-anbernic-rg34xx.dtb", "Anbernic RG34XX"),
    _board("rg34xx-sp", "sun50i-h700-anbernic-rg34xx-sp.dtb", "Anbernic RG34XX-SP"),
    _board("rg34xx-sp-v2", "sun50i-h700-anbernic-rg34xx-sp-v2-panel.dtb", "Anbernic RG34XX-SP"),
    _board("rg28xx", "sun50i-h700-anbernic-rg28xx.dtb", "Anbernic RG28XX"),
]

def board_file(profile, filename):
    return "boards/%s/%s" % (profile.path, filename)

def board_paths(field):
    return {}

DISK_RULES = {
    "//soc/allwinner/h700:boards/anbernic/h700/90-h700-disks.rules": "usr/lib/udev/rules.d/90-h700-disks.rules",
}
