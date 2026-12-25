#!/usr/bin/env python3
"""Deterministic OS-base OTA helpers: pack dtbs.tar and compute content-addressed os-base-id."""

import hashlib
import io
import pathlib
import sys
import tarfile


def pack_dtbs(epoch: int, out_path: pathlib.Path, pairs: list[str]) -> None:
    entries = []
    for pair in pairs:
        dest, src = pair.split("=", 1)
        entries.append((dest, pathlib.Path(src)))
    entries.sort(key=lambda item: item[0])
    with tarfile.open(out_path, "w", format=tarfile.USTAR_FORMAT) as tf:
        for dest, src in entries:
            data = src.read_bytes()
            info = tarfile.TarInfo(name=dest)
            info.size = len(data)
            info.mtime = epoch
            info.mode = 0o644
            info.uid = 0
            info.gid = 0
            info.uname = "root"
            info.gname = "root"
            tf.addfile(info, io.BytesIO(data))


def compute_os_base_id(out_path: pathlib.Path, inputs: list[str]) -> None:
    h = hashlib.sha256()
    for path_str in inputs:
        path = pathlib.Path(path_str)
        h.update(path.name.encode("utf-8") + b"\x00")
        with path.open("rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        h.update(b"\x00")
    out_path.write_text(f"b1-{h.hexdigest()[:8]}\n", encoding="ascii")


def main() -> None:
    cmd = sys.argv[1]
    if cmd == "dtbs":
        pack_dtbs(int(sys.argv[2]), pathlib.Path(sys.argv[3]), sys.argv[4:])
    elif cmd == "id":
        compute_os_base_id(pathlib.Path(sys.argv[2]), sys.argv[3:])
    else:
        sys.exit(f"unknown subcommand: {cmd}")


if __name__ == "__main__":
    main()
