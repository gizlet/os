"""Check the Gizlet OS root and data filesystems of a card image.

Usage: rootfs_test.py IMAGE BOOTER CONFIG_JSON FLASH_SH FLASH_CARD_SH SOC_CHECKS DISK_RULES...

CONFIG_JSON names the data filesystem UUID and the license notices required
under /usr/share/licenses. FLASH_SH, the card writer, grows the data
filesystem to fill cards of several sizes, and e2fsck checks each; its update
keeps a card's data partition. SOC_CHECKS is the rootfs_checks.py in the SoC's
directory: whatever only one SoC has is checked there.
"""

import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
from uuid import UUID

sys.path.insert(0, str(Path(__file__).parent))
import card  # noqa: E402
from card import run  # noqa: E402
from rootfs import Rootfs, output  # noqa: E402
import usb_storage_test  # noqa: E402


def extract(image, offset, size, path):
    with open(image, "rb") as source, open(path, "wb") as target:
        source.seek(offset)
        target.write(source.read(size))


def check_flash_growth(flash, flash_card, image, work):
    """Writes cards as flash.sh does and checks the grown data filesystem of each."""
    card_file = work / "card.img"
    data = work / "grown.ext4"
    # Tiny card (3-part fallback), 8 GiB (<10 GiB -> 1536 MiB), 16 GiB (<24 GiB -> 2048 MiB),
    # 32 GB (>=24 GiB -> 4096 MiB), and the MBR 2 TiB limit (>=24 GiB -> 4096 MiB).
    cases = (
        (465 << 20, (465 - 336) << 20),
        (8 << 30, 1536 << 20),
        (16 << 30, 2048 << 20),
        (31_300_000_256, 4096 << 20),
        (2 << 40, 4096 << 20),
    )
    for card_bytes, expected_p3_bytes in cases:
        written = int(output("bash", flash_card, flash, image, card_file, str(card_bytes)))
        _, offset, size = card.partitions(card_file)[0]["data"]
        assert size == expected_p3_bytes, f"{card_bytes}-byte card: expected p3={expected_p3_bytes}, got {size}"
        # The partition alone, sparse as the card.
        with open(card_file, "rb") as source, open(data, "wb") as target:
            target.truncate(size)
            position = offset
            while position < offset + size:
                try:
                    begin = os.lseek(source.fileno(), position, os.SEEK_DATA)
                except OSError:
                    break
                end = min(os.lseek(source.fileno(), begin, os.SEEK_HOLE), offset + size)
                source.seek(begin)
                target.seek(begin - offset)
                while begin < end:
                    chunk = source.read(min(1 << 22, end - begin))
                    target.write(chunk)
                    begin += len(chunk)
                position = end
        card_file.unlink()
        check = subprocess.run(["e2fsck", "-fn", data], capture_output=True, text=True)
        print(check.stdout, check.stderr, flush=True)
        assert check.returncode == 0 and "?" not in check.stdout, f"e2fsck on a {card_bytes}-byte card"
        blocks = int(re.search(r"^Block count:\s+(\d+)", output("dumpe2fs", "-h", data), re.M).group(1))
        # Every whole 4 KiB block: at 2 TiB the MBR's sector count is not a multiple of 8.
        assert blocks == size // 4096, f"{blocks} blocks on a {size}-byte partition"
        print(f"a {card_bytes}-byte card: {blocks} blocks, {written} written to grow them", flush=True)
        data.unlink()


def digest(path, offset, size):
    """SHA-256 of SIZE bytes at OFFSET of a sparse file, reading only its data."""
    sha = hashlib.sha256()
    with open(path, "rb") as source:
        position = offset
        while position < offset + size:
            try:
                begin = min(os.lseek(source.fileno(), position, os.SEEK_DATA), offset + size)
            except OSError:
                begin = offset + size
            sha.update(b"hole %d %d" % (position, begin))
            if begin >= offset + size:
                break
            end = min(os.lseek(source.fileno(), begin, os.SEEK_HOLE), offset + size)
            source.seek(begin)
            sha.update(source.read(end - begin))
            position = end
    return sha.hexdigest()


def check_flash_update(flash, flash_card, image, work, soc):
    """flash.sh's update rewrites the system and keeps the data partition; it refuses another card."""
    card_file = work / "update.img"
    output("bash", flash_card, flash, image, card_file, str(1 << 30))
    _, offset, size = card.partitions(card_file)[0]["data"]
    data = digest(card_file, offset, size)
    run("bash", flash_card, "--update", flash, image, card_file)
    assert digest(card_file, offset, size) == data, "the update changed the data partition"
    # Everything before the data partition but the partition table is the image's.
    with open(image, "rb") as source, open(card_file, "rb") as target:
        assert source.read(offset)[512:] == target.read(offset)[512:], "the update did not write the image's system"
    assert card.partitions(card_file)[0]["data"][2] == size, "the update changed the data partition's size"
    boot_offset = card.partitions(card_file)[0]["boot"][1]
    boot = f"{card_file}@@{boot_offset}"
    # Preserve user boot files and non-default board-selection force-* overrides across an update.
    override_name = soc.FORCED_BOARD
    auth_src = work / "authorized_keys"
    auth_src.write_text("ssh-ed25519 AAAA test@gizlet\n")
    override_src = work / override_name
    override_src.write_bytes(b"")
    run("mcopy", "-o", "-i", boot, auth_src, "::authorized_keys")
    run("mcopy", "-o", "-i", boot, override_src, f"::{override_name}")
    run("bash", flash_card, "--update", flash, image, card_file)
    assert digest(card_file, offset, size) == data, "the override-preserving update changed the data partition"
    restored_auth = work / "restored-authorized_keys"
    restored_override = work / f"restored-{override_name}"
    run("mcopy", "-o", "-i", boot, "::authorized_keys", restored_auth)
    run("mcopy", "-o", "-i", boot, f"::{override_name}", restored_override)
    assert restored_auth.read_text() == auth_src.read_text(), "update dropped authorized_keys"
    assert restored_override.read_bytes() == b"", f"update dropped {override_name}"
    with card_file.open("r+b") as target:
        target.seek(512)
        target.write(bytes(512))
    log = work / "gizlet.log"
    with open(image, "rb") as source:
        source.seek(512)
        image_models = source.read(512).rstrip(b"\0").decode("ascii").splitlines()[1:]
    assert image_models, "image lacks update-models entries"
    accepted_logs = getattr(soc, "LEGACY_LOGS", (f"[    0.000000] Machine model: {image_models[0]}\n",))
    refused_models = [None, "Unknown Handheld"]
    if "Game Console R36S" not in "".join(accepted_logs):
        refused_models.append("Game Console R36S")  # another SoC's
    for model in refused_models:
        if model:
            log.write_text(f"[    0.000000] Machine model: {model}\n")
            run("mcopy", "-o", "-i", boot, log, "::gizlet.log")
        before = digest(card_file, 0, offset + size)
        refused = subprocess.run(["bash", flash_card, "--update", flash, image, card_file], capture_output=True, text=True)
        assert refused.returncode != 0 and "board and display" in refused.stderr, refused.stderr
        assert digest(card_file, 0, offset + size) == before, "refused legacy update wrote to the card"
    for log_text in accepted_logs:
        with card_file.open("r+b") as target:
            target.seek(512)
            target.write(bytes(512))
        log.write_text(log_text)
        run("mcopy", "-o", "-i", boot, log, "::gizlet.log")
        run("bash", flash_card, "--update", flash, image, card_file)
        assert digest(card_file, offset, size) == data, "legacy migration changed the data partition"
    # A card with the pre-profiles data UUID is refused before writing.
    with open(card_file, "r+b") as target:
        target.seek(offset + 1024 + 0x68)
        target.write(UUID("17605036-fda0-4633-a95b-2ed27409a90c").bytes)
    before = digest(card_file, 0, offset + size)
    refused = subprocess.run(["bash", flash_card, "--update", flash, image, card_file], capture_output=True, text=True)
    assert refused.returncode != 0 and "cannot be updated" in refused.stderr, refused.stderr
    assert digest(card_file, 0, offset + size) == before, "a refused update changed the card"
    card_file.unlink()

    # 4-partition storage-v2 card: --update preserves BOTH p3 and p4, and an older
    # image lacking storage-v2 is refused with 0 bytes written.
    card4 = work / "update-4p.img"
    card4_bytes = 4 << 30
    output("bash", flash_card, flash, image, card4, str(card4_bytes))
    parts4, _ = card.partitions(card4)
    _, p3_off, p3_sz = parts4["data"]
    p4_off = p3_off + p3_sz
    p4_sz = card4_bytes - p4_off
    assert p4_sz >= (512 << 20), f"expected >= 512 MiB for p4, got {p4_sz}"
    p4_marker = b"EXFAT   GIZLETDATA-TEST-MARKER"
    with card4.open("r+b") as target:
        target.seek(494)
        target.write(struct.pack("<B3xB3xII", 0x00, 0x07, p4_off // 512, p4_sz // 512))
        target.seek(p4_off)
        target.write(p4_marker)
    p3_before = digest(card4, p3_off, p3_sz)
    p4_before = digest(card4, p4_off, p4_sz)
    run("bash", flash_card, "--update", flash, image, card4)
    parts4_after, _ = card.partitions(card4)
    assert parts4_after["data"] == (3, p3_off, p3_sz), parts4_after
    assert parts4_after["tf1"] == (4, p4_off, p4_sz), parts4_after
    assert digest(card4, p3_off, p3_sz) == p3_before, "4-partition update changed p3"
    assert digest(card4, p4_off, p4_sz) == p4_before, "4-partition update changed p4"
    # Downgrading a 4-partition card with a pre-storage-v2 image is refused cleanly.
    legacy_image = work / "legacy-v1.img"
    shutil.copyfile(image, legacy_image)
    legacy_feat = work / "legacy-features"
    legacy_feat.write_text("card-inbox\ncard-install\n")
    legacy_boot_off = card.partitions(legacy_image)[0]["boot"][1]
    run("mcopy", "-o", "-i", f"{legacy_image}@@{legacy_boot_off}", legacy_feat, "::features")
    before_down = digest(card4, 0, card4_bytes)
    down = subprocess.run(["bash", flash_card, "--update", flash, legacy_image, card4], capture_output=True, text=True)
    assert down.returncode != 0 and "storage-v2" in down.stderr and "cannot be updated" in down.stderr, down.stderr
    assert digest(card4, 0, card4_bytes) == before_down, "refused downgrade wrote to the card"
    legacy_image.unlink()
    card4.unlink()
    print("flash.sh's update keeps p3 (and p4 on 4-partition cards) and refuses another card or downgrade", flush=True)


def check_usb_mode_script(script_path):
    """Exercises gizlet-usb-mode multi-port transitions against a mocked sysfs/run/data tree."""
    real_mkdir = shutil.which("mkdir")
    assert real_mkdir, "mkdir not found in PATH"

    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        bin_dir = work / "bin"
        bin_dir.mkdir()
        root = work / "root"
        systemctl_log = work / "systemctl.log"

        def write_exec(path, content):
            path.write_text(content)
            path.chmod(0o755)

        write_exec(bin_dir / "findmnt", '#!/bin/sh\n[ "$3" = /dev/sda1 ]\n')
        write_exec(bin_dir / "flock", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "mountpoint", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "sync", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "ip", "#!/bin/sh\nexit 0\n")
        write_exec(
            bin_dir / "systemctl",
            f'#!/bin/sh\necho "$*" >> "{systemctl_log}"\nexit 0\n',
        )
        hid_fail_flag = work / "hid-fail"
        write_exec(
            bin_dir / "mkdir",
            f"""#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        */gizlet-ncm/functions/hid.usb0)
            if [ -e "{hid_fail_flag}" ]; then
                exit 1
            fi
            ;;
    esac
done
"{real_mkdir}" "$@"
for arg in "$@"; do
    case "$arg" in
        */gizlet-ncm/functions/ncm.usb0)
            "{real_mkdir}" -p "$arg/os_desc/interface.ncm"
            "{real_mkdir}" -p "${{arg%/functions/ncm.usb0}}/os_desc"
            ;;
        */gizlet-ncm/functions/hid.usb0)
            : > "$arg/no_out_endpoint"
            ;;
    esac
done
""",
        )

        route_fail_flag = work / "route-quiesce-fail"
        route_log = work / "route-order.log"
        orig_set_route = (
            'set_route_mode() {\n'
            '    _sm_dir=$(port_route_dir) || return 1\n'
            '    [ -e "$_sm_dir/mode" ] || return 1\n'
            '    { printf \'%s\\n\' "$1" > "$_sm_dir/mode"; } 2>/dev/null || return 1\n'
            '}'
        )
        mock_set_route = (
            'set_route_mode() {\n'
            '    _sm_dir=$(port_route_dir) || return 1\n'
            '    [ -e "$_sm_dir/mode" ] || return 1\n'
            f'    _cur_role=$(cat "$SYS_ROOT"/class/usb_role/*/role 2>/dev/null | head -n1 || true)\n'
            f'    _has_hub=0; find_port_root_hub >/dev/null 2>&1 && _has_hub=1\n'
            f'    printf \'%s:%s role:%s hub:%s\\n\' "$PORT_ROUTE_DEVICE" "$1" "$_cur_role" "$_has_hub" >> "{route_log}"\n'
            f'    if [ "$1" = "device" ] && [ -e "{route_fail_flag}" ]; then return 1; fi\n'
            '    { printf \'%s\\n\' "$1" > "$_sm_dir/mode"; } 2>/dev/null || return 1\n'
            '}'
        )
        orig_sleep = "sleep 0.1"
        delayed_hub_flag = work / "delayed-hub"
        delayed_hub_count = work / "delayed-hub-count"
        mock_sleep = (
            f'if [ -e "{delayed_hub_flag}" ]; then '
            f'_dc=$(cat "{delayed_hub_count}" 2>/dev/null || echo 0); '
            f'_dc=$((_dc + 1)); printf \'%s\\n\' "$_dc" > "{delayed_hub_count}"; '
            f'if [ "$_dc" -eq 3 ]; then '
            f'mkdir -p "$SYS_ROOT/devices/platform/ff300000.usb/usb1/1-0:1.0/usb1-port1" '
            f'"$SYS_ROOT/bus/usb/devices"; '
            f'ln -sfn ../../../devices/platform/ff300000.usb/usb1 "$SYS_ROOT/bus/usb/devices/usb1"; '
            f'fi; fi; true'
        )
        src = script_path.read_text()
        assert orig_set_route in src, "set_route_mode helper changed"
        # Speed up poll loops for tests while allowing delayed root-hub creation.
        script = work / "gizlet-usb-mode"
        write_exec(script, src.replace(orig_set_route, mock_set_route, 1).replace(orig_sleep, mock_sleep))

        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
        env["GIZLET_SYS"] = str(root / "sys")
        env["GIZLET_RUN"] = str(root / "run")
        env["GIZLET_DATA"] = str(root / "data")

        def run_script(*args):
            return subprocess.run(
                ["sh", str(script), *args],
                env=env,
                text=True,
                capture_output=True,
            )

        def write_dt_port(
            name,
            label,
            modes,
            default_mode,
            controllers,
            internal_role=None,
            route_device=None,
            route_needs_host_probe=False,
        ):
            p = root / "sys/firmware/devicetree/base/gizlet-usb-ports" / name
            p.mkdir(parents=True, exist_ok=True)
            (p / "label").write_bytes(label.encode() + b"\x00")
            (p / "modes").write_bytes(b"".join(m.encode() + b"\x00" for m in modes))
            (p / "default-mode").write_bytes(default_mode.encode() + b"\x00")
            (p / "controllers").write_bytes(b"".join(c.encode() + b"\x00" for c in controllers))
            if internal_role:
                (p / "internal-role").write_bytes(internal_role.encode() + b"\x00")
            if route_device:
                (p / "route-device").write_bytes(route_device.encode() + b"\x00")
            if route_needs_host_probe:
                (p / "route-needs-host-probe").write_bytes(b"")

        def reset_tree(role_name="ff300000.usb-role-switch", role="device", udc_name="ff300000.usb", udc_state="not attached"):
            if root.exists():
                shutil.rmtree(root)
            for rel in (
                "run/gizlet",
                "run/systemd/dnssd",
                "data/device/settings",
                f"sys/class/usb_role/{role_name}",
                f"sys/class/udc/{udc_name}",
                "sys/class/net/usb0",
                "sys/kernel/config/usb_gadget",
                "sys/firmware/devicetree/base",
            ):
                (root / rel).mkdir(parents=True, exist_ok=True)
            (root / "run/gizlet-data.ready").write_text("")
            (root / f"sys/class/usb_role/{role_name}/role").write_text(f"{role}\n")
            (root / f"sys/class/udc/{udc_name}/state").write_text(f"{udc_state}\n")
            (root / "sys/firmware/devicetree/base/model").write_bytes(b"Gizlet Test\x00")

        def add_root_hub(controller="ff300000.usb", bus="1"):
            rh_target = root / f"sys/devices/platform/{controller}/usb{bus}"
            (rh_target / f"{bus}-0:1.0/usb{bus}-port1").mkdir(parents=True, exist_ok=True)
            bus_usb = root / "sys/bus/usb/devices"
            bus_usb.mkdir(parents=True, exist_ok=True)
            link = bus_usb / f"usb{bus}"
            if link.exists() or link.is_symlink():
                link.unlink()
            link.symlink_to(f"../../../devices/platform/{controller}/usb{bus}")

        # 1. Host-probe board route (e.g. R36S V30 via DT route-device + route-needs-host-probe):
        #    default disabled (internal Wi-Fi), waits for matching root hub before enabling LDO9,
        #    propagates distinct last_error values faithfully without swallowing, and keeps boot safe.
        reset_tree()
        write_dt_port(
            "port-otg",
            "otg",
            ["disabled", "host", "device"],
            "disabled",
            ["ff300000.usb"],
            internal_role="wifi",
            route_device="r36-wifi-power",
            route_needs_host_probe=True,
        )
        add_root_hub("ff300000.usb", "1")
        role_file = root / "sys/class/usb_role/ff300000.usb-role-switch/role"
        v30_mode = root / "sys/bus/platform/devices/r36-wifi-power/mode"
        v30_mode.parent.mkdir(parents=True)
        v30_mode.write_text("disabled\n")
        persist_file = root / "data/device/settings/usb-modes/port-otg"
        gadget_udc = root / "sys/kernel/config/usb_gadget/gizlet-ncm/UDC"

        res = run_script("boot")
        assert res.returncode == 0 and res.stderr == "", res
        assert role_file.read_text().strip() == "host"
        assert v30_mode.read_text().strip() == "disabled"
        assert route_log.read_text().splitlines()[-1] == "r36-wifi-power:disabled role:host hub:1"

        # Delayed root-hub readiness: non-OTG usb2 must not satisfy port-otg,
        # and boot polls until ff300000.usb/usb1 hub Port 1 appears before set_route_mode.
        shutil.rmtree(root / "sys/bus/usb/devices")
        add_root_hub("ff340000.usb", "2")
        role_file.write_text("device\n")
        delayed_hub_flag.write_text("")
        res = run_script("boot")
        delayed_hub_flag.unlink()
        assert res.returncode == 0 and res.stderr == "", res
        assert int(delayed_hub_count.read_text().strip()) >= 3
        assert route_log.read_text().splitlines()[-1] == "r36-wifi-power:disabled role:host hub:1"
        delayed_hub_count.unlink()

        # Missing root hub fails open on boot (logs warning, still enables LDO9).
        shutil.rmtree(root / "sys/bus/usb/devices")
        add_root_hub("ff340000.usb", "2")
        role_file.write_text("device\n")
        res = run_script("boot")
        assert res.returncode == 0 and "timed out waiting for host root hub" in res.stderr, res
        assert route_log.read_text().splitlines()[-1] == "r36-wifi-power:disabled role:host hub:0"
        add_root_hub("ff300000.usb", "1")

        # Switching away from host must never power down attached storage.
        drive = root / "sys/devices/platform/ff300000.usb/usb1/block/sda/sda1"
        drive.mkdir(parents=True)
        (root / "sys/class/block").mkdir(parents=True)
        block = root / "sys/class/block/sda1"
        block.symlink_to(drive)
        for mode in ("disabled", "device"):
            result = run_script("set", "port-otg", mode)
            assert result.returncode == 8 and "storage_busy" in result.stderr, result
            assert role_file.read_text().strip() == "host"
            assert not persist_file.exists()
        block.unlink()

        # Quiesce failure (simulated -EBUSY via flag, legacy kernel without last_error) returns 6,
        # does not persist, leaves mode=disabled and records error (even if root hub is absent on set).
        shutil.rmtree(root / "sys/bus/usb/devices")
        route_fail_flag.write_text("")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 6 and res.stderr.strip() == "wifi_quiesce_failed", res
        assert v30_mode.read_text().strip() == "disabled"
        assert not persist_file.exists()
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "disabled"
        assert st["ports"][0]["error"] == "wifi_quiesce_failed"
        assert st["ports"][0]["quiesce_wifi"] is True
        assert st["ports"][0]["internal_role"] == "wifi"
        add_root_hub("ff300000.usb", "1")

        # Distinct onboard conflict errors (USB Hub / unsupported onboard device) propagate
        # without blaming the OTG cable.
        v30_last_error = v30_mode.parent / "last_error"
        v30_onboard = v30_mode.parent / "onboard_device"
        v30_onboard.write_text("hub 1a40:0101\n")
        v30_last_error.write_text("usb_hub_conflict\n")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 9 and res.stderr.strip() == "usb_hub_conflict", res
        assert not persist_file.exists()
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "disabled"
        assert st["ports"][0]["error"] == "usb_hub_conflict"
        assert st["ports"][0]["onboard_device"] == "hub 1a40:0101"
        assert st["ports"][0]["internal_role"] == "wifi"

        v30_onboard.write_text("unsupported 1234:5678\n")
        v30_last_error.write_text("unsupported_onboard_device\n")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 10 and res.stderr.strip() == "unsupported_onboard_device", res
        assert not persist_file.exists()
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["error"] == "unsupported_onboard_device"
        assert st["ports"][0]["onboard_device"] == "unsupported 1234:5678"

        # Cable conflict maps to exit 11 (device_cable_attached), distinct from wifi_quiesce_failed.
        v30_onboard.write_text("rtl8xxxu 0bda:8179\n")
        v30_last_error.write_text("cable_attached\n")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 11 and res.stderr.strip() == "device_cable_attached", res
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["error"] == "device_cable_attached"
        assert st["ports"][0]["quiesce_wifi"] is True
        assert st["ports"][0]["internal_role"] == "wifi"

        # Real soft-disconnect failure maps to exit 6 (wifi_quiesce_failed), while other kernel
        # errors like not_host are preserved faithfully rather than swallowed.
        v30_last_error.write_text("wifi_quiesce_failed\n")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 6 and res.stderr.strip() == "wifi_quiesce_failed", res
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["error"] == "wifi_quiesce_failed"

        v30_last_error.write_text("not_host\n")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 5 and res.stderr.strip() == "not_host", res
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["error"] == "not_host"

        # Wi-Fi-less board sharing r36s-v30.dtb (onboard_device=none) hides shared-Wi-Fi UI hints
        # and persists .onboard-absent so cable-attached reboots can restore saved Device mode.
        v30_persisted_absent = v30_mode.parent / "persisted_absent"
        v30_persisted_absent.write_text("0\n")
        v30_onboard.write_text("none\n")
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["onboard_device"] == "none"
        assert st["ports"][0]["internal_role"] is None
        assert st["ports"][0]["quiesce_wifi"] is False
        absent_persist = root / "data/device/settings/usb-modes/port-otg.onboard-absent"
        assert absent_persist.exists(), "status/sync must persist verified onboard-absent marker"
        assert v30_persisted_absent.read_text().strip() == "1"

        # Cold boot with persisted device mode and kernel onboard_device=unknown (e.g. PC cable
        # attached at boot) primes persisted_absent=1 before calling set_route_mode device.
        route_fail_flag.unlink()
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 0, res.stderr
        shutil.rmtree(root / "run/gizlet/usb-modes")
        v30_mode.write_text("disabled\n")
        v30_onboard.write_text("unknown\n")
        v30_persisted_absent.write_text("0\n")
        assert run_script("boot").returncode == 0
        assert v30_persisted_absent.read_text().strip() == "1"
        assert v30_mode.read_text().strip() == "device"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "device"
        assert st["ports"][0]["internal_role"] is None
        assert st["ports"][0]["quiesce_wifi"] is False

        # If the card is later moved to a board with real onboard Wi-Fi, observing rtl8xxxu clears
        # the stale persisted .onboard-absent marker and resets persisted_absent to 0.
        v30_onboard.write_text("rtl8xxxu 0bda:0179\n")
        st = json.loads(run_script("status").stdout)
        assert not absent_persist.exists(), "real onboard device must clear stale onboard-absent marker"
        assert v30_persisted_absent.read_text().strip() == "0"
        assert st["ports"][0]["internal_role"] == "wifi"
        assert st["ports"][0]["quiesce_wifi"] is True

        v30_onboard.unlink()
        v30_last_error.unlink()
        v30_persisted_absent.unlink()
        v30_mode.write_text("disabled\n")
        persist_file.unlink()
        shutil.rmtree(root / "run/gizlet/usb-modes")
        route_fail_flag.write_text("")

        # Retry with bus idle succeeds, waits for root hub, binds gadget, and persists device mode.
        route_fail_flag.unlink()
        role_file.write_text("device\n")
        res = run_script("set", "port-otg", "device")
        assert res.returncode == 0, res.stderr
        assert route_log.read_text().splitlines()[-1] == "r36-wifi-power:device role:host hub:1"
        assert v30_mode.read_text().strip() == "device"
        assert role_file.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "ff300000.usb"
        assert persist_file.read_text().strip() == "device"

        # Cold boot with persisted device while cable blocks quiesce: exits 0, keeps 5V off, sets error.
        shutil.rmtree(root / "run/gizlet/usb-modes")
        v30_mode.write_text("disabled\n")
        route_fail_flag.write_text("")
        assert run_script("boot").returncode == 0
        assert v30_mode.read_text().strip() == "disabled"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "disabled"
        assert st["ports"][0]["configured_mode"] == "device"
        assert st["ports"][0]["error"] == "wifi_quiesce_failed"

        # Switch to host (session-only, persists disabled so cold boot stays 0 V) and back to disabled.
        route_fail_flag.unlink()
        assert run_script("set", "port-otg", "host").returncode == 0
        assert v30_mode.read_text().strip() == "host" and role_file.read_text().strip() == "host"
        assert persist_file.read_text().strip() == "disabled"
        assert run_script("set", "port-otg", "disabled").returncode == 0
        assert v30_mode.read_text().strip() == "disabled" and role_file.read_text().strip() == "host"

        # 2. Mux-based board route (e.g. R36MAX2 via DT route-device without route-needs-host-probe):
        #    also verifies a custom future board route device name works with zero core-script changes.
        reset_tree()
        write_dt_port(
            "port-otg",
            "otg",
            ["disabled", "host", "device"],
            "disabled",
            ["ff300000.usb"],
            internal_role="wifi",
            route_device="r36-usb-route",
        )
        max2_mode = root / "sys/bus/platform/devices/r36-usb-route/mode"
        max2_mode.parent.mkdir(parents=True)
        max2_mode.write_text("device\n")
        assert run_script("boot").returncode == 0
        assert max2_mode.read_text().strip() == "disabled"
        assert role_file.read_text().strip() == "host"
        assert run_script("set", "port-otg", "host").returncode == 0
        assert max2_mode.read_text().strip() == "host"
        assert run_script("set", "port-otg", "device").returncode == 0
        assert max2_mode.read_text().strip() == "device" and role_file.read_text().strip() == "device"
        assert run_script("set", "port-otg", "disabled").returncode == 0
        assert max2_mode.read_text().strip() == "disabled" and role_file.read_text().strip() == "host"

        # 2b. Arbitrary board route-device declared in DT works without hardcoding board names.
        reset_tree()
        write_dt_port(
            "port-otg",
            "otg",
            ["disabled", "host", "device"],
            "disabled",
            ["ff300000.usb"],
            internal_role="wifi",
            route_device="custom-board-usb-mux",
        )
        custom_mode = root / "sys/bus/platform/devices/custom-board-usb-mux/mode"
        custom_mode.parent.mkdir(parents=True)
        custom_mode.write_text("device\n")
        assert run_script("boot").returncode == 0
        assert custom_mode.read_text().strip() == "disabled" and role_file.read_text().strip() == "host"
        assert run_script("set", "port-otg", "device").returncode == 0
        assert custom_mode.read_text().strip() == "device" and role_file.read_text().strip() == "device"

        # 2c. Legacy DTB without route-device still discovers r36-usb-route / r36-wifi-power.
        reset_tree()
        write_dt_port("port-otg", "otg", ["disabled", "host", "device"], "disabled", ["ff300000.usb"], internal_role="wifi")
        legacy_mode = root / "sys/bus/platform/devices/r36-usb-route/mode"
        legacy_mode.parent.mkdir(parents=True)
        legacy_mode.write_text("device\n")
        assert run_script("boot").returncode == 0
        assert legacy_mode.read_text().strip() == "disabled" and role_file.read_text().strip() == "host"

        # 3a. Reliable-extcon board (V12 / V20 / K36 / V30 / MAX2): defaults to
        #     disabled ("none"), refuses Host whenever extcon sees a computer cable
        #     (in disabled mode OR USB-suspended Device mode), and never blindly
        #     enables 5 V Host on cold boot even if an older release persisted "host".
        reset_tree()
        write_dt_port("port-otg", "otg", ["disabled", "host", "device"], "disabled", ["ff300000.usb"])
        assert run_script("boot").returncode == 0
        assert role_file.read_text().strip() == "none"

        extcon_cable = root / "sys/class/extcon/extcon0/cable.0"
        extcon_cable.mkdir(parents=True)
        (extcon_cable / "name").write_text("USB\n")
        (extcon_cable / "state").write_text("1\n")

        # Interactive Disabled -> Host blocked when reliable extcon reports USB=1.
        res = run_script("set", "port-otg", "host")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert role_file.read_text().strip() == "none"

        # Interactive Device (USB-suspended computer still plugged in!) -> Host also blocked.
        assert run_script("set", "port-otg", "device").returncode == 0
        udc_state_file = root / "sys/class/udc/ff300000.usb/state"
        udc_state_file.write_text("suspended\n")
        res = run_script("set", "port-otg", "host")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert role_file.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "ff300000.usb"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["cable_connected"] is True

        # Unplugging (extcon=0, UDC suspended) allows Device -> Host, and Host does not
        # persist across reboots (persists disabled).
        (extcon_cable / "state").write_text("0\n")
        assert run_script("set", "port-otg", "host").returncode == 0
        assert role_file.read_text().strip() == "host"
        assert persist_file.read_text().strip() == "disabled"

        # Cold boot with legacy persisted "host" always falls back safely to 0 V disabled.
        shutil.rmtree(root / "run/gizlet/usb-modes")
        persist_file.write_text("host\n")
        role_file.write_text("device\n")
        assert run_script("boot").returncode == 0
        assert role_file.read_text().strip() == "none"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "disabled"

        # 3b. G80CA (unreliable-vbus-detect): extcon USB=1 false positive must NOT
        #     block Disabled -> Host or unplugged Device -> Host, while actively
        #     enumerated Device (UDC "configured") -> Host is still refused and cold
        #     boot still never auto-enables 5 V Host.
        reset_tree()
        write_dt_port("port-otg", "otg", ["disabled", "host", "device"], "disabled", ["ff300000.usb"])
        (root / "sys/firmware/devicetree/base/gizlet-usb-ports/port-otg/unreliable-vbus-detect").write_bytes(b"")
        extcon_cable = root / "sys/class/extcon/extcon0/cable.0"
        extcon_cable.mkdir(parents=True)
        (extcon_cable / "name").write_text("USB\n")
        (extcon_cable / "state").write_text("1\n")
        assert run_script("boot").returncode == 0
        assert role_file.read_text().strip() == "none"

        # Disabled -> Host succeeds on G80CA even with stuck-high extcon USB=1.
        assert run_script("set", "port-otg", "host").returncode == 0
        assert role_file.read_text().strip() == "host"
        assert persist_file.read_text().strip() == "disabled"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "host"
        assert st["ports"][0]["error"] is None

        # Cold boot with legacy persisted "host" still stays safely at 0 V disabled.
        shutil.rmtree(root / "run/gizlet/usb-modes")
        persist_file.write_text("host\n")
        role_file.write_text("device\n")
        assert run_script("boot").returncode == 0
        assert role_file.read_text().strip() == "none"

        # Device mode: UDC "not attached" reports cable_connected=False despite extcon=1.
        assert run_script("set", "port-otg", "device").returncode == 0
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "device"
        assert st["ports"][0]["cable_connected"] is False

        # Device (UDC "configured") -> Host is refused without tearing down gadget or enabling 5 V.
        udc_state_file = root / "sys/class/udc/ff300000.usb/state"
        udc_state_file.write_text("configured\n")
        res = run_script("set", "port-otg", "host")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert role_file.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "ff300000.usb"
        assert persist_file.read_text().strip() == "device"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "device"
        assert st["ports"][0]["cable_connected"] is True
        assert st["ports"][0]["error"] == "cable_attached"

        # A USB-suspended computer (UDC "suspended") without reliable extcon must
        # conservatively remain blocked on Device -> Host so a sleeping host PC is
        # never back-fed 5 V. Switching Device -> Disabled (0 V) clears the gadget
        # and then Disabled -> Host succeeds despite extcon=1.
        udc_state_file.write_text("suspended\n")
        res = run_script("set", "port-otg", "host")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert role_file.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "ff300000.usb"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["cable_connected"] is True

        # Unplugging on controllers that drop UDC to "not attached" allows Device -> Host.
        udc_state_file.write_text("not attached\n")
        assert run_script("set", "port-otg", "host").returncode == 0
        assert role_file.read_text().strip() == "host"
        assert persist_file.read_text().strip() == "disabled"
        st = json.loads(run_script("status").stdout)
        assert st["ports"][0]["mode"] == "host"
        assert st["ports"][0]["error"] is None

        # On a controller without extcon (e.g. Allwinner), a USB-suspended computer
        # in Device mode is likewise conservatively blocked on Device -> Host until
        # UDC reports "not attached" (or the port is switched to Disabled first).
        reset_tree(role_name="5100400.phy-role-switch", udc_name="musb-hdrc.4.auto", udc_state="suspended")
        write_dt_port("port-bottom", "bottom", ["disabled", "host", "device"], "disabled", ["5100000.usb", "5101000.usb", "5101400.usb"])
        sunxi_role = root / "sys/class/usb_role/5100400.phy-role-switch/role"
        sunxi_udc_state = root / "sys/class/udc/musb-hdrc.4.auto/state"
        assert run_script("set", "port-bottom", "device").returncode == 0
        res = run_script("set", "port-bottom", "host")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert sunxi_role.read_text().strip() == "device"
        sunxi_udc_state.write_text("not attached\n")
        assert run_script("set", "port-bottom", "host").returncode == 0
        assert sunxi_role.read_text().strip() == "host"

        # 4. Dual-port Allwinner (Brick Pro): bottom defaults to disabled, top fixed host.
        reset_tree(role_name="5100400.phy-role-switch", udc_name="musb-hdrc.4.auto", udc_state="configured")
        write_dt_port("port-bottom", "bottom", ["disabled", "host", "device"], "disabled", ["5100000.usb", "5101000.usb", "5101400.usb"])
        write_dt_port("port-top", "top", ["host"], "host", ["5200000.usb", "5200400.usb"])
        sunxi_role = root / "sys/class/usb_role/5100400.phy-role-switch/role"
        assert run_script("boot").returncode == 0
        assert sunxi_role.read_text().strip() == "none"
        assert run_script("set", "port-top", "disabled").returncode == 3
        assert run_script("set", "port-bottom", "host").returncode == 0
        assert sunxi_role.read_text().strip() == "host"
        assert run_script("set", "port-bottom", "device").returncode == 0
        assert sunxi_role.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "musb-hdrc.4.auto"
        st = json.loads(run_script("status").stdout)
        assert [p["id"] for p in st["ports"]] == ["port-bottom", "port-top"]
        assert st["ports"][0]["mode"] == "device" and st["ports"][0]["cable_connected"] is True
        assert st["ports"][1]["mode"] == "host" and st["ports"][1]["supported_modes"] == ["host"]

        # 5. Peripheral-only dual-port board without usb_role (e.g. RK3566 RG353:
        #    port-otg dr_mode="peripheral" with modes ["disabled", "device"] +
        #    fixed port-host). Boot and Device <-> Disabled transitions must succeed
        #    without a role switch, while Host remains unsupported.
        reset_tree(udc_name="fcc00000.usb", udc_state="not attached")
        shutil.rmtree(root / "sys/class/usb_role")
        write_dt_port("port-otg", "otg", ["disabled", "device"], "disabled", ["fcc00000.usb"])
        write_dt_port("port-host", "host", ["host"], "host", ["fd000000.usb", "fd880000.usb", "fd8c0000.usb"])
        rk_persist = root / "data/device/settings/usb-modes/port-otg"
        assert run_script("boot").returncode == 0
        st = json.loads(run_script("status").stdout)
        assert {p["id"] for p in st["ports"]} == {"port-host", "port-otg"}
        by_id = {p["id"]: p for p in st["ports"]}
        assert by_id["port-otg"]["mode"] == "disabled" and by_id["port-otg"]["error"] is None
        assert by_id["port-host"]["mode"] == "host" and by_id["port-host"]["error"] is None
        res = run_script("set", "port-otg", "host")
        assert res.returncode == 3 and res.stderr.strip() == "unsupported_mode:host", res
        assert run_script("set", "port-otg", "device").returncode == 0
        assert gadget_udc.read_text().strip() == "fcc00000.usb"
        assert rk_persist.read_text().strip() == "device"
        assert (root / "sys/kernel/config/usb_gadget/gizlet-ncm/configs/c.1/ncm.usb0").is_symlink()
        assert (root / "sys/kernel/config/usb_gadget/gizlet-ncm/configs/c.1/hid.usb0").is_symlink()
        gadget_root = root / "sys/kernel/config/usb_gadget/gizlet-ncm"
        assert (gadget_root / "bDeviceClass").read_text().strip() == "0xEF"
        assert (gadget_root / "bDeviceSubClass").read_text().strip() == "0x02"
        assert (gadget_root / "bDeviceProtocol").read_text().strip() == "0x01"
        assert (gadget_root / "bcdDevice").read_text().strip() == "0x0200"
        assert (gadget_root / "functions/hid.usb0/report_length").read_text().strip() == "13"
        assert (gadget_root / "functions/hid.usb0/no_out_endpoint").read_text().strip() == "1"
        report_desc = (gadget_root / "functions/hid.usb0/report_desc").read_bytes()
        assert len(report_desc) == 142 and report_desc[:6] == b"\x05\x01\x09\x05\xa1\x01" and report_desc[-1:] == b"\xc0"
        desc_fn_start = src.index("write_gamepad_report_desc() {")
        desc_fn_end = src.index("\n}", desc_fn_start)
        desc_fn_body = src[desc_fn_start:desc_fn_end]
        assert desc_fn_body.count("printf ") == 1, "report_desc must be emitted in a single write() syscall for ConfigFS f_hid"
        # Cold boot with persisted device on a peripheral-only port succeeds without usb_role.
        shutil.rmtree(root / "run/gizlet/usb-modes")
        assert run_script("boot").returncode == 0
        st = json.loads(run_script("status").stdout)
        by_id = {p["id"]: p for p in st["ports"]}
        assert by_id["port-otg"]["mode"] == "device" and by_id["port-otg"]["error"] is None
        assert by_id["port-otg"]["gamepad_available"] is True
        assert run_script("set", "port-otg", "disabled").returncode == 0
        assert gadget_udc.read_text() == "\n"
        assert not (root / "sys/kernel/config/usb_gadget/gizlet-ncm/configs/c.1/ncm.usb0").exists()
        assert not (root / "sys/kernel/config/usb_gadget/gizlet-ncm/configs/c.1/hid.usb0").exists()
        assert rk_persist.read_text().strip() == "disabled"
        st = json.loads(run_script("status").stdout)
        by_id = {p["id"]: p for p in st["ports"]}
        assert by_id["port-otg"]["mode"] == "disabled" and by_id["port-otg"]["error"] is None
        assert by_id["port-otg"]["gamepad_available"] is False

        # Fallback to single-function CDC-NCM when f_hid is unavailable in the kernel.
        hid_fail_flag.write_text("")
        assert run_script("set", "port-otg", "device").returncode == 0
        assert (gadget_root / "bDeviceClass").read_text().strip() == "0x02"
        assert (gadget_root / "bcdDevice").read_text().strip() == "0x0100"
        assert (gadget_root / "configs/c.1/ncm.usb0").is_symlink()
        assert not (gadget_root / "configs/c.1/hid.usb0").exists()
        st = json.loads(run_script("status").stdout)
        by_id = {p["id"]: p for p in st["ports"]}
        assert by_id["port-otg"]["mode"] == "device" and by_id["port-otg"]["gamepad_available"] is False
        hid_fail_flag.unlink()
        assert run_script("set", "port-otg", "disabled").returncode == 0

        # A host-capable port without a usb_role switch must still refuse disabled and host.
        reset_tree(udc_name="ff300000.usb", udc_state="not attached")
        shutil.rmtree(root / "sys/class/usb_role")
        write_dt_port("port-otg", "otg", ["disabled", "host", "device"], "disabled", ["ff300000.usb"])
        res = run_script("set", "port-otg", "disabled")
        assert res.returncode == 5 and res.stderr.strip() == "no_role_switch", res
        res = run_script("set", "port-otg", "host")
        assert res.returncode == 5 and res.stderr.strip() == "no_role_switch", res

        # 6. gizlet-usb-mode must never start or stop iwd.service.
        if systemctl_log.exists():
            assert "iwd" not in systemctl_log.read_text(), f"unexpected iwd control: {systemctl_log.read_text()}"


def main():
    image, booter, config = sys.argv[1], Path(sys.argv[2]), json.loads(sys.argv[3])
    parts, _ = card.partitions(image)
    work = Path(tempfile.mkdtemp(prefix="rootfs-test-"))
    check_flash_growth(sys.argv[4], sys.argv[5], image, work)
    soc = card.load(sys.argv[6], Path(sys.argv[6]).parents[1] / "common")
    check_flash_update(sys.argv[4], sys.argv[5], image, work, soc)

    data = work / "data.ext4"
    extract(image, *parts["data"][1:], data)
    run("e2fsck", "-nf", data)
    assert output("blkid", "-p", "-s", "UUID", "-o", "value", data).strip() == config["data_uuid"], "data UUID"
    assert output("blkid", "-p", "-s", "LABEL", "-o", "value", data).strip() == "GIZLETVAR", "data label is GIZLETVAR"
    def names(directory):
        return {line.split("/")[5] for line in output("debugfs", "-R", f"ls -p {directory}", data).splitlines() if line.count("/") >= 5}
    # A fresh card holds only Gizlet runtime 1, a SquashFS file mounted at boot,
    # and no profile yet: the first boot creates one.
    expected = {"/device": {"runtime"}, "/device/runtime": {"1.sqfs"}, "/profiles": set()}
    for directory, entries in expected.items():
        assert "Type: directory" in output("debugfs", "-R", f"stat {directory}", data), directory
        assert names(directory) - {".", ".."} == entries, f"{directory} holds {sorted(names(directory))}"
    runtime = work / "runtime-1.sqfs"
    run("debugfs", "-R", f"dump /device/runtime/1.sqfs {runtime}", data)
    listing = output("unsquashfs", "-l", runtime)
    for path in ("lib/ld-linux-aarch64.so.1", "lib/libssl.so.3", "lib/libcrypto.so.3",
                 "lib/libEGL.so.1", "lib/libGLESv2.so.2", "lib/libgbm.so.1",
                 "lib/libvulkan.so.1", "lib/libvulkan_panfrost.so", "lib/libvulkan_powervr_mesa.so", "lib/libvulkan_lvp.so",
                 "lib/libraylib.so.600", "lib/libraylib.so.620", "lib/libSDL2-2.0.so.0", "lib/libSDL3.so.0",
                 "lib/dri/rockchip_dri.so", "lib/dri/sun4i-drm_dri.so", "lib/dri/zink_dri.so",
                 "lib/libpipewire-0.3.so.0",
                 "lib/alsa-lib/libasound_module_pcm_pipewire.so", "lib/alsa-lib/libasound_module_ctl_pipewire.so",
                 "lib/pipewire-0.3/libpipewire-module-protocol-native.so",
                 "lib/pipewire-0.3/libpipewire-module-client-node.so",
                 "lib/pipewire-0.3/libpipewire-module-adapter.so",
                 "lib/pipewire-0.3/libpipewire-module-metadata.so",
                 "lib/spa-0.2/support/libspa-support.so",
                 "lib/spa-0.2/audioconvert/libspa-audioconvert.so",
                 "share/alsa/alsa.conf.d/50-pipewire.conf",
                 "share/pipewire/client.conf",
                 "share/pipewire/client.conf.d/10-gizlet.conf",
                 "share/glvnd/egl_vendor.d/50_mesa.json",
                 "share/vulkan/icd.d/panfrost_icd.json", "share/vulkan/icd.d/powervr_mesa_icd.json", "share/vulkan/icd.d/lvp_icd.json",
                 "share/doc/raylib-6.0/copyright", "share/doc/raylib-6.2/copyright", "share/doc/sdl2/copyright", "share/doc/sdl3/copyright", "share/doc/mesa-vulkan-drivers/copyright",
                 "share/doc/libssl3t64/copyright",
                 "bin/gizlet-run", "bin/gizlet-gl-info", "bin/gizlet-vk-info", "bin/gizlet-video-info", "runtime-id",
                 "share/gizlet/video-sample.h264",
                 "share/fonts/GizletSans-Regular.ttf", "share/fonts/GizletSans-Bold.ttf",
                 "share/fonts/phosphor-icons.json", "share/fonts/NOTICE.txt",
                 "share/fonts/Atkinson-OFL.txt", "share/fonts/Noto-OFL.txt", "share/fonts/Phosphor-MIT.txt"):
        assert f"squashfs-root/{path}\n" in listing, f"runtime 1 lacks {path}"
    for removed in ("lib/alsa-lib/libasound_module_pcm_bluealsa.so",
                    "lib/alsa-lib/libasound_module_ctl_bluealsa.so",
                    "lib/alsa-lib/libasound_module_pcm_gizlet_boost.so"):
        assert f"squashfs-root/{removed}\n" not in listing, f"runtime 1 still carries legacy {removed}"
    assert "squashfs-root/release-tag\n" not in listing, "runtime 1 must not embed a release-tag"
    runtime_id = output("unsquashfs", "-cat", runtime, "runtime-id").strip()
    assert re.fullmatch(r"r1-[0-9a-f]{8}", runtime_id), f"unexpected runtime-id: {runtime_id!r}"
    copyright_modes = [
        line.split(None, 5)
        for line in output("unsquashfs", "-ll", runtime).splitlines()
        if line.endswith("/copyright") and " squashfs-root/share/doc/" in line
    ]
    assert copyright_modes, "runtime 1 has no share/doc/*/copyright files"
    bad_copyright_modes = [
        (cols[0], cols[5]) for cols in copyright_modes if cols[0] != "-rw-r--r--"
    ]
    assert not bad_copyright_modes, f"runtime 1 copyright files must be 0644: {bad_copyright_modes}"
    assert any("_dri.so" in line and "panfrost" in line for line in listing.splitlines()), "runtime 1 lacks Panfrost"
    for icd, so in (
        ("panfrost_icd.json", "libvulkan_panfrost.so"),
        ("powervr_mesa_icd.json", "libvulkan_powervr_mesa.so"),
        ("lvp_icd.json", "libvulkan_lvp.so"),
    ):
        manifest = json.loads(output("unsquashfs", "-cat", runtime, f"share/vulkan/icd.d/{icd}"))
        assert manifest["ICD"]["library_path"] == f"../../../lib/{so}", f"{icd}: {manifest}"
    for rl_tag, rl_so, rl_doc in (
        ("raylib60", "lib/libraylib.so.600", "share/doc/raylib-6.0/copyright"),
        ("raylib62", "lib/libraylib.so.620", "share/doc/raylib-6.2/copyright"),
    ):
        rl_extract = work / rl_tag
        run("unsquashfs", "-no-progress", "-d", rl_extract, runtime, rl_so, rl_doc, stdout=subprocess.DEVNULL)
        rl_soname = Path(rl_so).name
        rl_dyn = output("readelf", "-dW", rl_extract / rl_so)
        assert f"[{rl_soname}]" in rl_dyn and "(SONAME)" in rl_dyn, rl_dyn
        assert "libEGL.so.1" in rl_dyn, rl_dyn
        rl_syms = output("readelf", "--dyn-syms", "-W", rl_extract / rl_so)
        for sym in ("InitWindow", "CloseWindow", "rlGetVersion"):
            assert f" {sym}\n" in rl_syms or f" {sym}@" in rl_syms, f"{rl_soname} lacks {sym}"
        assert (rl_extract / rl_doc).stat().st_size > 0, f"{rl_doc} empty"

    sdl2_extract = work / "sdl2"
    run("unsquashfs", "-no-progress", "-d", sdl2_extract, runtime, "lib/libSDL2-2.0.so.0",
        "share/doc/sdl2/copyright", stdout=subprocess.DEVNULL)
    sdl2_dyn = output("readelf", "-dW", sdl2_extract / "lib/libSDL2-2.0.so.0")
    assert "[libSDL2-2.0.so.0]" in sdl2_dyn and "(SONAME)" in sdl2_dyn, sdl2_dyn
    sdl2_syms = output("readelf", "--dyn-syms", "-W", sdl2_extract / "lib/libSDL2-2.0.so.0")
    for sym in ("SDL_Init", "SDL_CreateWindow", "SDL_GL_CreateContext", "SDL_OpenAudioDevice", "SDL_GameControllerOpen"):
        assert f" {sym}\n" in sdl2_syms or f" {sym}@" in sdl2_syms, f"libSDL2-2.0.so.0 lacks {sym}"
    assert (sdl2_extract / "share/doc/sdl2/copyright").stat().st_size > 0, "sdl2 copyright empty"

    sdl3_extract = work / "sdl3"
    run("unsquashfs", "-no-progress", "-d", sdl3_extract, runtime, "lib/libSDL3.so.0",
        "share/doc/sdl3/copyright", stdout=subprocess.DEVNULL)
    sdl3_dyn = output("readelf", "-dW", sdl3_extract / "lib/libSDL3.so.0")
    assert "[libSDL3.so.0]" in sdl3_dyn and "(SONAME)" in sdl3_dyn, sdl3_dyn
    sdl3_syms = output("readelf", "--dyn-syms", "-W", sdl3_extract / "lib/libSDL3.so.0")
    for sym in ("SDL_Init", "SDL_CreateWindow", "SDL_GL_CreateContext", "SDL_Vulkan_LoadLibrary", "SDL_OpenAudioDevice", "SDL_OpenGamepad"):
        assert f" {sym}\n" in sdl3_syms or f" {sym}@" in sdl3_syms, f"libSDL3.so.0 lacks {sym}"
    assert (sdl3_extract / "share/doc/sdl3/copyright").stat().st_size > 0, "sdl3 copyright empty"

    shared = work / "shared-libs"
    run("unsquashfs", "-no-progress", "-d", shared, runtime,
        "lib/libOpenGL.so.*", "lib/libopenal.so*", "share/openal/*",
        "share/doc/libopengl0/copyright", "share/doc/libopenal*/copyright",
        "lib/libjpeg.so.*", "lib/libpng16.so.*", "lib/libfreetype.so.*",
        "share/doc/libjpeg*/copyright", "share/doc/libpng16*/copyright",
        "share/doc/libfreetype6/copyright", stdout=subprocess.DEVNULL)
    assert os.readlink(shared / "lib/libopenal.so") == "libopenal.so.1"
    for path in ("share/openal/hrtf/Default HRTF.mhr", "share/openal/presets/itu5.1.ambdec",
                 "share/doc/libopenal-data/copyright"):
        assert (shared / path).stat().st_size > 0, path
    for soname, package, symbol in (
        ("libOpenGL.so.0", "libopengl0", "glGetString"),
        ("libopenal.so.1", "libopenal1", "alcOpenDevice"),
        ("libjpeg.so.62", "libjpeg62-turbo", "jpeg_CreateDecompress@@LIBJPEG_6.2"),
        ("libjpeg.so.8", "libjpeg-turbo8", "jpeg_CreateDecompress@@LIBJPEG_8.0"),
        ("libpng16.so.16", "libpng16-16t64", "png_create_read_struct@@PNG16_0"),
        ("libfreetype.so.6", "libfreetype6", "FT_Init_FreeType"),
    ):
        library = shared / "lib" / soname
        dynamic = output("readelf", "-dW", library)
        assert any("(SONAME)" in line and f"[{soname}]" in line for line in dynamic.splitlines()), dynamic
        symbols = output("readelf", "--dyn-syms", "-W", library)
        assert any(line.endswith(" " + symbol) and " UND " not in line for line in symbols.splitlines()), (soname, symbol)
        assert (shared / "share/doc" / package / "copyright").stat().st_size > 0, package

    squashfs = work / "root.sqfs"
    extract(image, *parts["root"][1:], squashfs)
    root = work / "root"
    run("unsquashfs", "-no-progress", "-d", root, squashfs, stdout=subprocess.DEVNULL)
    # Debian with systemd as init; links are read, not followed, as they point into the card.
    assert os.readlink(root / "usr/sbin/init").endswith("/systemd"), "/sbin/init is systemd"
    systemd = root / "etc/systemd/system"
    common_wants = [
        "local-fs.target.wants/gizlet-var.service", "local-fs.target.wants/gizlet-data.service",
        "multi-user.target.wants/gizlet-session.service", "multi-user.target.wants/gizlet-boot-log.service",
        "multi-user.target.wants/gizlet-power.service",
        "multi-user.target.wants/gizlet-switches.service",
        "multi-user.target.wants/gizlet-services.service",
        "multi-user.target.wants/gizlet-shutdown-log.service",
        "multi-user.target.wants/gizlet-storage-migrate.service",
        "multi-user.target.wants/gizlet-inbox.service",
        "multi-user.target.wants/gizlet-zram.service",
        "multi-user.target.wants/pipewire.service",
        "sockets.target.wants/pipewire.socket",
        "sockets.target.wants/pipewire-manager.socket",
        "pipewire.service.wants/wireplumber.service",
        "sysinit.target.wants/gizlet-boot-guard.service",
        "sysinit.target.wants/gizlet-splash.service",
        "reboot.target.wants/gizlet-reboot-flag.service",
        "timers.target.wants/gizlet-late-log.timer",
    ]
    for wants in common_wants:
        assert (systemd / wants).is_symlink(), f"{wants} is enabled"
    shutdown_log_unit = (root / "usr/lib/systemd/system/gizlet-shutdown-log.service").read_text()
    for setting in ("RemainAfterExit=yes", "ExecStop=/usr/lib/gizlet/save-boot-log shutdown",
                    "dbus.socket", "dbus.service", "iwd.service", "ssh.service", "systemd-resolved.service"):
        assert setting in shutdown_log_unit, f"gizlet-shutdown-log.service lacks {setting}"
    # Early-boot battery guard / offline charging starts before gizlet-splash and all writable mounts.
    guard_unit = (root / "usr/lib/systemd/system/gizlet-boot-guard.service").read_text()
    for setting in ("DefaultDependencies=no", "Before=gizlet-splash.service gizlet-var.service gizlet-data.service",
                    "sysinit.target", "ConditionPathExists=!/run/gizlet-boot-guard.done",
                    "Type=oneshot", "RemainAfterExit=yes", "TimeoutStartSec=0",
                    "ExecStart=/usr/lib/gizlet/gizlet-splash --boot-guard", "WantedBy=sysinit.target"):
        assert setting in guard_unit, f"gizlet-boot-guard.service lacks {setting}"
    reboot_flag_unit = (root / "usr/lib/systemd/system/gizlet-reboot-flag.service").read_text()
    for setting in ("DefaultDependencies=no", "ExecStart=/usr/lib/gizlet/save-boot-log reboot-flag",
                    "WantedBy=reboot.target"):
        assert setting in reboot_flag_unit, f"gizlet-reboot-flag.service lacks {setting}"
    # The boot splash starts beside the early mounts and needs neither the data partition nor runtime 1.
    splash_unit = (root / "usr/lib/systemd/system/gizlet-splash.service").read_text()
    for setting in ("DefaultDependencies=no", "After=systemd-journald.socket gizlet-boot-guard.service",
                    "Before=gizlet-var.service gizlet-data.service",
                    "ConditionPathExists=!/run/gizlet-splash.done",
                    "Type=notify", "RemainAfterExit=yes",
                    "ExecStart=/usr/lib/gizlet/gizlet-splash", "WantedBy=sysinit.target"):
        assert setting in splash_unit, f"gizlet-splash.service lacks {setting}"
    zram_unit = (root / "usr/lib/systemd/system/gizlet-zram.service").read_text()
    for setting in (
        "After=gizlet-data.service",
        "Requires=gizlet-data.service",
        "Before=gizlet-session.service",
        "ConditionPathExists=/run/gizlet-data.ready",
        "ExecStart=/usr/lib/gizlet/gizlet-zram",
        "WantedBy=multi-user.target",
    ):
        assert setting in zram_unit, f"gizlet-zram.service lacks {setting}"
    assert (root / "usr/lib/gizlet/gizlet-zram").stat().st_mode & 0o111, "/usr/lib/gizlet/gizlet-zram is executable"
    # Wi-Fi and ssh are managed by gizlet-switches.service rather than enabled in the read-only rootfs.
    for wants in ("multi-user.target.wants/ssh.service", "multi-user.target.wants/iwd.service"):
        assert not (systemd / wants).is_symlink(), f"{wants} starts at boot"
    ssh_dropin = (root / "usr/lib/systemd/system/ssh.service.d/gizlet.conf").read_text()
    assert "Requires=gizlet-ssh.service" in ssh_dropin, "ssh.service uses gizlet-ssh"
    assert "Wants=gizlet-ssh-inhibit.service" in ssh_dropin, "ssh.service pulls in gizlet-ssh-inhibit"
    ssh_inhibit_unit = (root / "usr/lib/systemd/system/gizlet-ssh-inhibit.service").read_text()
    for setting in (
        "BindsTo=ssh.service",
        "PartOf=ssh.service",
        "After=ssh.service dbus.service systemd-logind.service",
        "ExecStart=/usr/bin/gizlet system ssh-inhibit",
    ):
        assert setting in ssh_inhibit_unit, f"gizlet-ssh-inhibit.service lacks {setting}"
    assert not (systemd / "multi-user.target.wants/gizlet-ssh-inhibit.service").is_symlink(), \
        "gizlet-ssh-inhibit starts only with ssh.service"
    sshd_conf = (root / "etc/ssh/sshd_config.d/gizlet.conf").read_text()
    for setting in ("ClientAliveInterval 30", "ClientAliveCountMax 3"):
        assert setting in sshd_conf, f"/etc/ssh/sshd_config.d/gizlet.conf lacks {setting}"
    assert (root / "usr/bin/systemd-inhibit").stat().st_mode & 0o111, "/usr/bin/systemd-inhibit is executable"
    data_unit = (root / "usr/lib/systemd/system/gizlet-data.service").read_text()
    assert "TimeoutStartSec=0" in data_unit, "gizlet-data disables start timeout for offline resize"
    assert "After=gizlet-var.service media.mount" in data_unit, "gizlet-data orders after media.mount"
    assert "Requires=gizlet-var.service media.mount" in data_unit, "gizlet-data requires media.mount"
    assert "ExecStartPost=-/usr/lib/gizlet/gizlet-switch apply-timezone" in data_unit, "gizlet-data applies timezone"
    assert "ExecStartPost=-/usr/lib/gizlet/gizlet-switch apply-brightness" in data_unit, "gizlet-data applies brightness"
    migrate_unit = (root / "usr/lib/systemd/system/gizlet-storage-migrate.service").read_text()
    for setting in (
        "After=gizlet-data.service",
        "Requires=gizlet-data.service",
        "Before=gizlet-session.service",
        "ConditionPathExists=/run/gizlet-migrate-v2.stage5",
        "TimeoutStartSec=0",
        "Type=oneshot",
        "ExecStart=/usr/bin/gizlet system storage finish-migrate-v2",
    ):
        assert setting in migrate_unit, f"gizlet-storage-migrate.service lacks {setting}"
    switch_script = (root / "usr/lib/gizlet/gizlet-switch").read_text()
    assert "apply-brightness)" in switch_script, "gizlet-switch supports apply-brightness"
    assert (root / "usr/lib/gizlet/gizlet-power").stat().st_mode & 0o111, "gizlet-power is executable"
    units = root / "usr/lib/systemd/system"
    session_unit = (units / "gizlet-session.service").read_text()
    for setting in ("ExecStart=/usr/lib/gizlet/boot-session", "OOMScoreAdjust=-500", "OOMPolicy=continue", "Restart=always"):
        assert setting in session_unit, f"gizlet-session.service lacks {setting}"
    power_unit = (units / "gizlet-power.service").read_text()
    for setting in ("ExecStart=/usr/lib/gizlet/gizlet-power", "OOMScoreAdjust=-500"):
        assert setting in power_unit, f"gizlet-power.service lacks {setting}"
    system_ui = (units / "gizlet-system-ui.service").read_text()
    for setting in ("ExecStart=/usr/lib/gizlet/launcher-release start --system-ui", "OOMScoreAdjust=-500",
                    "Restart=always", "Before=gizlet-session.service", "alsa-restore.service"):
        assert setting in system_ui, f"gizlet-system-ui.service lacks {setting}"
    assert (systemd / "multi-user.target.wants/gizlet-system-ui.service").is_symlink(), "the system UI starts at boot"
    assert not (units / "gizlet-volume-keys@.service").exists(), "the system UI handles the volume keys"
    rule = (root / "usr/lib/udev/rules.d/80-gizlet-volume-keys.rules").read_text()
    assert 'SYMLINK+="input/gizlet-volume-keys"' in rule, "volume keys rule lacks symlink"
    assert "SYSTEMD_WANTS" not in rule, "the volume keys start no unit of their own"
    assert not (root / "usr/lib/modprobe.d/gizlet-cast.conf").exists(), "legacy snd-aloop modprobe config must be removed"
    assert (root / "usr/lib/systemd/logind.conf.d/gizlet.conf").is_file(), "gizlet-power handles the power key"
    rate = (root / "usr/lib/tmpfiles.d/gizlet-cpufreq.conf").read_text()
    assert "w /sys/devices/system/cpu/cpufreq/schedutil/rate_limit_us - - - - 10000" in rate, "schedutil rate limit"
    # bluetoothd and gizlet-bt-remote start when a USB controller appears (udev pulls in bluetooth.target).
    # Audio routing and Bluetooth A2DP/LE Audio are owned by system-wide PipeWire + WirePlumber.
    assert (systemd / "bluetooth.target.wants/bluetooth.service").is_symlink(), "bluetooth.service is enabled"
    assert (systemd / "bluetooth.target.wants/gizlet-bt-remote.service").is_symlink(), "gizlet-bt-remote.service is enabled"
    assert not (systemd / "multi-user.target.wants/gizlet-bt-remote.service").is_symlink(), "gizlet-bt-remote starts on bluetooth.target"
    for removed in (
        "etc/systemd/system/bluetooth.target.wants/bluealsa.service",
        "etc/systemd/system/bluetooth.target.wants/bluealsa-aplay.service",
        "etc/systemd/system/multi-user.target.wants/bluealsa-aplay.service",
        "usr/lib/systemd/system/bluealsa.service.d/gizlet.conf",
        "usr/bin/bluealsa",
        "usr/bin/bluealsa-cli",
        "usr/share/dbus-1/system.d/bluealsa.conf",
        "usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_gizlet_boost.so",
    ):
        assert not os.path.lexists(root / removed), f"legacy audio file /{removed} must be removed"
    bt_main_conf = (root / "etc/bluetooth/main.conf").read_text()
    for setting in (
        "AutoEnable = true",
        "FastConnectable = true",
        "Privacy = device",
        "JustWorksRepairing = never",
        "MinConnectionInterval = 7",
        "MaxConnectionInterval = 9",
        "ConnectionLatency = 0",
    ):
        assert setting in bt_main_conf, f"/etc/bluetooth/main.conf lacks {setting}"
    bt_input_conf = (root / "etc/bluetooth/input.conf").read_text()
    for setting in ("UserspaceHID = true", "ClassicBondedOnly = true", "IdleTimeout = 0"):
        assert setting in bt_input_conf, f"/etc/bluetooth/input.conf lacks {setting}"
    assert "ClassicBondedOnly = false" not in bt_input_conf, "ClassicBondedOnly must stay true (CVE-2023-45866)"
    bt_remote_unit = (units / "gizlet-bt-remote.service").read_text()
    assert "ExecStart=/usr/bin/gizlet bt-remote serve" in bt_remote_unit, bt_remote_unit
    assert (systemd / "multi-user.target.wants/gizlet-inputd.service").is_symlink(), "gizlet-inputd.service is enabled"
    inputd_unit = (units / "gizlet-inputd.service").read_text()
    assert "ExecStart=/usr/lib/gizlet/launcher-release start --inputd" in inputd_unit, inputd_unit
    assert "OOMScoreAdjust=-500" in inputd_unit, inputd_unit
    # Static /etc/asound.conf routes all ALSA apps to PipeWire; no dynamic /run/gizlet-asound.conf symlink.
    asound_conf = root / "etc/asound.conf"
    assert asound_conf.is_file() and not asound_conf.is_symlink(), "/etc/asound.conf must be a static file"
    assert "type pipewire" in asound_conf.read_text(), "/etc/asound.conf must route default to pipewire"
    # Configured sun4i-codec boards (/proc/device-tree/gizlet-audio) bypass Debian's generic -20 dB
    # Line Out / Headphone attenuation in alsactl init while unconfigured boards fall through untouched.
    sun4i_init = (root / "usr/share/alsa/init/postinit/10-gizlet-sun4i.conf").read_text()
    for token in (
        'CARDINFO{driver}!="sun4i-codec"',
        'ACCESS!="/proc/device-tree/gizlet-audio"',
        'CTL{name}="Line Out Playback Volume"',
        'CTL{name}="Headphone Playback Volume"',
        'RESULT="true"',
    ):
        assert token in sun4i_init, f"10-gizlet-sun4i.conf lacks {token}"
    pw_socket = (units / "pipewire.socket").read_text()
    for setting in ("ListenStream=/run/pipewire/pipewire-0", "SocketUser=_pipewire", "SocketGroup=audio", "SocketMode=0660"):
        assert setting in pw_socket, f"pipewire.socket lacks {setting}"
    pw_mgr_socket = (units / "pipewire-manager.socket").read_text()
    for setting in ("ListenStream=/run/pipewire/pipewire-0-manager", "SocketUser=_pipewire", "SocketMode=0600"):
        assert setting in pw_mgr_socket, f"pipewire-manager.socket lacks {setting}"
    pw_service = (units / "pipewire.service").read_text()
    for setting in ("User=_pipewire", "Group=_pipewire", "ExecStart=/usr/bin/pipewire"):
        assert setting in pw_service, f"pipewire.service lacks {setting}"
    assert "RuntimeDirectory=" not in pw_service, "pipewire.service must not use RuntimeDirectory (clobbers socket groups)"
    pw_tmpfiles = (root / "usr/lib/tmpfiles.d/gizlet-pipewire.conf").read_text()
    assert "d /run/pipewire 0755 _pipewire _pipewire -" in pw_tmpfiles, pw_tmpfiles
    wp_service = (units / "wireplumber.service").read_text()
    for setting in ("User=_pipewire", "Group=_pipewire", "ExecStart=/usr/bin/wireplumber -p main-systemwide",
                    "PIPEWIRE_REMOTE=/run/pipewire/pipewire-0-manager", "XDG_STATE_HOME=/var/lib/wireplumber"):
        assert setting in wp_service, f"wireplumber.service lacks {setting}"
    for conf in (
        "etc/pipewire/pipewire.conf.d/10-gizlet-system.conf",
        "etc/pipewire/pipewire.conf.d/20-gizlet-boost.conf",
        "etc/pipewire/client.conf.d/10-gizlet.conf",
        "etc/wireplumber/wireplumber.conf.d/10-gizlet-system.conf",
        "etc/wireplumber/wireplumber.conf.d/20-gizlet-bluez.conf",
        "etc/wireplumber/wireplumber.conf.d/30-gizlet-priority.conf",
        "etc/dbus-1/system.d/gizlet-pipewire-bluetooth.conf",
    ):
        assert (root / conf).is_file() and (root / conf).stat().st_size > 0, f"missing /{conf}"
    pw_sys = (root / "etc/pipewire/pipewire.conf.d/10-gizlet-system.conf").read_text()
    for setting in (
        "default.clock.allowed-rates = [ 48000 ]",
        "default.clock.quantum       = 1024",
        "default.clock.min-quantum   = 512",
        "default.clock.max-quantum   = 2048",
    ):
        assert setting in pw_sys, f"10-gizlet-system.conf lacks {setting}"
    pw_boost = (root / "etc/pipewire/pipewire.conf.d/20-gizlet-boost.conf").read_text()
    for setting in ('"gain_db" = 0.0', '"hpf_hz"  = 0.0'):
        assert setting in pw_boost, f"20-gizlet-boost.conf lacks {setting}"
    wp_bluez = (root / "etc/wireplumber/wireplumber.conf.d/20-gizlet-bluez.conf").read_text()
    for setting in (
        "a2dp_source",
        "bap_source",
        "bluez5.telephony-dbus-service = false",
        'bluez5.hfphsp-backend         = "none"',
        "session.suspend-timeout-seconds = 15",
    ):
        assert setting in wp_bluez, f"20-gizlet-bluez.conf lacks {setting}"
    assert "bluez5.enable-hw-volume = true" not in wp_bluez, (
        "20-gizlet-bluez.conf must not override bluez-hardware.conf quirks with forced hw-volume"
    )
    wp_prio = (root / "etc/wireplumber/wireplumber.conf.d/30-gizlet-priority.conf").read_text()
    for setting in (
        "api.alsa.headroom               = 512",
        "api.alsa.period-size            = 1024",
        "api.alsa.period-num             = 4",
        "session.suspend-timeout-seconds = 15",
    ):
        assert setting in wp_prio, f"30-gizlet-priority.conf lacks {setting}"
    # Rootfs ships the matched forky PipeWire client overlay for retained pre-PipeWire
    # Runtime 1 images preserved across `flash.sh --update`.
    pw_compat = root / "usr/lib/gizlet/runtime-1-pw"
    assert os.access(pw_compat / "bin/gizlet-run", os.X_OK), "runtime-1-pw lacks executable bin/gizlet-run"
    for rel in (
        "lib/libpipewire-0.3.so.0",
        "lib/alsa-lib/libasound_module_pcm_pipewire.so",
        "lib/alsa-lib/libasound_module_ctl_pipewire.so",
        "lib/pipewire-0.3/libpipewire-module-protocol-native.so",
        "lib/pipewire-0.3/libpipewire-module-client-node.so",
        "lib/spa-0.2/support/libspa-support.so",
        "share/pipewire/client.conf",
        "share/pipewire/client.conf.d/10-gizlet.conf",
        "share/alsa/alsa.conf.d/50-pipewire.conf",
    ):
        assert (pw_compat / rel).exists(), f"runtime-1-pw lacks {rel}"
    for tool in ("usr/libexec/bluetooth/bluetoothd", "usr/bin/bluetoothctl", "usr/bin/btmgmt",
                 "usr/bin/pipewire", "usr/bin/wireplumber", "usr/bin/wpctl", "usr/bin/pw-dump"):
        assert (root / tool).exists(), f"/{tool}"
    boost_ladspa = root / "usr/lib/ladspa/libgizlet_boost_ladspa.so"
    assert boost_ladspa.is_file() and boost_ladspa.stat().st_size > 0, "base rootfs lacks gizlet_boost LADSPA plugin"
    assert "AArch64" in output("readelf", "-h", boost_ladspa), "gizlet_boost LADSPA plugin is AArch64"
    assert " ladspa_descriptor" in output("readelf", "--dyn-syms", "-W", boost_ladspa), "gizlet_boost lacks ladspa_descriptor"
    esp_conf = (root / "usr/lib/modprobe.d/esp-hosted.conf").read_text()
    assert "options esp32_usb radio_service=bt" in esp_conf, esp_conf
    aic_conf = (root / "usr/lib/modprobe.d/aic8800dc.conf").read_text()
    assert "options aic_load_fw aic_fw_path=/lib/firmware/aic8800" in aic_conf, aic_conf
    assert "options aic8800_fdrv ps_on=0 use_2040=0" in aic_conf, aic_conf
    rtw88_conf = (root / "usr/lib/modprobe.d/gizlet-rtw88.conf").read_text()
    assert "options rtw88_core disable_lps_deep=y" in rtw88_conf, rtw88_conf
    assert not (root / "etc/modprobe.d/gizlet-rtw88.conf").exists(), \
        "legacy /etc/modprobe.d/gizlet-rtw88.conf must be removed so it cannot shadow /usr/lib/modprobe.d/gizlet-rtw88.conf"
    castd_unit = (units / "gizlet-castd.service").read_text()
    assert "ExecStart=/usr/lib/gizlet/launcher-release start --castd" in castd_unit, castd_unit
    assert "Nice=10" in castd_unit, castd_unit
    assert not (systemd / "multi-user.target.wants/gizlet-castd.service").is_symlink(), "gizlet-castd starts on demand"
    lan_unit = (units / "gizlet-lan.service").read_text()
    # gizlet-lan 0.2 serve has no web page, so no --no-dashboard: the line ends at the socket.
    assert "ExecStart=/usr/lib/gizlet/gizlet-lan serve --socket /run/gizlet/lan.sock\n" in lan_unit, lan_unit
    assert "ExecStopPost=-/bin/rm -f /run/gizlet/lan.sock\n" in lan_unit, lan_unit
    assert "RuntimeDirectoryPreserve=yes" in lan_unit, lan_unit
    assert not (systemd / "multi-user.target.wants/gizlet-lan.service").is_symlink(), "gizlet-lan starts on demand"
    assert "lan) echo gizlet-lan.service" in switch_script, "gizlet-switch maps lan to gizlet-lan.service"
    assert "/var/lib/gizlet/device/settings/lan-gateway.json" in switch_script, "gizlet-switch auto-starts gizlet-lan when configured"
    # iwd no longer owns USB hardware routing on shared-bus boards (gizlet-usb-mode does).
    for route_conf in ("usr/lib/systemd/system/iwd.service.d/r36max2-route.conf",
                       "usr/lib/systemd/system/iwd.service.d/r36v30-route.conf"):
        assert not (root / route_conf).exists(), f"{route_conf} must be removed"
    # ZeroCD / driver-disk USB Wi-Fi adapters (such as Realtek 0bda:1a2b) switch automatically via udev.
    for tool in ("usr/sbin/usb_modeswitch", "usr/sbin/usb_modeswitch_dispatcher", "usr/lib/udev/usb_modeswitch"):
        assert (root / tool).stat().st_mode & 0o111, f"/{tool} is executable"
    assert (root / "usr/lib/systemd/system/usb_modeswitch@.service").is_file(), "usb_modeswitch@.service missing"
    modeswitch_rules = (root / "usr/lib/udev/rules.d/40-usb_modeswitch.rules").read_text()
    assert 'ATTR{idVendor}=="0bda", ATTR{idProduct}=="1a2b"' in modeswitch_rules, "40-usb_modeswitch.rules lacks 0bda:1a2b"
    realtek_modeswitch = (root / "usr/share/usb_modeswitch/0bda:1a2b").read_text()
    for setting in ("TargetVendor=0x0bda", "b711", "StandardEject=1"):
        assert setting in realtek_modeswitch, f"/usr/share/usb_modeswitch/0bda:1a2b lacks {setting}"
    for unit in ("getty@.service", "serial-getty@.service", "systemd-firstboot.service",
                 "e2scrub_all.timer", "e2scrub_reap.service",
                 "systemd-journal-catalog-update.service", "systemd-update-done.service"):
        assert os.readlink(systemd / unit) == "/dev/null", f"{unit} is masked"
    # systemd-resolved starts with iwd, not beside the data mount at boot.
    for link in ("sysinit.target.wants/systemd-resolved.service", "dbus-org.freedesktop.resolve1.service"):
        assert not os.path.lexists(systemd / link), f"systemd-resolved is enabled ({link})"
    iwd_dropin = (root / "usr/lib/systemd/system/iwd.service.d/gizlet.conf").read_text()
    assert "Wants=systemd-resolved.service" in iwd_dropin, "iwd.service starts systemd-resolved"
    assert "TimeoutStopSec=15" in iwd_dropin, "iwd.service caps stop wait"
    iwd_main = (root / "etc/iwd/main.conf").read_text()
    for setting in ("EnableNetworkConfiguration=true", "UseDefaultInterface=true", "InitialTimeout=5"):
        assert setting in iwd_main, f"/etc/iwd/main.conf lacks {setting}"
    wlan_link = (root / "usr/lib/systemd/network/70-gizlet-wlan.link").read_text()
    for setting in ("Type=wlan", "NamePolicy=keep kernel"):
        assert setting in wlan_link, f"70-gizlet-wlan.link lacks {setting}"
    gadget_link = (root / "usr/lib/systemd/network/69-gizlet-usb-gadget.link").read_text()
    assert "Type=gadget" in gadget_link and "Name=usb0" in gadget_link, "69-gizlet-usb-gadget.link pins usb0"
    gadget_net = (root / "usr/lib/systemd/network/19-gizlet-usb-gadget.network").read_text()
    for setting in ("Type=gadget", "DHCP=ipv4", "LinkLocalAddressing=yes", "MulticastDNS=yes", "Address=fe80::2/64"):
        assert setting in gadget_net, f"19-gizlet-usb-gadget.network lacks {setting}"
    wired_net = (root / "usr/lib/systemd/network/20-gizlet-wired.network").read_text()
    for setting in ("Driver=!virtio_net", "DHCP=yes", "LinkLocalAddressing=yes", "MulticastDNS=yes"):
        assert setting in wired_net, f"20-gizlet-wired.network lacks {setting}"
    assert (systemd / "multi-user.target.wants/systemd-networkd.service").is_symlink(), "systemd-networkd is enabled"
    assert os.readlink(systemd / "systemd-networkd-wait-online.service") == "/dev/null", "networkd-wait-online is masked"
    assert (systemd / "multi-user.target.wants/gizlet-usb-mode.service").is_symlink(), "gizlet-usb-mode is enabled"
    assert not (systemd / "multi-user.target.wants/gizlet-usb-boot-guard.service").exists(), "gizlet-usb-boot-guard must be removed"
    assert not (units / "gizlet-usb-boot-guard.service").exists(), "gizlet-usb-boot-guard.service must be removed"
    assert not (root / "usr/lib/gizlet/gizlet-usb-device").exists(), "legacy gizlet-usb-device must be removed"
    usb_mode_unit = (units / "gizlet-usb-mode.service").read_text()
    for line in (
        "After=gizlet-data.service systemd-udev-trigger.service",
        "Requires=gizlet-data.service",
        "Before=gizlet-switches.service",
        "ExecStart=/usr/lib/gizlet/gizlet-usb-mode boot",
    ):
        assert line in usb_mode_unit, f"gizlet-usb-mode.service lacks {line}"
    assert not (systemd / "multi-user.target.wants/gizlet-usb-relay.service").is_symlink(), "gizlet-usb-relay starts on demand"
    usb_relay_unit = (units / "gizlet-usb-relay.service").read_text()
    assert "ExecStart=/usr/bin/gizlet usb-relay serve" in usb_relay_unit, usb_relay_unit
    assert "TimeoutStopSec=" in usb_relay_unit, usb_relay_unit
    usb_mode_script = (root / "usr/lib/gizlet/gizlet-usb-mode").read_text()
    assert "printf '\\n' > \"$GADGET/UDC\"" in usb_mode_script, "teardown_gadget must write non-empty unbind to UDC"
    assert "route-device" in usb_mode_script and "set_route_mode()" in usb_mode_script, \
        "gizlet-usb-mode must drive board USB route drivers through the generic DT route-device contract"
    assert "port_uses_v30" not in usb_mode_script and "port_uses_max2" not in usb_mode_script, \
        "gizlet-usb-mode core logic must stay board-agnostic without v30/max2 branches"
    usb_mode_code = "\n".join(
        line for line in usb_mode_script.splitlines() if not line.lstrip().startswith("#")
    )
    assert "iwd" not in usb_mode_code, "gizlet-usb-mode must not start or stop iwd"
    assert (root / "usr/lib/gizlet/gizlet-usb-mode").stat().st_mode & 0o111, "gizlet-usb-mode is executable"
    check_usb_mode_script(root / "usr/lib/gizlet/gizlet-usb-mode")
    usb_storage_test.check(root)
    usb_status = json.loads(output("sh", str(root / "usr/lib/gizlet/gizlet-usb-mode"), "status"))
    assert isinstance(usb_status.get("ports"), list), usb_status
    wired_rule = (root / "usr/lib/udev/rules.d/90-gizlet-wired-resolved.rules").read_text()
    assert "systemd-resolved.service" in wired_rule, "udev starts systemd-resolved for USB wired/gadget interfaces"
    # It answers for the hostname by mDNS, which gizlet-hostname.service sets at
    # boot and when udev adds a network adapter.
    assert "MulticastDNS=yes" in (root / "usr/lib/systemd/resolved.conf.d/gizlet.conf").read_text(), "mDNS is on"
    assert (systemd / "multi-user.target.wants/gizlet-hostname.service").is_symlink(), "gizlet-hostname.service is enabled"
    assert "gizlet-hostname.service" in (root / "usr/lib/udev/rules.d/90-gizlet-hostname.rules").read_text(), \
        "udev sets the hostname for a new network adapter"
    # Network time sets the clock; the time zone is linked under /run at boot (gizlet-switch).
    assert (systemd / "sysinit.target.wants/systemd-timesyncd.service").is_symlink(), "systemd-timesyncd is enabled"
    assert "NTP=time.apple.com " in (root / "usr/lib/systemd/timesyncd.conf.d/gizlet.conf").read_text(), \
        "systemd-timesyncd asks Apple's time servers"
    timesync_dropin = (root / "usr/lib/systemd/system/systemd-timesyncd.service.d/gizlet.conf").read_text()
    assert "After=gizlet-data.service" in timesync_dropin, "systemd-timesyncd waits for /var/lib/gizlet"
    assert "ConditionPathExists=!/var/lib/gizlet/device/settings/time-manual" in timesync_dropin, \
        "systemd-timesyncd is skipped before boot sync when manual clock mode is persisted"
    shutdown_unit = (root / "usr/lib/systemd/system/gizlet-shutdown-log.service").read_text()
    assert "ExecStop=-/usr/bin/gizlet service save-clock" in shutdown_unit, \
        "shutdown persists manual clock time across all clean reboots and power-offs"
    assert os.readlink(root / "etc/localtime") == "/run/gizlet-localtime", "/etc/localtime points into /run"
    for zone in ("Etc/UTC", "Asia/Shanghai", "America/New_York"):
        assert (root / "usr/share/zoneinfo" / zone).read_bytes()[:4] == b"TZif", f"zone {zone}"
    # Each card creates its own identity at boot.
    assert not list((root / "etc/ssh").glob("ssh_host_*")), "the image carries ssh host keys"
    assert (root / "etc/machine-id").read_text() == "", "the image carries a machine ID"
    for script in ("boot-session", "gizlet-boot-device", "gizlet-lan", "gizlet-mount-data", "gizlet-mount-disk", "gizlet-runtime", "gizlet-ssh", "gizlet-setup", "gizlet-switch",
                   "gizlet-var", "save-boot-log", "gizlet-booter", "gizlet-splash", "launcher-release", "launcher/start",
                   "launcher/bin/gizlet-launcher", "launcher/bin/cli"):
        assert (root / "usr/lib/gizlet" / script).stat().st_mode & 0o111, f"/usr/lib/gizlet/{script} is executable"
    assert (root / "usr/bin/systemd-mount").stat().st_mode & 0o111, "/usr/bin/systemd-mount is executable"
    assert (root / "usr/bin/systemd-escape").stat().st_mode & 0o111, "/usr/bin/systemd-escape is executable"
    assert (root / "usr/bin/grep").is_file(), "/usr/bin/grep"
    assert (root / "usr/lib/systemd/system/media.mount").is_file(), "/usr/lib/systemd/system/media.mount"
    disk_dispatch = (root / "usr/lib/udev/rules.d/91-gizlet-disks.rules").read_text()
    for token in (
        'ENV{GIZLET_DISK_ROLE}=="tf2"',
        'ENV{GIZLET_DISK_ROLE}=="emmc"',
        'ENV{ID_FS_TYPE}=="vfat|exfat|ext2|ext3|ext4|ntfs"',
        'ENV{SYSTEMD_WANTS}+="gizlet-disk@%k.service"',
    ):
        assert token in disk_dispatch, f"91-gizlet-disks.rules lacks {token}"
    disk_unit = (root / "usr/lib/systemd/system/gizlet-disk@.service").read_text()
    for setting in (
        "BindsTo=dev-%i.device",
        "Requires=media.mount",
        "After=dev-%i.device media.mount gizlet-data.service",
        "ExecStart=/usr/lib/gizlet/gizlet-mount-disk %I "
        "/var/lib/gizlet/device/settings/disks.conf "
        "/var/lib/gizlet/device/settings/r36-disks.conf "
        "/var/lib/gizlet/device/settings/r36s-disks.conf "
        "/var/lib/gizlet/device/settings/rk3566-disks.conf "
        "/var/lib/gizlet/device/settings/sunxi-disks.conf",
    ):
        assert setting in disk_unit, f"gizlet-disk@.service lacks {setting}"
    for legacy_prefix in ("r36", "rk3566", "sunxi"):
        assert not os.path.lexists(root / f"usr/lib/gizlet/{legacy_prefix}-mount-disk"), f"legacy {legacy_prefix}-mount-disk must be removed"
        assert not os.path.lexists(root / f"usr/lib/systemd/system/{legacy_prefix}-disk@.service"), f"legacy {legacy_prefix}-disk@.service must be removed"
    assert os.readlink(root / "usr/bin/gizlet") == "/usr/lib/gizlet/launcher-release"
    # The Launcher offers the system update channel only on a card whose boot scripts follow it.
    assert (root / "usr/lib/gizlet/features/system-channel").is_file(), "boot scripts follow the system update channel"
    assert (root / "usr/lib/gizlet/features/os-ota-ab").is_file(), "rootfs declares A/B OS OTA support"
    os_base_id = (root / "usr/lib/gizlet/os-base-id").read_text("ascii").strip()
    assert re.fullmatch(r"b1-[0-9a-f]{8}", os_base_id), f"unexpected os-base-id: {os_base_id!r}"
    apps_readme = root / "usr/lib/gizlet/apps-README.md"
    assert apps_readme.is_file(), "rootfs ships apps-README.md"
    assert 0 < apps_readme.stat().st_size < 4096, "apps-README.md fits in one 4 KiB exFAT cluster"
    assert "GIZLETDATA/apps/" in apps_readme.read_text(), "apps-README.md names GIZLETDATA/apps/"
    launcher_readme = root / "usr/lib/gizlet/launcher-audio-readme.md"
    assert launcher_readme.is_file(), "rootfs ships launcher-audio-readme.md"
    assert 0 < launcher_readme.stat().st_size < 4096, "launcher-audio-readme.md fits in one 4 KiB exFAT cluster"
    assert "GIZLETDATA/shared/launcher/" in launcher_readme.read_text(), "launcher-audio-readme.md names shared/launcher"
    check_release_rules(root)
    check_ota_boot_commit_failure(root)
    check_launcher_release_download(root)
    check_boot_session_recovery(root)
    check_save_boot_log_audio_selection(root)
    # restore runs under the Launcher release lock (fd 9 of `launcher-release select`); the
    # runtime warmers it leaves in the background must not keep it.
    warmers = [line for line in (root / "usr/lib/gizlet/gizlet-ota-boot").read_text().splitlines()
               if line.strip().startswith("( cat ") and line.rstrip().endswith("&")]
    assert warmers and all("9>&-" in line for line in warmers), warmers
    # Bun is no longer shipped in production rootfs; JS/TS apps use gizlet/runtime-bunjs.
    for removed in ("usr/bin/bun", "usr/share/licenses/bun/LICENSE.md", "usr/share/licenses/bun"):
        assert not os.path.lexists(root / removed), f"/{removed} must not be in production rootfs"
    # Apps run as their own users: in the home group, which owns every profile's home/, and in
    # the groups udev's default rules give the controls, display, GPU and sound.
    passwd = {line.split(":")[0]: line.split(":") for line in (root / "etc/passwd").read_text().splitlines() if line}
    groups = {line.split(":")[0]: line.split(":") for line in (root / "etc/group").read_text().splitlines() if line}
    assert passwd["gizlet-home"][2:4] == ["1000", "1000"] and passwd["gizlet-home"][5] == "/home", passwd.get("gizlet-home")
    assert passwd["gizlet-home"][6] == "/usr/sbin/nologin", "the home user cannot log in"
    assert groups["gizlet-home"][2] == "1000", groups.get("gizlet-home")
    assert passwd["_pipewire"][2:4] == ["988", "988"] and passwd["_pipewire"][5] == "/run/pipewire", passwd.get("_pipewire")
    assert passwd["_pipewire"][6] == "/usr/sbin/nologin", "the pipewire user cannot log in"
    assert groups["_pipewire"][2] == "988", groups.get("_pipewire")
    shadow = (root / "etc/shadow").read_text()
    assert "\ngizlet-home:!*:" in "\n" + shadow, "the home user has no password"
    assert "\n_pipewire:!*:" in "\n" + shadow, "the pipewire user has no password"
    for group in ("input", "video", "render", "audio"):
        assert group in groups and groups[group][2].isdigit(), f"/etc/group has no {group} group"
    led_rule = (root / "usr/lib/udev/rules.d/90-gizlet-gamepad-leds.rules").read_text()
    for setting in ('SUBSYSTEM=="leds"', 'KERNEL=="*:gamepad|*:gamepad-*"', "/usr/bin/chgrp input", "/usr/bin/chmod 0664"):
        assert setting in led_rule, f"90-gizlet-gamepad-leds.rules lacks {setting}"
    rule_lines = [line for line in led_rule.splitlines() if line.strip() and not line.lstrip().startswith("#")]
    assert rule_lines and all('KERNEL=="*:gamepad|*:gamepad-*"' in line and "status" not in line and "charging" not in line for line in rule_lines), \
        f"gamepad LED rule must scope writes strictly to *:gamepad or *:gamepad-*: {rule_lines}"
    for tool in ("usr/bin/chgrp", "usr/bin/chmod"):
        assert (root / tool).stat().st_mode & 0o111, f"/{tool} is executable"
    # /usr/bin/gizlet takes none of root's locks or files for a caller without root.
    release = (root / "usr/lib/gizlet/launcher-release").read_text()
    assert '[ "${0##*/}" = gizlet ] && [ -z "$root" ]' in release, "launcher-release hands callers without root to the CLI"
    assert '[ "${2-}" = ssh-inhibit ]' in release, "launcher-release forwards gizlet system ssh-inhibit"
    # After boot the kernel keeps its messages off the LCD's console, which shows between apps.
    assert "kernel.printk = 3 " in (root / "usr/lib/sysctl.d/gizlet.conf").read_text(), "quiet console sysctl"
    assert (root / "usr/lib/systemd/system/systemd-sysctl.service").exists(), "systemd-sysctl applies sysctl.d"
    # First boot initializes 4-partition storage (p3 ext4 + p4 exFAT) and packs native apps as SquashFS.
    for tool in ("usr/sbin/sfdisk", "usr/bin/partx", "usr/sbin/resize2fs",
                 "usr/sbin/mkfs.exfat", "usr/sbin/fsck.exfat", "usr/bin/mksquashfs"):
        assert (root / tool).exists(), f"/{tool}"
    assert os.readlink(root / "data") == "/var/lib/gizlet", "/data symlinks to /var/lib/gizlet"
    for directory in ("var/lib/gizlet", "home"):
        assert (root / directory).is_dir(), f"/{directory}"
    for removed in ("media/tf2", "usr/lib/gizlet/gizlet-tf2", "usr/lib/udev/rules.d/90-gizlet-tf2.rules",
                    "usr/lib/systemd/system/gizlet-tf2@.service"):
        assert not (root / removed).exists(), f"unexpected legacy automounter: /{removed}"
    for installed, source in zip(config["disk_rules"], sys.argv[7:], strict=True):
        installed_path = root / installed
        assert installed_path.read_bytes() == Path(source).read_bytes(), installed
        rule_text = installed_path.read_text()
        assert 'ENV{GIZLET_DISK_ROLE}=' in rule_text, f"{installed} must assign GIZLET_DISK_ROLE"
        assert "ID_FS_TYPE" not in rule_text, f"{installed} must not duplicate filesystem policy (owned by 91-gizlet-disks.rules)"
        assert "SYSTEMD_WANTS" not in rule_text, f"{installed} must not duplicate service dispatch (owned by 91-gizlet-disks.rules)"
    loader, = (root / "usr/lib/modules").glob("*/extra/aic_load_fw.ko")
    release = loader.parent.parent.name
    rootfs = Rootfs(root, release)
    soc.check(rootfs)
    for module in ("kernel/drivers/block/zram/zram.ko", "kernel/mm/zsmalloc.ko"):
        assert (root / "usr/lib/modules" / release / module).is_file(), module
    alias = "usb:vA69Cp88DCd0000dc00dsc00dp00icFFiscFFipFFin00"
    resolved = output("modprobe", "-d", root, "-S", release, "--show-depends", alias)
    assert resolved.index("aic_load_fw.ko") < resolved.index("aic8800_fdrv.ko")
    aic_fdrv = root / "usr/lib/modules" / release / "extra/aic8800_fdrv.ko"
    aic_syms = output("readelf", "-sW", aic_fdrv)
    for sym in ("rwnx_he_cap_default", "aicwf_cca_fix_resume_8800dc", "usb_poison_urb", "usb_unpoison_urb"):
        assert f" {sym}\n" in aic_syms or f" {sym}@" in aic_syms, \
            f"aic8800_fdrv.ko lacks expected patched symbol {sym}"
    extra_modules = sorted((root / "usr/lib/modules" / release / "extra").glob("*.ko"))
    assert extra_modules, "no out-of-tree kernel modules installed"
    leaked_paths = [m.name for m in extra_modules if b"/tmp/" in m.read_bytes()]
    assert not leaked_paths, f"out-of-tree modules embed build paths: {leaked_paths}"
    firmware = root / "usr/lib/firmware/aic8800"
    assert (firmware / "fmacfw_patch_8800dc_u02.bin").resolve() == (firmware / "aic8800DC/fmacfw_patch_8800dc_u02.bin")
    assert (firmware / "fmacfw_patch_8800dc_u02.bin").stat().st_size > 0
    # In-tree USB storage, Wi-Fi, Ethernet and Bluetooth modules resolve cleanly.
    expected_modules = (
        # USB bulk-only and UAS transport, SCSI direct-access disks, NTFS3 on mount.
        ("usb:v1234p5678d0000dc00dsc00dp00ic08isc06ip50in00", "usb-storage.ko"),
        ("usb:v1234p5678d0000dc00dsc00dp00ic08isc06ip62in00", "uas.ko"),
        ("scsi:t-0x00", "scsi_mod.ko"),
        ("scsi:t-0x00", "sd_mod.ko"),
        ("fs-ntfs3", "ntfs3.ko"),
        ("usb:v0BDAp0179d0000dc00dsc00dp00icFFiscFFipFFin00", "rtl8xxxu.ko"),
        ("usb:v0BDApB711d0000dc00dsc00dp00icFFiscFFipFFin00", "rtl8xxxu.ko"),
        ("usb:v0BDApB720d0000dc00dsc00dp00icFFiscFFipFFin00", "rtl8xxxu.ko"),
        ("usb:v0BDApD723d0000dc00dsc00dp00icFFiscFFipFFin00", "rtw88_8723du.ko"),
        ("sdio:c07v024CdD723", "rtw88_8723ds.ko"),
        ("sdio:c07v024CdB703", "rtw88_8723cs.ko"),
        ("sdio:c07v024CdB723", "r8723bs.ko"),
        ("usb:v0BDApC811d0000dc00dsc00dp00icFFiscFFipFFin00", "rtw88_8821cu.ko"),
        ("usb:v0BDApB851d0000dc00dsc00dp00icFFiscFFipFFin00", "rtw89_8851bu.ko"),
        ("usb:v148Fp7601d0000dc00dsc00dp00ic00isc00ip00in00", "mt7601u.ko"),
        ("usb:v0E8Dp7612d0000dc00dsc00dp00ic00isc00ip00in00", "mt76x2u.ko"),
        ("usb:v0E8Dp7961d0000dc00dsc00dp00icFFiscFFipFFin00", "mt7921u.ko"),
        ("usb:v148Fp5370d0000dc00dsc00dp00ic00isc00ip00in00", "rt2800usb.ko"),
        ("usb:v0CF3p9271d0000dc00dsc00dp00ic00isc00ip00in00", "ath9k_htc.ko"),
        ("usb:v0BDAp8153d0000dc00dsc00dp00ic00isc00ip00in00", "r8152.ko"),
        ("usb:v303Ap40E0d0000dcE0dsc01dp01icE0isc01ip01in00", "btusb.ko"),
        ("usb:v303Ap4002d0000dc00dsc00dp00icFFisc00ip00in00", "esp32_usb.ko"),
    )
    for modalias, module_name in expected_modules:
        deps = output("modprobe", "-d", root, "-S", release, "--show-depends", modalias)
        assert f"/{module_name}" in deps, f"{modalias} did not resolve to {module_name}: {deps}"
    rtw88_usb_plan = rootfs.modprobe("usb:v0BDApC811d0000dc00dsc00dp00icFFiscFFipFFin00", "-C", root / "usr/lib/modprobe.d")
    assert "/rtw88_8821cu.ko" in rtw88_usb_plan and "disable_lps_deep=y" in rtw88_usb_plan, \
        f"rtw88_8821cu must load rtw88_core with disable_lps_deep=y: {rtw88_usb_plan}"
    # Every declared firmware file of in-tree wireless and r8152 modules is installed and non-empty
    # (ignoring PCIe-only mt7610e.bin shared with mt76x0u and non-existent legacy rtl8723bu_bt.bin).
    fw_root = (root / "usr/lib/firmware").resolve()
    ignored_firmware = {"mediatek/mt7610e.bin", "rtlwifi/rtl8723bu_bt.bin"}
    checked_modules = list((root / "usr/lib/modules" / release / "kernel/drivers/net/wireless").rglob("*.ko"))
    checked_modules.append(root / "usr/lib/modules" / release / "kernel/drivers/net/usb/r8152.ko")
    assert checked_modules, "no in-tree wireless modules installed"
    for module in checked_modules:
        declared = output("modinfo", "-F", "firmware", module).splitlines()
        for fw_rel in declared:
            if not fw_rel or fw_rel in ignored_firmware:
                continue
            fw_path = fw_root / fw_rel
            resolved_fw = fw_path.resolve()
            assert resolved_fw.is_relative_to(fw_root), f"{module.name} firmware escapes /usr/lib/firmware: {fw_rel}"
            assert resolved_fw.is_file() and resolved_fw.stat().st_size > 0, f"{module.name} missing firmware {fw_rel}"
    # Staging r8723bs has no MODULE_FIRMWARE macro, and Bluetooth firmware is selected dynamically.
    rootfs.has_firmware(
        "rtlwifi/rtl8723bs_nic.bin",
        "rtl_bt/rtl8723b_fw.bin",
        "rtl_bt/rtl8723b_config.bin",
        "rtl_bt/rtl8723d_fw.bin",
        "rtl_bt/rtl8723d_config.bin",
        "rtl_bt/rtl8761bu_fw.bin",
        "rtl_bt/rtl8761bu_config.bin",
        "rtl_bt/rtl8821c_fw.bin",
        "rtl_bt/rtl8821c_config.bin",
        "rtl_bt/rtl8821cs_fw.bin",
        "rtl_bt/rtl8821cs_config.bin",
        "rtl_bt/rtl8852bu_fw.bin",
        "rtl_bt/rtl8852bu_config.bin",
        "mediatek/BT_RAM_CODE_MT7961_1_2_hdr.bin",
    )
    for tool in ("usr/sbin/blkid", "usr/bin/findmnt", "usr/bin/mountpoint", "usr/bin/bash", "usr/bin/flock"):
        assert (root / tool).exists(), f"/{tool}"
    for notice in config["licenses"]:
        assert (root / "usr/share/licenses" / notice).stat().st_size > 0, f"license notice {notice}"
    for package in ("libc6", "systemd", "openssh-server", "iwd", "bluez", "pipewire", "wireplumber",
                    "exfatprogs", "squashfs-tools",
                    "libspa-0.2-bluetooth", "usb-modeswitch", "usb-modeswitch-data", "libjim0.83"):
        assert (root / "usr/share/doc" / package / "copyright").stat().st_size > 0, f"{package} copyright notice"
    assert (root / "usr/lib/gizlet/gizlet-booter").read_bytes() == booter.read_bytes(), "installed Booter differs from the build"
    for executable in ("usr/lib/gizlet/gizlet-booter", "usr/lib/gizlet/gizlet-splash", "usr/lib/gizlet/gizlet-lan", "usr/lib/gizlet/launcher/bin/gizlet-launcher",
                       "usr/lib/gizlet/launcher/bin/cli"):
        assert "AArch64" in output("readelf", "-h", root / executable), f"/{executable} is AArch64"
    cli_libraries = output("readelf", "-dW", root / "usr/lib/gizlet/launcher/bin/cli")
    assert "libraylib" not in cli_libraries, "the CLI runs without the launcher runtime"
    for static in ("usr/lib/gizlet/gizlet-booter", "usr/lib/gizlet/gizlet-splash"):
        assert "INTERP" not in output("readelf", "-lW", root / static), f"/{static} requires a dynamic loader"
    # The launcher runs against runtime 1, which has every library it needs, raylib among them.
    needed = re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", output("readelf", "-dW", root / "usr/lib/gizlet/launcher/bin/gizlet-launcher"))
    assert "libraylib.so.600" in needed, needed
    for library in needed:
        assert f"squashfs-root/lib/{library}\n" in listing, f"runtime 1 lacks {library} for the launcher"
    for path in ("gstreamer-1.0/libgstv4l2codecs.so", "libgstcodecs-1.0.so.0", "libgudev-1.0.so.0"):
        assert f"squashfs-root/lib/{path}\n" in listing, f"runtime 1 lacks {path} for hardware decoding"
    run("sha256sum", image, root / "usr/lib/gizlet/gizlet-booter")
    print("Root and data filesystems match the Gizlet OS layout")


def check_release_rules(root):
    """The boot scripts that choose the Launcher release and the OTA generation and that
    mount the data partition share /usr/lib/gizlet/release-rules, which answers the release
    versions and system-channel settings of launcher/crates/packages/src/ota/release_vectors.json under sh
    as the Launcher's tests have it answer them."""
    rules = root / "usr/lib/gizlet/release-rules"
    assert "/var/lib/gizlet/device/settings/system-channel" in rules.read_text(), "release-rules reads the system channel"
    for script in ("launcher-release", "gizlet-ota-boot"):
        text = (root / "usr/lib/gizlet" / script).read_text()
        assert re.search(r"^\. /usr/lib/gizlet/release-rules$", text, re.M), f"{script} sources release-rules"
        for name in ("system_channel", "dev_channel", "valid_version", "dev_version", "version_key", "newer"):
            assert not re.search(rf"^\s*{name}\s*\(\)", text, re.M), f"{script} defines its own {name}"

    def sh(*args):
        return subprocess.run(["sh", "-c", '. "$0"; "$@"', rules, *args], capture_output=True, text=True)

    vectors = json.loads((Path(__file__).resolve().parents[4] / "launcher/crates/packages/src/ota/release_vectors.json").read_text())
    order = vectors["order"]
    for version in order:
        assert sh("valid_version", version).returncode == 0, f"{version} is a release version"
        assert (sh("dev_version", version).returncode == 0) == ("-dev." in version), f"{version} dev"
        assert sh("newer", version, version).returncode == 1, f"{version} is not newer than itself"
    keys = [sh("version_key", version).stdout for version in order]
    assert keys == sorted(set(keys)), f"version keys out of order: {keys}"
    for older, newer in zip(order, order[1:]):
        assert sh("newer", newer, older).returncode == 0, f"{newer} is newer than {older}"
        assert sh("newer", older, newer).returncode == 1, f"{older} is not newer than {newer}"
    for wrong in vectors["invalid"]:
        assert sh("valid_version", wrong).returncode == 1, f"{wrong!r} is not a release version"
        assert sh("newer", wrong, order[0]).returncode == 1, f"{wrong!r} is never newer"
    assert sh("newer", "factory", order[0]).returncode == 1, "the factory Launcher is never newer"
    with tempfile.TemporaryDirectory() as temp:
        setting = Path(temp) / "system-channel"
        assert sh("system_channel", setting).stdout == "stable\n", "no setting is stable"
        for written, channel in vectors["channel"]:
            setting.write_bytes(written.encode())
            assert sh("system_channel", setting).stdout == channel + "\n", f"{written!r} means {channel}"
            assert (sh("dev_channel", setting).returncode == 0) == (channel == "dev"), f"{written!r}"
    print(f"release-rules: {len(order)} ordered, {len(vectors['invalid'])} invalid, {len(vectors['channel'])} channel settings")


def check_ota_boot_commit_failure(root):
    """Verifies gizlet-ota-boot confirm preserves the previous OS slot and OTA pointers
    when committing boot flags on GIZLETBOOT (p1) fails (POSIX sh set -e inside ||),
    and prunes the previous slot only after p1 flags are written and synced."""
    src = (root / "usr/lib/gizlet/gizlet-ota-boot").read_text()
    rules = root / "usr/lib/gizlet/release-rules"
    with tempfile.TemporaryDirectory(prefix="ota-boot-test-") as tmp:
        work = Path(tmp)
        bin_dir = work / "bin"
        bin_dir.mkdir()
        var_gizlet = work / "var"
        run_dir = work / "run"
        boot_mnt = run_dir / "gizlet-bootfs"
        mount_mode = work / "mount-mode"
        umount_log = work / "umount.log"

        def write_exec(path, content):
            path.write_text(content)
            path.chmod(0o755)

        write_exec(bin_dir / "flock", "#!/bin/sh\nexit 0\n")
        sync_fail = work / "sync-fail"
        write_exec(bin_dir / "sync", f'#!/bin/sh\n[ ! -e "{sync_fail}" ]\n')
        write_exec(bin_dir / "umount", f'#!/bin/sh\necho "$1" >> "{umount_log}"\nexit 0\n')
        mock_mount_boot = work / "mock-mount-boot"
        write_exec(
            mock_mount_boot,
            f"""#!/bin/sh
mode=$(cat "{mount_mode}")
case "$mode" in
    fail) exit 1 ;;
    ok) exit 0 ;;
    *) exit 1 ;;
esac
""",
        )

        mock_runtime = work / "mock-runtime"
        write_exec(mock_runtime, "#!/bin/sh\nmkdir -p \"$2/root\"\nexit 0\n")
        write_exec(bin_dir / "mountpoint", "#!/bin/sh\nexit 1\n")

        script = work / "gizlet-ota-boot"
        patched = (
            src.replace(". /usr/lib/gizlet/release-rules", f'. "{rules}"')
            .replace("/var/lib/gizlet", str(var_gizlet))
            .replace("/run/", f"{run_dir}/")
            .replace("/usr/lib/gizlet/gizlet-mount-boot", str(mock_mount_boot))
            .replace("/usr/lib/gizlet/gizlet-runtime", str(mock_runtime))
        )
        write_exec(script, patched)

        ota_store = var_gizlet / "device/ota"
        os_store = var_gizlet / "device/os"
        (ota_store / "v2.0.0.old123").mkdir(parents=True)
        (ota_store / "v2.1.0.new456").mkdir(parents=True)
        (ota_store / "current").symlink_to("v2.0.0.old123")
        (ota_store / "pending").symlink_to("v2.1.0.new456")
        (ota_store / "attempt").symlink_to("v2.1.0.new456")
        (os_store / "slot_a").mkdir(parents=True)
        (os_store / "slot_b").mkdir(parents=True)
        (os_store / "slot_a/rootfs.sqfs").write_bytes(b"hsqs-old-slot-a")
        (os_store / "slot_b/rootfs.sqfs").write_bytes(b"hsqs-new-slot-b")
        (os_store / "pending-tag").write_text("v2.1.0\n")
        run_dir.mkdir(parents=True)
        boot_mnt.mkdir(parents=True)
        (boot_mnt / "ota_cura.flg").write_text("slot=a\n")
        (boot_mnt / "ota_tryb.flg").write_text("slot=b\n")
        (boot_mnt / "ota_att.flg").write_text("slot=b\n")
        (run_dir / "gizlet-os-slot").write_text("b\n")
        (run_dir / "gizlet-os-trial").write_text("1\n")
        (run_dir / "gizlet-ota-trial").symlink_to("v2.1.0.new456")

        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"

        # 1) Mount failure: confirm must fail and preserve slot_a and all OTA pointers.
        mount_mode.write_text("fail")
        r1 = subprocess.run(["sh", str(script), "confirm"], env=env, capture_output=True, text=True)
        assert r1.returncode != 0, f"expected confirm failure on mount error: {r1.stdout}{r1.stderr}"
        assert (os_store / "slot_a/rootfs.sqfs").read_bytes() == b"hsqs-old-slot-a"
        assert (os_store / "pending-tag").is_file()
        assert (run_dir / "gizlet-os-trial").is_file()
        assert not (run_dir / "gizlet-ota-healthy").exists()
        assert os.readlink(ota_store / "current") == "v2.0.0.old123"
        assert os.readlink(ota_store / "pending") == "v2.1.0.new456"

        # 2) Write failure on mounted bootfs (EISDIR, fails even as uid 0): must unmount, fail, and preserve slot_a.
        mount_mode.write_text("ok")
        blocking_dir = boot_mnt / "ota_curb.new"
        blocking_dir.mkdir()
        r2 = subprocess.run(["sh", str(script), "confirm"], env=env, capture_output=True, text=True)
        blocking_dir.rmdir()
        assert r2.returncode != 0, f"expected confirm failure on bootfs write error: {r2.stdout}{r2.stderr}"
        assert str(boot_mnt) in umount_log.read_text(), "failed commit must still unmount bootfs"
        assert (os_store / "slot_a/rootfs.sqfs").read_bytes() == b"hsqs-old-slot-a"
        assert (os_store / "pending-tag").is_file()
        assert (run_dir / "gizlet-os-trial").is_file()
        assert not (run_dir / "gizlet-ota-healthy").exists()
        assert os.readlink(ota_store / "current") == "v2.0.0.old123"

        # 3) Sync failure mid-commit: must unmount, fail, and preserve slot_a.
        sync_fail.write_text("1")
        r3_fail = subprocess.run(["sh", str(script), "confirm"], env=env, capture_output=True, text=True)
        sync_fail.unlink()
        assert r3_fail.returncode != 0, f"expected confirm failure on sync error: {r3_fail.stdout}{r3_fail.stderr}"
        assert (os_store / "slot_a/rootfs.sqfs").read_bytes() == b"hsqs-old-slot-a"
        assert (run_dir / "gizlet-os-trial").is_file()
        assert not (run_dir / "gizlet-ota-healthy").exists()
        # Restore p1 flags for the final happy-path check.
        (boot_mnt / "ota_cura.flg").write_text("slot=a\n")
        (boot_mnt / "ota_tryb.flg").write_text("slot=b\n")
        (boot_mnt / "ota_att.flg").write_text("slot=b\n")
        if (boot_mnt / "ota_curb.flg").exists():
            (boot_mnt / "ota_curb.flg").unlink()

        # 4) Writable bootfs: confirm succeeds, updates flags, resets ota_att.flg in place to "0", advances current, and prunes slot_a.
        mount_mode.write_text("ok")
        r4 = subprocess.run(["sh", str(script), "confirm"], env=env, capture_output=True, text=True)
        assert r4.returncode == 0, f"expected confirm success: {r4.stdout}{r4.stderr}"
        assert (boot_mnt / "ota_curb.flg").read_text() == "slot=b\n"
        assert not (boot_mnt / "ota_cura.flg").exists()
        assert not (boot_mnt / "ota_tryb.flg").exists()
        assert (boot_mnt / "ota_att.flg").read_text() == "0"
        assert not (os_store / "slot_a").exists()
        assert not (os_store / "committing").exists()
        assert not (os_store / "pending-tag").exists()
        assert not (run_dir / "gizlet-os-trial").exists()
        assert (run_dir / "gizlet-ota-healthy").is_file()
        assert os.readlink(ota_store / "current") == "v2.1.0.new456"
        assert os.readlink(ota_store / "previous") == "v2.0.0.old123"

        # 5) Power loss after commit_os_slot completed and before set_pointer current:
        #    next boot enters confirmed slot b with os_trial=0, pending==attempt, and
        #    os/committing intact -> restore must finish advancing current without rollback.
        (ota_store / "v2.1.0.new456/legacy-runtime").write_text("")
        (ota_store / "v2.0.0.old123/legacy-runtime").write_text("")
        (ota_store / "current").unlink()
        (ota_store / "current").symlink_to("v2.0.0.old123")
        (ota_store / "previous").unlink()
        (ota_store / "pending").symlink_to("v2.1.0.new456")
        (ota_store / "attempt").symlink_to("v2.1.0.new456")
        (os_store / "slot_a").mkdir(exist_ok=True)
        (os_store / "slot_a/rootfs.sqfs").write_bytes(b"hsqs-old-slot-a")
        (os_store / "pending-tag").write_text("v2.1.0\n")
        (os_store / "committing").write_text("b v2.1.0.new456\n")
        r5 = subprocess.run(["sh", str(script), "restore", "0.0.0"], env=env, capture_output=True, text=True)
        assert r5.returncode == 0, f"expected interrupted-confirm restore success: {r5.stdout}{r5.stderr}"
        assert os.readlink(ota_store / "current") == "v2.1.0.new456"
        assert os.readlink(ota_store / "previous") == "v2.0.0.old123"
        assert not (ota_store / "pending").exists()
        assert not (ota_store / "attempt").exists()
        assert not (ota_store / "failed").exists()
        assert not (os_store / "committing").exists()
        assert not (os_store / "pending-tag").exists()
        assert not (os_store / "slot_a").exists()
        assert (ota_store / "v2.1.0.new456/confirmed").is_file()

        # 6) Power loss mid-commit_os_slot (ota_curb.flg written, ota_tryb.flg + 7B ota_att.flg
        #    leftover) while running confirmed slot b -> restore cleans flags and commits current.
        (ota_store / "v2.2.0.new789").mkdir(parents=True)
        (ota_store / "v2.2.0.new789/legacy-runtime").write_text("")
        (ota_store / "pending").symlink_to("v2.2.0.new789")
        (ota_store / "attempt").symlink_to("v2.2.0.new789")
        (os_store / "slot_a").mkdir(exist_ok=True)
        (os_store / "slot_a/rootfs.sqfs").write_bytes(b"hsqs-old-slot-a")
        (os_store / "pending-tag").write_text("v2.2.0\n")
        (os_store / "committing").write_text("b v2.2.0.new789\n")
        (boot_mnt / "ota_tryb.flg").write_text("slot=b\n")
        (boot_mnt / "ota_att.flg").write_text("slot=b\n")
        r6 = subprocess.run(["sh", str(script), "restore", "0.0.0"], env=env, capture_output=True, text=True)
        assert r6.returncode == 0, f"expected mid-p1-commit restore success: {r6.stdout}{r6.stderr}"
        assert not (boot_mnt / "ota_tryb.flg").exists()
        assert (boot_mnt / "ota_att.flg").read_text() == "0"
        assert os.readlink(ota_store / "current") == "v2.2.0.new789"
        assert os.readlink(ota_store / "previous") == "v2.1.0.new456"
        assert not (ota_store / "failed").exists()
        assert not (os_store / "committing").exists()
        assert not (os_store / "slot_a").exists()

        # 7) Power loss BEFORE commit_os_slot updated p1 (U-Boot rolled back to slot a while
        #    stale os/committing='b v2.3.0.bad999' remained) -> restore must roll back v2.3.0!
        (ota_store / "v2.3.0.bad999").mkdir(parents=True)
        (ota_store / "pending").symlink_to("v2.3.0.bad999")
        (ota_store / "attempt").symlink_to("v2.3.0.bad999")
        (os_store / "slot_b").mkdir(exist_ok=True)
        (os_store / "slot_b/rootfs.sqfs").write_bytes(b"hsqs-bad-slot-b")
        (os_store / "pending-tag").write_text("v2.3.0\n")
        (os_store / "committing").write_text("b v2.3.0.bad999\n")
        (run_dir / "gizlet-os-slot").write_text("a\n")
        (boot_mnt / "ota_curb.flg").unlink()
        (boot_mnt / "ota_cura.flg").write_text("slot=a\n")
        (boot_mnt / "ota_tryb.flg").write_text("slot=b\n")
        (boot_mnt / "ota_att.flg").write_text("slot=b\n")
        r7 = subprocess.run(["sh", str(script), "restore", "0.0.0"], env=env, capture_output=True, text=True)
        assert r7.returncode == 0, f"expected pre-p1 rollback restore success: {r7.stdout}{r7.stderr}"
        assert os.readlink(ota_store / "current") == "v2.2.0.new789"
        assert (ota_store / "failed").read_text() == "v2.3.0\n"
        assert not (ota_store / "pending").exists()
        assert not (ota_store / "attempt").exists()
        assert not (os_store / "committing").exists()
        assert not (os_store / "slot_b").exists()
        assert not (boot_mnt / "ota_tryb.flg").exists()
        assert (boot_mnt / "ota_att.flg").read_text() == "0"

        # 8) Switching system-channel back to stable while running a committed dev A/B slot
        #    must NEVER downgrade ota/current locally or drop /run/gizlet-ota-launcher into a
        #    mixed dev-launcher + old-stable-runtime state (Topic #198).
        settings_dir = var_gizlet / "device/settings"
        settings_dir.mkdir(parents=True, exist_ok=True)
        (settings_dir / "system-channel").write_text("stable\n")
        (ota_store / "v0.37.0.old000/launcher").mkdir(parents=True)
        (ota_store / "v0.37.0.old000/image.sqfs").write_bytes(b"hsqs-stable")
        (ota_store / "v0.37.0.old000/confirmed").write_text("")
        (ota_store / "v0.37.0.old000/legacy-runtime").write_text("")
        (ota_store / "v0.37.1-dev.265.dev265/launcher").mkdir(parents=True)
        (ota_store / "v0.37.1-dev.265.dev265/image.sqfs").write_bytes(b"hsqs-dev")
        (ota_store / "v0.37.1-dev.265.dev265/confirmed").write_text("")
        (ota_store / "v0.37.1-dev.265.dev265/legacy-runtime").write_text("")
        (ota_store / "current").unlink()
        (ota_store / "current").symlink_to("v0.37.1-dev.265.dev265")
        if (ota_store / "previous").exists() or (ota_store / "previous").is_symlink():
            (ota_store / "previous").unlink()
        (ota_store / "previous").symlink_to("v0.37.0.old000")
        (run_dir / "gizlet-os-slot").write_text("b\n")
        if (boot_mnt / "ota_cura.flg").exists():
            (boot_mnt / "ota_cura.flg").unlink()
        (boot_mnt / "ota_curb.flg").write_text("slot=b\n")
        r8 = subprocess.run(["sh", str(script), "restore", "0.37.1-dev.265"], env=env, capture_output=True, text=True)
        assert r8.returncode == 0, f"expected dev-on-stable restore success: {r8.stdout}{r8.stderr}"
        assert os.readlink(ota_store / "current") == "v0.37.1-dev.265.dev265"
        assert os.readlink(ota_store / "previous") == "v0.37.0.old000"
        assert os.readlink(run_dir / "gizlet-ota-launcher") == str(ota_store / "v0.37.1-dev.265.dev265/launcher")
        assert os.readlink(run_dir / "gizlet-ota-runtime") == str(ota_store / "v0.37.1-dev.265.dev265/root")

        # 9) Rolling back to an older-numbered stable tag on the same A/B slot (unchanged os-base-id):
        #    with `override-legacy` matching the slot's dev legacy_version, committed ota/current
        #    (v0.37.0) remains authoritative; installing a newer manual bundle (0.38.0) on the A/B
        #    slot still takes over because its legacy_version differs from override-legacy.
        (ota_store / "v0.37.0.old000/override-legacy").write_text("0.37.1-dev.266\n")
        (ota_store / "current").unlink()
        (ota_store / "current").symlink_to("v0.37.0.old000")
        r9_ab = subprocess.run(["sh", str(script), "restore", "0.37.1-dev.266"], env=env, capture_output=True, text=True)
        assert r9_ab.returncode == 0, f"expected same-slot stable restore success: {r9_ab.stdout}{r9_ab.stderr}"
        assert os.readlink(run_dir / "gizlet-ota-launcher") == str(ota_store / "v0.37.0.old000/launcher")
        assert os.readlink(run_dir / "gizlet-ota-runtime") == str(ota_store / "v0.37.0.old000/root")

        r9_manual_ab = subprocess.run(["sh", str(script), "restore", "0.38.0"], env=env, capture_output=True, text=True)
        assert r9_manual_ab.returncode == 0, f"expected manual override on A/B slot: {r9_manual_ab.stdout}{r9_manual_ab.stderr}"
        assert not (run_dir / "gizlet-ota-launcher").exists()
        assert os.readlink(run_dir / "gizlet-ota-runtime") == str(ota_store / "v0.37.0.old000/root")

        (run_dir / "gizlet-os-slot").write_text("factory\n")
        (boot_mnt / "ota_curb.flg").unlink()
        r9_factory = subprocess.run(["sh", str(script), "restore", "0.38.0"], env=env, capture_output=True, text=True)
        assert r9_factory.returncode == 0, f"expected factory override restore success: {r9_factory.stdout}{r9_factory.stderr}"
        assert not (run_dir / "gizlet-ota-launcher").exists()
        assert os.readlink(run_dir / "gizlet-ota-runtime") == str(ota_store / "v0.37.0.old000/root")

        # 10) Same-slot stable channel switch trial via `run`: pending v0.37.0 on slot b with
        #     legacy_version=0.37.1-dev.266 must NOT be dropped as older than legacy; it runs,
        #     confirms, and commits current=v0.37.0 with previous=v0.37.1-dev.266.
        (ota_store / "v0.37.1-dev.266.dev266/launcher").mkdir(parents=True)
        (ota_store / "v0.37.1-dev.266.dev266/image.sqfs").write_bytes(b"hsqs-dev266")
        (ota_store / "v0.37.1-dev.266.dev266/confirmed").write_text("")
        (ota_store / "v0.37.1-dev.266.dev266/legacy-runtime").write_text("")
        write_exec(
            ota_store / "v0.37.0.old000/launcher/start",
            f'#!/bin/sh\nsh "{script}" confirm || exit 1\necho ran-stable-trial\n',
        )
        (ota_store / "current").unlink()
        (ota_store / "current").symlink_to("v0.37.1-dev.266.dev266")
        (ota_store / "pending").symlink_to("v0.37.0.old000")
        (run_dir / "gizlet-os-slot").write_text("b\n")
        (boot_mnt / "ota_curb.flg").write_text("slot=b\n")
        r10 = subprocess.run(
            ["sh", str(script), "run", str(work / "legacy"), "0.37.1-dev.266"],
            env=env,
            capture_output=True,
            text=True,
        )
        assert r10.returncode == 0 and "ran-stable-trial" in r10.stdout, f"expected same-slot stable trial: {r10.stdout}{r10.stderr}"
        assert os.readlink(ota_store / "current") == "v0.37.0.old000"
        assert os.readlink(ota_store / "previous") == "v0.37.1-dev.266.dev266"
        assert not (ota_store / "pending").exists()

        # 11) Factory-slot explicit stable channel switch over a newer manual dev Launcher
        #     (override-legacy matches legacy_version): `run` must NOT drop pending, `restore`
        #     keeps the stable OTA Launcher active, and a later PC flash.sh --update to a newer
        #     factory release (different legacy_version) still overrides cleanly.
        (ota_store / "v1.10.0.stb110/launcher").mkdir(parents=True)
        (ota_store / "v1.10.0.stb110/image.sqfs").write_bytes(b"hsqs-stb110")
        (ota_store / "v1.10.0.stb110/legacy-runtime").write_text("")
        (ota_store / "v1.10.0.stb110/override-legacy").write_text("1.11.0-dev.2\n")
        write_exec(
            ota_store / "v1.10.0.stb110/launcher/start",
            f'#!/bin/sh\nsh "{script}" confirm || exit 1\necho ran-factory-stable-switch\n',
        )
        (run_dir / "gizlet-os-slot").write_text("factory\n")
        if (boot_mnt / "ota_curb.flg").exists():
            (boot_mnt / "ota_curb.flg").unlink()
        (ota_store / "pending").symlink_to("v1.10.0.stb110")
        r11_run = subprocess.run(
            ["sh", str(script), "run", str(work / "legacy"), "1.11.0-dev.2"],
            env=env,
            capture_output=True,
            text=True,
        )
        assert r11_run.returncode == 0 and "ran-factory-stable-switch" in r11_run.stdout, f"{r11_run.stdout}{r11_run.stderr}"
        assert os.readlink(ota_store / "current") == "v1.10.0.stb110"
        assert not (ota_store / "pending").exists()

        r11_restore = subprocess.run(["sh", str(script), "restore", "1.11.0-dev.2"], env=env, capture_output=True, text=True)
        assert r11_restore.returncode == 0, f"{r11_restore.stdout}{r11_restore.stderr}"
        assert os.readlink(run_dir / "gizlet-ota-launcher") == str(ota_store / "v1.10.0.stb110/launcher")

        r11_flash = subprocess.run(["sh", str(script), "restore", "2.1.0"], env=env, capture_output=True, text=True)
        assert r11_flash.returncode == 0, f"{r11_flash.stdout}{r11_flash.stderr}"
        assert not (run_dir / "gizlet-ota-launcher").exists()

        # 12) Fresh Dev card first boot (os_slot=factory, fv=0.43.6-dev.12, no factory-version):
        #     seeds system-channel=dev and factory-version, then preserves a manual Settings switch
        #     to stable across subsequent reboots with the same factory version.
        for p in ("current", "previous", "pending", "attempt"):
            if (ota_store / p).exists() or (ota_store / p).is_symlink():
                (ota_store / p).unlink()
        for f in ("system-channel", "factory-version"):
            if (settings_dir / f).exists():
                (settings_dir / f).unlink()
        (run_dir / "gizlet-os-slot").write_text("factory\n")
        r12_dev = subprocess.run(["sh", str(script), "restore", "0.43.6-dev.12", "0.43.6-dev.12"], env=env, capture_output=True, text=True)
        assert r12_dev.returncode == 0, f"{r12_dev.stdout}{r12_dev.stderr}"
        assert (settings_dir / "system-channel").read_text() == "dev\n"
        assert (settings_dir / "factory-version").read_text() == "0.43.6-dev.12\n"

        (settings_dir / "system-channel").write_text("stable\n")
        r12_manual = subprocess.run(["sh", str(script), "restore", "0.43.6-dev.12", "0.43.6-dev.12"], env=env, capture_output=True, text=True)
        assert r12_manual.returncode == 0, f"{r12_manual.stdout}{r12_manual.stderr}"
        assert (settings_dir / "system-channel").read_text() == "stable\n", "unchanged factory version must preserve manual channel choice"

        # 13) PC keep-data update flashing Stable p2 (0.43.5) over a card with a higher-numbered
        #     Dev OTA generation (v0.43.6-dev.15): flips system-channel to stable and clears stale
        #     Dev OTA pointers so the freshly flashed Stable p2 boots immediately.
        (ota_store / "v0.43.6-dev.15.dev015/launcher").mkdir(parents=True)
        (ota_store / "v0.43.6-dev.15.dev015/image.sqfs").write_bytes(b"hsqs-dev015")
        (ota_store / "v0.43.6-dev.15.dev015/confirmed").write_text("")
        (ota_store / "v0.43.6-dev.15.dev015/legacy-runtime").write_text("")
        (ota_store / "current").symlink_to("v0.43.6-dev.15.dev015")
        (ota_store / "previous").symlink_to("v0.37.0.old000")
        (settings_dir / "system-channel").write_text("dev\n")
        (settings_dir / "factory-version").write_text("0.43.6-dev.12\n")
        r13_pc_stable = subprocess.run(["sh", str(script), "restore", "0.43.5", "0.43.5"], env=env, capture_output=True, text=True)
        assert r13_pc_stable.returncode == 0, f"{r13_pc_stable.stdout}{r13_pc_stable.stderr}"
        assert (settings_dir / "system-channel").read_text() == "stable\n"
        assert (settings_dir / "factory-version").read_text() == "0.43.5\n"
        assert not (ota_store / "current").exists() and not (ota_store / "current").is_symlink()
        assert not (ota_store / "previous").exists() and not (ota_store / "previous").is_symlink()
        assert not (run_dir / "gizlet-ota-launcher").exists()

        # 14) PC keep-data update flashing the SAME Stable p2 (0.43.5 == factory-version) over an
        #     A/B Dev slot (os/slot_a present while p1 reset to factory): reconcile_os_boot detects
        #     the A/B->factory reset, flips system-channel to stable, and clears Dev ota/current.
        (os_store / "slot_a").mkdir(parents=True, exist_ok=True)
        (os_store / "slot_a/rootfs.sqfs").write_bytes(b"hsqs-dev-slot-a")
        (ota_store / "current").symlink_to("v0.43.6-dev.15.dev015")
        (settings_dir / "system-channel").write_text("dev\n")
        (settings_dir / "factory-version").write_text("0.43.5\n")
        r14_same_fv = subprocess.run(["sh", str(script), "restore", "0.43.5", "0.43.5"], env=env, capture_output=True, text=True)
        assert r14_same_fv.returncode == 0, f"{r14_same_fv.stdout}{r14_same_fv.stderr}"
        assert (settings_dir / "system-channel").read_text() == "stable\n"
        assert not (os_store / "slot_a").exists()
        assert not (ota_store / "current").exists() and not (ota_store / "current").is_symlink()

        # 15) Running on an A/B slot (os_slot=b) must NEVER overwrite system-channel even if
        #     factory-version differs or is missing.
        (settings_dir / "system-channel").write_text("dev\n")
        (settings_dir / "factory-version").unlink()
        (run_dir / "gizlet-os-slot").write_text("b\n")
        (boot_mnt / "ota_curb.flg").write_text("slot=b\n")
        r15_ab = subprocess.run(["sh", str(script), "restore", "0.43.5", "0.43.5"], env=env, capture_output=True, text=True)
        assert r15_ab.returncode == 0, f"{r15_ab.stdout}{r15_ab.stderr}"
        assert (settings_dir / "system-channel").read_text() == "dev\n"
        assert not (settings_dir / "factory-version").exists()

        # 16) Power-loss / sync failure mid-factory-channel reset: if sync fails before Dev OTA
        #     pointers are cleared, factory-version and stale slot_a must remain intact so the
        #     next boot retries and completes the cleanup cleanly.
        (run_dir / "gizlet-os-slot").write_text("factory\n")
        if (boot_mnt / "ota_curb.flg").exists():
            (boot_mnt / "ota_curb.flg").unlink()
        (os_store / "slot_a").mkdir(parents=True, exist_ok=True)
        (os_store / "slot_a/rootfs.sqfs").write_bytes(b"hsqs-dev-slot-a")
        (ota_store / "current").symlink_to("v0.43.6-dev.15.dev015")
        (settings_dir / "system-channel").write_text("dev\n")
        (settings_dir / "factory-version").write_text("0.43.5\n")
        sync_fail.write_text("1")
        r16_fail = subprocess.run(["sh", str(script), "restore", "0.43.5", "0.43.5"], env=env, capture_output=True, text=True)
        sync_fail.unlink()
        assert r16_fail.returncode == 0, f"{r16_fail.stdout}{r16_fail.stderr}"
        assert (os_store / "slot_a").is_dir(), "failed factory channel sync must preserve slot_a marker for retry"
        assert (ota_store / "current").is_symlink(), "failed sync before pointer cleanup left current intact"

        r16_retry = subprocess.run(["sh", str(script), "restore", "0.43.5", "0.43.5"], env=env, capture_output=True, text=True)
        assert r16_retry.returncode == 0, f"{r16_retry.stdout}{r16_retry.stderr}"
        assert (settings_dir / "system-channel").read_text() == "stable\n"
        assert (settings_dir / "factory-version").read_text() == "0.43.5\n"
        assert not (os_store / "slot_a").exists()
        assert not (ota_store / "current").exists() and not (ota_store / "current").is_symlink()
    print("gizlet-ota-boot confirm preserves previous OS slot on p1 commit failure and recovers interrupted commits")


def check_launcher_release_download(root):
    """Verifies `gizlet update <HTTPS_URL>` in launcher-release follows the same
    gizlet.cc -> dl.gizway.com 307 redirect contract as launcher/crates/packages/src/ota.rs:
    sends X-Gizlet-Download-Redirect: 1 only on versioned gizlet.cc release URLs, never forwards
    it to the CDN or third-party hosts, validates the pinned 307 target and optional signed
    query, retries once on CDN HTTP 403 while redacting tokens from stderr, and leaves non-mirror
    HTTPS URLs on the generic -L download path."""
    src = (root / "usr/lib/gizlet/launcher-release").read_text()
    rules = root / "usr/lib/gizlet/release-rules"

    def make_bundle(version):
        tar_buf = io.BytesIO()
        files = (
            ("manifest", f"gizlet-launcher-2 {version} aarch64-unknown-linux-gnu runtime-1\n".encode()),
            ("start", b"#!/bin/sh\nexit 0\n"),
            ("bin/gizlet-launcher", b"#!/bin/sh\nexit 0\n"),
            ("bin/cli", b"#!/bin/sh\nexit 0\n"),
        )
        with tarfile.open(fileobj=tar_buf, mode="w", format=tarfile.USTAR_FORMAT) as tf:
            for name, data in files:
                info = tarfile.TarInfo(name=name)
                info.size = len(data)
                info.mode = 0o644 if name == "manifest" else 0o755
                tf.addfile(info, io.BytesIO(data))
        sig = b"mock-ssh-signature"
        return f"{len(sig):08d}\n".encode() + sig + tar_buf.getvalue()

    with tempfile.TemporaryDirectory(prefix="launcher-release-dl-") as tmp:
        work = Path(tmp)
        bin_dir = work / "bin"
        bin_dir.mkdir()
        var_gizlet = work / "var"
        run_dir = work / "run"
        factory_dir = work / "factory"
        (var_gizlet / "device/settings").mkdir(parents=True)
        run_dir.mkdir(parents=True)
        factory_dir.mkdir(parents=True)
        (run_dir / "gizlet-data.ready").write_text("")
        (factory_dir / "allowed_signers").write_text("launcher ssh-ed25519 AAAA\n")

        def write_exec(path, content):
            path.write_text(content)
            path.chmod(0o755)

        write_exec(bin_dir / "id", "#!/bin/sh\necho 0\n")
        write_exec(bin_dir / "flock", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "sync", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "ssh-keygen", "#!/bin/sh\nexit 0\n")

        req_log = work / "curl.log"
        resign_flag = work / "resign.flag"
        write_exec(
            bin_dir / "curl",
            f"""#!/bin/sh
set -eu
out=
write_out=
opt_in=0
follow=0
globoff=0
url=
save_next=
for arg do
    case "$save_next" in
        output) out=$arg; save_next=; continue ;;
        write_out) write_out=$arg; save_next=; continue ;;
        header)
            [ "$arg" = "X-Gizlet-Download-Redirect: 1" ] && opt_in=1
            save_next=
            continue ;;
        skip) save_next=; continue ;;
    esac
    case "$arg" in
        -o|--output) save_next=output ;;
        -w|--write-out) save_next=write_out ;;
        -H) save_next=header ;;
        --proto|--proto-redir|--max-redirs|--connect-timeout|--max-time|--max-filesize) save_next=skip ;;
        -g|--globoff) globoff=1 ;;
        -L) follow=1 ;;
        -fsSL|-qfsSL) follow=1 ;;
        --) ;;
        http://*|https://*) url=$arg ;;
    esac
done
printf '%s\\topt_in=%s\\tfollow=%s\\tgloboff=%s\\n' "$url" "$opt_in" "$follow" "$globoff" >> "{req_log}"

emit_meta() {{
    case "$write_out" in
        *'location'*) printf '%s\\n%s\\n' "$1" "$2" ;;
        *'response_code'*) printf '%s\\n' "$1" ;;
    esac
}}

case "${{MOCK_MODE:-}}" in
    redirect)
        case "$url" in
            https://gizlet.cc/assets/releases/*)
                [ "$opt_in" = 1 ] && [ "$follow" = 0 ] && [ "$globoff" = 1 ] || exit 91
                if [ -n "${{MOCK_REDIRECT_SECOND:-}}" ] && [ -f "{resign_flag}" ]; then
                    emit_meta "${{MOCK_HOP1_CODE:-307}}" "$MOCK_REDIRECT_SECOND"
                else
                    emit_meta "${{MOCK_HOP1_CODE:-307}}" "${{MOCK_REDIRECT:-}}"
                fi
                exit 0 ;;
            https://dl.gizway.com/assets/releases/*)
                [ "$opt_in" = 0 ] && [ "$follow" = 0 ] && [ "$globoff" = 1 ] || exit 92
                if [ "${{MOCK_CDN_STATUS:-200}}" = "403-then-200" ]; then
                    if [ ! -f "{resign_flag}" ]; then
                        : > "{resign_flag}"
                        emit_meta 403 ""
                        printf 'curl: (22) HTTP 403 for %s\\n' "$url" >&2
                        exit 22
                    fi
                    cp "$MOCK_BUNDLE" "$out"
                    emit_meta 200 ""
                    exit 0
                elif [ "${{MOCK_CDN_STATUS:-200}}" = "403" ]; then
                    emit_meta 403 ""
                    printf 'curl: (22) HTTP 403 for %s\\n' "$url" >&2
                    exit 22
                elif [ "${{MOCK_CDN_STATUS:-200}}" = "307" ]; then
                    emit_meta 307 "$url"
                    exit 0
                fi
                cp "$MOCK_BUNDLE" "$out"
                emit_meta "${{MOCK_CDN_STATUS:-200}}" ""
                exit 0 ;;
            *) exit 93 ;;
        esac ;;
    direct200)
        [ "$opt_in" = 1 ] && [ "$follow" = 0 ] && [ "$globoff" = 1 ] || exit 94
        cp "$MOCK_BUNDLE" "$out"
        emit_meta 200 ""
        exit 0 ;;
    generic)
        [ "$opt_in" = 0 ] && [ "$follow" = 1 ] && [ "$globoff" = 1 ] || exit 95
        cp "$MOCK_BUNDLE" "$out"
        exit 0 ;;
    *) exit 99 ;;
esac
""",
        )

        script = work / "launcher-release"
        patched = (
            src.replace(". /usr/lib/gizlet/release-rules", f'. "{rules}"')
            .replace("/var/lib/gizlet", str(var_gizlet))
            .replace("/run/", f"{run_dir}/")
            .replace("factory=/usr/lib/gizlet/launcher\n", f"factory={factory_dir}\n")
        )
        write_exec(script, patched)
        gizlet_bin = work / "gizlet"
        gizlet_bin.symlink_to(script)

        def run_update(url, bundle_path, extra_env):
            if req_log.exists():
                req_log.unlink()
            if resign_flag.exists():
                resign_flag.unlink()
            env = os.environ.copy()
            env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
            env["MOCK_BUNDLE"] = str(bundle_path)
            env.update(extra_env)
            res = subprocess.run(["sh", str(gizlet_bin), "update", url], env=env, capture_output=True, text=True)
            lines = req_log.read_text().splitlines() if req_log.exists() else []
            return res, lines

        b_stable = work / "0.43.0.gizlet"
        b_stable.write_bytes(make_bundle("0.43.0"))
        b_dev = work / "0.43.1-dev.2.gizlet"
        b_dev.write_bytes(make_bundle("0.43.1-dev.2"))
        b_direct = work / "0.43.2.gizlet"
        b_direct.write_bytes(make_bundle("0.43.2"))
        b_resign = work / "0.43.3.gizlet"
        b_resign.write_bytes(make_bundle("0.43.3"))
        b_generic = work / "1.10.0.gizlet"
        b_generic.write_bytes(make_bundle("1.10.0"))

        stable_url = "https://gizlet.cc/assets/releases/v0.43.0/launcher/gizlet-launcher-0.43.0.gizlet"
        stable_cdn = "https://dl.gizway.com/assets/releases/v0.43.0/launcher/gizlet-launcher-0.43.0.gizlet"

        # 1) Stable versioned gizlet.cc URL -> 307 -> dl.gizway.com without forwarding opt-in header.
        r1, log1 = run_update(stable_url, b_stable, {"MOCK_MODE": "redirect", "MOCK_REDIRECT": stable_cdn})
        assert r1.returncode == 0 and "Installed Launcher release 0.43.0" in r1.stdout, f"{r1.stdout}{r1.stderr}"
        assert log1 == [
            f"{stable_url}\topt_in=1\tfollow=0\tgloboff=1",
            f"{stable_cdn}\topt_in=0\tfollow=0\tgloboff=1",
        ], log1
        assert (var_gizlet / "device/launcher-releases/0.43.0/manifest").is_file()

        # 2) Dev tag + signed CDN query parameters (?t=...&sign=...%3D) succeed without forwarding header.
        dev_url = "https://gizlet.cc/assets/releases/v0.43.1-dev.2/launcher/gizlet-launcher-0.43.1-dev.2.gizlet"
        dev_cdn = "https://dl.gizway.com/assets/releases/v0.43.1-dev.2/launcher/gizlet-launcher-0.43.1-dev.2.gizlet?t=1797242700&sign=AbC_123+x/y%3D"
        r2, log2 = run_update(dev_url, b_dev, {"MOCK_MODE": "redirect", "MOCK_REDIRECT": dev_cdn})
        assert r2.returncode == 0 and "Installed Launcher release 0.43.1-dev.2" in r2.stdout, f"{r2.stdout}{r2.stderr}"
        assert log2 == [
            f"{dev_url}\topt_in=1\tfollow=0\tgloboff=1",
            f"{dev_cdn}\topt_in=0\tfollow=0\tgloboff=1",
        ], log2

        # 3) Backward-compatible mirror returning HTTP 200 directly succeeds in 1 hop.
        direct_url = "https://gizlet.cc/assets/releases/v0.43.2/launcher/gizlet-launcher-0.43.2.gizlet"
        r3, log3 = run_update(direct_url, b_direct, {"MOCK_MODE": "direct200"})
        assert r3.returncode == 0 and "Installed Launcher release 0.43.2" in r3.stdout, f"{r3.stdout}{r3.stderr}"
        assert log3 == [f"{direct_url}\topt_in=1\tfollow=0\tgloboff=1"], log3

        # 4) Expired signed CDN token (HTTP 403) retries once from gizlet.cc; persistent 403 stops & redacts.
        resign_url = "https://gizlet.cc/assets/releases/v0.43.3/launcher/gizlet-launcher-0.43.3.gizlet"
        resign_base = "https://dl.gizway.com/assets/releases/v0.43.3/launcher/gizlet-launcher-0.43.3.gizlet"
        old_signed = f"{resign_base}?token=1797242700-expired-secret"
        fresh_signed = f"{resign_base}?t=1797243300&sign=fresh_token"
        r4_ok, log4_ok = run_update(
            resign_url,
            b_resign,
            {
                "MOCK_MODE": "redirect",
                "MOCK_REDIRECT": old_signed,
                "MOCK_REDIRECT_SECOND": fresh_signed,
                "MOCK_CDN_STATUS": "403-then-200",
            },
        )
        assert r4_ok.returncode == 0 and "Installed Launcher release 0.43.3" in r4_ok.stdout, f"{r4_ok.stdout}{r4_ok.stderr}"
        assert log4_ok == [
            f"{resign_url}\topt_in=1\tfollow=0\tgloboff=1",
            f"{old_signed}\topt_in=0\tfollow=0\tgloboff=1",
            f"{resign_url}\topt_in=1\tfollow=0\tgloboff=1",
            f"{fresh_signed}\topt_in=0\tfollow=0\tgloboff=1",
        ], log4_ok
        assert "1797242700-expired-secret" not in r4_ok.stderr

        r4_fail, log4_fail = run_update(
            resign_url,
            b_resign,
            {"MOCK_MODE": "redirect", "MOCK_REDIRECT": old_signed, "MOCK_CDN_STATUS": "403"},
        )
        assert r4_fail.returncode != 0
        assert len(log4_fail) == 4, log4_fail
        assert "1797242700-expired-secret" not in r4_fail.stderr, r4_fail.stderr
        assert "?<redacted>" in r4_fail.stderr, r4_fail.stderr

        # 5) Invalid redirects and second-hop redirects are rejected without following bad targets.
        r5_302, log5_302 = run_update(
            stable_url,
            b_stable,
            {"MOCK_MODE": "redirect", "MOCK_HOP1_CODE": "302", "MOCK_REDIRECT": stable_cdn},
        )
        assert r5_302.returncode != 0 and len(log5_302) == 1, log5_302

        r5_hop2, log5_hop2 = run_update(
            stable_url,
            b_stable,
            {"MOCK_MODE": "redirect", "MOCK_REDIRECT": stable_cdn, "MOCK_CDN_STATUS": "307"},
        )
        assert r5_hop2.returncode != 0 and len(log5_hop2) == 2, log5_hop2

        for bad_target in (
            stable_cdn.replace("https:", "http:"),
            stable_cdn.replace("v0.43.0", "v0.43.1"),
            stable_cdn.replace("dl.", "user@dl."),
            stable_cdn.replace("gizway.com", "gizway.com.invalid"),
            f"{stable_cdn}.other?token=1",
            f"{stable_cdn}?",
            f"{stable_cdn}#fragment",
            f"{stable_cdn}?token=a b",
            f"{stable_cdn}?token=a\"b",
            f"{stable_cdn}?token=a'b",
            f"{stable_cdn}?token=a\\b",
            f"{stable_cdn}?token=a\rb",
            f"{stable_cdn}?token=%ZZ",
            f"{stable_cdn}?token=%2",
            f"{stable_cdn}?token=[1-2]",
            f"{stable_cdn}?token={{a,b}}",
            f"{stable_cdn}?token=a?extra",
            f"{stable_cdn}?token=" + "a" * 2049,
            f"{stable_cdn}\nhttps://evil.example/x",
            f"{stable_cdn}\n",
        ):
            r_bad, log_bad = run_update(
                stable_url,
                b_stable,
                {"MOCK_MODE": "redirect", "MOCK_REDIRECT": bad_target},
            )
            assert r_bad.returncode != 0 and len(log_bad) == 1, f"{bad_target!r}: {log_bad}"

        # 6) Non-gizlet.cc or non-release URLs never send X-Gizlet-Download-Redirect and keep -L.
        for generic_url in (
            stable_cdn,
            "https://gizlet.io/assets/releases/v0.43.0/launcher/gizlet-launcher-0.43.0.gizlet",
            "https://localhost:8443/1.10.0.gizlet",
            "https://gizlet.cc.example/assets/releases/v0.43.0/launcher/gizlet-launcher-0.43.0.gizlet",
            "https://gizlet.cc:8443/assets/releases/v0.43.0/launcher/gizlet-launcher-0.43.0.gizlet",
            "https://gizlet.cc/assets/releases/v0.43.0/../launcher/gizlet-launcher-0.43.0.gizlet",
            "https://gizlet.cc/assets/releases/v0.43.0/launcher/gizlet-launcher-0.43.0.gizlet?x=1",
        ):
            r_gen, log_gen = run_update(generic_url, b_generic, {"MOCK_MODE": "generic"})
            assert r_gen.returncode == 0, f"{generic_url}: {r_gen.stdout}{r_gen.stderr}"
            assert log_gen == [f"{generic_url}\topt_in=0\tfollow=1\tgloboff=1"], f"{generic_url}: {log_gen}"
    print("launcher-release download follows the gizlet.cc -> dl.gizway.com 307 redirect contract")


def check_boot_session_recovery(root):
    """Verifies boot-session's bounded outer restart recovery, log preservation,
    and immediate recovery# bypasses (headless QEMU, boot.ini, OTA trial, clean exit,
    and handoff-exhausted session-recovery marker)."""
    src = (root / "usr/lib/gizlet/boot-session").read_text()
    with tempfile.TemporaryDirectory(prefix="gizlet-boot-session-test-") as td:
        work = Path(td)
        run_dir = work / "run"
        gizlet_run = run_dir / "gizlet"
        dev_dir = work / "dev"
        dri_dir = dev_dir / "dri"
        device_dir = work / "device"
        bin_dir = work / "bin"
        for d in (gizlet_run, dri_dir, device_dir, bin_dir):
            d.mkdir(parents=True, exist_ok=True)
        uptime_file = work / "uptime"
        attempts_file = work / "attempts"
        sleeps_file = work / "sleeps"
        plan_file = work / "plan"
        splash_log = work / "splash.log"

        def write_exec(path, content):
            path.write_text(content)
            path.chmod(0o755)

        if shutil.which("stdbuf") is None:
            write_exec(bin_dir / "stdbuf", "#!/bin/sh\nshift\nexec \"$@\"\n")

        write_exec(bin_dir / "stty", "#!/bin/sh\nexit 0\n")
        write_exec(
            bin_dir / "sleep",
            f"#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{sleeps_file}\"\n",
        )
        write_exec(
            work / "gizlet-splash",
            f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{splash_log}\"\n",
        )
        # Mock util-linux `script -q -f -e -c <cmd> <fifo>`: pops the next line
        # `status|advance_secs|log_text|touch_recovery` from plan_file, writes log_text
        # to fifo, advances uptime_file, optionally writes session-recovery, and exits status.
        write_exec(
            bin_dir / "script",
            f"""#!/bin/sh
fifo=""
for arg do
    fifo="$arg"
done
n=$(wc -l < "{attempts_file}" 2>/dev/null || echo 0)
n=$((n + 1))
printf '%s\\n' "$n" >> "{attempts_file}"
line=$(sed -n "${{n}}p" "{plan_file}")
status=${{line%%|*}}
rest=${{line#*|}}
delta=${{rest%%|*}}
rest=${{rest#*|}}
msg=${{rest%%|*}}
flag=${{rest#*|}}
printf '%s\\n' "$msg" > "$fifo"
cur=$(cut -d. -f1 "{uptime_file}" 2>/dev/null || echo 0)
printf '%s.00 0.00\\n' "$((cur + delta))" > "{uptime_file}"
if [ "$flag" = "recovery" ]; then
    printf 'builtin_crash_limit status=%s\\n' "$status" > "{gizlet_run}/session-recovery"
fi
exit "$status"
""",
        )

        script = work / "boot-session"
        patched = (
            src.replace("mkdir -p /run/gizlet 2>/dev/null || :", f'mkdir -p "{gizlet_run}" 2>/dev/null || :')
            .replace("chmod 0755 /run/gizlet 2>/dev/null || :", f'chmod 0755 "{gizlet_run}" 2>/dev/null || :')
            .replace(
                "[ -L /run/gizlet/root ] && rm -f /run/gizlet/root 2>/dev/null || :",
                f'[ -L "{gizlet_run}/root" ] && rm -f "{gizlet_run}/root" 2>/dev/null || :',
            )
            .replace("mkdir -p /run/gizlet/root 2>/dev/null || :", f'mkdir -p "{gizlet_run}/root" 2>/dev/null || :')
            .replace("chmod 0700 /run/gizlet/root 2>/dev/null || :", f'chmod 0700 "{gizlet_run}/root" 2>/dev/null || :')
            .replace(
                "export HOME=/run/gizlet/root PATH=/usr/sbin:/usr/bin:/sbin:/bin",
                f'export HOME="{gizlet_run}/root" PATH="{bin_dir}:/usr/sbin:/usr/bin:/sbin:/bin"',
            )
            .replace("MIGRATE_STAGE5=/run/gizlet-migrate-v2.stage5", f"MIGRATE_STAGE5={run_dir}/gizlet-migrate-v2.stage5")
            .replace("DATA_READY=/run/gizlet-data.ready", f"DATA_READY={run_dir}/gizlet-data.ready")
            .replace("BOOT_INI=/var/lib/gizlet/device/boot.ini", f"BOOT_INI={device_dir}/boot.ini")
            .replace("OTA_TRIAL=/run/gizlet-ota-trial", f"OTA_TRIAL={run_dir}/gizlet-ota-trial")
            .replace("OS_TRIAL=/run/gizlet-os-trial", f"OS_TRIAL={run_dir}/gizlet-os-trial")
            .replace("SESSION_RECOVERY=/run/gizlet/session-recovery", f"SESSION_RECOVERY={gizlet_run}/session-recovery")
            .replace("DRI_DIR=/dev/dri", f"DRI_DIR={dri_dir}")
            .replace("UPTIME_FILE=/proc/uptime", f"UPTIME_FILE={uptime_file}")
            .replace("LOG=/run/gizlet-session.log", f"LOG={run_dir}/gizlet-session.log")
            .replace("PREV_LOG=/run/gizlet-session.prev.log", f"PREV_LOG={run_dir}/gizlet-session.prev.log")
            .replace("FIFO=/run/gizlet-session.fifo", f"FIFO={run_dir}/gizlet-session.fifo")
            .replace("BOOTER=/usr/lib/gizlet/gizlet-booter", f"BOOTER={work}/gizlet-booter")
            .replace("SPLASH=/usr/lib/gizlet/gizlet-splash", f"SPLASH={work}/gizlet-splash")
            .replace("exec /bin/bash --noprofile --norc -i", "echo recovery-shell-opened")
        )
        assert "exec /bin/bash" not in patched, "boot-session recovery exec line changed"
        write_exec(script, patched)

        def reset_case(*, has_display=True, data_ready=True):
            for p in (
                attempts_file,
                sleeps_file,
                splash_log,
                run_dir / "gizlet-session.log",
                run_dir / "gizlet-session.prev.log",
                run_dir / "gizlet-migrate-v2.stage5",
                run_dir / "gizlet-data.ready",
                run_dir / "gizlet-ota-trial",
                run_dir / "gizlet-os-trial",
                gizlet_run / "session-recovery",
                device_dir / "boot.ini",
                dri_dir / "card0",
            ):
                if p.exists() or p.is_symlink():
                    p.unlink()
            uptime_file.write_text("100.00 0.00\n")
            if data_ready:
                (run_dir / "gizlet-data.ready").write_text("")
            if has_display:
                # Symlink to /dev/null satisfies `[ -c "$card" ]` without root.
                (dri_dir / "card0").symlink_to("/dev/null")

        def run_case(plan_lines):
            plan_file.write_text("\n".join(plan_lines) + "\n")
            res = subprocess.run(["sh", str(script)], capture_output=True, text=True)
            assert res.returncode == 0, f"{res.stdout}{res.stderr}"
            assert "recovery-shell-opened" in res.stdout, res.stdout
            attempts = len(attempts_file.read_text().splitlines()) if attempts_file.exists() else 0
            sleeps = sleeps_file.read_text().splitlines() if sleeps_file.exists() else []
            return res, attempts, sleeps

        # 1) Headless QEMU (no /dev/dri/card*): 1 attempt, 0 sleeps, immediate recovery#.
        reset_case(has_display=False)
        res, attempts, sleeps = run_case(["1|0|Gizlet launcher: no display|"])
        assert (attempts, sleeps) == (1, []), (attempts, sleeps, res.stdout)
        assert "boot entry finished with status 1" in res.stdout

        # 2) Clean exit (status 0) with display: 1 attempt, 0 sleeps, immediate recovery#.
        reset_case(has_display=True)
        _, attempts, sleeps = run_case(["0|5|ota-confirmed|"])
        assert (attempts, sleeps) == (1, []), (attempts, sleeps)

        # 3) Custom boot.ini (regular file, dangling symlink, FIFO): never auto-restarts.
        for kind in ("file", "dangling", "fifo"):
            reset_case(has_display=True)
            ini = device_dir / "boot.ini"
            if kind == "file":
                ini.write_text("[boot]\nentry=bin/hello\n")
            elif kind == "dangling":
                ini.symlink_to("/nonexistent/boot.ini")
            else:
                os.mkfifo(ini)
            _, attempts, sleeps = run_case(["137|0|custom-fail|"])
            assert (attempts, sleeps) == (1, []), (kind, attempts, sleeps)

        # 4) Active Launcher OTA or A/B OS OTA trial: never auto-restarts.
        reset_case(has_display=True)
        (run_dir / "gizlet-ota-trial").symlink_to("v2.0.1.abc123")
        _, attempts, sleeps = run_case(["1|0|ota-trial-fail|"])
        assert (attempts, sleeps) == (1, []), (attempts, sleeps)

        reset_case(has_display=True)
        (run_dir / "gizlet-os-trial").write_text("1\n")
        _, attempts, sleeps = run_case(["1|0|os-trial-fail|"])
        assert (attempts, sleeps) == (1, []), (attempts, sleeps)

        # 5) Built-in Launcher already exhausted handoff.rs budget (session-recovery marker):
        #    boot-session opens recovery# directly without multiplicative retries.
        reset_case(has_display=True)
        _, attempts, sleeps = run_case(["139|1|handoff-exhausted|recovery"])
        assert (attempts, sleeps) == (1, []), (attempts, sleeps)

        # 6) Rapid outer crash loop (3 consecutive rapid crashes): 2 retries [1s, 2s],
        #    preserves previous session log in gizlet-session.prev.log, then opens recovery#.
        reset_case(has_display=True)
        res, attempts, sleeps = run_case([
            "137|1|outer-crash-1|",
            "139|1|outer-crash-2|",
            "101|1|outer-crash-3|",
        ])
        assert (attempts, sleeps) == (3, ["1", "2"]), (attempts, sleeps, res.stdout)
        assert "restarting (1/2)" in res.stdout and "restarting (2/2)" in res.stdout
        assert "3 times consecutively" in res.stdout
        prev_log = (run_dir / "gizlet-session.prev.log").read_text()
        cur_log = (run_dir / "gizlet-session.log").read_text()
        assert "outer-crash-2" in prev_log and "restarting (2/2)" in prev_log, prev_log
        assert "outer-crash-3" in cur_log, cur_log

        # 7) Healthy uptime (>= 15s) resets the consecutive crash counter.
        reset_case(has_display=True)
        _, attempts, sleeps = run_case([
            "137|1|crash-before-healthy|",
            "137|20|crash-after-healthy|",
            "0|5|clean-after-reset|",
        ])
        assert (attempts, sleeps) == (3, ["1", "1"]), (attempts, sleeps)

        # 8) Incomplete migration or missing data mounts skip booter altogether.
        reset_case(has_display=True, data_ready=False)
        res, attempts, sleeps = run_case([])
        assert (attempts, sleeps) == (0, []) and "data mounts unavailable" in res.stdout

        reset_case(has_display=True, data_ready=True)
        (run_dir / "gizlet-migrate-v2.stage5").write_text("")
        res, attempts, sleeps = run_case([])
        assert (attempts, sleeps) == (0, []) and "storage migration incomplete" in res.stdout
    print("boot-session rate-limits outer recovery, preserves previous log, and bypasses recovery cases cleanly")


def check_save_boot_log_audio_selection(root):
    """Verifies save-boot-log's diag_summary skips HDMI, USB, and Loopback cards
    when querying audio_route while still listing every sound card under audio=,
    and late_state captures gizlet-audio-jack logs."""
    src = (root / "usr/lib/gizlet/save-boot-log").read_text()
    assert "-u gizlet-audio-jack" in src, "save-boot-log late_state should collect gizlet-audio-jack logs"
    start = src.index("redact_secrets() {")
    end = src.index("\nboot_state() {")
    funcs = src[start:end]

    with tempfile.TemporaryDirectory(prefix="gizlet-save-boot-log-test-") as td:
        work = Path(td)
        asound = work / "asound"
        bin_dir = work / "bin"
        bin_dir.mkdir(parents=True, exist_ok=True)
        harness = work / "diag_summary.sh"
        harness.write_text("#!/bin/sh\n" + funcs.replace("/proc/asound", str(asound)) + "\ndiag_summary\n")
        harness.chmod(0o755)

        amixer = bin_dir / "amixer"
        amixer.write_text(
            """#!/bin/sh
card=""
if [ "${1:-}" = "-c" ]; then
    card=$2
    shift 2
fi
[ "${1:-}" = "scontents" ] || exit 2
[ -f "$MOCK_AMIXER_DIR/$card" ] && cat "$MOCK_AMIXER_DIR/$card"
exit 0
"""
        )
        amixer.chmod(0o755)

        amixer_dir = work / "amixer"
        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
        env["MOCK_AMIXER_DIR"] = str(amixer_dir)

        def run_diag():
            res = subprocess.run(["/bin/sh", str(harness)], env=env, capture_output=True, text=True, check=True)
            fields = {}
            for line in res.stdout.splitlines():
                if "=" in line:
                    k, v = line.split("=", 1)
                    fields[k] = v
            return fields

        def reset_cards():
            if asound.exists():
                shutil.rmtree(asound)
            if amixer_dir.exists():
                shutil.rmtree(amixer_dir)
            asound.mkdir(parents=True)
            amixer_dir.mkdir(parents=True)

        # 1) RK3566 horizontal (card0=HDMI, card1=rk817ext): audio= lists both, audio_route= reads card1.
        reset_cards()
        (asound / "card0").mkdir()
        (asound / "card0/id").write_text("rockchiphdmi0\n")
        (asound / "card1").mkdir()
        (asound / "card1/id").write_text("rk817ext\n")
        (amixer_dir / "0").write_text("")
        (amixer_dir / "1").write_text(
            "Simple mixer control 'Master',0\n"
            "  Front Left: Playback 248 [97%] [-3.75dB]\n"
            "Simple mixer control 'Playback Mux',0\n"
            "  Item0: 'HP'\n"
            "Simple mixer control 'Internal Speakers',0\n"
            "  Mono: Playback [on]\n"
        )
        fields = run_diag()
        assert fields["audio"] == "card0:rockchiphdmi0,card1:rk817ext", fields
        assert fields["audio_route"] == "Master=97%,Playback Mux=HP,Internal Speakers=on", fields

        # 2) USB DAC + Loopback + mixed-case HDMI ahead of onboard codec: skips all three.
        reset_cards()
        for idx, cid in ((0, "Audio"), (1, "Loopback"), (2, "AllwinnerHDMI"), (3, "H616AudioCodec")):
            (asound / f"card{idx}").mkdir()
            (asound / f"card{idx}/id").write_text(f"{cid}\n")
        (asound / "card0/usbid").write_text("3302:29e3\n")
        (amixer_dir / "0").write_text("Simple mixer control 'Master',0\n  Front Left: Playback 10 [10%]\n")
        (amixer_dir / "3").write_text("Simple mixer control 'DAC',0\n  Front Left: Playback 192 [100%]\n")
        fields = run_diag()
        assert fields["audio"] == "card0:Audio,card1:Loopback,card2:AllwinnerHDMI,card3:H616AudioCodec", fields
        assert fields["audio_route"] == "DAC=100%", fields

        # 3) HDMI-only fallback stays non-fatal and reports audio_route=none.
        reset_cards()
        (asound / "card0").mkdir()
        (asound / "card0/id").write_text("rockchiphdmi0\n")
        (amixer_dir / "0").write_text("")
        fields = run_diag()
        assert fields["audio"] == "card0:rockchiphdmi0", fields
        assert fields["audio_route"] == "none", fields
    print("save-boot-log diag_summary selects onboard analog audio card ahead of HDMI, USB, and Loopback")


if __name__ == "__main__":
    main()
