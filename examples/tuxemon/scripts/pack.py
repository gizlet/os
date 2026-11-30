import hashlib
import json
import sys
import tomllib
import zipfile
from pathlib import Path


def main():
    staging, dist = map(Path, sys.argv[1:])
    spec = tomllib.loads((Path(__file__).resolve().parents[1] / "gizlet.toml").read_text())
    manifest = {key: spec[key] for key in ("id", "name", "version", "runtime", "color", "description", "descriptions")}
    manifest.update(schema=1, **spec["packages"][0])
    (staging / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    files = sorted(file for file in staging.rglob("*") if file.is_file())
    name = "-".join(manifest[key] for key in ("id", "version", "target", "tier")) + ".gzl"
    path = dist / name
    temporary = path.with_suffix(".gzl.tmp")
    try:
        with zipfile.ZipFile(temporary, "w", allowZip64=False) as archive:
            checksums = []
            for file in files:
                relative = file.relative_to(staging).as_posix()
                with file.open("rb") as stream:
                    checksum = hashlib.file_digest(stream, "sha256").hexdigest()
                checksums.append(f"{checksum}  {relative}\n")
                archive.write(file, relative)
            archive.writestr("CHECKSUMS", "".join(checksums))
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)
    print(path)


if __name__ == "__main__":
    main()
