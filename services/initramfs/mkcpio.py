#!/usr/bin/env python3
"""Builds a deterministic SVR4 newc cpio archive for the embedded kernel initramfs."""

import pathlib
import stat
import sys


def pad4(n: int) -> bytes:
    rem = n % 4
    return b"\x00" * ((4 - rem) % 4)


def cpio_entry(
    ino: int,
    mode: int,
    nlink: int,
    mtime: int,
    name: str,
    data: bytes,
    rdevmajor: int = 0,
    rdevminor: int = 0,
) -> bytes:
    name_bytes = name.encode("ascii") + b"\x00"
    header = (
        f"070701"
        f"{ino:08x}"
        f"{mode:08x}"
        f"{0:08x}"
        f"{0:08x}"
        f"{nlink:08x}"
        f"{mtime:08x}"
        f"{len(data):08x}"
        f"{0:08x}"
        f"{0:08x}"
        f"{rdevmajor:08x}"
        f"{rdevminor:08x}"
        f"{len(name_bytes):08x}"
        f"{0:08x}"
    ).encode("ascii")
    out = header + name_bytes + pad4(len(header) + len(name_bytes))
    if data:
        out += data + pad4(len(data))
    return out


def main() -> None:
    if len(sys.argv) != 4:
        sys.exit("usage: mkcpio.py INIT_BIN EPOCH OUT_CPIO")
    init_bin = pathlib.Path(sys.argv[1]).read_bytes()
    epoch = int(sys.argv[2])
    out_path = pathlib.Path(sys.argv[3])

    chunks = []
    ino = 1
    for d in ("dev", "mnt", "mnt/p3", "newroot", "proc", "run", "sys"):
        chunks.append(cpio_entry(ino, stat.S_IFDIR | 0o755, 2, epoch, d, b""))
        ino += 1
    # Provide /dev/console and /dev/null so Linux opens the initial console before PID 1 starts.
    chunks.append(cpio_entry(ino, stat.S_IFCHR | 0o600, 1, epoch, "dev/console", b"", 5, 1))
    ino += 1
    chunks.append(cpio_entry(ino, stat.S_IFCHR | 0o666, 1, epoch, "dev/null", b"", 1, 3))
    ino += 1
    chunks.append(cpio_entry(ino, stat.S_IFREG | 0o755, 1, epoch, "init", init_bin))
    chunks.append(cpio_entry(0, 0, 1, 0, "TRAILER!!!", b""))

    payload = b"".join(chunks)
    # Pad archive to a 512-byte boundary, matching standard cpio tools.
    rem = len(payload) % 512
    if rem:
        payload += b"\x00" * (512 - rem)
    out_path.write_bytes(payload)


if __name__ == "__main__":
    main()
