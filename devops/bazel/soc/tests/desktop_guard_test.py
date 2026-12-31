"""Offline QEMU test of the real guest systemd, gizlet run and cgroup v2.

Run on the card-test runner with an uncompressed IMAGE and KERNEL_NAME on its
boot partition. Only a disposable, offline QEMU snapshot sees the fixture.
"""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).parent))
import card  # noqa: E402
from qemu.guest import PROMPT, Console, expect_lines, send  # noqa: E402
from qemu.packages import gzl, rootfs_image  # noqa: E402

APP = "dev.example.desktop"
GUARDED_APP = "dev.example.home"
UNIT = f"gizlet-desktop-{APP}.scope"
SCOPE = f"/sys/fs/cgroup/system.slice/{UNIT}"
GUARDED_UNIT = f"gizlet-desktop-{GUARDED_APP}.scope"
GUARDED_SCOPE = f"/sys/fs/cgroup/system.slice/{GUARDED_UNIT}"
NOTICE = "/run/gizlet-desktop-notice.json"


def fixture(rootfs, pack=None):
    manifest = {
        "schema": 3, "kind": "app", "id": APP, "name": "Desktop guard fixture",
        "version": "0.1.0", "runtime": 1, "target": "aarch64-unknown-linux-gnu",
        "tier": "lite", "entry": "bin/probe", "rootfs": "desktop.sqfs",
        "desktop_session": "container",
    }
    if pack is not None:
        manifest.update(schema=5, version="0.1.1", assets=[
            {"name": "art", "mount": "art", "size": len(pack), "sha256": hashlib.sha256(pack).hexdigest(),
             "required": True, "download": True},
            {"name": "note", "kind": "file", "mount": "manual/note.txt", "required": False, "download": False},
        ])
    script = Path(__file__).with_name("desktop_guard_fixture.sh").read_bytes()
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644),
                "bin/probe": (script, 0o755), "desktop.sqfs": (rootfs, 0o644)})


def guarded_fixture():
    manifest = {
        "schema": 3, "kind": "app", "id": GUARDED_APP, "name": "Guarded desktop launcher fixture",
        "version": "0.1.0", "runtime": 1, "target": "aarch64-unknown-linux-gnu",
        "tier": "lite", "entry": "bin/probe",
        "desktop_session": "guarded",
        "permissions": ["apps.read", "apps.launch"],
    }
    script = Path(__file__).with_name("desktop_guard_fixture.sh").read_bytes()
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644),
                "bin/probe": (script, 0o755)})


@contextmanager
def boot(image, kernel, root, mib, work):
    # Never modify the supplied card image or attach the guest to a network.
    # Keep systemd runnable alongside the CLI during early boot. The real
    # supervisor deadlines and all guest memory budgets stay unchanged.
    args = ["qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a35", "-smp", "2", "-m", str(mib),
            "-display", "none", "-monitor", "none", "-serial", "stdio", "-no-reboot", "-nic", "none",
            "-kernel", str(kernel), "-append", f"console=ttyAMA0 root={root} rootfstype=squashfs rootwait ro",
            "-drive", f"if=none,id=d0,format=raw,snapshot=on,file={str(image).replace(',', ',,')}",
            "-device", "virtio-blk-device,drive=d0"]
    with subprocess.Popen(args, env={**os.environ, "TMPDIR": str(work)}, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as guest, selectors.DefaultSelector() as serial:
        try:
            serial.register(guest.stdout, selectors.EVENT_READ)
            console = Console(guest, serial)
            console.expect(PROMPT, timeout=300)
            yield console
            console.stop()
        finally:
            if guest.poll() is None:
                guest.kill()
                guest.wait(timeout=10)


def check(console, mode, notice, *, app=APP, scope=SCOPE, flags="", success=False, launched=True, extra=None):
    # Match complete lines. A failed preflight may never reach even the first
    # instruction of the ordinary app. Keep the console command under 1 KiB.
    code = "-eq" if success else "-ne"
    expected = "grep -qx guarded-entry /run/desktop-test" if launched else "! grep -qx entry-started /run/desktop-test"
    parts = ["gizlet", "run", *(flags.split() if flags else []), app, *([mode] if mode else [])]
    run = f"{' '.join(parts)} >/run/desktop-test 2>&1"
    if mode == "detached":
        # The app can read the public parent limits, but a strict host umask
        # makes the delegated children private to the supervisor. Inspect the
        # actual workload (not the short-lived support probe) from the host.
        console.command(f"{run} </dev/null & app=$!")
        expect_lines(console, f"cg={scope}; for i in $(seq 100); do "
                     "grep -qx detached-ready /run/desktop-test && break; sleep 0.1; done; "
                     "test $(cat $cg/desktop/memory.low) -gt 0 && "
                     "test $(cat $cg/work-*/memory.oom.group) -eq 1 && echo protected-children",
                     b"protected-children")
        run = "wait $app"
    cmd = (f"{run}; rc=$?; cat /run/desktop-test; "
           f"test $rc {code} 0 && {expected} && grep -qx '\"{notice}\"' {NOTICE} "
           f"&& ! mountpoint -q /run/gizlet-rootfs/{app} && echo guard-result-ok")
    expect_lines(console, cmd, *([extra] if extra else []), b"guard-result-ok")
    if notice != "Busy":
        expect_lines(console, f"for i in $(seq 30); do [ ! -d {scope} ] && break; sleep 0.1; done; "
                     f"test ! -d {scope} && test ! -e /run/gizlet/desktop-owner "
                     "&& test ! -e /run/gizlet/desktop-pressure && echo empty", b"empty")


def exercise(console, rootfs, low_memory):
    send(console, fixture(rootfs), "/run/desktop-test.gzl")
    expect_lines(console, "gizlet install /run/desktop-test.gzl && echo fixture-installed", b"fixture-installed")
    if low_memory:
        check(console, "ordinary", "LowMemory", launched=False)
        return
    check(console, "ordinary", "Closed", success=True)
    check(console, "detached", "Forced", success=True, extra=b"detached-ready")
    expect_lines(console, f"dir=/run/gizlet/profile/apps/{APP}; read leader child < $dir/detached; "
                 "test ! -e /proc/$leader && test ! -e /proc/$child && grep -qx received $dir/term "
                 "&& awk 'NR == 1 {start=$1} NR == 2 {exit ($1-start < 2.9)}' $dir/leaving /proc/uptime "
                 "&& echo reaped", b"reaped")
    check(console, "relaunch", "Closed", success=True, extra=b"saved-state-intact")
    check(console, "clean-logout", "Closed", success=True)
    check(console, "teardown-race", "Failed")
    check(console, "display-exit", "Critical")
    # Container desktop sessions cannot run in launcher mode.
    expect_lines(console, f"! gizlet run --launcher-mode {APP} >/run/desktop-test 2>&1 "
                 "&& grep -q 'cannot be a launcher' /run/desktop-test "
                 "&& ! grep -qx entry-started /run/desktop-test && echo container-launcher-refused",
                 b"container-launcher-refused")
    # Guarded desktop sessions need no rootfs/userns and may run as a custom home-screen launcher.
    send(console, guarded_fixture(), "/run/guarded-test.gzl")
    expect_lines(console, "gizlet install /run/guarded-test.gzl && echo guarded-installed", b"guarded-installed")
    check(console, "", "Closed", app=GUARDED_APP, scope=GUARDED_SCOPE,
          flags="--launcher-mode", success=True, extra=b"guarded-launcher-ok")
    # A native TF1 payload, a hosted pack and an explicitly bound file must
    # survive removal of the original /media, without exposing their parents.
    art = {"schema": 1, "id": APP, "name": "art", "mount": "art"}
    pack = gzl({"asset.json": (json.dumps(art).encode(), 0o644), "paper.txt": (b"hosted\n", 0o644)})
    send(console, pack, "/run/art.gzla")
    send(console, fixture(rootfs, pack), "/run/with-assets.gzl")
    expect_lines(console, "gizlet install /run/with-assets.gzl /run/art.gzla && echo installed-assets",
                 b"installed-assets")
    expect_lines(console, "echo manual >/run/gizlet/tf1-rw/mnt/note.txt && "
                 f"gizlet assets bind {APP} note /media/tf1/note.txt && echo bound", b"bound")
    check(console, "assets", "Closed", success=True, extra=b"assets-isolated")
    # A colliding, short-lived scope is never joined, killed or bypassed.
    console.command(f"systemd-run --scope --quiet --collect --unit={UNIT} -- /usr/bin/sleep 12 "
                    "</dev/null >/dev/null 2>&1 &")
    expect_lines(console, f"for i in $(seq 30); do [ -d {SCOPE} ] && break; sleep 0.1; done; "
                 f"test -d {SCOPE} && echo old-scope", b"old-scope")
    check(console, "ordinary", "Busy", launched=False)
    expect_lines(console, f"systemctl is-active {UNIT}; systemctl is-active gizlet-system-ui", b"active", b"active")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("kernel_name")
    args = parser.parse_args()
    parts, signature = card.partitions(args.image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    with tempfile.TemporaryDirectory(prefix="desktop-guard-") as temp:
        work = Path(temp)
        kernel = work / "kernel"
        subprocess.run(["mcopy", "-i", f"{args.image}@@{parts['boot'][1]}", "::" + args.kernel_name, kernel], check=True)
        # Match a normal first boot. The compact factory image has no free
        # data space for app saves or a fourth partition until it is expanded.
        disk = work / "card.img"
        shutil.copyfile(args.image, disk)
        os.truncate(disk, max(disk.stat().st_size, 16 << 30))
        rootfs = rootfs_image(work)
        for mib in (512, 1024):
            with boot(disk, kernel, root, mib, work) as console:
                expect_lines(console, "test -e /run/gizlet-tf1.ready && echo tf1-ready", b"tf1-ready")
                exercise(console, rootfs, mib == 512)
    print("Desktop guard guest checks passed")


if __name__ == "__main__":
    main()
