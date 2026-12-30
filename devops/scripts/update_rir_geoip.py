#!/usr/bin/env python3
"""Builds launcher/crates/base/assets/rir-geoip.bin from the five official RIR delegated tables.

Usage:
    # Build from local copies (afrinic.txt, apnic.txt, arin.txt, lacnic.txt, ripencc.txt):
    python3 devops/scripts/update_rir_geoip.py --dir /path/to/rir

    # Download fresh official RIR tables and rebuild:
    python3 devops/scripts/update_rir_geoip.py --download

Binary format (zlib-compressed):
    magic        4 bytes   b"GZIR"
    version      1 byte    1
    snapshot     u32 LE    YYYYMMDD (latest date across the 5 RIR headers)
    cc_count     u16 LE    number of 2-letter lowercase ISO territory codes (<= 255)
    cc_table     2*N bytes ASCII lowercase territory codes, sorted
    v4_count     u32 LE    number of merged non-overlapping IPv4 ranges
    v6_count     u32 LE    number of merged non-overlapping IPv6 /64-aligned ranges
    v4_entries   repeated  (gap_varint, span_varint, cc_idx_u8)
    v6_entries   repeated  (gap_varint, span_varint, cc_idx_u8)  # top 64 bits
"""

from __future__ import annotations

import argparse
import hashlib
import ipaddress
import pathlib
import struct
import sys
import tempfile
import urllib.request
import zlib

RIR_URLS = {
    "afrinic.txt": "https://ftp.afrinic.net/pub/stats/afrinic/delegated-afrinic-extended-latest",
    "apnic.txt": "https://ftp.apnic.net/stats/apnic/delegated-apnic-extended-latest",
    "arin.txt": "https://ftp.arin.net/pub/stats/arin/delegated-arin-extended-latest",
    "lacnic.txt": "https://ftp.lacnic.net/pub/stats/lacnic/delegated-lacnic-extended-latest",
    "ripencc.txt": "https://ftp.ripe.net/pub/stats/ripencc/delegated-ripencc-extended-latest",
}

MAGIC = b"GZIR"
VERSION = 1


def encode_uvarint(value: int, out: bytearray) -> None:
    if value < 0:
        raise ValueError(f"negative varint value: {value}")
    while value >= 0x80:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.append(value)


def load_territories(path: pathlib.Path) -> set[str]:
    codes: set[str] = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        code = line.split("\t", 1)[0].strip().lower()
        if len(code) == 2 and code.isascii() and code.isalpha():
            codes.add(code)
    if not codes:
        raise RuntimeError(f"no territory codes found in {path}")
    return codes


def parse_rir_file(
    path: pathlib.Path,
    territories: set[str],
    v4: list[tuple[int, int, str]],
    v6: list[tuple[int, int, str]],
) -> int:
    expected_records: int | None = None
    snapshot_date = 0
    seen_records = 0

    with path.open("r", encoding="utf-8") as fh:
        for raw in fh:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split("|")
            if expected_records is None and len(parts) >= 6 and parts[0][0].isdigit():
                expected_records = int(parts[3])
                enddate = parts[5]
                if len(enddate) == 8 and enddate.isdigit():
                    snapshot_date = max(snapshot_date, int(enddate))
                continue
            if len(parts) >= 6 and parts[5] == "summary":
                continue
            if len(parts) < 7:
                continue
            seen_records += 1
            _reg, cc, rtype, start, value, _date, status = parts[:7]
            if status not in ("allocated", "assigned"):
                continue
            code = cc.strip().lower()
            if len(code) != 2 or not code.isascii() or not code.isalpha():
                continue
            if code not in territories:
                continue
            if rtype == "ipv4":
                addr = int(ipaddress.IPv4Address(start))
                count = int(value)
                if count <= 0 or addr + count - 1 > 0xFFFFFFFF:
                    raise ValueError(f"{path}: invalid IPv4 range {start}/{value}")
                v4.append((addr, addr + count - 1, code))
            elif rtype == "ipv6":
                addr = int(ipaddress.IPv6Address(start))
                prefix = int(value)
                if prefix <= 0 or prefix > 64:
                    raise ValueError(f"{path}: IPv6 prefix /{prefix} > /64 not supported ({start})")
                start_hi = addr >> 64
                size_hi = 1 << (64 - prefix)
                end_hi = start_hi + size_hi - 1
                if end_hi > 0xFFFFFFFFFFFFFFFF:
                    raise ValueError(f"{path}: invalid IPv6 range {start}/{prefix}")
                v6.append((start_hi, end_hi, code))

    if expected_records is None:
        raise RuntimeError(f"{path}: missing RIR version header")
    # Allow tiny header rounding differences (some RIRs omit/count 1-2 reserved lines differently),
    # while still catching truncated downloads reliably.
    if seen_records < expected_records - 100:
        raise RuntimeError(
            f"{path}: file appears truncated (expected ~{expected_records} records, saw {seen_records})"
        )
    return snapshot_date


def normalize_and_merge(ranges: list[tuple[int, int, str]]) -> list[tuple[int, int, str]]:
    """Sorts, resolves any overlaps (narrower range wins), and merges adjacent same-country ranges."""
    # Sort by start ascending, then narrower ranges first so more-specific allocations win.
    ranges.sort(key=lambda item: (item[0], item[1] - item[0], item[2]))
    out: list[tuple[int, int, str]] = []
    for start, end, cc in ranges:
        if out and start <= out[-1][1]:
            prev_s, prev_e, prev_cc = out[-1]
            if prev_cc == cc:
                if end > prev_e:
                    out[-1] = (prev_s, end, prev_cc)
                continue
            if start == prev_s:
                # Earlier entry is narrower (or equal); trim the current entry past it.
                if end <= prev_e:
                    continue
                start = prev_e + 1
            else:
                # Split/trim earlier broader entry so the narrower inner range wins.
                out[-1] = (prev_s, start - 1, prev_cc)
                if prev_e > end:
                    out.append((start, end, cc))
                    out.append((end + 1, prev_e, prev_cc))
                    continue
        if out and out[-1][2] == cc and out[-1][1] + 1 == start:
            out[-1] = (out[-1][0], end, cc)
        else:
            out.append((start, end, cc))

    # Sanity-verify strict non-overlapping ascending order.
    for i in range(1, len(out)):
        assert out[i - 1][0] <= out[i - 1][1] < out[i][0] <= out[i][1], (
            f"range invariant broken at {i}: {out[i - 1]} vs {out[i]}"
        )
    return out


def encode_table(
    snapshot_date: int,
    v4: list[tuple[int, int, str]],
    v6: list[tuple[int, int, str]],
) -> bytes:
    countries = sorted({cc for _, _, cc in v4} | {cc for _, _, cc in v6})
    if len(countries) > 255:
        raise RuntimeError(f"too many country codes ({len(countries)} > 255)")
    cc_to_idx = {cc: idx for idx, cc in enumerate(countries)}

    raw = bytearray()
    raw.extend(MAGIC)
    raw.append(VERSION)
    raw.extend(struct.pack("<IH", snapshot_date, len(countries)))
    for cc in countries:
        raw.extend(cc.encode("ascii"))
    raw.extend(struct.pack("<II", len(v4), len(v6)))

    prev = 0
    for start, end, cc in v4:
        encode_uvarint(start - prev, raw)
        encode_uvarint(end - start, raw)
        raw.append(cc_to_idx[cc])
        prev = end + 1

    prev = 0
    for start_hi, end_hi, cc in v6:
        encode_uvarint(start_hi - prev, raw)
        encode_uvarint(end_hi - start_hi, raw)
        raw.append(cc_to_idx[cc])
        prev = end_hi + 1

    return zlib.compress(bytes(raw), level=9)


def download_all(dest: pathlib.Path) -> None:
    for name, url in RIR_URLS.items():
        print(f"Downloading {name} from {url} ...", file=sys.stderr)
        req = urllib.request.Request(url, headers={"User-Agent": "gizlet-os-rir-updater/1"})
        with urllib.request.urlopen(req, timeout=180) as resp:
            (dest / name).write_bytes(resp.read())


def main() -> int:
    repo_root = pathlib.Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--dir", type=pathlib.Path, help="Directory with the 5 downloaded RIR *.txt files")
    group.add_argument("--download", action="store_true", help="Download latest official RIR files")
    parser.add_argument(
        "--territories",
        type=pathlib.Path,
        default=repo_root / "launcher/crates/base/src/territories.tsv",
        help="Path to launcher/crates/base/src/territories.tsv",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        default=repo_root / "launcher/crates/base/assets/rir-geoip.bin",
        help="Output compressed binary path",
    )
    args = parser.parse_args()

    territories = load_territories(args.territories)
    v4: list[tuple[int, int, str]] = []
    v6: list[tuple[int, int, str]] = []
    snapshot_date = 0

    with tempfile.TemporaryDirectory() as tmp:
        src_dir = args.dir
        if args.download:
            src_dir = pathlib.Path(tmp)
            download_all(src_dir)
        assert src_dir is not None
        for name in sorted(RIR_URLS):
            path = src_dir / name
            if not path.is_file():
                raise SystemExit(f"missing RIR file: {path}")
            date = parse_rir_file(path, territories, v4, v6)
            snapshot_date = max(snapshot_date, date)

    merged_v4 = normalize_and_merge(v4)
    merged_v6 = normalize_and_merge(v6)
    compressed = encode_table(snapshot_date, merged_v4, merged_v6)

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(compressed)
    digest = hashlib.sha256(compressed).hexdigest()
    print(
        f"Wrote {args.out} ({len(compressed)} bytes, sha256={digest}, "
        f"snapshot={snapshot_date}, ipv4={len(merged_v4)}, ipv6={len(merged_v6)})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
