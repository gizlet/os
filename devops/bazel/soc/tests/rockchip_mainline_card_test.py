"""Check a Rockchip mainline-boot (u-boot-rockchip.bin at 32 KiB) card image.

Usage: rockchip_mainline_card_test.py IMAGE UBOOT_BIN BOOT_CMD CONFIG_JSON VALIDATOR...

CONFIG_JSON describes the card: MBR disk signature, partitions as
[boot flag, type, first sector, sectors], total size, boot partition files,
expected boot features, console string and board profiles.
The Rockchip RK3566/RK3568 BootROM loads `u-boot-rockchip.bin` (RKNS v2 IDB
with DDR TPL + SPL, followed by the U-Boot + TF-A BL31 FIT image) from offset
32 KiB (sector 64).
"""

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
RK_UBOOT_OFFSET = 32 * 1024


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


def check_rockchip_uboot(card_bytes, expected_uboot, boot_offset_bytes):
    assert card_bytes == expected_uboot, "32 KiB U-Boot payload on card differs from built u-boot-rockchip.bin"
    assert RK_UBOOT_OFFSET + len(card_bytes) <= boot_offset_bytes, (
        f"u-boot-rockchip.bin ({len(card_bytes)} bytes at {RK_UBOOT_OFFSET}) overlaps boot partition at {boot_offset_bytes}"
    )
    assert card_bytes[:4] == b"RKNS", f"missing RKNS v2 IDB magic at 32 KiB: {card_bytes[:4]!r}"
    # Embedded U-Boot + TF-A BL31 FIT image follows the TPL+SPL IDB payload.
    fit_offset = card_bytes.find(b"\xd0\x0d\xfe\xed", 4096)
    assert fit_offset >= 4096, "embedded U-Boot/BL31 FIT image missing in u-boot-rockchip.bin"
    print(f"Rockchip RKNS U-Boot verified (FIT at +{fit_offset}, total={len(card_bytes)} bytes)")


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
            assert not (tokens and tokens[0] in ("fatrm", "setexpr", "ext4load")), (
                f"Forbidden U-Boot command in boot.cmd: {segment!r}"
            )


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


def check_boot_selection(commands, work, files, profiles, root_option, console, extra_bootargs=""):
    shell = """
kernel_addr_r='$kernel_addr_r'
fdt_addr_r='$fdt_addr_r'
setenv() { export "$1=$2"; }
env() { :; }
gizlet_select() {
    [ "$1" = "${ACTIVE_MMC}:1" ] || { echo "wrong gizlet_select arg: $1 (expected ${ACTIVE_MMC}:1)" >&2; exit 1; }
    export gizlet_select_mode="${TEST_SELECT_MODE:-auto}"
    if [ -n "${TEST_SELECT_FILE:-}" ]; then
        export gizlet_select_file="$TEST_SELECT_FILE"
    else
        unset gizlet_select_file
    fi
}
gizlet_boot_reason() {
    [ "$1" = "${ACTIVE_MMC}:1" ] || { echo "wrong gizlet_boot_reason arg: $1 (expected ${ACTIVE_MMC}:1)" >&2; exit 1; }
    export gizlet_boot_reason="${TEST_BOOT_REASON:-button}"
}
save() {
    [ "$1" = "mmc" ] && [ "$2" = "${ACTIVE_MMC}:1" ] && [ -n "$5" ] || exit 1
    printf 'slot=x\n' > "$4"
    echo "save $4"
}
available() { [ "$1" != "$missing" ] && [ -f "$1" ]; }
test() {
    if [ "$1" != -e ]; then [ "$@" ]; return; fi
    [ "$2" = "mmc" ] || exit 1
    [ "$3" = "${ACTIVE_MMC}:1" ] || return 1
    case "$4" in
        force-*) [ "$override" = "$4" ] ;;
        *) available "$4" ;;
    esac
}
fatload() {
    [ "$1" = "mmc" ] && [ "$2" = "${ACTIVE_MMC}:1" ] || exit 1
    available "$4" || return 1
    export filesize=$(wc -c < "$4" | tr -d ' ')
    case "$4" in
        ota_*.flg) ;;
        *) echo "load $3 $4" ;;
    esac
}
booti() { echo "boot $gizlet_selection $bootargs"; exit 0; }
override=$1; missing=$2
"""
    fallback = profiles[0]
    assert "root=" + fallback["root"] == root_option
    suffix = f" {extra_bootargs}" if extra_bootargs else ""
    cases = [
        ("auto", "", "", "", fallback["dtb"], fallback["root"], "fallback"),
        ("invalid", "typo.dtb", "", "", fallback["dtb"], fallback["root"], "fallback"),
        ("invalid", "../boot.scr", "", "", fallback["dtb"], fallback["root"], "fallback"),
    ]
    for profile in profiles:
        cases.append((
            "manual", profile["dtb_name"], "", "",
            profile["dtb"], profile["root"], "manual-" + profile["dtb_name"],
        ))
        if profile is not fallback:
            cases.append((
                "manual", profile["dtb_name"], "", profile["dtb"],
                fallback["dtb"], fallback["root"], "fallback",
            ))
        override = "force-" + profile["dtb_name"].removesuffix(".dtb")
        sel = "override" if profile is fallback else "override-" + profile["name"]
        cases.append(("auto", "", override, "", profile["dtb"], profile["root"], sel))
        cases.append(("manual", fallback["dtb_name"], override, "", profile["dtb"], profile["root"], sel))
        if profile is not fallback:
            cases.append(("auto", "", override, profile["dtb"], fallback["dtb"], fallback["root"], "fallback"))
            cases.append((
                "manual", profile["dtb_name"], "force-" + fallback["dtb_name"].removesuffix(".dtb"), "",
                profile["dtb"], profile["root"], "manual-" + profile["dtb_name"],
            ))
    custom_dtb = work / "dtbs" / "custom-board.dtb"
    custom_dtb.write_bytes(b"custom")
    cases.append((
        "manual", "custom-board.dtb", "", "",
        "dtbs/custom-board.dtb", fallback["root"], "manual-custom-board.dtb",
    ))
    # Verify both TF1=mmc1 (RG353V/P/M with eMMC on mmc0) and TF1=mmc0 (RG353VS/PS without eMMC),
    # both when bootstd sets devnum and when boot.scr probes mmc 1:1 / mmc 0:1.
    mmc_modes = [
        ("1", "1"),
        ("1", ""),
        ("0", "0"),
        ("0", ""),
    ]
    for active_mmc, devnum in mmc_modes:
        for sel_mode, sel_file, override, missing, exp_dtb, exp_root, selection in cases:
            env = {"ACTIVE_MMC": active_mmc, "TEST_SELECT_MODE": sel_mode}
            if devnum:
                env["devnum"] = devnum
            if sel_file:
                env["TEST_SELECT_FILE"] = sel_file
            result = subprocess.run(
                ["sh", "-c", shell + commands.decode(), "boot", override, missing],
                cwd=work,
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )
            assert result.stdout.splitlines() == [
                f"load $kernel_addr_r {files['kernel']}",
                f"load $fdt_addr_r {exp_dtb}",
                f"boot {selection} console={console} vt.global_cursor_default=0 root={exp_root} rootfstype=squashfs rootwait ro{suffix} gizlet.boot_reason=button gizlet.os_slot=factory gizlet.os_trial=0 cpufreq.default_governor=powersave",
            ], (active_mmc, devnum, sel_mode, sel_file, override, missing, result.stdout)
    custom_dtb.unlink()

    # Exercise A/B OS slot selection, try-once ota_att.flg write, rollback, charger bypass, and fallbacks.
    ab_dir = Path(tempfile.mkdtemp(prefix="rk3566-ab-"))
    (ab_dir / "dtbs").mkdir()
    (ab_dir / "dtbs" / "boards.json").write_text("{}\n")
    (ab_dir / "slot_a" / "dtbs").mkdir(parents=True)
    (ab_dir / "slot_b" / "dtbs").mkdir(parents=True)
    (ab_dir / "Image").write_bytes(b"k")
    (ab_dir / "slot_b" / "Image").write_bytes(b"kb")
    (ab_dir / fallback["dtb"]).write_bytes(b"d")
    (ab_dir / "slot_a" / fallback["dtb"]).write_bytes(b"da")
    (ab_dir / "slot_b" / fallback["dtb"]).write_bytes(b"db")

    def run_ab(flags, reason="button", missing_path="", active_mmc="1", att="0"):
        for f in ("ota_cura.flg", "ota_curb.flg", "ota_trya.flg", "ota_tryb.flg", "ota_att.flg", "gizlet-migrate-v2.req"):
            p = ab_dir / f
            if p.exists():
                p.unlink()
        if att is not None:
            (ab_dir / "ota_att.flg").write_text(att)
        for f in flags:
            (ab_dir / f).write_text("slot=x\n")
        env = {"ACTIVE_MMC": active_mmc, "devnum": active_mmc, "TEST_SELECT_MODE": "auto", "TEST_BOOT_REASON": reason}
        return subprocess.run(
            ["sh", "-c", shell + commands.decode(), "boot", "", missing_path],
            cwd=ab_dir, env=env, check=True, capture_output=True, text=True,
        ).stdout.splitlines()

    def ab_boot(slot, trial, reason="button", mig=False):
        mig_suffix = " gizlet.os_mig=1" if mig else ""
        return (
            f"boot fallback console={console} vt.global_cursor_default=0 "
            f"root={fallback['root']} rootfstype=squashfs rootwait ro{suffix} "
            f"gizlet.boot_reason={reason} gizlet.os_slot={slot} gizlet.os_trial={trial} cpufreq.default_governor=powersave{mig_suffix}"
        )

    for mmc in ("0", "1"):
        assert run_ab(["ota_curb.flg"], active_mmc=mmc) == [
            "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0),
        ]
        assert run_ab(["ota_cura.flg"], active_mmc=mmc) == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r slot_a/{fallback['dtb']}", ab_boot("a", 0),
        ]
        assert run_ab(["ota_tryb.flg"], active_mmc=mmc) == [
            "save ota_att.flg", "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 1),
        ]
        assert (ab_dir / "ota_att.flg").stat().st_size == 7
        assert run_ab(["ota_tryb.flg"], active_mmc=mmc, att="slot=b\n") == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0),
        ]
        assert run_ab(["ota_tryb.flg"], active_mmc=mmc, att=None) == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0),
        ]
        assert run_ab(["ota_curb.flg", "ota_trya.flg"], active_mmc=mmc, att="slot=a\n") == [
            "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0),
        ]
        assert run_ab(["ota_tryb.flg"], reason="charger", active_mmc=mmc) == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0, reason="charger"),
        ]
        assert (ab_dir / "ota_att.flg").read_text() == "0"
        assert run_ab(["ota_curb.flg"], missing_path="slot_b/Image", active_mmc=mmc) == [
            "load $kernel_addr_r Image", f"load $fdt_addr_r {fallback['dtb']}", ab_boot("factory", 0),
        ]
        assert run_ab(["ota_curb.flg", "ota_trya.flg"], missing_path="Image", active_mmc=mmc) == [
            "save ota_att.flg", "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0),
        ]
        assert run_ab(["ota_curb.flg", "gizlet-migrate-v2.req"], active_mmc=mmc) == [
            "load $kernel_addr_r slot_b/Image", f"load $fdt_addr_r slot_b/{fallback['dtb']}", ab_boot("b", 0, mig=True),
        ]


def main():
    image, uboot_bin, boot_cmd, config, *validators = sys.argv[1:]
    image, uboot_bin, boot_cmd = map(Path, (image, uboot_bin, boot_cmd))
    config = json.loads(config)
    work = Path(tempfile.mkdtemp(prefix="rk3566-card-test-"))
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
        boot_index = next(i for i, p in enumerate(config["partitions"]) if p[0] == 0x80)
        start, sectors = config["partitions"][boot_index][2:]
        card.seek(RK_UBOOT_OFFSET)
        check_rockchip_uboot(card.read(len(expected_uboot)), expected_uboot, start * SECTOR)
        card.seek(start * SECTOR)
        (work / "boot.vfat").write_bytes(card.read(sectors * SECTOR))

    run("sfdisk", "--dump", image)
    run("fsck.fat", "-n", work / "boot.vfat")
    files = config["boot_files"]
    for name in files.values():
        dest = work / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        run("mcopy", "-i", work / "boot.vfat", "::" + name, dest)
    default_dtb = config["profiles"][0]["dtb_name"]
    if "selection" in files:
        expected_sel = default_dtb + "\n"
        assert (work / files["selection"]).read_text("ascii") == expected_sel, (
            f"dtbs/selection.txt must default to {default_dtb}"
        )
        check_fat16_selection_file((work / "boot.vfat").read_bytes(), expected_sel.encode("ascii"))
    if "boards_json" in files:
        manifest = json.loads((work / files["boards_json"]).read_text("utf-8"))
        assert manifest["schema_version"] == 1
        assert manifest["supports_auto"] is False
        assert manifest["default_dtb"] == default_dtb
        assert [b["dtb"] for b in manifest["boards"]] == [p["dtb_name"] for p in config["profiles"]]
        for entry, profile in zip(manifest["boards"], config["profiles"], strict=True):
            assert entry["id"] == profile["name"]
            assert entry["name"] == profile["label"]
            assert entry["root"] == profile["root"]
            assert entry["hint"] == profile["hint"]
    if "boot_features" in config:
        run("mcopy", "-i", work / "boot.vfat", "::features", work / "features")
        features = (work / "features").read_text("ascii").splitlines()
        assert features == config["boot_features"], f"boot partition features {features}"
        print(f"The boot partition's features: {' '.join(features)}")
    run("dumpimage", "-l", work / files["script"])
    kernel = (work / files["kernel"]).read_bytes()
    assert kernel[56:60] == b"ARM\x64", "AArch64 Linux Image magic"
    assert 2 * len(kernel) <= 56 * MIB, f"Dual-bank kernel ({2 * len(kernel)} B) exceeds 56 MiB p1 budget"
    script, commands = (work / files["script"]).read_bytes(), boot_cmd.read_bytes()
    check_script(script, commands)
    profiles = config["profiles"]
    models = []
    seen_models = set()
    for profile, validator in zip(profiles, validators, strict=True):
        tree = profile["dtb"]
        if tree != files["dtb"]:
            dest = work / tree
            dest.parent.mkdir(parents=True, exist_ok=True)
            run("mcopy", "-i", work / "boot.vfat", "::" + tree, dest)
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
