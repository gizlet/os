"""Boot a Gizlet OS card image on QEMU virt and exercise installation and recovery.

Usage: qemu_test.py IMAGE KERNEL_NAME FLASH_SH FLASH_CARD_SH PACK_RELEASE_SH --bun BUN_BIN
       [OTA_FIXTURE_SH | os_ota | print | inbox | migrate_v2]

KERNEL_NAME is the kernel file on the card's boot partition. The kernel boots
the card's SquashFS partition, which the test finds through the MBR, with
systemd. The build VM's OpenSSH client logs in to the guest's sshd over a
forwarded virtio-net port.

This only picks the suite. What the suites check is in qemu/, one module per
subject.
"""

import os
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).parent))
from qemu import boot, direct_install, guest, inbox, os_ota, ota, printing, services, storage_v2  # noqa: E402

if __name__ == "__main__":
    bun_bin = None
    positional = []
    idx = 1
    while idx < len(sys.argv):
        if sys.argv[idx] == "--bun" and idx + 1 < len(sys.argv):
            bun_bin = Path(sys.argv[idx + 1]).resolve()
            idx += 2
        else:
            positional.append(sys.argv[idx])
            idx += 1
    assert bun_bin is not None and bun_bin.is_file(), "missing --bun path"
    with tempfile.TemporaryDirectory(dir=os.environ.get("TEST_TMPDIR")) as temp:
        temp_path = Path(temp)
        guest.TEST_TOOLS_IMAGE = guest.build_test_tools_image(bun_bin, temp_path)
        common = (Path(positional[0]).resolve(), positional[1], positional[2], positional[3], Path(positional[4]))
        if len(positional) == 6 and positional[5] == "print":
            printing.print_scenarios(*common[:4], temp_path)
        elif len(positional) == 6 and positional[5] == "inbox":
            inbox.inbox_scenarios(*common, temp_path)
            direct_install.direct_install_scenarios(*common[:4], temp_path)
        elif len(positional) == 6 and positional[5] == "migrate_v2":
            storage_v2.migrate_v2_scenarios(*common[:4], temp_path)
        elif len(positional) == 6 and positional[5] == "os_ota":
            os_ota.os_base_ota_scenarios(*common, temp_path)
        elif len(positional) == 6:
            ota.ota_scenarios(*common, Path(positional[5]), temp_path)
        else:
            # Only the boot suite's services listen on the socket helper.
            services.SOCK_LISTEN_BIN = services.build_sock_listen_bin(temp_path)
            boot.scenarios(*common, temp_path)
