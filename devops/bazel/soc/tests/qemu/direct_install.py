"""The inbox suite, second half: apps a computer installs on the card itself."""

import hashlib
import json
import subprocess

import card

from .guest import PROMPT, boot, expect_lines, mount_test_tools, send
from .card_files import DIR_MODE, PACKAGES_MODE, edit_data
from .packages import gzl

DIRECT_APP = "dev.gizlet.direct-app"
# The handheld's own install of the same files, under an ID of the same length.
DIRECT_REF = "dev.gizlet.direct-ref"
DIRECT_REPO = "github.com/fixture/direct-app"
APPS = "/device/packages/apps"


def direct_app(app_id, version):
    """An app with a nested folder, as the desktop Launchers install it on the card."""
    manifest = {"schema": 2, "kind": "app", "id": app_id, "name": "Direct Test", "version": version, "runtime": 1,
                "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/hello.sh"}
    script = f'#!/bin/sh\necho "direct-app {version} $(cat "$GIZLET_APP_DIR/assets/sub/data.txt")"\n'
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/hello.sh": (script.encode(), 0o755),
                "assets/sub/data.txt": (b"data-ok\n", 0o644)})


def origin(version, package):
    """The origins.json entry of a Store package, as serde_json writes it: its fields in order."""
    return {"repo": DIRECT_REPO, "category": None, "repository_id": 4343, "version": version, "tag": f"v{version}",
            "sha256": hashlib.sha256(package).hexdigest(), "channel": "stable"}


def wait_for_boot_apply(console):
    """Waits until this boot's gizlet-inbox.service has exited, and checks that it succeeded.
    systemd's record of the service is this boot's alone; file times are not: the guest has no
    RTC, so every boot starts its clock at systemd's built-in epoch, and the info.json an earlier
    boot wrote can be newer than this boot's /run/gizlet-data.ready before this boot's apply ran."""
    expect_lines(console, "timeout 300 sh -c 'until [ \"$(systemctl show -P ExecMainExitTimestampMonotonic gizlet-inbox.service)\" != 0 ]; "
                          "do sleep 1; done' && systemctl show -P Result gizlet-inbox.service", b"success")


def direct_install_scenarios(image, kernel_name, flash, flash_card, work):
    """Apps a desktop Launcher installs on the card in a computer, written with debugfs as
    gizlet-card writes them: on a freshly written card, the first boot lists and runs the app,
    stars it on the profile it creates, and the Store knows where it came from; its files are
    what the handheld's own `gizlet install` writes. A card pulled out mid-install, before the
    new version took the old one's place, boots with the old version and its origin; one pulled
    out after, with the new version and its origin."""
    # A folder of its own: the inbox scenarios before it leave their kernel and card in WORK.
    work = work / "direct"
    work.mkdir()
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)
    private = work / "direct.img"
    subprocess.run(["bash", flash_card, flash, image, private, str(2 << 30)], check=True)
    old, new = direct_app(DIRECT_APP, "1.0.0"), direct_app(DIRECT_APP, "1.1.0")
    origins = json.dumps({DIRECT_APP: origin("1.0.0", old)}, indent=2).encode()

    def fresh(data):
        # A fresh card has no profile: the star is the device's.
        data.mkdir("/device/packages", PACKAGES_MODE)
        data.mkdir(APPS, PACKAGES_MODE)
        data.unpack(old, f"{APPS}/{DIRECT_APP}")
        # The Store's folder stays root's alone.
        data.mkdir("/device/store", 0o700)
        data.put("/device/store/origins.json", origins)
        data.put("/device/inbox-stars", f"{DIRECT_APP}\n".encode())

    edit_data(private, work, fresh)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        mount_test_tools(console)
        wait_for_boot_apply(console)
        # The first boot discards any legacy device/inbox-stars written by a desktop card writer
        # without moving it into the profile; the installed app runs normally.
        expect_lines(console, "test ! -e /data/device/inbox-stars && test ! -e /run/gizlet/profile/launcher/inbox-stars && echo stars-discarded; "
                              f"gizlet list; gizlet run {DIRECT_APP}",
                     b"stars-discarded", f"{DIRECT_APP}\t1.0.0\tDirect Test".encode(), b"direct-app 1.0.0 data-ok")
        # The same files as the handheld's own install writes them: names, types, modes, owners and sizes.
        send(console, direct_app(DIRECT_REF, "1.0.0"), "/tmp/ref.gzl")
        listing = "find . -printf '%P|%y|%m|%u:%g|%s\\n' | LC_ALL=C sort"
        expect_lines(console, f"gizlet install /tmp/ref.gzl >/dev/null && cd /data/device/packages/apps && "
                              f"(cd {DIRECT_APP} && {listing}) > /tmp/direct && (cd {DIRECT_REF} && {listing}) > /tmp/ref && "
                              "diff /tmp/direct /tmp/ref && echo same-as-gizlet-install; grep '^|' /tmp/ref; cd /",
                     b"same-as-gizlet-install", f"|d|{DIR_MODE:o}|root:root|4096".encode())
        # The Store knows where it came from: its update check names the repository, and origins.json
        # reads back as the handheld writes it.
        send(console, b"""Bun.serve({ hostname: "127.0.0.1", port: 8771, async fetch(request) {
  if (new URL(request.url).pathname !== "/api/v1/updates") return new Response(null, { status: 404 });
  await Bun.write("/tmp/updates-asked.json", await request.text());
  return Response.json({ gizlets: [] });
} });
console.log("updates-server-up");
""", "/tmp/updates.js")
        console.command("(bun /tmp/updates.js </dev/null >/tmp/updates.log 2>&1 &); "
                        "timeout 300 sh -c 'until grep -q updates-server-up /tmp/updates.log; do sleep 1; done'")
        expect_lines(console, "export GIZLET_MIRROR=http://127.0.0.1:8771; gizlet store updates; "
                              "bun -e 'const b = await Bun.file(\"/tmp/updates-asked.json\").json(); const i = b.installed[0]; "
                              "console.log(b.installed.length, i.id, i.repo, i.repository_id, i.version, i.channel)'; "
                              f"gizlet store channel {DIRECT_APP} dev >/dev/null && gizlet store channel {DIRECT_APP} stable >/dev/null && "
                              "sha256sum /data/device/store/origins.json | cut -d ' ' -f 1; unset GIZLET_MIRROR",
                     b"everything from the Store is up to date", f"1 {DIRECT_APP} {DIRECT_REPO} 4343 1.0.0 stable".encode(),
                     hashlib.sha256(origins).hexdigest().encode())
        console.enter(f"echo stamp-$(date -r /data/device/packages/apps/{DIRECT_APP}/manifest.json +%s.%N)-end")
        console.expect(b"\r\nstamp-")
        before = console.expect(b"-end\r\n").decode()
        console.expect(PROMPT)
        console.stop()

    def pending(version, package):
        return json.dumps({"id": DIRECT_APP, "origin": origin(version, package), "before": before}).encode()

    # Pulled out mid-install: the installed version moved aside, the new one half unpacked, its origin
    # waiting in pending.json, and the superblock's valid bit still cleared.
    def cut_before(data):
        data.put("/device/store/pending.json", pending("1.1.0", new))
        data.rename(f"{APPS}/{DIRECT_APP}", f"{APPS}/.old-{DIRECT_APP}")
        data.mkdir(f"{APPS}/.install-gizlet-card")
        data.mkdir(f"{APPS}/.install-gizlet-card/bin")
        data.put(f"{APPS}/.install-gizlet-card/manifest.json", b"{}", 0o644)

    edit_data(private, work, cut_before, interrupt=True)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        mount_test_tools(console)
        wait_for_boot_apply(console)
        # Settled at boot, before any command: the old version is back, with its origin.
        expect_lines(console, "grep -c 'data filesystem checked after an unfinished write' /run/gizlet-boot.log; "
                              "ls -A /data/device/packages/apps | grep -c '^[.]\\(old\\|install\\)-'; "
                              "test ! -e /data/device/store/pending.json && echo pending-settled; "
                              f"date -r /data/device/packages/apps/{DIRECT_APP}/manifest.json +%s.%N; "
                              f"gizlet list | grep {DIRECT_APP}; gizlet run {DIRECT_APP}; "
                              f"bun -e 'const o = (await Bun.file(\"/data/device/store/origins.json\").json())[\"{DIRECT_APP}\"]; "
                              "console.log(o.version, o.tag)'",
                     b"1", b"0", b"pending-settled", before.encode(), f"{DIRECT_APP}\t1.0.0\tDirect Test".encode(),
                     b"direct-app 1.0.0 data-ok", b"1.0.0 v1.0.0")
        console.stop()

    # Pulled out after the new version took its place, before its origin was recorded.
    def cut_after(data):
        data.put("/device/store/pending.json", pending("1.1.0", new))
        data.rename(f"{APPS}/{DIRECT_APP}", f"{APPS}/.old-{DIRECT_APP}")
        data.unpack(new, f"{APPS}/{DIRECT_APP}")

    edit_data(private, work, cut_after, interrupt=True)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        mount_test_tools(console)
        wait_for_boot_apply(console)
        expect_lines(console, "ls -A /data/device/packages/apps | grep -c '^[.]\\(old\\|install\\)-'; "
                              "test ! -e /data/device/store/pending.json && echo pending-settled; "
                              f"gizlet list | grep {DIRECT_APP}; gizlet run {DIRECT_APP}; "
                              f"bun -e 'const o = (await Bun.file(\"/data/device/store/origins.json\").json())[\"{DIRECT_APP}\"]; "
                              "console.log(o.version, o.tag, o.sha256)'",
                     b"0", b"pending-settled", f"{DIRECT_APP}\t1.1.0\tDirect Test".encode(), b"direct-app 1.1.0 data-ok",
                     f"1.1.0 v1.1.0 {hashlib.sha256(new).hexdigest()}".encode())
        console.stop()
    print("apps a computer installs directly boot as installed: listed, run, starred and known to the Store, with the "
          "handheld's own files; a card pulled out before or after the new version took its place is settled at boot")
