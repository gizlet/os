"""Check an Allwinner sunxi mainline-boot card image read back as a regular file.

Usage: sunxi_card_test.py IMAGE UBOOT_BIN BOOT_CMD CONFIG_JSON VALIDATOR...

CONFIG_JSON describes the board's card: MBR disk signature, partitions as
[boot flag, type, first sector, sectors], total size, the boot partition's file
names, expected boot features, console string and board profiles.
The Allwinner BootROM loads `u-boot-sunxi-with-spl.bin` (SPL eGON.BT0 + FIT
containing BL31 and U-Boot) from offset 8 KiB (sector 16).
"""

import json
from pathlib import Path
import struct
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).parent))
import card  # noqa: E402
import mainline_boot  # noqa: E402

EGON_STAMP = 0x5F0A6C39
SUNXI_SPL_OFFSET = 8 * 1024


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


def main():
    image, uboot_bin, boot_cmd, config, *validators = sys.argv[1:]
    image, uboot_bin, boot_cmd = map(Path, (image, uboot_bin, boot_cmd))
    config = json.loads(config)
    work = Path(tempfile.mkdtemp(prefix="card-test-"))
    expected_uboot = uboot_bin.read_bytes()
    with image.open("rb") as file:
        listed_models, root_option, boot = card.read_layout(file, config)
        file.seek(SUNXI_SPL_OFFSET)
        check_sunxi_spl(file.read(len(expected_uboot)), expected_uboot)
    card.unpack_boot(image, boot, config, work)
    card.check_boot_files(work, config, supports_auto=False)
    commands = boot_cmd.read_bytes()
    card.check_script((work / config["boot_files"]["script"]).read_bytes(), commands)
    models = card.check_boards(work, config, validators)
    assert listed_models == models, f"card update allowlist differs: {listed_models} != {models}"
    mainline_boot.check_boot_selection(commands, work, config, root_option, mmc_modes=[("0", "")])
    print(f"Active root {root_option}")
    files = config["boot_files"]
    card.run("sha256sum", image, work / files["kernel"], work / files["dtb"])


if __name__ == "__main__":
    main()
