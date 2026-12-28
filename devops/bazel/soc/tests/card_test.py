"""Check a Rockchip legacy-boot card image read back as a regular file.

Usage: card_test.py IMAGE BL31_ELF TRUST_SHA256 BOOT_CMD CONFIG_JSON

CONFIG_JSON describes the board's card: MBR disk signature, partitions as
[boot flag, type, first sector, sectors], total size, the pinned IDB digest
and length, the boot partition's file names, optional `dtb_copies` that must
equal the device tree, device tree expectations and `overlays` that must apply
to it.
The BootROM stages sit at the legacy offsets: IDB at sector 64, U-Boot at
8 MiB and BL31 trust at 12 MiB.
"""

import hashlib
import json
from pathlib import Path
import runpy
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib

MIB = 1024 * 1024
SECTOR = 512


def rk_crc32(payload):
    # Rockchip loaderimage uses a non-reflected CRC with init=0 and this polynomial.
    table = []
    for byte in range(256):
        crc = byte << 24
        for _ in range(8):
            crc = ((crc << 1) ^ (0x04C10DB7 if crc & 0x80000000 else 0)) & 0xFFFFFFFF
        table.append(crc)
    crc = 0
    for byte in payload:
        crc = ((crc << 8) & 0xFFFFFFFF) ^ table[(crc >> 24) ^ byte]
    return crc


def check_loader(loader, work):
    primary = loader[:MIB]
    assert len(loader) == 4 * MIB and loader == primary * 4, "U-Boot copies"
    magic, version, reserved, addr, size, crc, digest_size = struct.unpack_from("<8s6I", primary)
    assert (magic, version, reserved, addr, digest_size) == (b"LOADER  ", 0, 0, 0x200000, 32), "LOADER header"
    assert 0 < size <= MIB - 2048, "U-Boot length"
    payload = primary[2048:2048 + size]
    assert rk_crc32(payload) == crc, "U-Boot CRC"
    assert hashlib.sha256(payload + primary[16:24] + primary[28:32]).digest() == primary[32:64], "U-Boot SHA-256"
    # Verify U-Boot's embedded dt-spl.dtb retains &emmc so do_hwrev() can probe mmc0.
    offset = 0
    uboot_dtb = None
    while True:
        offset = payload.find(b"\xd0\x0d\xfe\xed", offset)
        if offset < 0 or offset + 40 > len(payload):
            break
        _, totalsize, _, _, _, ver, *_ = struct.unpack_from(">10I", payload, offset)
        if 1024 <= totalsize <= len(payload) - offset and ver == 17:
            uboot_dtb = work / "uboot.dtb"
            uboot_dtb.write_bytes(payload[offset:offset + totalsize])
            break
        offset += 4
    assert uboot_dtb is not None, "embedded U-Boot FDT missing"
    assert fdt(uboot_dtb, "/aliases", "mmc0") == "/dwmmc@ff390000", "U-Boot FDT missing mmc0 alias"
    assert fdt(uboot_dtb, "/dwmmc@ff390000", "status") == "okay", "U-Boot FDT missing enabled &emmc"
    assert fdt(uboot_dtb, "/aliases", "i2c0") == "/i2c@ff180000", "U-Boot FDT missing i2c0 alias"
    assert fdt(uboot_dtb, "/aliases", "i2c1") == "/i2c@ff190000", "U-Boot FDT missing i2c1 alias"
    assert fdt(uboot_dtb, "/aliases", "i2c2") == "/i2c@ff1a0000", "U-Boot FDT missing i2c2 alias"
    assert fdt(uboot_dtb, "/i2c@ff180000", "status") == "okay", "U-Boot FDT missing enabled &i2c0"
    assert fdt(uboot_dtb, "/i2c@ff190000", "status") == "okay", "U-Boot FDT missing enabled &i2c1"
    assert fdt(uboot_dtb, "/i2c@ff1a0000", "status") == "okay", "U-Boot FDT missing enabled &i2c2"
    i2c0_children = subprocess.run(["fdtget", "-l", uboot_dtb, "/i2c@ff180000"],
                                   check=True, capture_output=True, text=True).stdout.split()
    assert not i2c0_children, f"U-Boot FDT must keep pmic@20 stripped from &i2c0: {i2c0_children}"


def elf_segments(elf):
    assert elf[:6] == b"\x7fELF\x02\x01" and struct.unpack_from("<H", elf, 18)[0] == 183, "AArch64 BL31 ELF"
    offset, = struct.unpack_from("<Q", elf, 32)
    size, count = struct.unpack_from("<HH", elf, 54)
    assert size == 56 and offset + count * size <= len(elf), "ELF program header extent"
    segments = []
    for i in range(count):
        kind, _, start, vaddr, paddr, filesz, _, _ = struct.unpack_from("<II6Q", elf, offset + i * size)
        if kind == 1:
            assert filesz > 0 and start + filesz <= len(elf), "ELF PT_LOAD extent"
            segments.append((vaddr, paddr, elf[start:start + filesz]))
    return segments


def check_trust(trust, segments, golden):
    primary = trust[:2 * MIB]
    assert len(trust) == 4 * MIB and trust == primary * 2, "BL31 backup copy"
    magic, version, flags, size = struct.unpack_from("<4sIII", primary)
    count, sign = size >> 16, (size & 0xFFFF) * 4
    assert (magic, version, flags, count, sign) == (b"BL3X", 0, 0x23, len(segments), 0x320 + 48 * len(segments)), "BL3X component table"
    next_sector = 4
    for i, (_, paddr, segment) in enumerate(segments):
        desc = 0x320 + 48 * i
        digest, addr, padded_size, _, _ = struct.unpack_from("<32s4I", primary, desc)
        kind, start, sectors, _ = struct.unpack_from("<4sIII", primary, sign + 256 + 16 * i)
        assert addr == paddr, f"BL31[{i}] physical load address {addr:#x} != {paddr:#x}"
        expected_sectors = ((len(segment) + 2047) // 2048) * 4
        assert padded_size == sectors == expected_sectors, f"BL31[{i}] sector count"
        assert kind == b"BL31" and start == next_sector, f"BL31[{i}] storage address"
        next_sector += sectors
        payload = primary[start * SECTOR:next_sector * SECTOR]
        assert payload == segment.ljust(sectors * SECTOR, b"\0"), f"BL31[{i}] ELF contents"
        assert hashlib.sha256(payload).digest() == digest, f"BL31[{i}] segment digest"
    assert hashlib.sha256(trust).hexdigest() == golden, "4 MiB trust region differs from the pinned digest"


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
    import shlex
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


def check_regressions(trust, segments, golden, script, commands):
    case = unittest.TestCase()
    # Both old trust copies had correct payload digests even when the load table used VMAs.
    wrong = bytearray(trust[:2 * MIB])
    for i, (vaddr, _, _) in enumerate(segments):
        struct.pack_into("<I", wrong, 0x320 + 48 * i + 32, vaddr)
    with case.assertRaisesRegex(AssertionError, "physical load address"):
        check_trust(wrong * 2, segments, golden)
    wrong = bytearray(trust[:2 * MIB])
    struct.pack_into("<I", wrong, 0x320 + 36, 0)
    with case.assertRaisesRegex(AssertionError, "sector count"):
        check_trust(wrong * 2, segments, golden)
    with case.assertRaisesRegex(AssertionError, "component table"):
        check_trust((b"BL3X" + bytes(2 * MIB - 4)) * 2, segments, golden)
    wrong = bytearray(script)
    wrong[30] = 2  # IH_TYPE_KERNEL with an otherwise valid header and command stream.
    struct.pack_into(">I", wrong, 4, zlib.crc32(wrong[:4] + bytes(4) + wrong[8:64]))
    with case.assertRaisesRegex(AssertionError, "image type"):
        check_script(wrong, commands)
    print("Rejected incorrect physical addresses, sector counts, signature-only trust and non-script boot image")


def run(*command, **options):
    print("+", " ".join(map(str, command)), flush=True)
    return subprocess.run(command, check=True, **options)


def fdt(dtb, node, prop, kind=None):
    command = ["fdtget"] + (["-t", kind] if kind else []) + [dtb, node, prop]
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()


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


def check_device_tree(dtb, config):
    for node, prop, value in config.get("properties", []):
        assert fdt(dtb, node, prop) == value, f"{node} {prop}"
    for node, prop, target in config.get("links", []):
        assert fdt(dtb, node, prop, "x") == fdt(dtb, target, "phandle", "x"), f"{node} {prop} -> {target}"
    print(f"Device tree matches {len(config.get('properties', []))} properties and {len(config.get('links', []))} links")


def check_battery_tree(dtb):
    max_uv = int(fdt(dtb, "/battery", "voltage-max-design-microvolt", "u"))
    min_uv = int(fdt(dtb, "/battery", "voltage-min-design-microvolt", "u"))
    res_uohm = int(fdt(dtb, "/battery", "factory-internal-resistance-micro-ohms", "u"))
    cap_uah = int(fdt(dtb, "/battery", "charge-full-design-microamp-hours", "u"))
    assert max_uv == 4200000, f"{dtb}: voltage-max-design-microvolt={max_uv}"
    assert min_uv == 3450000, f"{dtb}: voltage-min-design-microvolt={min_uv}"
    assert res_uohm >= 100000, f"{dtb}: factory-internal-resistance-micro-ohms={res_uohm}"
    assert 1500000 <= cap_uah <= 6000000, f"{dtb}: charge-full-design-microamp-hours={cap_uah}"
    cells = [int(x) for x in fdt(dtb, "/battery", "ocv-capacity-table-0", "u").split()]
    assert len(cells) == 42, f"{dtb}: expected 21 OCV entries, got {len(cells) // 2}"
    pairs = [(cells[i], cells[i + 1]) for i in range(0, len(cells), 2)]
    assert pairs[0] == (4160000, 100), f"{dtb}: OCV 100% entry {pairs[0]}"
    assert pairs[-2] == (3530000, 5), f"{dtb}: OCV 5% entry {pairs[-2]} must align with U-Boot 3.53 V gate"
    assert pairs[-1] == (min_uv, 0), f"{dtb}: OCV 0% entry {pairs[-1]} must match voltage-min-design {min_uv}"
    for i in range(len(pairs) - 1):
        assert pairs[i][0] > pairs[i + 1][0], f"{dtb}: OCV voltages not strictly decreasing at {i}: {pairs[i]} -> {pairs[i + 1]}"
        assert pairs[i][1] > pairs[i + 1][1], f"{dtb}: OCV capacities not strictly decreasing at {i}: {pairs[i]} -> {pairs[i + 1]}"


def check_freq_tree(dtb):
    cpu_opps = [
        ("opp-600000000", "950000 950000 1350000"),
        ("opp-816000000", "1050000 1050000 1350000"),
        ("opp-1008000000", "1175000 1175000 1350000"),
        ("opp-1200000000", "1300000 1300000 1350000"),
        ("opp-1296000000", "1350000 1350000 1350000"),
        ("opp-1416000000", "1350000 1350000 1350000"),
    ]
    listed_cpu = subprocess.check_output(["fdtget", "-l", dtb, "/opp-table-0"], text=True).split()
    assert sorted(listed_cpu) == sorted(name for name, _ in cpu_opps), f"{dtb}: unexpected /opp-table-0 nodes {listed_cpu}"
    for opp, microvolt in cpu_opps:
        assert fdt(dtb, f"/opp-table-0/{opp}", "opp-microvolt", "u") == microvolt, f"{dtb}: {opp}"
    assert fdt(dtb, "/opp-table-0/opp-1008000000", "opp-suspend") == "", f"{dtb}: opp-suspend must live on opp-1008000000"
    for absent_node, prop in (
        ("/opp-table-0/opp-600000000", "opp-suspend"),
        ("/opp-table-0/opp-1416000000", "turbo-mode"),
    ):
        try:
            fdt(dtb, absent_node, prop)
        except subprocess.CalledProcessError:
            pass
        else:
            raise AssertionError(f"{dtb}: {absent_node} must not define {prop}")
    gpu_opps = [
        ("opp-200000000", "950000 950000 1150000"),
        ("opp-300000000", "975000 975000 1150000"),
        ("opp-400000000", "1050000 1050000 1150000"),
        ("opp-480000000", "1125000 1125000 1150000"),
        ("opp-560000000", "1150000 1150000 1150000"),
        ("opp-600000000", "1150000 1150000 1150000"),
    ]
    listed_gpu = subprocess.check_output(["fdtget", "-l", dtb, "/opp-table-1"], text=True).split()
    assert sorted(listed_gpu) == sorted(name for name, _ in gpu_opps), f"{dtb}: unexpected /opp-table-1 nodes {listed_gpu}"
    gpu_ranges = []
    for opp, microvolt in gpu_opps:
        got = fdt(dtb, f"/opp-table-1/{opp}", "opp-microvolt", "u")
        assert got == microvolt, f"{dtb}: {opp}"
        vals = [int(x) for x in got.split()]
        gpu_ranges.append((vals[1], vals[2]))
    ram_opps = [
        ("opp-328000000", "950000 950000 1150000"),
        ("opp-450000000", "950000 950000 1150000"),
        ("opp-528000000", "975000 975000 1150000"),
        ("opp-666000000", "1050000 1050000 1150000"),
        ("opp-768000000", "1100000 1100000 1150000"),
    ]
    listed_ram = subprocess.check_output(["fdtget", "-l", dtb, "/opp-table-dmc"], text=True).split()
    assert sorted(listed_ram) == sorted(name for name, _ in ram_opps), f"{dtb}: unexpected /opp-table-dmc nodes {listed_ram}"
    ram_ranges = []
    for opp, microvolt in ram_opps:
        got = fdt(dtb, f"/opp-table-dmc/{opp}", "opp-microvolt", "u")
        assert got == microvolt, f"{dtb}: {opp}"
        vals = [int(x) for x in got.split()]
        ram_ranges.append((vals[1], vals[2]))
    # Shared vdd_logic rail: every (GPU, RAM) OPP pair must have a valid voltage overlap.
    for g_min, g_max in gpu_ranges:
        for r_min, r_max in ram_ranges:
            assert max(g_min, r_min) <= min(g_max, r_max), (
                f"{dtb}: incompatible shared vdd_logic range GPU [{g_min},{g_max}] vs RAM [{r_min},{r_max}]"
            )
    assert fdt(dtb, "/dmc", "status") == "disabled", f"{dtb}: /dmc must default to disabled"
    assert int(fdt(dtb, "/dmc", "center-supply", "u")) > 0, f"{dtb}: /dmc must reference vdd_logic"
    for prop, expected in [
        ("cpu-opps-mhz", "600 816 1008 1200 1296 1416"),
        ("cpu-default-min-mhz", "1008"),
        ("cpu-default-max-mhz", "1008"),
        ("cpu-stock-max-mhz", "1296"),
        ("cpu-active-min-mhz", "1008"),
        ("cpu-active-max-mhz", "1008"),
        ("gpu-opps-mhz", "200 300 400 480 560 600"),
        ("gpu-default-min-mhz", "480"),
        ("gpu-default-max-mhz", "480"),
        ("gpu-stock-max-mhz", "480"),
        ("gpu-active-min-mhz", "480"),
        ("gpu-active-max-mhz", "480"),
        ("ram-opps-mhz", "328 450 528 666 768"),
        ("ram-default-min-mhz", "328"),
        ("ram-default-max-mhz", "328"),
        ("ram-stock-max-mhz", "666"),
        ("ram-active-min-mhz", "328"),
        ("ram-active-max-mhz", "328"),
    ]:
        assert fdt(dtb, "/gizlet-freq", prop, "u") == expected, f"{dtb}: /gizlet-freq/{prop}"
    try:
        fdt(dtb, "/gizlet-overclock", "cpu-default-mhz", "u")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError(f"{dtb}: legacy /gizlet-overclock node must be absent")


def check_fat16_selection_file(boot_vfat):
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
    assert size == len(b"auto\n") and size <= 512, f"dtbs/selection.txt unexpected size {size}"
    next_cluster = struct.unpack_from("<H", boot_vfat, fat_start + cluster * 2)[0]
    assert next_cluster >= 0xFFF8, f"dtbs/selection.txt spans multiple clusters ({next_cluster:#x})"
    data_off = data_start + (cluster - 2) * cluster_bytes
    assert boot_vfat[data_off:data_off + size] == b"auto\n", "dtbs/selection.txt raw cluster mismatch"


def check_fat16_ota_att_file(boot_vfat):
    """Verify ota_att.flg is pre-allocated as a single 32-byte lowercase 8.3 entry
    (lcase=0x18, no LFN) within the first 64 FAT16 root entries, containing b'0',
    so Hardkernel U-Boot 2017.09 fat_write.c always overwrites it in place."""
    sector_size = struct.unpack_from("<H", boot_vfat, 11)[0]
    cluster_sectors = boot_vfat[13]
    reserved = struct.unpack_from("<H", boot_vfat, 14)[0]
    fat_count = boot_vfat[16]
    root_entries = struct.unpack_from("<H", boot_vfat, 17)[0]
    fat_sectors = struct.unpack_from("<H", boot_vfat, 22)[0]
    cluster_bytes = cluster_sectors * sector_size
    root_start = (reserved + fat_count * fat_sectors) * sector_size
    root_bytes = ((root_entries * 32 + sector_size - 1) // sector_size) * sector_size
    data_start = root_start + root_bytes
    root = boot_vfat[root_start:root_start + root_bytes]

    found = None
    prev_was_lfn = False
    for idx in range(root_entries):
        ent = root[idx * 32:(idx + 1) * 32]
        if ent[0] == 0:
            break
        if ent[0] == 0xE5:
            prev_was_lfn = False
            continue
        attr = ent[11]
        if attr == 0x0F:
            prev_was_lfn = True
            continue
        if ent[0:11] == b"OTA_ATT FLG" and not (attr & 0x18):
            found = (idx, prev_was_lfn, ent[12], struct.unpack_from("<H", ent, 26)[0], struct.unpack_from("<I", ent, 28)[0])
            break
        prev_was_lfn = False
    assert found is not None, "FAT16 rootdir missing pre-allocated ota_att.flg"
    idx, has_lfn, lcase, cluster, size = found
    assert idx < 64, f"ota_att.flg must sit in first FAT16 root cluster (<64), got index {idx}"
    assert not has_lfn, "ota_att.flg must be a single 8.3 entry without LFN"
    assert lcase == 0x18, f"ota_att.flg must have lcase=0x18 (CASE_LOWER_BASE|CASE_LOWER_EXT) for U-Boot 2017.09 fat_write, got {lcase:#x}"
    assert 2 <= cluster < 0xFFF0 and size == 1, f"ota_att.flg bad cluster={cluster} size={size}"
    data_off = data_start + (cluster - 2) * cluster_bytes
    assert boot_vfat[data_off:data_off + 1] == b"0", "ota_att.flg must be armed with b'0'"


def check_boot_selection(commands, work, files, profiles, root_option):
    assert b"force-" not in commands, "boot.cmd must not retain removed force-* overrides"
    assert b"diag-safe" not in commands, "boot.cmd must not retain removed diag-safe override (default fixed OPP is the safe baseline)"
    shell = """
setenv() { export "$1=$2"; }
env() { :; }
gizlet_select() {
    export gizlet_select_mode="${TEST_SELECT_MODE:-auto}"
    if [ -n "${TEST_SELECT_FILE:-}" ]; then
        export gizlet_select_file="$TEST_SELECT_FILE"
    else
        unset gizlet_select_file
    fi
}
gizlet_boot_reason() { export gizlet_boot_reason="${TEST_BOOT_REASON:-button}"; }
gizlet_log() { [ "$#" -eq 2 ] && [ "$1" = "$gizlet_log" ] || exit 1; export "gizlet_stage=$2" "filesize=400"; }
gizlet_save_emmc() { echo "save-emmc"; }
gizlet_freq() { [ "$#" -eq 1 ] && [ "$1" = "0x01f00000" ] || exit 1; echo "gizlet_freq $1"; }
fdt() { echo "fdt $*"; }
save() {
    [ "$1 $2" = "mmc 1:1" ] && [ -n "$5" ] || exit 1
    if [ "$4" != "uboot.log" ]; then
        printf 'slot=x\n' > "$4"
        echo "save $4"
    fi
}
available() { [ "$1" != "$missing" ] && [ -f "$1" ]; }
test() {
    if [ "$1" != -e ]; then [ "$@" ]; return; fi
    [ "$2 $3" = "mmc 1:1" ] || exit 1
    available "$4"
}
fatload() {
    [ "$1 $2" = "mmc 1:1" ] || exit 1
    available "$4" || return 1
    [ "$4" != "$TEST_LOAD_FAIL" ] || return 1
    export filesize="${TEST_HEX_PREFIX:-}$(wc -c < "$4" | tr -d ' ')"
    case "$4" in
        ota_*.flg) ;;
        *) echo "load $3 $4" ;;
    esac
}
booti() { echo "boot $gizlet_selection $bootargs"; exit 0; }
missing=$1
"""
    fallback = profiles[0]
    assert "root=" + fallback["root"] == root_option

    def expected_freq_fdt(managed=True):
        if not managed:
            return []
        return ["fdt addr 0x01f00000", "fdt resize 4096", "gizlet_freq 0x01f00000"]

    cases = [({"hwrev": rev}, "", "", "", fallback["dtb"], fallback["root"], "fallback", True)
             for rev in ("unknown", "", "rg351v", "v00")]
    cases.extend([
        ({"hwrev": "rg351v", "gizlet_emmc": "yes", "gizlet_emmc_size": "16g", "gizlet_lcd_rst": "d3"},
         "auto", "", "", fallback["dtb"], fallback["root"], "fallback", True),
        ({"hwrev": "rg351v", "gizlet_emmc": "yes", "gizlet_emmc_size": "8g", "gizlet_lcd_rst": "b7"},
         "auto", "", "", fallback["dtb"], fallback["root"], "fallback", True),
        ({"hwrev": "rg351v", "gizlet_emmc": "yes", "gizlet_emmc_size": "4g", "gizlet_lcd_rst": "b7"},
         "auto", "", "", fallback["dtb"], fallback["root"], "fallback", True),
        # Invalid dtbs/selection.txt cleanly falls back to hardware detection.
        (profiles[3]["detect"], "invalid", "typo.dtb", "",
         profiles[3]["dtb"], profiles[3]["root"], profiles[3]["name"], True),
        ({"hwrev": "v00"}, "invalid", "../boot.scr", "",
         fallback["dtb"], fallback["root"], "fallback", True),
    ])
    for profile in profiles:
        if profile["detect"]:
            cases.extend([
                (profile["detect"], "auto", "", "", profile["dtb"], profile["root"], profile["name"], True),
                (profile["detect"], "auto", "", profile["dtb"], fallback["dtb"], fallback["root"], "fallback", True),
            ])
        else:
            assert f"setenv gizlet_selection {profile['name']}\n".encode() not in commands, (
                f"manual-only profile {profile['name']} must not appear in boot.cmd auto-detection"
            )
        cases.extend([
            ({"hwrev": "v00"}, "manual", profile["dtb_name"], "",
             profile["dtb"], profile["root"], "manual-" + profile["dtb_name"], True),
            ({"hwrev": "v00"}, "manual", profile["dtb_name"], profile["dtb"],
             fallback["dtb"], fallback["root"], "fallback", True),
        ])
    # Custom user-placed DTB inside dtbs/ boots with default PARTUUID root and untouched OPPs.
    custom_dtb = work / "dtbs" / "custom-board.dtb"
    custom_dtb.write_bytes(b"custom")
    cases.append(
        ({"hwrev": "v00"}, "manual", "custom-board.dtb", "",
         "dtbs/custom-board.dtb", fallback["root"], "manual-custom-board.dtb", False)
    )
    for signals, sel_mode, sel_file, missing, exp_dtb, exp_root, selection, managed in cases:
        env = dict(signals)
        if sel_mode:
            env["TEST_SELECT_MODE"] = sel_mode
        if sel_file:
            env["TEST_SELECT_FILE"] = sel_file
        result = subprocess.run(["sh", "-c", shell + commands.decode() + '\necho "$gizlet_stage"', "boot", missing],
                                cwd=work, env=env, check=True, capture_output=True, text=True)
        if missing == fallback["dtb"]:
            assert result.stdout.splitlines() == ["save-emmc", f"load 0x09000000 {files['kernel']}", "load-failed"], result.stdout
            continue
        # A missing DC35V DTB must not change the fallback board's sleep mode.
        sleep_arg = " mem_sleep_default=s2idle" if exp_dtb == "dtbs/dc35v.dtb" else ""
        assert result.stdout.splitlines() == [
            "save-emmc",
            f"load 0x09000000 {files['kernel']}", f"load 0x01f00000 {exp_dtb}",
            *expected_freq_fdt(managed=managed),
            f"boot {selection} console=ttyS2,1500000n8 vt.global_cursor_default=0 root={exp_root} rootfstype=squashfs rootwait ro snd_soc_core.pmdown_time=150 gizlet.boot_reason=button gizlet.os_slot=factory gizlet.os_trial=0 cpufreq.default_governor=powersave{sleep_arg}",
        ], (signals, sel_mode, sel_file, result.stdout)
    custom_dtb.unlink()

    # Exercise A/B OS slot selection, try-once ota_att.flg write, rollback, charger bypass, and fallbacks.
    ab_dir = Path(tempfile.mkdtemp(prefix="rk3326-ab-"))
    (ab_dir / "dtbs").mkdir()
    (ab_dir / "slot_a" / "dtbs").mkdir(parents=True)
    (ab_dir / "slot_b" / "dtbs").mkdir(parents=True)
    (ab_dir / "Image").write_bytes(b"k")
    (ab_dir / "slot_b" / "Image").write_bytes(b"kb")
    (ab_dir / fallback["dtb"]).write_bytes(b"d")
    (ab_dir / "slot_a" / fallback["dtb"]).write_bytes(b"da")
    (ab_dir / "slot_b" / fallback["dtb"]).write_bytes(b"db")

    def run_ab(flags, reason="button", missing_path="", att="0", hex_prefix="0x", manual=None, load_fail=""):
        for f in ("ota_cura.flg", "ota_curb.flg", "ota_trya.flg", "ota_tryb.flg", "ota_att.flg", "gizlet-migrate-v2.req"):
            p = ab_dir / f
            if p.exists():
                p.unlink()
        if att is not None:
            (ab_dir / "ota_att.flg").write_text(att)
        for f in flags:
            (ab_dir / f).write_text("slot=x\n")
        env = {"hwrev": "v00", "TEST_BOOT_REASON": reason, "TEST_HEX_PREFIX": hex_prefix}
        env["TEST_LOAD_FAIL"] = load_fail
        if manual:
            env.update(TEST_SELECT_MODE="manual", TEST_SELECT_FILE=manual)
        return subprocess.run(
            ["sh", "-c", shell + commands.decode() + '\necho "$gizlet_stage"', "boot", missing_path],
            cwd=ab_dir, env=env, check=True, capture_output=True, text=True,
        ).stdout.splitlines()

    def ab_boot(slot, trial, reason="button", mig=False):
        mig_suffix = " gizlet.os_mig=1" if mig else ""
        return (
            f"boot fallback console=ttyS2,1500000n8 vt.global_cursor_default=0 "
            f"root={fallback['root']} rootfstype=squashfs rootwait ro snd_soc_core.pmdown_time=150 "
            f"gizlet.boot_reason={reason} gizlet.os_slot={slot} gizlet.os_trial={trial} cpufreq.default_governor=powersave{mig_suffix}"
        )

    assert run_ab(["ota_curb.flg"]) == [
        "save-emmc", "load 0x09000000 slot_b/Image", f"load 0x01f00000 slot_b/{fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("b", 0),
    ]
    assert run_ab(["ota_cura.flg"]) == [
        "save-emmc", "load 0x09000000 Image", f"load 0x01f00000 slot_a/{fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("a", 0),
    ]
    # The DC35V policy must survive slot selection and either bootargs rebuild.
    for prefix in ("", "slot_a/", "slot_b/"):
        (ab_dir / prefix / "dtbs/dc35v.dtb").write_bytes(b"d")
    for flags, load_fail, slot in (
        (["ota_cura.flg"], "", "a"),
        (["ota_curb.flg"], "", "b"),
        (["ota_cura.flg", "ota_tryb.flg"], "slot_b/Image", "a"),
        (["ota_curb.flg", "ota_trya.flg"], "Image", "b"),
    ):
        lines = run_ab(flags, load_fail=load_fail, manual="dc35v.dtb")
        assert lines[-1].startswith("boot manual-dc35v.dtb "), lines
        assert f" gizlet.os_slot={slot} " in lines[-1], lines
        assert lines[-1].split().count("mem_sleep_default=s2idle") == 1, lines
    # First boot with ota_tryb.flg + armed 1-byte ota_att.flg overwrites ota_att.flg in place
    # and enters trial on slot b (for both U-Boot 2017.09 filesize=0x1 and mainline filesize=1).
    for prefix in ("0x", ""):
        assert run_ab(["ota_tryb.flg"], hex_prefix=prefix) == [
            "save ota_att.flg", "save-emmc", "load 0x09000000 slot_b/Image", f"load 0x01f00000 slot_b/{fallback['dtb']}",
            *expected_freq_fdt(), ab_boot("b", 1),
        ]
        assert (ab_dir / "ota_att.flg").stat().st_size == 7
    # Second boot with ota_tryb.flg + already-attempted 7-byte ota_att.flg rolls back to factory (Image + p2).
    assert run_ab(["ota_tryb.flg"], att="slot=b\n") == [
        "save-emmc", "load 0x09000000 Image", f"load 0x01f00000 {fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("factory", 0),
    ]
    # Missing ota_att.flg safely rolls back instead of creating a new FAT16 root entry in U-Boot.
    assert run_ab(["ota_tryb.flg"], att=None) == [
        "save-emmc", "load 0x09000000 Image", f"load 0x01f00000 {fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("factory", 0),
    ]
    # Failed slot a trial while slot b is confirmed rolls back to slot b.
    assert run_ab(["ota_curb.flg", "ota_trya.flg"], att="slot=a\n") == [
        "save-emmc", "load 0x09000000 slot_b/Image", f"load 0x01f00000 slot_b/{fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("b", 0),
    ]
    # Offline charger wake never burns ota_att.flg or starts an OS trial.
    assert run_ab(["ota_tryb.flg"], reason="charger") == [
        "save-emmc", "load 0x09000000 Image", f"load 0x01f00000 {fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("factory", 0, reason="charger"),
    ]
    assert (ab_dir / "ota_att.flg").read_text() == "0"
    # Missing slot_b/Image falls back in the same boot to Image.
    assert run_ab(["ota_curb.flg"], missing_path="slot_b/Image") == [
        "save-emmc", "load 0x09000000 Image", f"load 0x01f00000 {fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("factory", 0),
    ]
    # Symmetric fallback: failed Image while ota_curb.flg + slot_b/Image exist boots slot_b.
    assert run_ab(["ota_curb.flg", "ota_trya.flg"], missing_path="Image") == [
        "save ota_att.flg", "save-emmc", "load 0x09000000 slot_b/Image", f"load 0x01f00000 slot_b/{fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("b", 0),
    ]
    # Pending storage-v2 migration appends gizlet.os_mig=1 so initramfs runs from ramroot.
    assert run_ab(["ota_curb.flg", "gizlet-migrate-v2.req"]) == [
        "save-emmc", "load 0x09000000 slot_b/Image", f"load 0x01f00000 slot_b/{fallback['dtb']}",
        *expected_freq_fdt(), ab_boot("b", 0, mig=True),
    ]


def main():
    image, bl31, trust_pin, boot_cmd, config, *rest = sys.argv[1:]
    diag_test = None
    diag_patch = None
    validators = []
    idx = 0
    while idx < len(rest):
        if rest[idx] == "--diag-test" and idx + 1 < len(rest):
            diag_test = Path(rest[idx + 1])
            idx += 2
        elif rest[idx] == "--diag-patch" and idx + 1 < len(rest):
            diag_patch = Path(rest[idx + 1])
            idx += 2
        else:
            validators.append(rest[idx])
            idx += 1
    image, bl31, trust_pin, boot_cmd = map(Path, (image, bl31, trust_pin, boot_cmd))
    config = json.loads(config)
    work = Path(tempfile.mkdtemp(prefix="card-test-"))
    with image.open("rb") as card:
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
        idb = config["idbloader"]
        card.seek(64 * SECTOR)
        assert hashlib.sha256(card.read(idb["size"])).hexdigest() == idb["sha256"], "IDB, DDR or miniloader differs"
        card.seek(8 * MIB)
        check_loader(card.read(4 * MIB), work)
        trust = card.read(4 * MIB)
        boot_index = next(i for i, p in enumerate(config["partitions"]) if p[0] == 0x80)
        start, sectors = config["partitions"][boot_index][2:]
        card.seek(start * SECTOR)
        (work / "boot.vfat").write_bytes(card.read(sectors * SECTOR))
    run("sfdisk", "--dump", image)
    run("fsck.fat", "-n", work / "boot.vfat")
    files = config["boot_files"]
    for name in files.values():
        dest = work / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        run("mcopy", "-i", work / "boot.vfat", "::" + name, dest)
    if "selection" in files:
        assert (work / files["selection"]).read_text("ascii") == "auto\n", "dtbs/selection.txt must default to auto"
        check_fat16_selection_file((work / "boot.vfat").read_bytes())
    check_fat16_ota_att_file((work / "boot.vfat").read_bytes())
    if "boards_json" in files:
        manifest = json.loads((work / files["boards_json"]).read_text("utf-8"))
        assert manifest["schema_version"] == 1
        assert manifest["supports_auto"] is True
        assert manifest["default_dtb"] == config["profiles"][0]["dtb_name"]
        assert [b["dtb"] for b in manifest["boards"]] == [p["dtb_name"] for p in config["profiles"]]
        for entry, profile in zip(manifest["boards"], config["profiles"], strict=True):
            assert entry["id"] == profile["name"]
            assert entry["name"] == profile["label"]
            assert entry["root"] == profile["root"]
            assert entry["hint"] == profile["hint"]
            assert "overclock" not in entry
    # Desktop Launchers read the features file from a card in a computer, one name a line.
    if "boot_features" in config:
        run("mcopy", "-i", work / "boot.vfat", "::features", work / "features")
        features = (work / "features").read_text("ascii").splitlines()
        assert features == config["boot_features"], f"boot partition features {features}"
        print(f"The boot partition's features: {' '.join(features)}")
    dtb = (work / files["dtb"]).read_bytes()
    for name in config.get("dtb_copies", []):
        run("mcopy", "-i", work / "boot.vfat", "::" + name, work / name)
        assert (work / name).read_bytes() == dtb, f"{name} differs from {files['dtb']}"
    print(f"U-Boot finds the device tree under {len(config.get('dtb_copies', []))} revision names")
    run("dumpimage", "-l", work / files["script"])
    kernel = (work / files["kernel"]).read_bytes()
    assert kernel[56:60] == b"ARM\x64", "AArch64 Linux Image magic"
    # Ensure dual-bank A/B kernel + DTBs leave ample headroom on 64 MiB FAT16 GIZLETBOOT.
    assert 2 * len(kernel) <= 56 * MIB, f"Dual-bank kernel ({2 * len(kernel)} B) exceeds 56 MiB p1 budget"

    segments = elf_segments(bl31.read_bytes())
    golden = trust_pin.read_text().split()[0]
    check_trust(trust, segments, golden)
    script, commands = (work / files["script"]).read_bytes(), boot_cmd.read_bytes()
    check_script(script, commands)
    profiles = config["profiles"]
    models = []
    for profile, validator in zip(profiles, validators, strict=True):
        tree = profile["dtb"]
        if tree != files["dtb"]:
            dest = work / tree
            dest.parent.mkdir(parents=True, exist_ok=True)
            run("mcopy", "-i", work / "boot.vfat", "::" + tree, dest)
        runpy.run_path(validator)["check"](str(work / tree), fdt, check_device_tree)
        check_battery_tree(str(work / tree))
        check_freq_tree(str(work / tree))
        models.append(fdt(str(work / tree), "/", "model"))
        models.extend(profile.get("legacy_models", []))
    assert marker[1:] == models, "card update allowlist differs from the installed device trees"
    check_boot_selection(commands, work, files, profiles, root_option)
    print(f"Active root {root_option}")
    print(f"BL31 primary and backup match ELF PT_LOAD segments and pinned digest {golden}")
    for i, (_, addr, data) in enumerate(segments):
        print(f"  BL31[{i}] physical={addr:#010x} bytes={len(data)}")
    check_regressions(trust, segments, golden, script, commands)
    if diag_test is not None and diag_patch is not None:
        result = subprocess.run(
            ["/bin/sh", str(diag_test), str(diag_patch)],
            text=True,
            capture_output=True,
            timeout=15,
        )
        assert result.returncode == 0, (
            f"diag parser test failed (rc={result.returncode}):\n"
            f"{result.stdout}{result.stderr}"
        )
        print(result.stdout.strip())
    for overlay in config.get("overlays", []):
        name = overlay["file"]
        run("mcopy", "-i", work / "boot.vfat", "::" + name, work / name)
        merged = work / (name + ".merged.dtb")
        run("fdtoverlay", "-i", work / files["dtb"], "-o", merged, work / name)
        for node, prop, value in overlay["properties"]:
            assert fdt(str(merged), node, prop) == value, f"{name}: {node} {prop}"
        print(f"Overlay {name} applies to {files['dtb']}")
    run("sha256sum", image, work / files["kernel"], work / files["dtb"])


if __name__ == "__main__":
    main()
