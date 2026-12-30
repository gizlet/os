"""The inbox suite, first half: changes a computer leaves in device/inbox/."""

import hashlib
import json
import subprocess

import card

from .guest import OTA_INSTALL_SECONDS, PROMPT, boot, expect_lines, mount_test_tools, send
from .card_files import data_partition, write_data
from .packages import gzl, runner_fixtures, service_gzl

INBOX_APP = "dev.gizlet.inbox-app"
INBOX_GONE = "dev.gizlet.inbox-gone"
INBOX_SERVICE = "dev.gizlet.inbox-clock"
INBOX_FULL = "dev.gizlet.inbox-full"
INBOX_BAD = "dev.gizlet.inbox-bad"
INBOX_LATE = "dev.gizlet.inbox-late"
INBOX_REPO = "github.com/fixture/inbox-app"
INBOX_RESULTS = ("bun -e 'const r = await Bun.file(\"/data/device/inbox/results.json\").json(); "
                 "for (const o of r.results) console.log([o.op, o.id ?? o.tag, o.version ?? \"-\", o.status, o.code ?? \"-\"].join(\" \")); "
                 "console.log(\"plan\", r.plan, r.finished === null ? \"unfinished\" : \"finished\")'")


def inbox_app(app_id, version, tier="lite"):
    """An app for the inbox test: says its version, and with `wait` keeps running until killed."""
    manifest = {"schema": 2, "kind": "app", "id": app_id, "name": "Inbox Test", "names": {"zh-CN": "收件箱测试"},
                "version": version, "runtime": 1, "target": "aarch64-unknown-linux-gnu", "tier": tier, "entry": "bin/hello.sh"}
    script = f'#!/bin/sh\necho "inbox-app {version}"\n[ "$1" = wait ] && exec sleep 6060\nexit 0\n'
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/hello.sh": (script.encode(), 0o755)})


def install_change(name, app_id, version, data, kind="app", **more):
    """The plan's install change for DATA, staged as NAME, as the desktop Launchers write it."""
    return {"op": "install", "file": name, "id": app_id, "version": version, "kind": kind,
            "size": len(data), "sha256": hashlib.sha256(data).hexdigest(), **more}


def write_inbox(private, work, plan, files=None, dirs=None, results=None, leftovers=(), interrupt=False):
    """Writes device/inbox/ on the powered-off card as gizlet-card stage does on a computer:
    the journal replayed first, then the packages and system update folders, root's and
    private (files 0600, folders 0700), then plan.json. RESULTS stands for an earlier
    apply's results.json, LEFTOVERS for what a write cut short leaves, and INTERRUPT clears
    the superblock's valid bit, as a card pulled out mid-write has it."""
    with data_partition(private, work) as fs:
        write_data(fs, work, plan, files, dirs, results, leftovers, interrupt)


def wait_for_inbox(console, timeout=300):
    """Waits until gizlet-inbox.service has finished the plan in the inbox."""
    expect_lines(console, f"timeout {timeout} sh -c 'until ! gizlet inbox status | grep -q \"^applying now\" "
                          "&& gizlet inbox status | grep -q \"^latest results: .*, finished \"; do sleep 1; done' && echo inbox-applied",
                 b"inbox-applied")


def inbox_scenarios(image, kernel_name, flash, flash_card, pack_release, work):
    """Changes a computer leaves in device/inbox/ while the card is out of the handheld, written
    with debugfs as gizlet-card writes them: at boot, gizlet-inbox.service uninstalls, installs
    a Store package (its origin recorded, starred on Home) and a service, rejects a package for
    another tier, a damaged one and a system update that does not verify, and deletes what a
    write cut short left. A running app's update waits for the next apply; a signed system
    update in the inbox is staged as OTA stages one and starts at the next restart. An apply
    cut short goes on where it stopped, and a card pulled out mid-write is checked by e2fsck
    before /data is mounted."""
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)
    private = work / "inbox.img"
    subprocess.run(["bash", flash_card, flash, image, private, str(2 << 30)], check=True)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        mount_test_tools(console)
        send(console, inbox_app(INBOX_GONE, "1.0.0"), "/tmp/gone.gzl")
        console.command(f"gizlet install /tmp/gone.gzl && mkdir -p /run/gizlet/profile/apps/{INBOX_GONE} && "
                        f"echo kept > /run/gizlet/profile/apps/{INBOX_GONE}/save")
        # Every boot describes the handheld for the desktop Launchers, after the inbox.
        expect_lines(
            console, "timeout 120 sh -c 'until test -f /data/device/info.json; do sleep 1; done'; stat -c %a /data/device/info.json; "
                     "bun -e 'const i = await Bun.file(\"/data/device/info.json\").json(); "
                     "console.log(i.schema, i.inbox, i.tier, i.targets.join(\",\"), i.system_channel, typeof i.model, typeof i.updated, "
                     "i.unprivileged, Object.keys(i).length)'; "
                     "gizlet inbox status",
            b"644", b"1 3 lite aarch64-unknown-linux-gnu,aarch64-unknown-linux-musl stable string string true 11", b"no changes waiting")
        console.stop()

    # The computer: uninstall one app, install a Store app (starred) and a service from a
    # file, a package for a full-tier device, a damaged one and an unsigned system update.
    app = inbox_app(INBOX_APP, "1.0.0")
    service = service_gzl(INBOX_SERVICE, "1.0.0", b"exec sleep 4747\n")
    full = inbox_app(INBOX_FULL, "1.0.0", tier="full")
    bad = inbox_app(INBOX_BAD, "1.0.0")
    damaged = bytearray(bad)
    damaged[len(bad) // 2] ^= 0xFF
    rfix = runner_fixtures(work)
    files = {f"{INBOX_APP}-1.0.0-aarch64-unknown-linux-gnu-lite.gzl": app,
             f"{INBOX_SERVICE}-1.0.0-aarch64-unknown-linux-gnu-lite.gzl": service,
             f"{INBOX_FULL}-1.0.0-aarch64-unknown-linux-gnu-full.gzl": full,
             f"{INBOX_BAD}-1.0.0-aarch64-unknown-linux-gnu-lite.gzl": bytes(damaged),
             "io.gizlet.inbox-rt-1.0.0-aarch64-unknown-linux-gnu-lite.gzl": rfix["inbox_rt"],
             "dev.gizlet.inbox-runner-1.0.0-aarch64-unknown-linux-gnu-lite.gzl": rfix["inbox_runner_app"]}
    names = list(files)
    plan = {"schema": 1, "id": "20261207T093012Z-7f3a", "from": "QEMU test", "created": "2026-12-07T09:30:12Z", "changes": [
        {"op": "uninstall", "id": INBOX_GONE, "kind": "app"},
        install_change(names[0], INBOX_APP, "1.0.0", app, repo=INBOX_REPO, repository_id=4242, channel="stable", favorite=True),
        install_change(names[1], INBOX_SERVICE, "1.0.0", service, kind="service"),
        install_change(names[2], INBOX_FULL, "1.0.0", full),
        install_change(names[3], INBOX_BAD, "1.0.0", bad),
        install_change(names[4], "io.gizlet.inbox-rt", "1.0.0", rfix["inbox_rt"], kind="runtime"),
        install_change(names[5], "dev.gizlet.inbox-runner", "1.0.0", rfix["inbox_runner_app"]),
        {"op": "system", "tag": "v9.9.9", "dir": "system-v9.9.9"},
    ]}
    write_inbox(private, work, plan, files=files,
                dirs={"system-v9.9.9": {"manifest.json": b'{"schema_version":1,"tag":"v9.9.9"}', "manifest.json.sig": b"not a signature"}},
                leftovers=[f".{INBOX_LATE}-1.0.0-aarch64-unknown-linux-gnu-lite.gzl.part", "stray.gzl"])
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        mount_test_tools(console)
        wait_for_inbox(console)
        expect_lines(console, INBOX_RESULTS,
                     f"uninstall {INBOX_GONE} - done -".encode(),
                     f"install {INBOX_APP} 1.0.0 done -".encode(),
                     f"install {INBOX_SERVICE} 1.0.0 done -".encode(),
                     f"install {INBOX_FULL} 1.0.0 rejected tier".encode(),
                     f"install {INBOX_BAD} 1.0.0 rejected checksum".encode(),
                     b"install io.gizlet.inbox-rt 1.0.0 done -",
                     b"install dev.gizlet.inbox-runner 1.0.0 done -",
                     b"system v9.9.9 - rejected signature",
                     b"plan 20261207T093012Z-7f3a finished")
        expect_lines(
            console,
            "gizlet run dev.gizlet.inbox-runner; "
            "mountpoint -q /run/gizlet/mnt/io.gizlet.inbox-rt || echo inbox-rt-unmounted; "
            "gizlet uninstall dev.gizlet.inbox-runner >/dev/null && "
            "test -d /data/device/packages/runtimes/io.gizlet.inbox-rt && echo inbox-rt-kept; "
            "gizlet uninstall io.gizlet.inbox-rt >/dev/null && "
            "test ! -e /data/device/packages/runtimes/io.gizlet.inbox-rt && echo inbox-rt-removed",
            b"runner-app-id=dev.gizlet.inbox-runner",
            b"runner-args-ok",
            b"runner-rt1-ok",
            b"runner-dir-file=from-payload",
            b"runner-mounted",
            b"payload-mounted",
            b"inbox-rt-unmounted",
            b"inbox-rt-kept",
            b"inbox-rt-removed",
        )
        # The plan, its files and the leftovers are gone; the results stay, private.
        expect_lines(console, "LC_ALL=C ls -1A /data/device/inbox; stat -c %a /data/device/inbox/results.json", b"results.json", b"600")
        # Every profile keeps the uninstalled app's saves; the Store app runs, is recorded as the
        # Store's, and legacy `favorite: true` plan entries are accepted without creating
        # inbox-stars or writing settings.ini; the service runs and starts at boot.
        expect_lines(console, f"gizlet list | grep -c {INBOX_GONE}; cat /run/gizlet/profile/apps/{INBOX_GONE}/save; gizlet run {INBOX_APP}; "
                              "bun -e 'const o = (await Bun.file(\"/data/device/store/origins.json\").json())[\"" + INBOX_APP + "\"]; "
                              "console.log(o.repo, o.repository_id, o.channel, o.version)'; "
                              "test ! -e /run/gizlet/profile/launcher/inbox-stars && echo no-inbox-stars; "
                              f"grep -c '^favorite = {INBOX_APP}$' /run/gizlet/profile/launcher/settings.ini 2>/dev/null || echo not-in-settings; "
                              f"systemctl is-active gizlet-service-{INBOX_SERVICE}.service; gizlet service list | grep {INBOX_SERVICE} | cut -f4",
                     b"0", b"kept", b"inbox-app 1.0.0", f"{INBOX_REPO} 4242 stable 1.0.0".encode(), b"no-inbox-stars",
                     b"not-in-settings", b"active", b"enabled")
        expect_lines(console, "gizlet inbox status | head -n 2",
                     b"no changes waiting")
        # A running app's update waits for the next apply, which makes it once the app has quit.
        update = inbox_app(INBOX_APP, "1.1.0")
        send(console, update, "/data/device/inbox/update.gzl")
        waiting = json.dumps({"schema": 1, "id": "20261207T110000Z-0002", "from": "QEMU test", "changes": [
            install_change("update.gzl", INBOX_APP, "1.1.0", update, repo=INBOX_REPO, repository_id=4242, channel="stable")]})
        send(console, waiting.encode(), "/data/device/inbox/plan.json")
        # Exact command-line matching avoids counting the shell running pgrep.
        expect_lines(console, f"gizlet run {INBOX_APP} wait </dev/null >/tmp/running.log 2>&1 & inbox_app_pid=$!; "
                              "timeout 30 sh -c 'until pgrep -fx \"sleep 6060\" >/dev/null; do sleep 0.2; done' "
                              "&& echo inbox-app-running",
                     b"inbox-app-running")
        expect_lines(console, "gizlet inbox apply; LC_ALL=C ls -1A /data/device/inbox",
                     f"install {INBOX_APP} 1.1.0: deferred to the next boot (running): {INBOX_APP} is in use".encode(),
                     b"plan.json", b"results.json", b"update.gzl")
        # The launcher releases the running lock when it exits after its child.
        expect_lines(console, "pkill -fx 'sleep 6060' && "
                              "timeout 30 sh -c 'while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done' sh \"$inbox_app_pid\" "
                              "&& echo inbox-app-exited",
                     b"inbox-app-exited")
        expect_lines(console, f"gizlet inbox apply; LC_ALL=C ls -1A /data/device/inbox; gizlet run {INBOX_APP}",
                     f"install {INBOX_APP} 1.1.0: done".encode(), b"results.json", b"inbox-app 1.1.0")
        # A signed system update in the inbox is staged as OTA stages a download. The fixture's key
        # stands in for the built-in one, which only gizlet/os's releases sign with.
        console.command("set +H; mkdir -p /data/inbox-fixture && cd /data/inbox-fixture && ssh-keygen -qt ed25519 -N '' -f test-key && "
                        "printf 'launcher namespaces=\"gizlet-launcher\" %s\\n' \"$(cat test-key.pub)\" > allowed_signers && "
                        "mount --bind allowed_signers /usr/lib/gizlet/launcher/allowed_signers")
        send(console, pack_release.read_bytes(), "/data/inbox-fixture/pack.sh")
        send(console, b"#!/bin/sh\nif [ -L /run/gizlet-ota-trial ]; then\n    /usr/lib/gizlet/gizlet-ota-boot confirm || exit\nfi\n"
                      b"echo inbox-ota-confirmed\n", "/data/inbox-fixture/start.sh")
        send(console, b"""#!/bin/sh
set -eu
dir=/data/device/inbox/system-v2.0.0
mkdir -p "$dir/runtime" "$dir/launcher"
# The Runtime this card runs, so staging links it instead of copying.
ln /data/device/runtime/1.sqfs "$dir/runtime/gizlet-runtime-1.sqfs"
sh pack.sh 2.0.0 test-key /usr/lib/gizlet/launcher/bin/gizlet-launcher /usr/lib/gizlet/launcher/bin/cli "$dir/launcher/gizlet-launcher-2.0.0.gizlet"
runtime=$(sha256sum "$dir/runtime/gizlet-runtime-1.sqfs") bundle=$(sha256sum "$dir/launcher/gizlet-launcher-2.0.0.gizlet")
cat > "$dir/manifest.json" <<EOF
{"schema_version":1,"tag":"v2.0.0","ota":{"protocol":3,"arch":"aarch64","runtime_abi":1,
"runtime":{"path":"runtime/gizlet-runtime-1.sqfs","bytes":$(stat -c %s "$dir/runtime/gizlet-runtime-1.sqfs"),"sha256":"${runtime%% *}"},
"launcher":{"path":"launcher/gizlet-launcher-2.0.0.gizlet","bytes":$(stat -c %s "$dir/launcher/gizlet-launcher-2.0.0.gizlet"),"sha256":"${bundle%% *}"}}}
EOF
ssh-keygen -Y sign -f test-key -n gizlet-launcher "$dir/manifest.json"
printf '%s\\n' '{"schema":1,"id":"20261207T120000Z-0003","from":"QEMU test","changes":[{"op":"system","tag":"v2.0.0","dir":"system-v2.0.0"}]}' > /data/device/inbox/plan.json
echo system-staged-in-inbox
""", "/data/inbox-fixture/stage.sh")
        console.enter("sh stage.sh")
        console.expect(b"\r\nsystem-staged-in-inbox\r\n", timeout=OTA_INSTALL_SECONDS)
        console.expect(PROMPT)
        console.enter("gizlet inbox apply; LC_ALL=C ls -1A /data/device/inbox; gizlet system ota status | grep Pending; "
                      "test -f /data/device/runtime/1.sqfs && echo runtime-kept")
        output = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        for line in (b"system v2.0.0: done", b"results.json", b"Pending restart: v2.0.0", b"runtime-kept"):
            assert line in output, output.decode(errors="replace")
        console.stop()
    with boot(private, kernel, root) as console:
        # The staged pair starts at the restart, as after an OTA update, and info.json says so.
        console.expect(b"\r\ninbox-ota-confirmed\r\n", timeout=OTA_INSTALL_SECONDS)
        console.expect(PROMPT)
        mount_test_tools(console)
        expect_lines(console, "gizlet system ota status | head -n 1; gizlet inbox apply >/dev/null; "
                              "bun -e 'console.log((await Bun.file(\"/data/device/info.json\").json()).launcher)'",
                     b"Launcher: v2.0.0", b"v2.0.0")
        console.stop()

    # An apply cut short by a power loss, after it recorded its first change and deleted that
    # change's file, and a card then pulled out of a computer in the middle of another write:
    # its leftovers are there and its superblock lacks the valid bit.
    late = inbox_app(INBOX_LATE, "1.0.0")
    late_name = f"{INBOX_LATE}-1.0.0-aarch64-unknown-linux-gnu-lite.gzl"
    plan = {"schema": 1, "id": "20261207T130000Z-0004", "from": "QEMU test", "changes": [
        install_change(f"{INBOX_FULL}.gzl", INBOX_FULL, "1.0.0", full),
        {"op": "uninstall", "id": INBOX_SERVICE, "kind": "service"},
        install_change(late_name, INBOX_LATE, "1.0.0", late),
    ]}
    earlier = {"schema": 1, "plan": plan["id"], "from": "QEMU test", "started": "2026-12-07T13:01:00Z", "finished": None, "results": [
        {"op": "install", "id": INBOX_FULL, "version": "1.0.0", "status": "rejected", "code": "tier",
         "message": "it needs a full-tier device", "at": "2026-12-07T13:01:05Z"}]}
    write_inbox(private, work, plan, files={late_name: late}, results=earlier,
                leftovers=[".plan.json.new.part", "plan.json.new"], interrupt=True)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        mount_test_tools(console)
        wait_for_inbox(console)
        expect_lines(console, "grep -c 'data filesystem checked after an unfinished write' /run/gizlet-boot.log; "
                              "grep -Eq '^e2fsck: GIZLET(DATA|VAR)' /run/gizlet-boot.log && echo e2fsck-logged; "
                              "grep -c 'gizlet-mount-data steps:.* checked=' /run/gizlet-boot.log; "
                              "dumpe2fs -h \"$(findmnt -n -o SOURCE /var/lib/gizlet)\" 2>/dev/null | grep '^Filesystem state:' | tr -s ' '",
                     b"1", b"e2fsck-logged", b"1", b"Filesystem state: clean")
        expect_lines(console, INBOX_RESULTS,
                     f"install {INBOX_FULL} 1.0.0 rejected tier".encode(),
                     f"uninstall {INBOX_SERVICE} - done -".encode(),
                     f"install {INBOX_LATE} 1.0.0 done -".encode(),
                     b"plan 20261207T130000Z-0004 finished")
        expect_lines(console, "grep -c '\"at\": \"2026-12-07T13:01:05Z\"' /data/device/inbox/results.json; LC_ALL=C ls -1A /data/device/inbox; "
                              f"gizlet run {INBOX_LATE}; systemctl is-active gizlet-service-{INBOX_SERVICE}.service; "
                              f"test -d /run/gizlet/profile/services/{INBOX_SERVICE} && echo state-kept",
                     b"1", b"results.json", b"inbox-app 1.0.0", b"inactive", b"state-kept")
        console.stop()
    print("gizlet-inbox.service makes the changes a computer left on the card: uninstalls keeping saves, Store and file "
          "installs with origins, stars and services, rejections, deferral while an app runs, a signed system update "
          "staged for the next restart, resuming a cut-short apply, cleanup, and e2fsck for a card pulled out mid-write")
