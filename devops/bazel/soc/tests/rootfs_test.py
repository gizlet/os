"""Check the Gizlet OS root and data filesystems of a card image.

Usage: rootfs_test.py IMAGE BOOTER CONFIG_JSON FLASH_SH FLASH_CARD_SH

CONFIG_JSON names the data filesystem UUID and the license notices required
under /usr/share/licenses. FLASH_SH, the card writer, grows the data
filesystem to fill cards of several sizes, and e2fsck checks each; its update
keeps a card's data partition.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from uuid import UUID

sys.path.insert(0, str(Path(__file__).parent))
import card  # noqa: E402


def run(*command, **options):
    print("+", " ".join(map(str, command)), flush=True)
    return subprocess.run(command, check=True, text=True, **options)


def output(*command):
    return run(*command, capture_output=True).stdout


def extract(image, offset, size, path):
    with open(image, "rb") as source, open(path, "wb") as target:
        source.seek(offset)
        target.write(source.read(size))


def check_flash_growth(flash, flash_card, image, work):
    """Writes cards as flash.sh does and checks the grown data filesystem of each."""
    card_file = work / "card.img"
    data = work / "grown.ext4"
    # Two groups, the last one 1 MiB; a 32 GB card; the MBR's 2 TiB limit.
    for card_bytes in (465 << 20, 31_300_000_256, 2 << 40):
        written = int(output("bash", flash_card, flash, image, card_file, str(card_bytes)))
        _, offset, size = card.partitions(card_file)[0]["data"]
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


def check_flash_update(flash, flash_card, image, work, soc_profile="rk3326"):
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
    override_by_soc = {
        "rk3326": "force-r36max-1024",
        "allwinner-h700": "force-sun50i-h700-anbernic-rg40xx-h",
        "allwinner-a133": "force-sun50i-a133-trimui-brick-pro",
    }
    override_name = override_by_soc[soc_profile]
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
    refused_models = (None, "Unknown Handheld") if soc_profile == "rk3326" else (None, "Unknown Handheld", "Game Console R36S")
    for model in refused_models:
        if model:
            log.write_text(f"[    0.000000] Machine model: {model}\n")
            run("mcopy", "-o", "-i", boot, log, "::gizlet.log")
        before = digest(card_file, 0, offset + size)
        refused = subprocess.run(["bash", flash_card, "--update", flash, image, card_file], capture_output=True, text=True)
        assert refused.returncode != 0 and "board and display" in refused.stderr, refused.stderr
        assert digest(card_file, 0, offset + size) == before, "refused legacy update wrote to the card"
    if soc_profile == "rk3326":
        accepted_logs = (
            "[    0.000000] Machine model: Game Console R36S\n[    1.000000] display ID 38 21 1f matched st7703\n",
            "[    0.000000] Machine model: R36MAX2 (1024x768)\n",
        )
    else:
        with open(image, "rb") as source:
            source.seek(512)
            image_models = source.read(512).rstrip(b"\0").decode("ascii").splitlines()[1:]
        assert image_models, "image lacks update-models entries"
        accepted_logs = (f"[    0.000000] Machine model: {image_models[0]}\n",)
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
    print("flash.sh's update keeps the data partition and refuses another card", flush=True)


def check_usb_device_script(script_path):
    """Exercises gizlet-usb-device state transitions against a mocked sysfs/run tree."""
    real_mkdir = shutil.which("mkdir")
    assert real_mkdir, "mkdir not found in PATH"
    source = script_path.read_text()

    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        bin_dir = work / "bin"
        bin_dir.mkdir()
        root = work / "root"
        mock_iwd = work / "iwd.active"

        def write_exec(path, content):
            path.write_text(content)
            path.chmod(0o755)

        write_exec(bin_dir / "flock", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "mountpoint", "#!/bin/sh\nexit 0\n")
        write_exec(bin_dir / "ip", "#!/bin/sh\nexit 0\n")
        write_exec(
            bin_dir / "systemctl",
            f"""#!/bin/sh
if [ "$1" = "is-active" ]; then
    [ -e "{mock_iwd}" ]
    exit $?
fi
if [ "$1" = "stop" ] && [ "$2" = "iwd.service" ]; then
    rm -f "{mock_iwd}"
    exit 0
fi
if [ "$1" = "start" ]; then
    for a in "$@"; do
        [ "$a" = "iwd.service" ] && : > "{mock_iwd}"
    done
    exit 0
fi
exit 0
""",
        )
        write_exec(
            bin_dir / "mkdir",
            f"""#!/bin/sh
"{real_mkdir}" "$@"
for arg in "$@"; do
    case "$arg" in
        */gizlet-ncm/functions/ncm.usb0)
            "{real_mkdir}" -p "$arg/os_desc/interface.ncm"
            "{real_mkdir}" -p "${{arg%/functions/ncm.usb0}}/os_desc"
            ;;
    esac
done
""",
        )

        # Rewrite system root prefixes into our temp sandbox.
        rewritten = (
            source
            .replace("/run/gizlet", str(root / "run/gizlet"))
            .replace("/run/systemd", str(root / "run/systemd"))
            .replace("/sys/", str(root / "sys") + "/")
            .replace("/data/", str(root / "data") + "/")
            .replace("sleep 0.1", "true")
        )
        # Enforce the kernel r36s-v30-wifi-power invariant in the mock: entering
        # external_device from a non-external_device mode requires host role.
        kernel_guard = (
            'set_v30_mode() {\n'
            '    if [ -w "$V30_WIFI_MODE" ]; then\n'
            '        if [ "$1" = "external_device" ] && [ "$(read_v30_mode || true)" != "external_device" ] && [ "$(read_usb_role || true)" != "host" ]; then\n'
            '            return 1\n'
            '        fi\n'
            '        printf \'%s\\n\' "$1" > "$V30_WIFI_MODE"\n'
            '    fi\n'
            '}'
        )
        orig_set_v30 = (
            'set_v30_mode() {\n'
            '    if [ -w "$V30_WIFI_MODE" ]; then\n'
            '        printf \'%s\\n\' "$1" > "$V30_WIFI_MODE"\n'
            '    fi\n'
            '}'
        )
        assert orig_set_v30 in rewritten, "set_v30_mode helper changed"
        script = work / "gizlet-usb-device"
        write_exec(script, rewritten.replace(orig_set_v30, kernel_guard, 1))

        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"

        def run_script(*args, script_file=script):
            return subprocess.run(
                ["sh", str(script_file), *args],
                env=env,
                text=True,
                capture_output=True,
            )

        def reset_tree(role="host", udc_state="not attached", extcon_state=None):
            if root.exists():
                shutil.rmtree(root)
            mock_iwd.unlink(missing_ok=True)
            for rel in (
                "run/gizlet",
                "run/systemd/dnssd",
                "sys/class/usb_role/ff300000.usb-role-switch",
                "sys/class/udc/ff300000.usb",
                "sys/class/net/usb0",
                "sys/kernel/config/usb_gadget",
                "sys/bus/usb/devices",
                "sys/firmware/devicetree/base",
            ):
                (root / rel).mkdir(parents=True, exist_ok=True)
            (root / "sys/class/usb_role/ff300000.usb-role-switch/role").write_text(f"{role}\n")
            (root / "sys/class/udc/ff300000.usb/state").write_text(f"{udc_state}\n")
            (root / "sys/firmware/devicetree/base/model").write_bytes(b"Game Console R36S V30\x00")
            if extcon_state is not None:
                cable = root / "sys/class/extcon/extcon0/cable.0"
                cable.mkdir(parents=True, exist_ok=True)
                (cable / "name").write_text("USB\n")
                (cable / "state").write_text(f"{extcon_state}\n")

        role_file = root / "sys/class/usb_role/ff300000.usb-role-switch/role"
        udc_state_file = root / "sys/class/udc/ff300000.usb/state"
        v30_dir = root / "sys/bus/platform/devices/r36-wifi-power"
        v30_mode = v30_dir / "mode"
        v30_wifi = v30_dir / "internal_wifi"
        active_file = root / "run/gizlet/usb-device/active"
        awaiting_file = root / "run/gizlet/usb-device/awaiting-unplug"
        gadget_udc = root / "sys/kernel/config/usb_gadget/gizlet-ncm/UDC"

        # 1. V30 normal on (iwd active) -> quiesces via mode=external_device, preserves internal_wifi.
        reset_tree(role="host")
        v30_dir.mkdir(parents=True)
        v30_mode.write_text("internal_wifi\n")
        v30_wifi.write_text("1\n")
        mock_iwd.write_text("")
        res = run_script("on")
        assert res.returncode == 0, res.stderr
        assert v30_mode.read_text().strip() == "external_device"
        assert v30_wifi.read_text().strip() == "1"
        assert role_file.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "ff300000.usb"

        # 2. V30 off while cable attached -> awaiting_unplug, mode stays external_device; re-on works.
        udc_state_file.write_text("configured\n")
        res = run_script("off")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert v30_mode.read_text().strip() == "external_device"
        assert awaiting_file.exists()
        res = run_script("on")
        assert res.returncode == 0, res.stderr
        assert v30_mode.read_text().strip() == "external_device"
        assert not awaiting_file.exists()

        # 3. V30 off -> awaiting_unplug -> unplug -> poll-unplug restores mode=off, host, and iwd;
        #    a subsequent off while already in host/internal_wifi mode must preserve onboard Wi-Fi.
        udc_state_file.write_text("configured\n")
        assert run_script("off").returncode == 4
        udc_state_file.write_text("not attached\n")
        res = run_script("poll-unplug")
        assert res.returncode == 0, res.stderr
        assert v30_mode.read_text().strip() == "off"
        assert role_file.read_text().strip() == "host"
        assert mock_iwd.exists() and not active_file.exists()

        v30_mode.write_text("internal_wifi\n")
        res = run_script("off")
        assert res.returncode == 0, res.stderr
        assert v30_mode.read_text().strip() == "internal_wifi"
        assert role_file.read_text().strip() == "host"

        # 4. Boot-with-cable regression: boot-guard keeps device role with mode=off; on refuses
        #    while cable is attached (no host VBUS backfeed, no false external_device), and once
        #    unplugged switches to host to quiesce before entering device mode.
        reset_tree(role="device", extcon_state=1)
        v30_dir.mkdir(parents=True)
        v30_mode.write_text("off\n")
        v30_wifi.write_text("0\n")
        res = run_script("boot-guard")
        assert res.returncode == 0, res.stderr
        assert role_file.read_text().strip() == "device"
        assert v30_mode.read_text().strip() == "off"
        assert active_file.exists() and awaiting_file.exists()

        res = run_script("on")
        assert res.returncode == 4 and res.stderr.strip() == "cable_attached", res
        assert role_file.read_text().strip() == "device"
        assert v30_mode.read_text().strip() == "off"
        assert active_file.exists() and awaiting_file.exists()

        (root / "sys/class/extcon/extcon0/cable.0/state").write_text("0\n")
        res = run_script("on")
        assert res.returncode == 0, res.stderr
        assert v30_mode.read_text().strip() == "external_device"
        assert role_file.read_text().strip() == "device"
        assert gadget_udc.read_text().strip() == "ff300000.usb"
        assert not awaiting_file.exists()

        # 5. Quiesce failure rolls back active state and restarts iwd.
        reset_tree(role="host")
        v30_dir.mkdir(parents=True)
        v30_mode.write_text("internal_wifi\n")
        v30_wifi.write_text("1\n")
        mock_iwd.write_text("")
        fail_script = work / "gizlet-usb-device-fail"
        write_exec(fail_script, rewritten.replace(orig_set_v30, "set_v30_mode() { return 1; }", 1))
        res = run_script("on", script_file=fail_script)
        assert res.returncode == 6 and res.stderr.strip() == "wifi_quiesce_failed", res
        assert not active_file.exists() and mock_iwd.exists()
        assert role_file.read_text().strip() == "host"

        # 6. no_udc rolls back mode=off, host role, and iwd.
        reset_tree(role="host")
        shutil.rmtree(root / "sys/class/udc/ff300000.usb")
        v30_dir.mkdir(parents=True)
        v30_mode.write_text("internal_wifi\n")
        v30_wifi.write_text("1\n")
        mock_iwd.write_text("")
        res = run_script("on")
        assert res.returncode == 5 and res.stderr.strip() == "no_udc", res
        assert v30_mode.read_text().strip() == "off"
        assert role_file.read_text().strip() == "host"
        assert mock_iwd.exists() and not active_file.exists()

        # 7. Old-kernel fallback (only internal_wifi exists).
        reset_tree(role="host")
        v30_dir.mkdir(parents=True)
        v30_wifi.write_text("1\n")
        res = run_script("on")
        assert res.returncode == 0, res.stderr
        assert v30_wifi.read_text().strip() == "0"
        assert role_file.read_text().strip() == "device"

        # 8. R36MAX2 mux transitions remain intact.
        reset_tree(role="host")
        max2_dir = root / "sys/bus/platform/devices/r36-usb-route"
        max2_dir.mkdir(parents=True)
        max2_mode = max2_dir / "mode"
        max2_mode.write_text("internal_wifi\n")
        mock_iwd.write_text("")
        assert run_script("on").returncode == 0
        assert max2_mode.read_text().strip() == "external_device"
        assert run_script("off").returncode == 0
        assert max2_mode.read_text().strip() == "internal_wifi"
        assert mock_iwd.exists()

        # 9. Dual-port board (e.g. Brick Pro): dedicated host port peripherals do not
        #    block OTG device mode, while peripherals on the OTG controller still do.
        reset_tree(role="host")
        dt_ports = root / "sys/firmware/devicetree/base/gizlet-usb-ports"
        (dt_ports / "port-bottom").mkdir(parents=True)
        (dt_ports / "port-bottom/label").write_bytes(b"bottom\x00")
        (dt_ports / "port-bottom/mode").write_bytes(b"otg\x00")
        (dt_ports / "port-bottom/controllers").write_bytes(b"5100000.usb\x005101000.usb\x005101400.usb\x00")
        (dt_ports / "port-top").mkdir(parents=True)
        (dt_ports / "port-top/label").write_bytes(b"top\x00")
        (dt_ports / "port-top/mode").write_bytes(b"host\x00")
        (dt_ports / "port-top/controllers").write_bytes(b"5200000.usb\x005200400.usb\x00")

        st = json.loads(run_script("status").stdout)
        assert st["available"] is True, st
        assert st["port_label"] == "bottom", st
        assert st["port_mode"] == "otg", st
        assert st["shares_wifi"] is False, st
        assert st["has_dedicated_host"] is True, st
        assert st["host_port_label"] == "top", st

        # Peripheral on top host port (5200000.usb) must not block bottom OTG switch.
        top_dev = root / "sys/devices/platform/soc/5200000.usb/usb2/2-1"
        top_dev.mkdir(parents=True)
        (top_dev / "idVendor").write_text("046d\n")
        (top_dev / "idProduct").write_text("c52b\n")
        (top_dev / "product").write_text("Top Dongle\n")
        os.symlink(top_dev, root / "sys/bus/usb/devices/2-1")
        res = run_script("on")
        assert res.returncode == 0, res.stderr
        assert run_script("off").returncode == 0

        # Peripheral on bottom OTG port (5101000.usb) must still block with exit 3.
        bot_dev = root / "sys/devices/platform/soc/5101000.usb/usb1/1-1"
        bot_dev.mkdir(parents=True)
        (bot_dev / "idVendor").write_text("1234\n")
        (bot_dev / "idProduct").write_text("5678\n")
        (bot_dev / "product").write_text("Bottom Stick\n")
        os.symlink(bot_dev, root / "sys/bus/usb/devices/1-1")
        res = run_script("on")
        assert res.returncode == 3 and res.stderr.strip() == "external_device_attached:Bottom Stick", res

        # 10. Device-only port (mode=device) works without /sys/class/usb_role and turns off directly.
        reset_tree(role="host")
        shutil.rmtree(root / "sys/class/usb_role/ff300000.usb-role-switch")
        dt_ports = root / "sys/firmware/devicetree/base/gizlet-usb-ports"
        (dt_ports / "port-bottom").mkdir(parents=True)
        (dt_ports / "port-bottom/label").write_bytes(b"bottom\x00")
        (dt_ports / "port-bottom/mode").write_bytes(b"device\x00")
        (dt_ports / "port-top").mkdir(parents=True)
        (dt_ports / "port-top/label").write_bytes(b"top\x00")
        (dt_ports / "port-top/mode").write_bytes(b"host\x00")
        st = json.loads(run_script("status").stdout)
        assert st["available"] is True and st["port_mode"] == "device" and st["has_dedicated_host"] is True, st
        res = run_script("on")
        assert res.returncode == 0, res.stderr
        assert gadget_udc.read_text().strip() == "ff300000.usb"
        udc_state_file.write_text("configured\n")
        res = run_script("off")
        assert res.returncode == 0, res.stderr
        assert not active_file.exists() and not awaiting_file.exists()

        # 11. Host-only board reports available=false even if usb_role exists.
        reset_tree(role="host")
        dt_ports = root / "sys/firmware/devicetree/base/gizlet-usb-ports"
        (dt_ports / "port-host").mkdir(parents=True)
        (dt_ports / "port-host/label").write_bytes(b"top\x00")
        (dt_ports / "port-host/mode").write_bytes(b"host\x00")
        st = json.loads(run_script("status").stdout)
        assert st["available"] is False and st["has_dedicated_host"] is True, st


def main():
    image, booter, config = sys.argv[1], Path(sys.argv[2]), json.loads(sys.argv[3])
    parts, _ = card.partitions(image)
    work = Path(tempfile.mkdtemp(prefix="rootfs-test-"))
    check_flash_growth(sys.argv[4], sys.argv[5], image, work)
    check_flash_update(sys.argv[4], sys.argv[5], image, work, config.get("soc_profile", "rk3326"))

    data = work / "data.ext4"
    extract(image, *parts["data"][1:], data)
    run("e2fsck", "-nf", data)
    assert output("blkid", "-p", "-s", "UUID", "-o", "value", data).strip() == config["data_uuid"], "data UUID"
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
                 "lib/libraylib.so.600", "lib/libraylib.so.620", "lib/libSDL2-2.0.so.0",
                 "lib/dri/rockchip_dri.so", "lib/dri/sun4i-drm_dri.so", "lib/dri/zink_dri.so",
                 "lib/alsa-lib/libasound_module_pcm_bluealsa.so", "lib/alsa-lib/libasound_module_ctl_bluealsa.so",
                 "share/glvnd/egl_vendor.d/50_mesa.json",
                 "share/vulkan/icd.d/panfrost_icd.json", "share/vulkan/icd.d/powervr_mesa_icd.json", "share/vulkan/icd.d/lvp_icd.json",
                 "share/doc/raylib-6.0/copyright", "share/doc/raylib-6.2/copyright", "share/doc/sdl2/copyright", "share/doc/mesa-vulkan-drivers/copyright",
                 "share/doc/libssl3t64/copyright",
                 "bin/gizlet-run", "bin/gizlet-gl-info", "bin/gizlet-vk-info", "runtime-id",
                 "share/fonts/GizletSans-Regular.ttf", "share/fonts/GizletSans-Bold.ttf",
                 "share/fonts/phosphor-icons.json", "share/fonts/NOTICE.txt",
                 "share/fonts/Atkinson-OFL.txt", "share/fonts/Noto-OFL.txt", "share/fonts/Phosphor-MIT.txt"):
        assert f"squashfs-root/{path}\n" in listing, f"runtime 1 lacks {path}"
    assert "squashfs-root/release-tag\n" not in listing, "runtime 1 must not embed a release-tag"
    runtime_id = output("unsquashfs", "-cat", runtime, "runtime-id").strip()
    assert re.fullmatch(r"r1-[0-9a-f]{8}", runtime_id), f"unexpected runtime-id: {runtime_id!r}"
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
    soc_profile = config.get("soc_profile", "rk3326")
    # Debian with systemd as init; links are read, not followed, as they point into the card.
    assert os.readlink(root / "usr/sbin/init").endswith("/systemd"), "/sbin/init is systemd"
    systemd = root / "etc/systemd/system"
    common_wants = [
        "local-fs.target.wants/gizlet-var.service", "local-fs.target.wants/gizlet-data.service",
        "multi-user.target.wants/gizlet-session.service", "multi-user.target.wants/gizlet-boot-log.service",
        "multi-user.target.wants/gizlet-power.service",
        "multi-user.target.wants/gizlet-switches.service",
        "multi-user.target.wants/gizlet-services.service",
        "multi-user.target.wants/gizlet-inbox.service",
        "sysinit.target.wants/gizlet-splash.service",
        "timers.target.wants/gizlet-late-log.timer",
    ]
    if soc_profile == "rk3326":
        common_wants.append("multi-user.target.wants/gizlet-audio-jack.service")
    for wants in common_wants:
        assert (systemd / wants).is_symlink(), f"{wants} is enabled"
    # The boot splash starts beside the early mounts and needs neither the data partition nor runtime 1.
    splash_unit = (root / "usr/lib/systemd/system/gizlet-splash.service").read_text()
    for setting in ("DefaultDependencies=no", "Before=gizlet-var.service gizlet-data.service", "Type=notify",
                    "ExecStart=/usr/lib/gizlet/gizlet-splash", "WantedBy=sysinit.target"):
        assert setting in splash_unit, f"gizlet-splash.service lacks {setting}"
    # Wi-Fi and ssh are managed by gizlet-switches.service rather than enabled in the read-only rootfs.
    for wants in ("multi-user.target.wants/ssh.service", "multi-user.target.wants/iwd.service"):
        assert not (systemd / wants).is_symlink(), f"{wants} starts at boot"
    assert (root / "usr/lib/systemd/system/ssh.service.d/gizlet.conf").is_file(), "ssh.service uses gizlet-ssh"
    data_unit = (root / "usr/lib/systemd/system/gizlet-data.service").read_text()
    assert "ExecStartPost=-/usr/lib/gizlet/gizlet-switch apply-timezone" in data_unit, "gizlet-data applies timezone"
    assert "ExecStartPost=-/usr/lib/gizlet/gizlet-switch apply-brightness" in data_unit, "gizlet-data applies brightness"
    switch_script = (root / "usr/lib/gizlet/gizlet-switch").read_text()
    assert "apply-brightness)" in switch_script, "gizlet-switch supports apply-brightness"
    for tool in (("gizlet-audio-jack", "gizlet-power") if soc_profile == "rk3326" else ("gizlet-power",)):
        assert (root / "usr/lib/gizlet" / tool).stat().st_mode & 0o111, f"{tool} is executable"
    units = root / "usr/lib/systemd/system"
    system_ui = (units / "gizlet-system-ui.service").read_text()
    for setting in ("ExecStart=/usr/lib/gizlet/launcher-release start --system-ui", "Restart=always",
                    "Before=gizlet-session.service"):
        assert setting in system_ui, f"gizlet-system-ui.service lacks {setting}"
    assert (systemd / "multi-user.target.wants/gizlet-system-ui.service").is_symlink(), "the system UI starts at boot"
    assert not (units / "gizlet-volume-keys@.service").exists(), "the system UI handles the volume keys"
    rule = (root / "usr/lib/udev/rules.d/80-gizlet-volume-keys.rules").read_text()
    assert 'SYMLINK+="input/gizlet-volume-keys"' in rule, "volume keys rule lacks symlink"
    assert "SYSTEMD_WANTS" not in rule, "the volume keys start no unit of their own"
    assert "pcm_substreams=3" in (root / "usr/lib/modprobe.d/gizlet-cast.conf").read_text(), "a loopback substream for the Bluetooth bridge"
    assert (root / "usr/bin/alsaloop").stat().st_mode & 0o111, "alsaloop bridges a Bluetooth speaker"
    if soc_profile == "rk3326":
        assert 'ATTRS{name}=="gpio-keys-vol"' in rule, "R36S volume keys lack ATTRS{name}"
        audio = (units / "gizlet-audio-jack.service.d/r36s.conf").read_text()
        for setting in ("GIZLET_AUDIO_CONTROL=Playback Mux", "GIZLET_AUDIO_HEADPHONE=HP", "GIZLET_AUDIO_SPEAKER=SPK"):
            assert setting in audio, f"R36S audio routing lacks {setting}"
        power = (units / "gizlet-power.service.d/r36s.conf").read_text()
        assert "GIZLET_POWER_NOT_CHARGING_IS_EXTERNAL=1" in power, "R36S charger quirk"
        assert "GIZLET_POWER_CRITICAL_UV=3260000" in power, "R36S critical battery voltage failsafe"
    elif soc_profile == "allwinner-h700":
        assert 'ATTRS{name}=="gpio-keys-volume"' in rule, "H700 volume keys rule must match gpio-keys-volume"
    elif soc_profile == "allwinner-a133":
        assert 'ATTRS{name}=="gpio-keys-vol"' in rule, "A133 volume keys rule must match gpio-keys-vol"
    assert (root / "usr/lib/systemd/logind.conf.d/gizlet.conf").is_file(), "gizlet-power handles the power key"
    rate = (root / "usr/lib/tmpfiles.d/gizlet-cpufreq.conf").read_text()
    assert "w /sys/devices/system/cpu/cpufreq/schedutil/rate_limit_us - - - - 10000" in rate, "schedutil rate limit"
    # bluetoothd, bluealsa and gizlet-bt-remote start when a USB controller appears (udev pulls in bluetooth.target).
    assert (systemd / "bluetooth.target.wants/bluetooth.service").is_symlink(), "bluetooth.service is enabled"
    assert (systemd / "bluetooth.target.wants/bluealsa.service").is_symlink(), "bluealsa.service is enabled"
    assert (systemd / "bluetooth.target.wants/gizlet-bt-remote.service").is_symlink(), "gizlet-bt-remote.service is enabled"
    assert not (systemd / "multi-user.target.wants/gizlet-bt-remote.service").is_symlink(), "gizlet-bt-remote starts on bluetooth.target"
    assert not (systemd / "bluetooth.target.wants/bluealsa-aplay.service").is_symlink(), "bluealsa-aplay.service is disabled"
    assert not (systemd / "multi-user.target.wants/bluealsa-aplay.service").is_symlink(), "bluealsa-aplay.service is disabled"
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
    for setting in ("UserspaceHID = true", "IdleTimeout = 0"):
        assert setting in bt_input_conf, f"/etc/bluetooth/input.conf lacks {setting}"
    bt_remote_unit = (units / "gizlet-bt-remote.service").read_text()
    assert "ExecStart=/usr/bin/gizlet bt-remote serve" in bt_remote_unit, bt_remote_unit
    bluealsa_dropin = (root / "usr/lib/systemd/system/bluealsa.service.d/gizlet.conf").read_text()
    assert "ExecStart=/usr/bin/bluealsa -S -p a2dp-source" in bluealsa_dropin, bluealsa_dropin
    assert "a2dp-sink" not in bluealsa_dropin, bluealsa_dropin
    assert os.readlink(root / "etc/asound.conf") == "/run/gizlet-asound.conf", "/etc/asound.conf points into /run"
    for tool in ("usr/libexec/bluetooth/bluetoothd", "usr/bin/bluetoothctl", "usr/bin/btmgmt",
                 "usr/bin/bluealsa", "usr/bin/bluealsa-cli", "usr/share/dbus-1/system.d/bluealsa.conf"):
        assert (root / tool).exists(), f"/{tool}"
    esp_conf = (root / "usr/lib/modprobe.d/esp-hosted.conf").read_text()
    assert "options esp32_usb radio_service=bt" in esp_conf, esp_conf
    aic_conf = (root / "usr/lib/modprobe.d/aic8800dc.conf").read_text()
    assert "options aic_load_fw aic_fw_path=/lib/firmware/aic8800" in aic_conf, aic_conf
    assert "options aic8800_fdrv ps_on=0 use_2040=0" in aic_conf, aic_conf
    cast_modprobe = (root / "usr/lib/modprobe.d/gizlet-cast.conf").read_text()
    assert "options snd-aloop index=4 pcm_substreams=3" in cast_modprobe, cast_modprobe
    castd_unit = (units / "gizlet-castd.service").read_text()
    assert "ExecStart=/usr/lib/gizlet/launcher-release start --castd" in castd_unit, castd_unit
    assert "Nice=10" in castd_unit, castd_unit
    assert not (systemd / "multi-user.target.wants/gizlet-castd.service").is_symlink(), "gizlet-castd starts on demand"
    lan_unit = (units / "gizlet-lan.service").read_text()
    assert "ExecStart=/usr/lib/gizlet/gizlet-lan serve --socket /run/gizlet/lan.sock --no-dashboard" in lan_unit, lan_unit
    assert "RuntimeDirectoryPreserve=yes" in lan_unit, lan_unit
    assert not (systemd / "multi-user.target.wants/gizlet-lan.service").is_symlink(), "gizlet-lan starts on demand"
    assert "lan) echo gizlet-lan.service" in switch_script, "gizlet-switch maps lan to gizlet-lan.service"
    assert "/data/device/settings/lan-gateway.json" in switch_script, "gizlet-switch auto-starts gizlet-lan when configured"
    if soc_profile == "rk3326":
        for route_conf in ("usr/lib/systemd/system/iwd.service.d/r36max2-route.conf",
                           "usr/lib/systemd/system/iwd.service.d/r36v30-route.conf"):
            route_text = (root / route_conf).read_text()
            assert "303a:4002" in route_text and "0bda:1a2b" in route_text, route_conf
            for directive in ("ExecStartPre=", "ExecStopPost="):
                lines = [line for line in route_text.splitlines() if line.startswith(directive)]
                assert lines and all("/run/gizlet/usb-device/active" in line for line in lines), \
                    f"{route_conf} {directive} must guard /run/gizlet/usb-device/active"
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
    assert (systemd / "multi-user.target.wants/gizlet-usb-boot-guard.service").is_symlink(), "gizlet-usb-boot-guard is enabled"
    assert not (systemd / "multi-user.target.wants/gizlet-usb-relay.service").is_symlink(), "gizlet-usb-relay starts on demand"
    usb_relay_unit = (units / "gizlet-usb-relay.service").read_text()
    assert "ExecStart=/usr/bin/gizlet usb-relay serve" in usb_relay_unit, usb_relay_unit
    assert "TimeoutStopSec=" in usb_relay_unit, usb_relay_unit
    usb_device_script = (root / "usr/lib/gizlet/gizlet-usb-device").read_text()
    assert "printf '\\n' > \"$GADGET/UDC\"" in usb_device_script, "teardown_gadget must write non-empty unbind to UDC"
    assert "/sys/bus/platform/devices/r36-wifi-power/mode" in usb_device_script, \
        "gizlet-usb-device must quiesce V30 RTL8188EU via r36-wifi-power/mode"
    assert (root / "usr/lib/gizlet/gizlet-usb-device").stat().st_mode & 0o111, "gizlet-usb-device is executable"
    check_usb_device_script(root / "usr/lib/gizlet/gizlet-usb-device")
    usb_status = json.loads(output("sh", str(root / "usr/lib/gizlet/gizlet-usb-device"), "status"))
    assert isinstance(usb_status.get("available"), bool), usb_status
    assert isinstance(usb_status.get("cable_connected"), bool), usb_status
    assert usb_status.get("mode") in ("host", "device", "awaiting_unplug"), usb_status
    for field in ("iface", "udc_state", "ipv4", "ipv6_ll", "port_label", "port_mode", "host_port_label"):
        assert usb_status.get(field) is None or isinstance(usb_status.get(field), str), usb_status
    for field in ("shares_wifi", "has_dedicated_host"):
        assert isinstance(usb_status.get(field), bool), usb_status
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
    assert os.readlink(root / "etc/localtime") == "/run/gizlet-localtime", "/etc/localtime points into /run"
    for zone in ("Etc/UTC", "Asia/Shanghai", "America/New_York"):
        assert (root / "usr/share/zoneinfo" / zone).read_bytes()[:4] == b"TZif", f"zone {zone}"
    # Each card creates its own identity at boot.
    assert not list((root / "etc/ssh").glob("ssh_host_*")), "the image carries ssh host keys"
    assert (root / "etc/machine-id").read_text() == "", "the image carries a machine ID"
    for script in ("boot-session", "gizlet-boot-device", "gizlet-lan", "gizlet-mount-data", "gizlet-runtime", "gizlet-ssh", "gizlet-setup", "gizlet-switch",
                   "gizlet-var", "save-boot-log", "gizlet-booter", "gizlet-splash", "launcher-release", "launcher/start",
                   "launcher/bin/gizlet-launcher", "launcher/bin/cli"):
        assert (root / "usr/lib/gizlet" / script).stat().st_mode & 0o111, f"/usr/lib/gizlet/{script} is executable"
    assert os.readlink(root / "usr/bin/gizlet") == "/usr/lib/gizlet/launcher-release"
    # The Launcher offers the system update channel only on a card whose boot scripts follow it.
    assert (root / "usr/lib/gizlet/features/system-channel").is_file(), "boot scripts follow the system update channel"
    check_release_rules(root)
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
    shadow = (root / "etc/shadow").read_text()
    assert "\ngizlet-home:!*:" in "\n" + shadow, "the home user has no password"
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
    # After boot the kernel keeps its messages off the LCD's console, which shows between apps.
    assert "kernel.printk = 3 " in (root / "usr/lib/sysctl.d/gizlet.conf").read_text(), "quiet console sysctl"
    assert (root / "usr/lib/systemd/system/systemd-sysctl.service").exists(), "systemd-sysctl applies sysctl.d"
    # First boot grows the data partition and its filesystem.
    for tool in ("usr/sbin/sfdisk", "usr/bin/partx", "usr/sbin/resize2fs"):
        assert (root / tool).exists(), f"/{tool}"
    for directory in ("data", "home"):
        assert (root / directory).is_dir(), f"/{directory}"
    for removed in ("media/tf2", "usr/lib/gizlet/gizlet-tf2", "usr/lib/udev/rules.d/90-gizlet-tf2.rules",
                    "usr/lib/systemd/system/gizlet-tf2@.service"):
        assert not (root / removed).exists(), f"unexpected legacy automounter: /{removed}"
    if soc_profile == "rk3326":
        for installed in ("usr/lib/gizlet/r36-mount-disk", "usr/bin/systemd-mount"):
            assert (root / installed).stat().st_mode & 0o111, f"/{installed} is executable"
        for installed in ("usr/bin/grep", "usr/lib/systemd/system/r36-disk@.service",
                          "usr/lib/systemd/system/media.mount"):
            assert (root / installed).is_file(), f"/{installed}"
    else:
        for installed in ("usr/lib/gizlet/sunxi-mount-disk", "usr/bin/systemd-mount"):
            assert (root / installed).stat().st_mode & 0o111, f"/{installed} is executable"
        for installed in ("usr/bin/grep", "usr/lib/systemd/system/sunxi-disk@.service",
                          "usr/lib/systemd/system/media.mount"):
            assert (root / installed).is_file(), f"/{installed}"
    for installed, source in zip(config["disk_rules"], sys.argv[6:], strict=True):
        assert (root / installed).read_bytes() == Path(source).read_bytes(), installed
    loader, = (root / "usr/lib/modules").glob("*/extra/aic_load_fw.ko")
    release = loader.parent.parent.name
    alias = "usb:vA69Cp88DCd0000dc00dsc00dp00icFFiscFFipFFin00"
    resolved = output("modprobe", "-d", root, "-S", release, "--show-depends", alias)
    assert resolved.index("aic_load_fw.ko") < resolved.index("aic8800_fdrv.ko")
    firmware = root / "usr/lib/firmware/aic8800"
    assert (firmware / "fmacfw_patch_8800dc_u02.bin").resolve() == (firmware / "aic8800DC/fmacfw_patch_8800dc_u02.bin")
    assert (firmware / "fmacfw_patch_8800dc_u02.bin").stat().st_size > 0
    # In-tree Wi-Fi (including all RTL8723 variants), USB Ethernet and Bluetooth modules resolve cleanly.
    expected_modules = (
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
    aloop_deps = output("modprobe", "-d", root, "-S", release, "--show-depends", "snd-aloop")
    assert "/snd-aloop.ko" in aloop_deps, f"snd-aloop missing: {aloop_deps}"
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
    for fw_rel in (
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
    ):
        resolved_fw = (fw_root / fw_rel).resolve()
        assert resolved_fw.is_relative_to(fw_root), f"firmware escapes /usr/lib/firmware: {fw_rel}"
        assert resolved_fw.is_file() and resolved_fw.stat().st_size > 0, f"missing firmware {fw_rel}"
    if soc_profile == "allwinner-h700":
        builtin = (root / "usr/lib/modules" / release / "modules.builtin").read_text()
        for driver in (
            "kernel/drivers/power/supply/axp20x_battery.ko",
            "kernel/drivers/power/supply/axp20x_usb_power.ko",
            "kernel/drivers/iio/adc/axp20x_adc.ko",
            "kernel/drivers/input/keyboard/gpio_keys.ko",
        ):
            assert driver in builtin, f"H700 kernel missing built-in driver {driver}"
    if soc_profile == "allwinner-a133":
        builtin = (root / "usr/lib/modules" / release / "modules.builtin").read_text()
        for driver in (
            "kernel/drivers/mfd/axp20x.ko",
            "kernel/drivers/mfd/axp20x-i2c.ko",
            "kernel/drivers/input/misc/axp20x-pek.ko",
            "kernel/drivers/power/supply/axp20x_battery.ko",
            "kernel/drivers/power/supply/axp20x_usb_power.ko",
            "kernel/drivers/iio/adc/axp20x_adc.ko",
            "kernel/drivers/input/keyboard/gpio_keys.ko",
            "kernel/drivers/input/joystick/trimui-i2c-joypad.ko",
            "kernel/sound/soc/sunxi/sun4i-codec.ko",
            "kernel/drivers/gpu/drm/panel/panel-generic-dsi.ko",
            "kernel/drivers/gpu/drm/sun4i/sun6i_mipi_dsi.ko",
            "kernel/drivers/pwm/pwm-sun50i-a100.ko",
        ):
            assert driver in builtin, f"A133 kernel missing built-in driver {driver}"
        for fw_rel in (
            "powervr/rogue_22.102.54.38_v1.fw",
            "powervr/rogue_22.67.54.30_v1.fw",
            "powervr/rogue_22.68.54.30_v1.fw",
            "xr829/boot_xr829.bin",
            "xr829/fw_xr829.bin",
            "xr829/sdd_xr829.bin",
        ):
            resolved_fw = (fw_root / fw_rel).resolve()
            assert resolved_fw.is_relative_to(fw_root), f"firmware escapes /usr/lib/firmware: {fw_rel}"
            assert resolved_fw.is_file() and resolved_fw.stat().st_size > 0, f"missing firmware {fw_rel}"
        xr_deps = output("modprobe", "-d", root, "-S", release, "--show-depends", "sdio:c00v0A9Ed2282")
        assert "/xradio_wlan.ko" in xr_deps, f"xradio_wlan.ko missing for XR829 SDIO modalias: {xr_deps}"
        pvr_deps = output("modprobe", "-d", root, "-S", release, "--show-depends", "powervr")
        assert "/powervr.ko" in pvr_deps, f"powervr.ko missing: {pvr_deps}"
        assert "options powervr exp_hw_support=1" in (root / "etc/modprobe.d/powervr.conf").read_text()
        pvr_sysconf = (root / "usr/lib/systemd/system.conf.d/60-gizlet-powervr.conf").read_text()
        assert "[Manager]" in pvr_sysconf and "DefaultEnvironment=PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1" in pvr_sysconf, pvr_sysconf
        assert not (root / "etc/environment.d/60-gizlet-powervr.conf").exists(), "PowerVR opt-in must configure systemd system services, not user-only environment.d"
    if soc_profile == "rk3326":
        for installed in ("usr/lib/gizlet/r36-route-audio", "usr/lib/gizlet/audio-jack.d/R36MAX2", "usr/lib/gizlet/audio-jack.d/R36SV12"):
            assert os.access(root / installed, os.X_OK), installed
    for tool in ("usr/sbin/blkid", "usr/bin/findmnt", "usr/bin/mountpoint"):
        assert (root / tool).exists(), f"/{tool}"
    for notice in config["licenses"]:
        assert (root / "usr/share/licenses" / notice).stat().st_size > 0, f"license notice {notice}"
    for package in ("libc6", "systemd", "openssh-server", "iwd", "bluez", "bluez-alsa-utils",
                    "libasound2-plugin-bluez", "usb-modeswitch", "usb-modeswitch-data", "libjim0.83"):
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
    versions and system-channel settings of launcher/src/ota/release_vectors.json under sh
    as the Launcher's tests have it answer them."""
    rules = root / "usr/lib/gizlet/release-rules"
    assert "/data/device/settings/system-channel" in rules.read_text(), "release-rules reads the system channel"
    for script in ("launcher-release", "gizlet-ota-boot", "gizlet-mount-data"):
        text = (root / "usr/lib/gizlet" / script).read_text()
        assert re.search(r"^\. /usr/lib/gizlet/release-rules$", text, re.M), f"{script} sources release-rules"
        for name in ("system_channel", "dev_channel", "valid_version", "dev_version", "version_key", "newer"):
            assert not re.search(rf"^\s*{name}\s*\(\)", text, re.M), f"{script} defines its own {name}"

    def sh(*args):
        return subprocess.run(["sh", "-c", '. "$0"; "$@"', rules, *args], capture_output=True, text=True)

    vectors = json.loads((Path(__file__).resolve().parents[4] / "launcher/src/ota/release_vectors.json").read_text())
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


if __name__ == "__main__":
    main()
