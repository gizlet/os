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
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).parent))
import card  # noqa: E402
import mainline_boot  # noqa: E402

RK_UBOOT_OFFSET = 32 * 1024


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


def main():
    image, uboot_bin, boot_cmd, config, *validators = sys.argv[1:]
    image, uboot_bin, boot_cmd = map(Path, (image, uboot_bin, boot_cmd))
    config = json.loads(config)
    work = Path(tempfile.mkdtemp(prefix="card-test-"))
    expected_uboot = uboot_bin.read_bytes()
    with image.open("rb") as file:
        listed_models, root_option, boot = card.read_layout(file, config)
        file.seek(RK_UBOOT_OFFSET)
        check_rockchip_uboot(file.read(len(expected_uboot)), expected_uboot, boot[0])
    card.unpack_boot(image, boot, config, work)
    card.check_boot_files(work, config, supports_auto=False)
    commands = boot_cmd.read_bytes()
    card.check_script((work / config["boot_files"]["script"]).read_bytes(), commands)
    models = card.check_boards(work, config, validators)
    assert listed_models == models, f"card update allowlist differs: {listed_models} != {models}"
    # Verify both TF1=mmc1 (RG353V/P/M with eMMC on mmc0) and TF1=mmc0 (RG353VS/PS without eMMC),
    # both when bootstd sets devnum and when boot.scr probes mmc 1:1 / mmc 0:1.
    mmc_modes = [("1", "1"), ("1", ""), ("0", "0"), ("0", "")]
    mainline_boot.check_boot_selection(commands, work, config, root_option, mmc_modes)
    print(f"Active root {root_option}")
    files = config["boot_files"]
    card.run("sha256sum", image, work / files["kernel"], work / files["dtb"])


if __name__ == "__main__":
    main()
