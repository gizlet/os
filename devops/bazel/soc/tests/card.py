"""What the tests of a card image share: finding its partitions, and what has to hold for the card of every SoC."""

import json
from pathlib import Path
import runpy
import shlex
import struct
import subprocess
import sys
from types import SimpleNamespace
import zlib

MIB = 1024 * 1024
SECTOR = 512


def partitions(image):
    """Returns {"boot", "root", "data"} (plus "tf1" on 4-partition storage-v2 cards) -> (MBR index from 1, byte offset, byte size), and the disk signature."""
    found = {}
    with open(image, "rb") as card:
        mbr = card.read(SECTOR)
        signature, = struct.unpack_from("<I", mbr, 440)
        for index in range(4):
            boot, kind, start, sectors = struct.unpack_from("<B3xB3xII", mbr, 446 + 16 * index)
            if not sectors:
                continue
            card.seek(start * SECTOR)
            head = card.read(2048)
            where = (index + 1, start * SECTOR, sectors * SECTOR)
            if head[:4] == b"hsqs":
                found["root"] = where
            elif head[1080:1082] == b"\x53\xef":
                found["data"] = where
            elif boot == 0x80:
                found["boot"] = where
            elif index == 3 and kind == 0x07:
                found["tf1"] = where
    assert {"boot", "root", "data"} <= set(found) <= {"boot", "root", "data", "tf1"}, f"partitions found: {sorted(found)}"
    return found, signature


def run(*command, **options):
    print("+", " ".join(map(str, command)), flush=True)
    return subprocess.run(command, check=True, **options)


def load(path, common):
    """What the Python file PATH defines. It can import the modules in the directory COMMON."""
    if str(common) not in sys.path:
        sys.path.append(str(common))
    return SimpleNamespace(**runpy.run_path(path))


# --- The partition table and the boot partition


def check_mbr(card, config):
    mbr = card.read(SECTOR)
    assert mbr[510:] == b"\x55\xaa", "MBR boot signature"
    assert mbr[440:444] == bytes.fromhex(config["disk_signature"])[::-1], "MBR disk signature"
    expected = config["partitions"]
    for index in range(4):
        entry = mbr[446 + 16 * index:462 + 16 * index]
        if index < len(expected):
            assert list(struct.unpack("<B3xB3xII", entry)) == expected[index], f"partition {index + 1}"
        else:
            assert entry == bytes(16), f"unexpected partition {index + 1}"
    assert card.seek(0, 2) == config["size_mib"] * MIB, "truncated or oversized card"
    return mbr


def read_layout(card, config):
    """Checks the partition table of the open image CARD.

    Returns the models that the update marker lists, the kernel's root= option
    and the boot partition's byte offset and size.
    """
    mbr = check_mbr(card, config)
    card.seek(SECTOR)
    marker = card.read(SECTOR).rstrip(b"\0").decode("ascii").splitlines()
    assert marker[0] == "GIZLET-UPDATE-MODELS-1"
    disk_id, = struct.unpack_from("<I", mbr, 440)
    # The immutable system and the mutable data filesystem may both use MBR type 0x83.
    # Identify the actual SquashFS by its on-card superblock at the listed partition offset.
    roots = []
    for i in range(4):
        entry = 446 + 16 * i
        if mbr[entry + 4] == 0x83:
            card.seek(struct.unpack_from("<I", mbr, entry + 8)[0] * SECTOR)
            if card.read(4) == b"hsqs":
                roots.append(i + 1)
    assert len(roots) == 1, "expected one SquashFS root partition"
    root_option = f"root=PARTUUID={disk_id:08x}-{roots[0]:02x}"
    boot_index = next(i for i, p in enumerate(config["partitions"]) if p[0] == 0x80)
    start, sectors = config["partitions"][boot_index][2:]
    return marker[1:], root_option, (start * SECTOR, sectors * SECTOR)


def copy_from_boot(work, name):
    """Copies the file NAME of the boot partition to WORK."""
    dest = work / name
    dest.parent.mkdir(parents=True, exist_ok=True)
    run("mcopy", "-i", work / "boot.vfat", "::" + name, dest)


def unpack_boot(image, boot, config, work):
    """Checks the boot partition's filesystem and leaves it, as boot.vfat, and its boot_files in WORK."""
    with image.open("rb") as card:
        card.seek(boot[0])
        (work / "boot.vfat").write_bytes(card.read(boot[1]))
    run("sfdisk", "--dump", image)
    run("fsck.fat", "-n", work / "boot.vfat")
    for name in config["boot_files"].values():
        copy_from_boot(work, name)


def check_fat16_selection_file(boot_vfat, expected_bytes):
    """Verify dtbs/selection.txt is pre-allocated as a single-cluster file for raw 2-sector patching."""
    sector_size = struct.unpack_from("<H", boot_vfat, 11)[0]
    cluster_sectors = boot_vfat[13]
    reserved = struct.unpack_from("<H", boot_vfat, 14)[0]
    fat_count = boot_vfat[16]
    root_entries = struct.unpack_from("<H", boot_vfat, 17)[0]
    fat_sectors = struct.unpack_from("<H", boot_vfat, 22)[0]
    assert sector_size == 512, f"unexpected FAT16 sector size {sector_size}"
    cluster_bytes = cluster_sectors * sector_size
    assert cluster_bytes >= 512, f"cluster size too small: {cluster_bytes}"
    fat_start = reserved * sector_size
    root_start = (reserved + fat_count * fat_sectors) * sector_size
    root_bytes = ((root_entries * 32 + sector_size - 1) // sector_size) * sector_size
    data_start = root_start + root_bytes

    def iter_dir(buf):
        lfn = ""
        name_offsets = (1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30)
        for off in range(0, len(buf), 32):
            first = buf[off]
            if first == 0:
                break
            if first == 0xE5:
                lfn = ""
                continue
            attr = buf[off + 11]
            if attr == 0x0F:
                if first & 0x40:
                    lfn = ""
                chars = []
                for noff in name_offsets:
                    code = struct.unpack_from("<H", buf, off + noff)[0]
                    if code in (0, 0xFFFF):
                        break
                    chars.append(chr(code))
                lfn = "".join(chars) + lfn
                continue
            base = buf[off:off + 8].decode("ascii", "replace").rstrip(" ")
            ext = buf[off + 8:off + 11].decode("ascii", "replace").rstrip(" ")
            short_name = f"{base}.{ext}" if ext else base
            name = lfn if lfn else short_name
            lfn = ""
            if attr & 0x08:
                continue
            cluster = struct.unpack_from("<H", buf, off + 26)[0]
            size = struct.unpack_from("<I", buf, off + 28)[0]
            yield name, attr, cluster, size

    dtbs_cluster = None
    for name, attr, cluster, _ in iter_dir(boot_vfat[root_start:root_start + root_bytes]):
        if name.lower() == "dtbs" and (attr & 0x10):
            dtbs_cluster = cluster
            break
    assert dtbs_cluster is not None and dtbs_cluster >= 2, "FAT16 missing dtbs/ directory"

    dtbs_dir = bytearray()
    c = dtbs_cluster
    while 2 <= c < 0xFFF0:
        off = data_start + (c - 2) * cluster_bytes
        dtbs_dir.extend(boot_vfat[off:off + cluster_bytes])
        c = struct.unpack_from("<H", boot_vfat, fat_start + c * 2)[0]

    sel_entry = None
    for name, attr, cluster, size in iter_dir(dtbs_dir):
        if name.lower() == "selection.txt" and not (attr & 0x10):
            sel_entry = (cluster, size)
            break
    assert sel_entry is not None, "FAT16 missing dtbs/selection.txt"
    cluster, size = sel_entry
    assert 2 <= cluster < 0xFFF0, f"dtbs/selection.txt invalid cluster {cluster}"
    assert size == len(expected_bytes) and size <= 128, f"dtbs/selection.txt unexpected size {size}"
    next_cluster = struct.unpack_from("<H", boot_vfat, fat_start + cluster * 2)[0]
    assert next_cluster >= 0xFFF8, f"dtbs/selection.txt spans multiple clusters ({next_cluster:#x})"
    data_off = data_start + (cluster - 2) * cluster_bytes
    assert boot_vfat[data_off:data_off + size] == expected_bytes, "dtbs/selection.txt raw cluster mismatch"


def check_boot_files(work, config, supports_auto):
    """Checks the board selection, the board list, the features, the boot script's format and the kernel on the boot partition.

    With SUPPORTS_AUTO U-Boot recognizes the board; otherwise the first board is the default.
    """
    files, profiles = config["boot_files"], config["profiles"]
    if "selection" in files:
        expected = "auto\n" if supports_auto else profiles[0]["dtb_name"] + "\n"
        assert (work / files["selection"]).read_text("ascii") == expected, f"dtbs/selection.txt must default to {expected!r}"
        check_fat16_selection_file((work / "boot.vfat").read_bytes(), expected.encode("ascii"))
    if "boards_json" in files:
        manifest = json.loads((work / files["boards_json"]).read_text("utf-8"))
        assert manifest["schema_version"] == 1
        assert manifest["supports_auto"] is supports_auto
        assert manifest["default_dtb"] == profiles[0]["dtb_name"]
        assert [b["dtb"] for b in manifest["boards"]] == [p["dtb_name"] for p in profiles]
        for entry, profile in zip(manifest["boards"], profiles, strict=True):
            assert entry["id"] == profile["name"]
            assert entry["name"] == profile["label"]
            assert entry["root"] == profile["root"]
            assert entry["hint"] == profile["hint"]
            assert "overclock" not in entry
    # Desktop Launchers read the features file from a card in a computer, one name a line.
    if "boot_features" in config:
        copy_from_boot(work, "features")
        features = (work / "features").read_text("ascii").splitlines()
        assert features == config["boot_features"], f"boot partition features {features}"
        print(f"The boot partition's features: {' '.join(features)}")
    run("dumpimage", "-l", work / files["script"])
    kernel = (work / files["kernel"]).read_bytes()
    assert kernel[56:60] == b"ARM\x64", "AArch64 Linux Image magic"
    # Ensure dual-bank A/B kernel + DTBs leave ample headroom on 64 MiB FAT16 GIZLETBOOT.
    assert 2 * len(kernel) <= 56 * MIB, f"Dual-bank kernel ({2 * len(kernel)} B) exceeds 56 MiB p1 budget"


def check_script(script, commands):
    header, payload = script[:64], script[64:]
    magic, hcrc, _, size, load, entry, dcrc, os_id, arch, kind, compression = struct.unpack_from(">7I4B", header)
    assert (magic, size, load, entry) == (0x27051956, len(payload), 0, 0), "U-Boot script header"
    assert (os_id, arch, kind, compression) == (5, 22, 6, 0), "U-Boot image type"
    assert zlib.crc32(header[:4] + bytes(4) + header[8:]) == hcrc, "script header CRC"
    assert zlib.crc32(payload) == dcrc, "script data CRC"
    assert struct.unpack_from(">II", payload) == (len(commands), 0) and payload[8:] == commands, "boot.cmd contents"
    # U-Boot defaults to CONFIG_SYS_MAXARGS=16; verify no simple command exceeds it,
    # and forbid commands missing from shipped SoC U-Boot builds (fatrm, setexpr, ext4load).
    for line in commands.decode().splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        for segment in stripped.split("&&"):
            tokens = shlex.split(segment.strip().rstrip(";"))
            if tokens and tokens[0] in ("if", "elif"):
                tokens = tokens[1:]
            if tokens and tokens[-1] == "then":
                tokens = tokens[:-1]
            assert len(tokens) <= 16, f"U-Boot command exceeds CONFIG_SYS_MAXARGS=16 ({len(tokens)} args): {segment!r}"
            assert not (tokens and tokens[0] in ("fatrm", "setexpr", "ext4load")), (
                f"Forbidden U-Boot command in boot.cmd: {segment!r}"
            )


# --- The boards' device trees


def fdt(dtb, node, prop, kind=None):
    command = ["fdtget"] + (["-t", kind] if kind else []) + [dtb, node, prop]
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()


def check_device_tree(dtb, config):
    for node, prop, value in config.get("properties", []):
        assert fdt(dtb, node, prop) == value, f"{node} {prop}"
    for node, prop, target in config.get("links", []):
        assert fdt(dtb, node, prop, "x") == fdt(dtb, target, "phandle", "x"), f"{node} {prop} -> {target}"


def check_boards(work, config, validators, *checks):
    """Runs each board's verify.py, and CHECKS, on its device tree. Returns the models an update marker has to list.

    A verify.py can import what the boards of its SoC share from boards/common/.
    """
    models = []
    for profile, validator in zip(config["profiles"], validators, strict=True):
        tree = profile["dtb"]
        if tree != config["boot_files"]["dtb"]:
            copy_from_boot(work, tree)
        dtb = str(work / tree)
        load(validator, Path(validator).parents[2] / "common").check(dtb, fdt, check_device_tree)
        for check in checks:
            check(dtb)
        for model in [fdt(dtb, "/", "model"), *profile.get("legacy_models", [])]:
            if model not in models:
                models.append(model)
        print(f"{tree} passes {validator}")
    return models
