"""The migration suite: the four-partition card and moving a three-partition one to it."""

import os
import shutil
import subprocess

import card

from .guest import PROMPT, boot, expect_lines
from .card_files import check_4part_host_fs


def migrate_v2_scenarios(image, kernel_name, flash, flash_card, work):
    """Exercises all TF1 4-partition storage-v2 boot paths and offline 3->4 migration in QEMU:
      1. Path A: Raw 464 MiB image cold-booted on 16 GiB (p3=2 GiB) and 64 GiB (p3=4 GiB) cards.
      2. Path D: Legacy 3-partition 16 GiB card (meta_bg,^resize_inode) without .req stays 3-partition.
      3. Path C pre-flight gate: insufficient p4 space aborts cleanly, deletes .req, logs error, 0 changes.
      4. Path C offline 3->4 migration: shrinks ext4, relabels GIZLETVAR, atomic MBR, mkfs.exfat,
         dual-layer RO /media/tf1 + 0700 /run/gizlet/tf1-rw sandbox enforcement, preserves data & SSH key.
      5. Path B crash recovery: power loss after MBR write before mkfs.exfat recovers cleanly on reboot.
      6. flash.sh --update on a 4-partition card preserves both p3 and p4 completely intact.
    """
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)

    # 1. Path A: raw compact 464 MiB image on 16 GiB and 64 GiB sparse disks.
    for gib, expected_p3_mib in ((16, 2048), (64, 4096)):
        fresh = work / f"fresh-{gib}g.img"
        shutil.copyfile(image, fresh)
        os.truncate(fresh, gib << 30)
        with boot(fresh, kernel, root, tools=False) as console:
            console.expect(PROMPT)
            expect_lines(
                console,
                "test \"$(readlink /data)\" = /var/lib/gizlet && echo symlink-ok; "
                "test -f /run/gizlet-tf1.ready && test -d /media/tf1/apps && test -d /media/tf1/shared && test -d /media/tf1/roms && test -f /var/lib/gizlet/device/settings/tf1-roms-seeded && echo tf1-ok; "
                "test -f /media/tf1/apps/README.md && cmp -s /usr/lib/gizlet/apps-README.md /media/tf1/apps/README.md && echo apps-readme-ok; "
                "test -f /media/tf1/shared/launcher/README.md && cmp -s /usr/lib/gizlet/launcher-audio-readme.md /media/tf1/shared/launcher/README.md && echo launcher-readme-ok; "
                "test \"$(stat -c %a /run/gizlet/tf1-rw)\" = 700 && echo guard-0700; "
                "(touch /media/tf1/nope 2>/dev/null && echo bad-rw || echo ro-enforced); "
                "printf 'fresh-ok\\n' > /run/gizlet/tf1-rw/mnt/shared/probe.txt && cat /media/tf1/shared/probe.txt",
                b"symlink-ok", b"tf1-ok", b"apps-readme-ok", b"launcher-readme-ok", b"guard-0700", b"ro-enforced", b"fresh-ok",
            )
            console.stop(clean=True)
        check_4part_host_fs(fresh, work, expected_p3_mib)
        if gib == 16:
            # 1b. Path A fresh-card interruption recovery: zero p4 header + leave
            #     gizlet-init-v2.pending on p1 (simulating power loss after MBR write
            #     before mkfs.exfat) and verify next boot recovers without .req.
            fresh_parts, _ = card.partitions(fresh)
            fresh_boot_off = fresh_parts["boot"][1]
            fresh_p4_off = fresh_parts["tf1"][1]
            with fresh.open("r+b") as target:
                target.seek(fresh_p4_off)
                target.write(bytes(65536))
            init_marker = work / "init.pending"
            init_marker.write_text("")
            subprocess.run(["mcopy", "-o", "-i", f"{fresh}@@{fresh_boot_off}", init_marker, "::gizlet-init-v2.pending"], check=True)
            with boot(fresh, kernel, root, tools=False) as console:
                console.expect(PROMPT, timeout=180)
                expect_lines(
                    console,
                    "grep -q 'recovered interrupted fresh-card init: formatted GIZLETDATA' /run/gizlet-boot.log && echo init-recovered; "
                    "test -f /run/gizlet-tf1.ready && test -d /media/tf1/apps && test -d /media/tf1/shared && test -d /media/tf1/roms && echo tf1-ready",
                    b"init-recovered", b"tf1-ready",
                )
                console.stop(clean=True)
            check_4part_host_fs(fresh, work, expected_p3_mib)
            fresh_listing = subprocess.run(["mdir", "-b", "-i", f"{fresh}@@{fresh_boot_off}", "::"],
                                           check=True, capture_output=True, text=True).stdout.lower()
            assert "gizlet-init-v2.pending" not in fresh_listing, f"init marker still present: {fresh_listing}"
            print("Path A interruption recovery: unformatted p4 recovered via gizlet-init-v2.pending")
        fresh.unlink()
        print(f"Path A ({gib} GiB raw image): initialized p3={expected_p3_mib} MiB GIZLETVAR + p4 GIZLETDATA exFAT")

    # 2. Construct a realistic legacy 3-partition 16 GiB card (p3 fills all 16 GiB, label GIZLETDATA,
    #    built with the real sdcard.cfg ext4 layout meta_bg,^resize_inode) by flashing a copy of image
    #    with storage-v2 stripped from p1/features so flash.sh stretches p3 to the full 16 GiB.
    legacy_img = work / "legacy-v1-src.img"
    shutil.copyfile(image, legacy_img)
    legacy_feat = work / "legacy-features"
    legacy_feat.write_text("card-inbox\ncard-install\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_img}@@{parts['boot'][1]}", legacy_feat, "::features"], check=True)
    legacy_card = work / "legacy-16g.img"
    subprocess.run(["bash", flash_card, flash, legacy_img, legacy_card, str(16 << 30)], check=True)
    legacy_img.unlink()
    # Now update the card's p1+p2 to the new storage-v2 image (Step 1 of the upgrade flow),
    # leaving p3 stretched across the full 16 GiB as a legacy 3-partition card.
    subprocess.run(["bash", flash_card, "--update", flash, image, legacy_card], check=True)

    # Boot Path D (no .req): verify 3-partition layout is untouched, seed test files & 0600 SSH key.
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT)
        expect_lines(
            console,
            "test ! -e /run/gizlet-tf1.ready && echo no-tf1; "
            "e2label \"$(findmnt -n -o SOURCE /var/lib/gizlet)\" GIZLETDATA && "
            "mkdir -p /var/lib/gizlet/device/settings/ssh /var/lib/gizlet/device/shared/dev.test.app && "
            "printf 'keep-settings\\n' > /var/lib/gizlet/device/settings/keep.txt && "
            "printf 'secret-key\\n' > /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key && "
            "chmod 0600 /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key && "
            "printf 'shared-payload\\n' > /var/lib/gizlet/device/shared/dev.test.app/data.bin && "
            "printf 'profile-save\\n' > /home/save.txt && sync && echo legacy-seeded",
            b"no-tf1", b"legacy-seeded",
        )
        console.stop()
    legacy_parts, _ = card.partitions(legacy_card)
    assert "tf1" not in legacy_parts, f"Path D must not create p4: {legacy_parts}"
    print("Path D: legacy 3-partition 16 GiB card boots untouched without .req")

    # 3. Path C negative pre-flight gate: target_p3_mib=16000 leaves < 512 MiB for p4.
    boot_off = legacy_parts["boot"][1]
    bad_req = work / "bad.req"
    bad_req.write_text("version=1\ntarget_p3_mib=16000\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", bad_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT)
        expect_lines(
            console,
            "test ! -e /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo gate-aborted-cleanly",
            b"gate-aborted-cleanly",
        )
        console.stop()
    assert "tf1" not in card.partitions(legacy_card)[0], "aborted migration must not modify MBR"
    req_listing = subprocess.run(["mdir", "-b", "-i", f"{legacy_card}@@{boot_off}", "::"],
                                 check=True, capture_output=True, text=True).stdout.lower()
    assert "gizlet-migrate-v2.req" not in req_listing, f"aborted .req still present: {req_listing}"
    mig_log = subprocess.run(["mtype", "-i", f"{legacy_card}@@{boot_off}", "::gizlet-migrate-v2.log"],
                             check=True, capture_output=True, text=True).stdout
    assert "status=error" in mig_log and "reason=insufficient_disk_space" in mig_log, mig_log
    print("Path C gate: insufficient p4 space rejected cleanly with 0 modifications")

    # 4. Path C happy path: offline shrink p3 (16 GiB -> 2 GiB), atomic MBR, mkfs.exfat, Stage 5 migration, sandbox checks.
    good_req = work / "good.req"
    good_req.write_text("version=1\ntarget_p3_mib=2048\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", good_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT, timeout=300)
        expect_lines(
            console,
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && test -d /media/tf1/roms && test -f /var/lib/gizlet/device/settings/tf1-roms-seeded && echo stage5-done; "
            "cat /media/tf1/shared/dev.test.app/data.bin; "
            "test ! -e /var/lib/gizlet/device/shared/dev.test.app && echo old-shared-removed; "
            "cat /var/lib/gizlet/device/settings/keep.txt; "
            "cat /home/save.txt; "
            "test \"$(stat -c %a /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key)\" = 600 && "
            "cat /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key; "
            "test -x /var/lib/gizlet/device/runtime/1/bin/gizlet-run && echo rt1-ok; "
            "setpriv --reuid=20000 --regid=1000 --clear-groups sh -c "
            "'ls /run/gizlet/tf1-rw/mnt 2>/dev/null && echo leak-rw || echo tf1-rw-denied; "
            "touch /media/tf1/evil 2>/dev/null && echo leak-root || echo root-ro; "
            "touch /media/tf1/apps/evil 2>/dev/null && echo leak-apps || echo apps-ro'",
            b"stage5-done", b"shared-payload", b"old-shared-removed",
            b"keep-settings", b"profile-save", b"secret-key", b"rt1-ok",
            b"tf1-rw-denied", b"root-ro", b"apps-ro",
        )
        console.stop(clean=True)
    migrated_parts = check_4part_host_fs(legacy_card, work, 2048)
    post_mig_listing = subprocess.run(["mdir", "-b", "-i", f"{legacy_card}@@{boot_off}", "::"],
                                      check=True, capture_output=True, text=True).stdout.lower()
    assert "gizlet-migrate-v2.req" not in post_mig_listing, f"completed .req still present: {post_mig_listing}"
    post_mig_log = subprocess.run(["mtype", "-i", f"{legacy_card}@@{boot_off}", "::gizlet-migrate-v2.log"],
                                  check=True, capture_output=True, text=True).stdout
    assert "status=ok" in post_mig_log, post_mig_log
    print("Path C (16 GiB legacy -> 4-part): shrunk p3 to 2048 MiB, formatted p4 exFAT, Stage 5+6 & sandbox verified")

    # 5a. Path B crash recovery (dirty existing exFAT during Stage 5): NEVER reformat!
    #     Flip VolumeFlags dirty bit (0x0002 at offset 0x6A) in the main exFAT boot sector
    #     and update the 11-sector boot checksum so fsck.exfat -n flags the volume dirty,
    #     restore status=stage4_ok + .req, and verify fsck.exfat -p repairs WITHOUT wiping
    #     already-migrated files on p4!
    p4_off = migrated_parts["tf1"][1]
    with legacy_card.open("r+b") as target:
        target.seek(p4_off)
        boot_region = bytearray(target.read(12 * 512))
        flags = int.from_bytes(boot_region[0x6A:0x6C], "little") | 0x0002
        boot_region[0x6A:0x6C] = flags.to_bytes(2, "little")
        # Recompute exFAT 11-sector boot checksum (skipping VolumeFlags 0x6A..0x6B & PercentInUse 0x70).
        checksum = 0
        for idx in range(11 * 512):
            if idx in (0x6A, 0x6B, 0x70):
                continue
            checksum = ((((checksum & 1) << 31) | (checksum >> 1)) + boot_region[idx]) & 0xFFFFFFFF
        ck_bytes = checksum.to_bytes(4, "little")
        boot_region[11 * 512 : 12 * 512] = ck_bytes * (512 // 4)
        target.seek(p4_off)
        target.write(boot_region)
    stage4_log = work / "stage4.log"
    stage4_log.write_text("status=stage4_ok\ntarget_p3_mib=2048\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", stage4_log, "::gizlet-migrate-v2.log"], check=True)
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", good_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT, timeout=180)
        expect_lines(
            console,
            "(grep -q 'formatted GIZLETDATA' /run/gizlet-boot.log && echo bad-reformat || echo preserved-exfat); "
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo stage5-resumed; "
            "cat /media/tf1/shared/dev.test.app/data.bin",
            b"preserved-exfat", b"stage5-resumed", b"shared-payload",
        )
        console.stop(clean=True)
    check_4part_host_fs(legacy_card, work, 2048)
    print("Path B dirty exFAT recovery: preserved migrated files without reformatting")

    # 5b. Path B crash recovery (truly unformatted p4 before mkfs.exfat): zero p4 header,
    #     remove gizlet-migrate-v2.log (no status=stage4_ok), keep .req -> formats cleanly.
    with legacy_card.open("r+b") as target:
        target.seek(p4_off)
        target.write(bytes(65536))
    subprocess.run(["mdel", "-i", f"{legacy_card}@@{boot_off}", "::gizlet-migrate-v2.log"], check=True)
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", good_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT, timeout=180)
        expect_lines(
            console,
            "grep -q 'recovered interrupted storage-v2 migration: formatted GIZLETDATA' /run/gizlet-boot.log && echo recovered; "
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && test -d /media/tf1/roms && echo stage5-finished; "
            "rmdir /run/gizlet/tf1-rw/mnt/roms && "
            "printf 'survives-update\\n' > /run/gizlet/tf1-rw/mnt/shared/keep.txt && "
            "printf 'stale-apps-readme\\n' > /run/gizlet/tf1-rw/mnt/apps/README.md && "
            "printf 'stale-readme\\n' > /run/gizlet/tf1-rw/mnt/shared/launcher/README.md && "
            "printf 'custom-bgm\\n' > /run/gizlet/tf1-rw/mnt/shared/launcher/bgm.mp3 && "
            "sync && cat /media/tf1/shared/keep.txt",
            b"recovered", b"stage5-finished", b"survives-update",
        )
        console.stop(clean=True)
    check_4part_host_fs(legacy_card, work, 2048)
    print("Path B crash recovery: interrupted post-MBR boot recovered mkfs.exfat cleanly")

    # 6. flash.sh --update on the 4-partition card keeps both p3 and p4 intact,
    #    force-updates shared/launcher/README.md and leaves user files in shared/launcher/ untouched.
    subprocess.run(["bash", flash_card, "--update", flash, image, legacy_card], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /var/lib/gizlet/device/settings/keep.txt; cat /media/tf1/shared/keep.txt; "
            "test ! -e /media/tf1/roms && echo roms-stay-removed; "
            "cmp -s /usr/lib/gizlet/apps-README.md /media/tf1/apps/README.md && echo apps-readme-refreshed; "
            "cmp -s /usr/lib/gizlet/launcher-audio-readme.md /media/tf1/shared/launcher/README.md && echo readme-refreshed; "
            "cat /media/tf1/shared/launcher/bgm.mp3",
            b"keep-settings", b"survives-update", b"roms-stay-removed", b"apps-readme-refreshed", b"readme-refreshed", b"custom-bgm",
        )
        console.stop(clean=True)
    check_4part_host_fs(legacy_card, work, 2048)
    legacy_card.unlink()
    print("4-partition flash.sh --update preserved both p3 and p4 intact")
