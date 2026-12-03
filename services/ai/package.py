import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path


RUST_TARGET = "aarch64-unknown-linux-gnu"
FONTS = {"Inter-Regular.ttf": "Inter-OFL.txt", "Inter-SemiBold.ttf": "Inter-OFL.txt",
         "DroidSansFallbackFull.ttf": "DroidSansFallback-LICENSE.txt"}
LICENSE_NAME = re.compile(r"(?i)^(licen[cs]e|copying|notice|unlicense)([.\-_][A-Za-z0-9.\-_]*)?$")


def launcher_fonts(source):
    """The fonts directory of the rayui release the Launcher locks, which
    bundles the fonts the Launcher draws with and their licenses."""
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--quiet", "--locked", "--format-version", "1"],
        cwd=source.parent.parent / "launcher"))
    rayui = next(package for package in meta["packages"] if package["name"] == "rayui")
    return Path(rayui["manifest_path"]).parent / "fonts"


def settings_program(source, path):
    """The settings program the launcher opens (settings/, Rust and raylib) at
    PATH, the launcher's fonts it draws with, and the licenses of what it links:
    its crates, Rust's standard library and the parts zig links in."""
    crate = source / "settings"
    env = dict(os.environ,
               CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=str(crate / "zig-cc"),
               CARGO_ENCODED_RUSTFLAGS=f"--remap-path-prefix={source}=/src")
    subprocess.run(["cargo", "build", "--quiet", "--release", "--locked", "--target", RUST_TARGET],
                   cwd=crate, env=env, check=True)
    files = {path: ((crate / "target" / RUST_TARGET / "release" / "gizlet-ai-settings").read_bytes(), 0o755),
             "licenses/gizlet-ai-settings.txt": ((crate / "LICENSE").read_bytes(), 0o644)}
    fonts = launcher_fonts(source)
    for font, license_file in FONTS.items():
        files[f"share/gizlet-ai-settings/{font}"] = ((fonts / font).read_bytes(), 0o644)
        files[f"licenses/fonts/{license_file}"] = ((fonts / license_file).read_bytes(), 0o644)
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--quiet", "--locked", "--format-version", "1", "--filter-platform", RUST_TARGET],
        cwd=crate))
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    linked, queue = set(), [meta["resolve"]["root"]]
    while queue:
        for dep in nodes[queue.pop()]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]) and dep["pkg"] not in linked:
                linked.add(dep["pkg"])
                queue.append(dep["pkg"])
    for package in meta["packages"]:
        if package["id"] not in linked:
            continue
        directory = Path(package["manifest_path"]).parent
        found = sorted(f for f in directory.iterdir() if f.is_file() and LICENSE_NAME.match(f.name))
        if not found:
            sys.exit(f"no license file in crate {package['name']} {package['version']}")
        for f in found:
            files[f"licenses/crates/{package['name']}-{package['version']}/{f.name}"] = (f.read_bytes(), 0o644)
    rust = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()) / "share/doc/rust/licenses"
    files["licenses/rust/LICENSE-MIT.txt"] = ((rust / "MIT.txt").read_bytes(), 0o644)
    files["licenses/rust/LICENSE-APACHE.txt"] = ((rust / "Apache-2.0.txt").read_bytes(), 0o644)
    # zig env prints ZON (or JSON before 0.14); both name lib_dir the same way.
    zig_env = subprocess.check_output(["zig", "env"], text=True)
    zig_lib = Path(re.search(r'\.?"?lib_dir"?\s*[=:]\s*"([^"]+)"', zig_env).group(1))
    zig_license = next(p / "LICENSE" for p in (zig_lib.parent, zig_lib.parent.parent, zig_lib.parent.parent.parent)
                       if (p / "LICENSE").is_file())
    files["licenses/zig/LICENSE"] = (zig_license.read_bytes(), 0o644)
    files["licenses/zig/libunwind/LICENSE.TXT"] = ((zig_lib / "libunwind" / "LICENSE.TXT").read_bytes(), 0o644)
    return files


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
        files.update(settings_program(source, spec["settings"]))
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
