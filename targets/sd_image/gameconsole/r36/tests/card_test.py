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


def check_loader(loader):
    primary = loader[:MIB]
    assert len(loader) == 4 * MIB and loader == primary * 4, "U-Boot copies"
    magic, version, reserved, addr, size, crc, digest_size = struct.unpack_from("<8s6I", primary)
    assert (magic, version, reserved, addr, digest_size) == (b"LOADER  ", 0, 0, 0x200000, 32), "LOADER header"
    assert 0 < size <= MIB - 2048, "U-Boot length"
    payload = primary[2048:2048 + size]
    assert rk_crc32(payload) == crc, "U-Boot CRC"
    assert hashlib.sha256(payload + primary[16:24] + primary[28:32]).digest() == primary[32:64], "U-Boot SHA-256"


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


def check_max_display(dtb):
    panel = "/dsi@ff450000/panel@0"
    encoded = fdt(dtb, panel, "panel_description", "bx")
    lines = bytes(int(part, 16) for part in encoded.split()).rstrip(b"\0").decode().split("\0")
    assert lines[:2] == [
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=62000 horizontal=1024,90,80,80 vertical=768,16,8,8 default=1",
    ]
    packets = bytearray()
    for line in lines[2:]:
        assert line.startswith("I seq=")
        command, *delay = line.removeprefix("I seq=").split()
        data = bytes.fromhex(command)
        assert 1 <= len(data) <= 2
        assert not delay or (len(delay) == 1 and delay[0].startswith("wait="))
        wait_ms = int(delay[0].removeprefix("wait="), 16) if delay else 0
        packet_type = {1: 0x05, 2: 0x15}[len(data)]
        packets.extend((packet_type, wait_ms, len(data)))
        packets.extend(data)
    assert hashlib.sha256(packets).hexdigest() == "cdd83d9a745d7804a39316113685d6a239a930e3d7b99bea45bb75f3bde1ca1e"
    assert fdt(dtb, panel, "gizlet,full-panel-init") == ""
    assert fdt(dtb, "/aliases", "mmc1") == "/mmc@ff370000"
    serial = fdt(dtb, "/aliases", "serial2")
    assert serial == "/serial@ff178000"
    assert fdt(dtb, serial, "pinctrl-0", "u") == fdt(dtb, "/pinctrl/uart5/uart5-xfer", "phandle", "u")
    assert fdt(dtb, "/backlight", "default-brightness-level", "u") == "200"
    assert fdt(dtb, "/battery", "charge-full-design-microamp-hours", "u") == "2867000"
    for node, prop, controller, pin, polarity in [
        (panel, "reset-gpios", "gpio@ff270000", 27, 1),
        ("/vcc18-lcd0", "gpio", "gpio@ff270000", 3, 0),
        ("/vibrator", "enable-gpios", "gpio@ff040000", 15, 0),
        ("/vbus-wifi-regulator", "gpio", "gpio@ff040000", 1, 1),
        ("/joypad", "amux-en-gpios", "gpio@ff260000", 11, 1),
        ("/joypad", "amux-a-gpios", "gpio@ff260000", 16, 1),
        ("/joypad", "amux-b-gpios", "gpio@ff260000", 15, 1),
        ("/gpio-leds/gamepad-red", "gpios", "gpio@ff260000", 2, 0),
        ("/gpio-leds/gamepad-green", "gpios", "gpio@ff260000", 1, 0),
        ("/gpio-leds/gamepad-blue", "gpios", "gpio@ff260000", 0, 0),
    ]:
        phandle = fdt(dtb, "/pinctrl/" + controller, "phandle", "u")
        assert fdt(dtb, node, prop, "u") == f"{phandle} {pin} {polarity}", (node, prop)
    saradc = fdt(dtb, "/saradc@ff288000", "phandle", "u")
    assert fdt(dtb, "/vbus-wifi-regulator", "regulator-always-on") == ""
    assert fdt(dtb, "/vbus-wifi-regulator", "regulator-min-microvolt", "u") == "3300000"
    assert fdt(dtb, "/joypad", "io-channels", "u") == f"{saradc} 1"
    assert fdt(dtb, "/joypad", "amux-channel-mapping", "u") == "3 2 0 1"
    for prop in ["invert-absx", "invert-absry"]:
        assert fdt(dtb, "/joypad", prop) == ""
    volume = "/gpio-keys-vol"
    assert fdt(dtb, volume, "compatible") == "adc-keys"
    assert fdt(dtb, volume, "io-channels", "u") == f"{saradc} 2"
    assert fdt(dtb, volume, "autorepeat") == ""
    for child, code, threshold in [("button-vol-up", 115, 15000), ("button-vol-down", 114, 295000), ("button-mute", 113, 800000)]:
        assert fdt(dtb, f"{volume}/{child}", "linux,code", "u") == str(code)
        assert fdt(dtb, f"{volume}/{child}", "press-threshold-microvolt", "u") == str(threshold)


def check_boot_selection(commands, work, files, max_dtb, root_option):
    shell = """
setenv() { export "$1=$2"; }
env() { :; }
save() { [ "$1 $2" = "mmc 1:1" ] || exit 1; }
test() {
    if [ "$1" != -e ]; then [ "$@" ]; return; fi
    [ "$2 $3" = "mmc 1:1" ] || exit 1
    case "$4" in
        force-r36s) [ "$override" = on ] ;;
        *) [ "$available" = yes ] && [ -f "$4" ] ;;
    esac
}
fatload() { [ "$1 $2" = "mmc 1:1" ] && [ -f "$4" ] || exit 1; echo "load $3 $4"; }
booti() { echo "boot $bootargs"; exit 0; }
hwrev=$1; override=$2; available=$3
"""
    for hwrev, override, available, tree, root in [
        ("r33s", "off", "yes", files["dtb"], root_option),
        ("rg351v", "off", "yes", max_dtb, "root=/dev/mmcblk1p2"),
        ("rg351v", "on", "yes", files["dtb"], root_option),
        ("rg351v", "off", "no", files["dtb"], root_option),
        ("v00", "off", "yes", files["dtb"], root_option),
        ("", "off", "yes", files["dtb"], root_option),
    ]:
        result = subprocess.run(["sh", "-c", shell + commands.decode(), "boot", hwrev, override, available],
                                cwd=work, check=True, capture_output=True, text=True)
        assert result.stdout.splitlines()[-3:] == [
            f"load 0x09000000 {files['kernel']}", f"load 0x01f00000 {tree}",
            f"boot console=tty0 console=ttyS2,1500000n8 {root} rootfstype=squashfs rootwait ro",
        ], (hwrev, override, result.stdout)


def main():
    image, bl31, trust_pin, boot_cmd, config = sys.argv[1:]
    image, bl31, trust_pin, boot_cmd = map(Path, (image, bl31, trust_pin, boot_cmd))
    config = json.loads(config)
    work = Path(tempfile.mkdtemp(prefix="card-test-"))
    with image.open("rb") as card:
        mbr = check_mbr(card, config)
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
        check_loader(card.read(4 * MIB))
        trust = card.read(4 * MIB)
        boot_index = next(i for i, p in enumerate(config["partitions"]) if p[0] == 0x80)
        start, sectors = config["partitions"][boot_index][2:]
        card.seek(start * SECTOR)
        (work / "boot.vfat").write_bytes(card.read(sectors * SECTOR))
    run("sfdisk", "--dump", image)
    run("fsck.fat", "-n", work / "boot.vfat")
    files = config["boot_files"]
    for name in files.values():
        run("mcopy", "-i", work / "boot.vfat", "::" + name, work / name)
    dtb = (work / files["dtb"]).read_bytes()
    for name in config.get("dtb_copies", []):
        run("mcopy", "-i", work / "boot.vfat", "::" + name, work / name)
        assert (work / name).read_bytes() == dtb, f"{name} differs from {files['dtb']}"
    print(f"U-Boot finds the device tree under {len(config.get('dtb_copies', []))} revision names")
    run("dumpimage", "-l", work / files["script"])
    kernel = (work / files["kernel"]).read_bytes()
    assert kernel[56:60] == b"ARM\x64", "AArch64 Linux Image magic"

    segments = elf_segments(bl31.read_bytes())
    golden = trust_pin.read_text().split()[0]
    check_trust(trust, segments, golden)
    script, commands = (work / files["script"]).read_bytes(), boot_cmd.read_bytes()
    check_script(script, commands)
    max_dtb = config["max_dtb"]
    run("mcopy", "-i", work / "boot.vfat", "::" + max_dtb, work / max_dtb)
    check_max_display(str(work / max_dtb))
    check_boot_selection(commands, work, files, max_dtb, root_option)
    print(f"Active root {root_option}")
    print(f"BL31 primary and backup match ELF PT_LOAD segments and pinned digest {golden}")
    for i, (_, addr, data) in enumerate(segments):
        print(f"  BL31[{i}] physical={addr:#010x} bytes={len(data)}")
    check_regressions(trust, segments, golden, script, commands)
    check_device_tree(str(work / files["dtb"]), config.get("device_tree", {}))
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
