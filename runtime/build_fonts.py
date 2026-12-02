"""Build the static fonts and icon map used by Gizlet applications."""

import json
import re
import shutil
import sys
import tempfile
import zipfile
from pathlib import Path


def prepare(source, destination, characters, weight):
    font = TTFont(source, recalcTimestamp=False)
    options = subset.Options()
    options.drop_tables += ["GDEF", "GSUB", "GPOS", "BASE", "STAT", "MATH", "vhea", "vmtx", "VORG"]
    options.hinting = False
    builder = subset.Subsetter(options=options)
    builder.populate(unicodes=characters)
    builder.subset(font)
    if "fvar" in font:
        instantiateVariableFont(font, {"wght": weight}, inplace=True, optimize=False)
    if font["head"].unitsPerEm != 1000:
        scale_upem(font, 1000)
    font.save(destination)


def merge(inputs, output, weight_name, weight, icon_map, scratch):
    inputs_by_priority = [
        inputs / "Atkinson.ttf",
        inputs / "Noto.ttf",
        inputs / f"Phosphor-{weight_name}.ttf",
    ]
    latin, cjk, icons = [set(TTFont(source).getBestCmap()) for source in inputs_by_priority]
    icon_points = set(icon_map.values())
    if not icon_points <= icons or icon_points & (latin | cjk):
        raise ValueError(f"Incompatible Phosphor {weight_name} character map")
    characters_by_priority = [latin, cjk - latin, icon_points]
    files = []
    for source, characters in zip(inputs_by_priority, characters_by_priority):
        prepared = scratch / source.name
        prepare(source, prepared, characters, weight)
        files.append(prepared)

    font = Merger().merge(files)
    names = font["name"]
    family = "Gizlet Sans"
    postscript_name = f"GizletSans-{weight_name}"
    replacements = {
        1: family, 2: weight_name, 3: postscript_name, 4: f"{family} {weight_name}",
        5: "Version 1.000", 6: postscript_name,
    }
    names.names = [entry for entry in names.names if entry.nameID not in (*replacements, 16, 17, 21, 22)]
    for name_id, value in replacements.items():
        names.setName(value, name_id, 3, 1, 0x409)
    font.recalcTimestamp = False
    if set(font.getBestCmap()) != latin | cjk | icon_points or font["OS/2"].usWeightClass != weight:
        raise ValueError(f"Unexpected coverage or weight in {postscript_name}")
    font.save(output / f"{postscript_name}.ttf")


def main(inputs, output, scratch):
    output.mkdir(parents=True, exist_ok=True)
    glyphs = re.findall(
        r'\.ph\.ph-([a-z0-9-]+):before\s*\{\s*content:\s*"\\([a-fA-F0-9]+)";',
        (inputs / "Phosphor.css").read_text(),
    )
    icon_map = {name: int(code, 16) for name, code in glyphs}
    if not icon_map or not all(0xE000 <= code <= 0xF8FF for code in icon_map.values()):
        raise ValueError("Expected Phosphor icon names in the Unicode Private Use Area")
    for weight_name, weight in (("Regular", 400), ("Bold", 700)):
        merge(inputs, output, weight_name, weight, icon_map, scratch)
    (output / "phosphor-icons.json").write_text(json.dumps(icon_map, sort_keys=True, indent=2) + "\n")
    for filename in ("Atkinson-OFL.txt", "Noto-OFL.txt", "Phosphor-MIT.txt"):
        shutil.copyfile(inputs / filename, output / filename)
    noto_copyright = TTFont(inputs / "Noto.ttf")["name"].getDebugName(0)
    (output / "NOTICE.txt").write_text(
        "Gizlet Sans is distributed under SIL Open Font License 1.1.\n"
        "It combines Atkinson Hyperlegible Next, Noto Sans CJK SC and Phosphor Icons.\n"
        "The upstream license terms and copyright notices accompany this font.\n"
        f"Noto Sans CJK SC: {noto_copyright}\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    input_dir, output_dir = map(Path, sys.argv[1:])
    with tempfile.TemporaryDirectory() as temp_dir:
        scratch_dir = Path(temp_dir)
        with zipfile.ZipFile(input_dir / "fonttools.whl") as wheel:
            wheel.extractall(scratch_dir / "fonttools")
        sys.path.insert(0, str(scratch_dir / "fonttools"))
        from fontTools import subset
        from fontTools.merge import Merger
        from fontTools.ttLib import TTFont
        from fontTools.ttLib.scaleUpem import scale_upem
        from fontTools.varLib.instancer import instantiateVariableFont

        main(input_dir, output_dir, scratch_dir)
