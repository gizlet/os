"""Exercise the installed USB storage helpers without privileges or physical disks."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(root):
    lib = root / "usr/lib"
    rule = (lib / "udev/rules.d/90-gizlet-usb-storage.rules").read_text()
    for required in ('ACTION=="add|change"', 'SUBSYSTEM=="block"', 'KERNEL=="sd[a-z]*"', 'SUBSYSTEMS=="usb"',
                     'ATTR{size}=="0", ENV{SYSTEMD_READY}="0"',
                     'ENV{ID_FS_TYPE}=="vfat|exfat|ext4|ntfs"', 'ENV{SYSTEMD_WANTS}+="gizlet-usb-storage@%k.service"'):
        assert required in rule, required
    # Both disk and partition events reach the helper through their USB ancestor.
    # The SCSI disk driver is not the USB interface driver.
    match, = [line for line in rule.splitlines() if line.endswith('ENV{.GIZLET_USB_STORAGE}="1"')]
    assert 'SUBSYSTEM=="block", KERNEL=="sd[a-z]*", SUBSYSTEMS=="usb"' in match
    assert 'DRIVER==' not in match and 'DRIVERS==' not in match
    assert 'ACTION=="change", ENV{DEVTYPE}=="disk", ENV{DISK_MEDIA_CHANGE}=="1"' in rule
    assert 'systemctl --no-block start gizlet-usb-change@%k-$env{DISKSEQ}.service' in rule
    change = (lib / "systemd/system/gizlet-usb-change@.service").read_text()
    assert "ExecStart=/usr/lib/gizlet/gizlet-usb-storage change %i" in change
    service = (lib / "systemd/system/gizlet-usb-storage@.service").read_text()
    for required in ("BindsTo=dev-%i.device", "Requires=media.mount", "RemainAfterExit=yes",
                     "ExecStart=/usr/lib/gizlet/gizlet-usb-storage mount %i",
                     "ExecStopPost=/usr/lib/gizlet/gizlet-usb-storage remove %i"):
        assert required in service, required
    storage = lib / "gizlet/gizlet-usb-storage"
    eject = lib / "gizlet/gizlet-usb-eject"
    assert os.access(storage, os.X_OK) and os.access(eject, os.X_OK)

    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp).resolve()
        block = work / "sys/class/block"
        media = work / "media"
        state = work / "run/gizlet-usb"
        dev = work / "dev"
        info = work / "proc/self/mountinfo"
        swaps = work / "proc/swaps"
        log = work / "umount.log"
        for directory in (work / "bin", block, media, dev / "block", info.parent):
            directory.mkdir(parents=True)
        info.write_text("1 0 179:2 / / ro - squashfs /dev/root ro\n")
        swaps.write_text("Filename Type Size Used Priority\n")
        log.touch()

        def write_exec(path, text):
            path.write_text(text)
            path.chmod(0o755)

        # Redirect only the installed script's path constants and block-file
        # check. The real service has no environment overrides or test mode.
        script = storage.read_text().replace("PATH=/usr/sbin:", 'PATH="$ROOT/bin":/usr/sbin:')
        for key in ("sys", "dev", "media", "state", "mountinfo", "swaps"):
            assert f"\n{key}=/" in script
            script = script.replace(f"\n{key}=/", f'\n{key}="$ROOT"/')
        write_exec(work / "storage", script.replace("-b $dev/$name", "-f $dev/$name"))
        write_exec(work / "eject", eject.read_text().replace("/usr/lib/gizlet/gizlet-usb-storage", '"$ROOT/storage"'))
        write_exec(work / "bin/flock", '#!/bin/sh\n[ "$1" = 9 ]\n')
        write_exec(work / "bin/blkid", '''#!/bin/sh
[ "$1 $2 $3 $4 $5" = "-p -o value -s TYPE" ] || exit 2
[ ! -f "$ROOT/ambiguous" ] || exit 8
echo "$6" >> "$ROOT/probes"
cat "$6"
''')
        write_exec(work / "bin/systemctl", '''#!/bin/sh
echo "$*" >> "$ROOT/restarts"
''')
        write_exec(work / "bin/mount", '''#!/bin/sh
set -eu
[ "$1 $2 $4" = "-i -t -o" ]
[ ! -f "$ROOT/fail" ] || exit 32
name=${6##*/}
read -r devno < "$ROOT/sys/class/block/$name/dev"
opts=$5
if [ -f "$ROOT/unsafe" ]; then opts=rw; fi
id=$((100 + ${devno#*:}))
echo "$id 1 $devno / $7 $opts shared:2 - $3 $6 ro" >> "$ROOT/proc/self/mountinfo"
''')
        write_exec(work / "bin/umount", '''#!/bin/sh
set -eu
echo "$*" >> "$ROOT/umount.log"
if [ "$1" = -l ]; then shift; else [ ! -f "$ROOT/busy-${2##*/}" ] || exit 32; fi
[ "$1" = -- ] && [ "$#" -eq 2 ]
info=$ROOT/proc/self/mountinfo
awk -v dst="$2" '$5 != dst' "$info" > "$info.new"
mv "$info.new" "$info"
''')

        def run(action, name, *args, ok=True):
            cmd = [work / "eject"] if action == "eject" else [work / "storage", action]
            result = subprocess.run([*cmd, name, *args], env=dict(os.environ, ROOT=str(work)), capture_output=True, text=True)
            assert (result.returncode == 0) == ok, (action, name, args, result.returncode, result.stderr)

        def disk(name, minor, fs, driver="usb-storage", partitions=()):
            interface = work / f"sys/devices/usb1/1-{minor}/1-{minor}:1.0"
            node = interface / f"host0/target0:0:0/0:0:0:0/block/{name}"
            node.mkdir(parents=True)
            target = work / "sys/bus/usb/drivers" / driver
            target.mkdir(parents=True, exist_ok=True)
            (interface / "driver").symlink_to(target)
            scsi_driver = work / "sys/bus/scsi/drivers/sd"
            scsi_driver.mkdir(parents=True, exist_ok=True)
            (node.parent.parent / "driver").symlink_to(scsi_driver)
            (node / "diskseq").write_text(f"{minor + 1}\n")
            for index, kind in [(0, fs), *partitions]:
                vol = name + (str(index) if index else "")
                part = node / vol if index else node
                (part / "holders").mkdir(parents=True)
                if index:
                    (part / "partition").write_text(f"{index}\n")
                (block / vol).symlink_to(part)
                (dev / vol).write_text(kind + "\n")
                number = f"8:{minor + index}"
                (dev / "block" / number).symlink_to(dev / vol)
                (part / "dev").write_text(number + "\n")
                (part / "size").write_text("65536\n")

        disk("sda", 0, "vfat", partitions=((1, "vfat"), (2, "exfat"), (10, "ext4")))
        disk("sdb", 16, "ntfs", driver="uas")
        disk("sdaa", 32, "vfat")
        disk("sdc", 48, "vfat", driver="other")
        disk("sdd", 64, "iso9660")
        for wrong in ("../sda", "sda0", "sda1/..", "mmcblk0p1", "sdc", "sr0", "sda1\n"):
            run("mount", wrong, ok=False)
        run("mount", "sdd")
        run("mount", "sda")  # Has partitions, despite a stray FAT signature.
        for flag in ("ambiguous", "fail", "unsafe"):
            (work / flag).touch()
            run("mount", "sdb", ok=flag == "ambiguous")
            (work / flag).unlink()
            assert not (state / "sdb.mount").exists()
        assert len(info.read_text().splitlines()) == 1 and not list(media.iterdir())
        log.write_text("")
        (media / "usb-sda1").symlink_to(media)
        run("mount", "sda1", ok=False)
        (media / "usb-sda1").unlink()
        safe = info.read_text()
        info.write_text(safe + "3 1 8:2 / /data rw - ext4 /dev/root rw\n")
        run("mount", "sda1", ok=False)
        info.write_text(safe)
        swaps.write_text(f"{dev}/sda2 partition 100 0 -2\n")
        run("mount", "sda1", ok=False)
        swaps.write_text("")
        (block / "sda/holders/dm-0").touch()
        run("mount", "sda1", ok=False)
        (block / "sda/holders/dm-0").unlink()

        for vol, kind in (("sda1", "vfat"), ("sda2", "exfat"), ("sda10", "ext4"), ("sdb", "ntfs3"), ("sdaa", "vfat")):
            run("mount", vol)
            run("mount", vol)  # Duplicate event.
            entry, = [line for line in info.read_text().splitlines() if line.split()[4] == str(media / f"usb-{vol}")]
            options = set(entry.split()[5].split(","))
            assert {"ro", "nodev", "nosuid", "noexec", "nosymfollow"} <= options
            assert not options.intersection(("rw", "force"))
            if kind == "ext4":
                assert "noload" in options
            else:
                assert {"fmask=0333", "dmask=0222"} <= options
            assert entry.endswith(f" - {kind} {dev}/{vol} ro")

        token = (state / "sda1.mount").read_text().strip()
        assert token == "1:101"
        for args in ((), ("2:101",), ("1:999",)):
            run("eject", "sda1", *args, ok=False)
        before = info.read_text()
        info.write_text(before + f"999 1 8:2 / /other ro - exfat {dev}/sda2 ro\n")
        run("eject", "sda1", token, ok=False)
        info.write_text(before)
        marker = state / "sda2.mount"
        marker.write_text("2:102\n")
        run("eject", "sda1", token, ok=False)
        marker.write_text("1:102\n")
        # A private game namespace or a service bind still references a sibling
        # even if a plain unmount in the host namespace would succeed.
        other = work / "proc/321/mountinfo"
        other.parent.mkdir()
        other.write_text(f"901 1 8:2 / /media/usb-sda2 ro - exfat {dev}/sda2 ro\n")
        run("eject", "sda1", token, ok=False)
        other.write_text(f"902 1 8:2 /roms /app/game ro master:9 - exfat {dev}/sda2 ro\n")
        run("eject", "sda1", token, ok=False)
        other.write_text(f"903 1 8:2 / {media}/usb-sda2 ro master:9 - exfat {dev}/sda2 ro\n")
        assert not log.read_text()
        busy = work / "busy-usb-sda10"
        busy.touch()
        run("eject", "sda1", token, ok=False)
        assert info.read_text() == before and not (state / "sda.ejected").exists()
        busy.unlink()
        (state / "sda1.index-1-101").touch()
        (state / "sdb.index-17-116").touch()
        run("eject", "sda1", token)
        assert not (state / "sda1.index-1-101").exists()
        assert (state / "sdb.index-17-116").exists()
        assert all(line.startswith("-- ") for line in log.read_text().splitlines())
        for vol in ("sda1", "sda2", "sda10"):
            run("mount", vol)  # A queued add/change must not undo an eject.
            assert not (state / f"{vol}.mount").exists() and not (media / f"usb-{vol}").exists()
        assert (state / "sdb.mount").exists() and (state / "sdaa.mount").exists()
        (block / "sda/diskseq").write_text("70\n")
        run("mount", "sda1")
        run("eject", "sda1", token, ok=False)  # Same kernel name and recycled mount ID.
        run("remove", "sda1")  # Delayed stop with a new device present.
        assert (state / "sda1.mount").read_text() == "70:101\n"
        # A reader can report new media before dropping its old partitions.
        # Parent and child nodes remain nonzero and the other disks stay live.
        run("mount", "sda2")
        (state / "sda1.index-70-101").touch()
        (work / "probes").write_text("")
        run("change", "sda1-70", ok=False)
        run("change", "sda-70")
        assert not (work / "probes").read_text()
        (block / "sda/diskseq").write_text("72\n")
        run("change", "sda-70")  # Delayed event for the old medium.
        assert (state / "sda1.mount").exists() and (state / "sda2.mount").exists()
        run("change", "sda-72")
        run("change", "sda-72")  # Reprobe only once, even if duplicated.
        assert (work / "probes").read_text() == f"{dev}/sda\n"
        assert not (work / "restarts").exists()
        assert not (state / "sda1.index-70-101").exists()
        assert not (media / "usb-sda1").exists() and not (media / "usb-sda2").exists()
        assert (state / "sdaa.mount").exists() and (state / "sdb.mount").exists()
        run("mount", "sda1")  # The fresh partition add after the scan.
        run("change", "sda-72")
        assert (state / "sda1.mount").read_text() == "72:101\n"
        run("eject", "sdaa", "33:132")
        (block / "sdb/diskseq").write_text("73\n")
        run("change", "sdb-73")  # Whole-disk replacement without an empty state.
        assert (work / "restarts").read_text() == "--no-block restart gizlet-usb-storage@sdb.service\n"
        run("mount", "sdb")
        # Eject leaves the whole-disk systemd unit active but no mount marker.
        # A reader can report a replacement without an intervening empty state.
        run("eject", "sdb", "73:116")
        (work / "restarts").write_text("")
        run("change", "sdb-73")
        run("mount", "sdb")
        assert not (work / "restarts").read_text() and not (state / "sdb.mount").exists()
        (block / "sdb/diskseq").write_text("74\n")
        run("change", "sdb-73")
        assert not (work / "restarts").read_text()
        run("change", "sdb-74")
        run("change", "sdb-74")
        assert (work / "restarts").read_text() == "--no-block restart gizlet-usb-storage@sdb.service\n"
        run("mount", "sdb")
        assert (state / "sdb.mount").read_text() == "74:116\n"
        # Empty readers keep their whole-disk node until physically unplugged.
        (block / "sdb/size").write_text("0\n")
        run("remove", "sdb")
        assert not (media / "usb-sdb").exists()
        (block / "sdb/size").write_text("65536\n")
        (block / "sdb/diskseq").write_text("71\n")
        run("mount", "sdb")
        (block / "sdb").unlink()
        (work / "busy-usb-sdb").touch()
        run("remove", "sdb")
        assert log.read_text().endswith(f"-l -- {media}/usb-sdb\n")
        assert not (media / "usb-sdb").exists() and not (state / "sdb.mount").exists()
        assert (media / "usb-sda1").exists()
    print("USB storage: hotplug, read-only filesystems, disk identity, eject and unplug checks passed")


if __name__ == "__main__":
    check(Path(sys.argv[1]))
