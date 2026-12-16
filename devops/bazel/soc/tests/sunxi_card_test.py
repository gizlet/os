"""Check an Allwinner sunxi mainline-boot card image read back as a regular file.

Usage: sunxi_card_test.py IMAGE UBOOT_BIN BOOT_CMD CONFIG_JSON VALIDATOR...

CONFIG_JSON describes the board's card: MBR disk signature, partitions as
[boot flag, type, first sector, sectors], total size, the boot partition's file
names, expected boot features, console string and board profiles.
The Allwinner BootROM loads `u-boot-sunxi-with-spl.bin` (SPL eGON.BT0 + FIT
containing BL31 and U-Boot) from offset 8 KiB (sector 16).
"""

import hashlib
import json
from pathlib import Path
import runpy
import shlex
import struct
import subprocess
import sys
import tempfile
import zlib

MIB = 1024 * 1024
SECTOR = 512
EGON_STAMP = 0x5F0A6C39
SUNXI_SPL_OFFSET = 8 * 1024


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


def check_sunxi_spl(card_bytes, expected_uboot):
    assert card_bytes == expected_uboot, "8 KiB U-Boot payload on card differs from built u-boot-sunxi-with-spl.bin"
    assert card_bytes[4:12] == b"eGON.BT0", f"missing eGON.BT0 magic at 8 KiB: {card_bytes[4:12]!r}"
    checksum, length = struct.unpack_from("<II", card_bytes, 12)
    assert 512 <= length <= 128 * 1024 and length % 4 == 0 and length <= len(card_bytes), f"unexpected SPL length {length}"
    words = struct.unpack_from(f"<{length // 4}I", card_bytes, 0)
    computed = (sum(words) - checksum + EGON_STAMP) & 0xFFFFFFFF
    assert computed == checksum, f"eGON.BT0 checksum mismatch: {computed:#010x} != {checksum:#010x}"
    # FIT image (U-Boot + TF-A BL31) follows the SPL header.
    fit_offset = card_bytes.find(b"\xd0\x0d\xfe\xed", length)
    assert fit_offset >= length, "embedded U-Boot/BL31 FIT image missing after eGON.BT0 SPL"
    print(f"Allwinner eGON.BT0 SPL verified (length={length}, FIT at +{fit_offset}, total={len(card_bytes)} bytes)")


def check_script(script, commands):
    header, payload = script[:64], script[64:]
    magic, hcrc, _, size, load, entry, dcrc, os_id, arch, kind, compression = struct.unpack_from(">7I4B", header)
    assert (magic, size, load, entry) == (0x27051956, len(payload), 0, 0), "U-Boot script header"
    assert (os_id, arch, kind, compression) == (5, 22, 6, 0), "U-Boot image type"
    assert zlib.crc32(header[:4] + bytes(4) + header[8:]) == hcrc, "script header CRC"
    assert zlib.crc32(payload) == dcrc, "script data CRC"
    assert struct.unpack_from(">II", payload) == (len(commands), 0) and payload[8:] == commands, "boot.cmd contents"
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


def check_boot_selection(commands, work, files, profiles, root_option, console, extra_bootargs=""):
    shell = """
kernel_addr_r='$kernel_addr_r'
fdt_addr_r='$fdt_addr_r'
setenv() { export "$1=$2"; }
env() { :; }
available() { [ "$1" != "$missing" ] && [ -f "$1" ]; }
test() {
    if [ "$1" != -e ]; then [ "$@" ]; return; fi
    [ "$2 $3" = "mmc 0:1" ] || exit 1
    case "$4" in
        force-*) [ "$override" = "$4" ] ;;
        *) available "$4" ;;
    esac
}
fatload() { [ "$1 $2" = "mmc 0:1" ] || exit 1; available "$4" || return 1; echo "load $3 $4"; }
booti() { echo "boot $gizlet_selection $bootargs"; exit 0; }
override=$1; missing=$2
"""
    fallback = profiles[0]
    assert "root=" + fallback["root"] == root_option
    suffix = f" {extra_bootargs}" if extra_bootargs else ""
    cases = [("", "", fallback, "fallback")]
    for profile in profiles:
        override = "force-" + profile["dtb"].removesuffix(".dtb")
        sel = "override" if profile is fallback else "override-" + profile["name"]
        cases.append((override, "", profile, sel))
        if profile is not fallback:
            cases.append((override, profile["dtb"], fallback, "fallback"))
    for override, missing, profile, selection in cases:
        result = subprocess.run(
            ["sh", "-c", shell + commands.decode(), "boot", override, missing],
            cwd=work,
            check=True,
            capture_output=True,
            text=True,
        )
        assert result.stdout.splitlines() == [
            f"load $kernel_addr_r {files['kernel']}",
            f"load $fdt_addr_r {profile['dtb']}",
            f"boot {selection} console={console} vt.global_cursor_default=0 root={profile['root']} rootfstype=squashfs rootwait ro{suffix}",
        ], (override, missing, result.stdout)


def main():
    image, uboot_bin, boot_cmd, config, *validators = sys.argv[1:]
    image, uboot_bin, boot_cmd = map(Path, (image, uboot_bin, boot_cmd))
    config = json.loads(config)
    work = Path(tempfile.mkdtemp(prefix="sunxi-card-test-"))
    expected_uboot = uboot_bin.read_bytes()
    with image.open("rb") as card:
        mbr = check_mbr(card, config)
        card.seek(SECTOR)
        marker = card.read(SECTOR).rstrip(b"\0").decode("ascii").splitlines()
        assert marker[0] == "GIZLET-UPDATE-MODELS-1"
        disk_id, = struct.unpack_from("<I", mbr, 440)
        roots = []
        for i in range(4):
            entry = 446 + 16 * i
            if mbr[entry + 4] == 0x83:
                card.seek(struct.unpack_from("<I", mbr, entry + 8)[0] * SECTOR)
                if card.read(4) == b"hsqs":
                    roots.append(i + 1)
        assert len(roots) == 1, "expected one SquashFS root partition"
        root_option = f"root=PARTUUID={disk_id:08x}-{roots[0]:02x}"
        card.seek(SUNXI_SPL_OFFSET)
        check_sunxi_spl(card.read(len(expected_uboot)), expected_uboot)
        boot_index = next(i for i, p in enumerate(config["partitions"]) if p[0] == 0x80)
        start, sectors = config["partitions"][boot_index][2:]
        card.seek(start * SECTOR)
        (work / "boot.vfat").write_bytes(card.read(sectors * SECTOR))

    run("sfdisk", "--dump", image)
    run("fsck.fat", "-n", work / "boot.vfat")
    files = config["boot_files"]
    for name in files.values():
        run("mcopy", "-i", work / "boot.vfat", "::" + name, work / name)
    if "boot_features" in config:
        run("mcopy", "-i", work / "boot.vfat", "::features", work / "features")
        features = (work / "features").read_text("ascii").splitlines()
        assert features == config["boot_features"], f"boot partition features {features}"
        print(f"The boot partition's features: {' '.join(features)}")
    run("dumpimage", "-l", work / files["script"])
    kernel = (work / files["kernel"]).read_bytes()
    assert kernel[56:60] == b"ARM\x64", "AArch64 Linux Image magic"
    script, commands = (work / files["script"]).read_bytes(), boot_cmd.read_bytes()
    check_script(script, commands)
    profiles = config["profiles"]
    models = []
    seen_models = set()
    for profile, validator in zip(profiles, validators, strict=True):
        tree = profile["dtb"]
        if tree != files["dtb"]:
            run("mcopy", "-i", work / "boot.vfat", "::" + tree, work / tree)
        runpy.run_path(validator)["check"](str(work / tree), fdt, check_device_tree)
        for model in [fdt(str(work / tree), "/", "model"), *profile.get("legacy_models", [])]:
            if model not in seen_models:
                seen_models.add(model)
                models.append(model)
    assert marker[1:] == models, f"card update allowlist differs: {marker[1:]} != {models}"
    check_boot_selection(
        commands, work, files, profiles, root_option,
        config["console"], config.get("extra_bootargs", ""),
    )
    print(f"Active root {root_option}")
    run("sha256sum", image, work / files["kernel"], work / files["dtb"])


if __name__ == "__main__":
    main()
