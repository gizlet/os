import hashlib
import json
import os
import stat
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path


def main():
    source = Path(__file__).resolve().parent
    dist = Path(sys.argv[1]).resolve()
    dist.mkdir(parents=True, exist_ok=True)
    manifest = (source / "manifest.json").read_bytes()
    spec = json.loads(manifest)
    filename = "-".join(spec[key] for key in ("id", "version", "target", "tier"))
    destination = dist / (filename + ".gzl")
    with tempfile.TemporaryDirectory(dir=dist) as temporary:
        binary = Path(temporary) / "gizlet-ai"
        qrcode = json.loads(subprocess.check_output(
            ["go", "mod", "download", "-json", "github.com/skip2/go-qrcode"], cwd=source,
        ))
        go_root = Path(subprocess.check_output(["go", "env", "GOROOT"], cwd=source, text=True).strip())
        go_license = go_root / "LICENSE"
        if not go_license.is_file():
            go_license = go_root.parent / "LICENSE"
        subprocess.run(
            ["go", "build", "-mod=readonly", "-trimpath", "-buildvcs=false",
             "-ldflags=-s -w", "-o", binary, "."],
            cwd=source,
            env=dict(os.environ, GOOS="linux", GOARCH="arm64", CGO_ENABLED="0"),
            check=True,
        )
        files = {
            "manifest.json": (manifest, 0o644),
            spec["entry"]: (binary.read_bytes(), 0o755),
            "licenses/go.txt": (go_license.read_bytes(), 0o644),
            "licenses/go-qrcode.txt": ((Path(qrcode["Dir"]) / "LICENSE").read_bytes(), 0o644),
        }
        checksums = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n"
                            for name, (data, _) in sorted(files.items()))
        files["CHECKSUMS"] = (checksums.encode(), 0o644)
        archive_path = Path(temporary) / destination.name
        with zipfile.ZipFile(archive_path, "w", allowZip64=False) as archive:
            for name, (data, mode) in sorted(files.items()):
                entry = zipfile.ZipInfo(name)
                entry.create_system = 3
                entry.external_attr = (stat.S_IFREG | mode) << 16
                archive.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        archive_path.replace(destination)
    print(destination)


if __name__ == "__main__":
    main()
