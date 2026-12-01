"""Packs Print Worksheet as a .gzl in DIST: its manifest, the script and CHECKSUMS.

Usage: python3 -I examples/print-worksheet/package.py DIST
"""

import hashlib
import json
import sys
import zipfile
from pathlib import Path


def main():
    source = Path(__file__).resolve().parent
    dist = Path(sys.argv[1]).resolve()
    dist.mkdir(parents=True, exist_ok=True)
    manifest = (source / "manifest.json").read_bytes()
    spec = json.loads(manifest)
    files = {"manifest.json": (manifest, 0o644), spec["entry"]: ((source / "worksheet.js").read_bytes(), 0o755)}
    sums = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, (data, _) in sorted(files.items()))
    files["CHECKSUMS"] = (sums.encode(), 0o644)
    destination = dist / ("-".join(spec[key] for key in ("id", "version", "target", "tier")) + ".gzl")
    with zipfile.ZipFile(destination, "w", zipfile.ZIP_DEFLATED) as package:
        for name, (data, mode) in files.items():
            info = zipfile.ZipInfo(name, (2024, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = (0o100000 | mode) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            package.writestr(info, data)
    print(destination)


if __name__ == "__main__":
    main()
