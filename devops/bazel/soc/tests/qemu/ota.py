"""The OTA suite: system updates of the Launcher and Runtime 1, and the update channel."""

import json
import subprocess

import card

from .guest import OTA_INSTALL_SECONDS, PROMPT, boot, expect_lines, mount_test_tools, send
from .packages import gzl


def start_ota_fixture(console, pack_release, ota_fixture, tag, dev_tag=None):
    """Serves the fixture's releases as mirror.test: `tag` as the latest release, and `dev_tag`
    as the latest on the dev channel (`tag` too without it)."""
    mount_test_tools(console)
    work = f"/data/ota-fixture/{dev_tag or tag}"
    console.command(f"rm -rf /data/ota-fixture && mkdir -p {work} && cd {work} && ssh-keygen -qt ed25519 -N '' -f test-key "
                    "&& mkdir -p /data/device/launcher-releases "
                    "&& ssh-keygen -qt ed25519 -N '' -f manual-key "
                    "&& (printf 'launcher '; cat manual-key.pub) > /data/device/settings/allowed_signers")
    send(console, pack_release.read_bytes(), f"{work}/pack.sh")
    send(console, ota_fixture.read_bytes(), f"{work}/ota_fixture.sh")
    console.enter(f"sh {work}/ota_fixture.sh && echo ota-fixture-ready")
    # It copies, hashes and signs four releases under QEMU, as slow as staging one on a GitHub-hosted ARM runner.
    console.expect(b"\r\nota-fixture-ready\r\n", timeout=OTA_INSTALL_SECONDS)
    console.expect(PROMPT)
    console.command(f"cd {work}/ota && echo {tag} > latest && echo {dev_tag or tag} > latest-dev && "
                    "(bun serve.js </dev/null >/tmp/ota-server.log 2>&1 &)")
    console.command("export CURL_CA_BUNDLE=$PWD/tls.crt PATH=$PWD/bin:$PATH")
    # Bun starts slowly under QEMU on a busy runner; the guest may get only a few tries a minute.
    console.enter("timeout 300 sh -c 'until curl -qfsS --max-time 5 -o /dev/null "
                  "https://mirror.test/api/v1/os/releases/latest; do sleep 1; done' "
                  "&& echo ota-https-ready || cat /tmp/ota-server.log")
    output = console.expect(PROMPT, timeout=330)
    assert b"\r\nota-https-ready\r\n" in output, output.decode(errors="replace")


def stage_ota_in_background(console):
    send(console, b"""import { createConnection } from "node:net";
const client = createConnection("/run/gizlet-ota-jobs.sock", () => client.end(process.argv[2]));
client.setEncoding("utf8");
let response = "";
client.on("data", chunk => response += chunk);
client.on("end", () => console.log(JSON.stringify(JSON.parse(response))));
""", "/data/ota-fixture/v2.0.0/ota/jobs.js")
    console.command("systemd-run --quiet --unit=gizlet-ota-jobs --service-type=exec "
                    "--socket-property=ListenStream=/run/gizlet-ota-jobs.sock "
                    "--socket-property=SocketMode=0600 --socket-property=RemoveOnStop=yes "
                    '--setenv="PATH=$PATH" --setenv="CURL_CA_BUNDLE=$CURL_CA_BUNDLE" '
                    "/usr/bin/gizlet ota-worker")
    start = """bun jobs.js '{"Start":{"tag":"v2.0.0","host":"mirror.test"}}'"""
    snapshot = """bun jobs.js '"Snapshot"'"""
    cancel = """bun jobs.js '"Cancel"'"""
    expect_lines(console, f"echo signature > fault; {start} | grep -q '\"Ok\"' && "
                 f"for i in $(seq 100); do {snapshot} > job.json; "
                 "if grep -q 'Release signature verification failed' job.json; then echo worker-refused; break; fi; "
                 "sleep .2; done; test ! -L /data/device/ota/pending && echo no-pending",
                 b"worker-refused", b"no-pending")
    expect_lines(console, f"echo hold > fault; {start} | grep -q '\"Ok\"' && echo worker-started; "
                 f"for i in $(seq 100); do {snapshot} > job.json; "
                 "if grep -q '\"Runtime\"' job.json && compgen -G '/data/device/ota/.stage.*/image.sqfs' >/dev/null; "
                 "then echo worker-downloading; break; fi; sleep .2; done; "
                 f"{cancel}; for i in $(seq 100); do {snapshot} > job.json; "
                 "if grep -q '\"Cancelled\"' job.json; then echo worker-cancelled; break; fi; sleep .2; done; "
                 "test ! -L /data/device/ota/pending && echo no-pending",
                 b"worker-started", b"worker-downloading", b"true", b"worker-cancelled", b"no-pending")
    console.enter(f"{start} | grep -q '\"Ok\"' && echo worker-started; "
                  f"for i in $(seq 100); do {snapshot} > job.json; "
                  "if grep -q '\"Runtime\"' job.json && compgen -G '/data/device/ota/.stage.*/image.sqfs' >/dev/null; "
                  "then echo worker-downloading; break; fi; sleep .2; done; "
                  "gizlet run dev.gizlet.ota-test ALSA_CONFIG_DIR; "
                  f"{snapshot} > job.json; grep -q '\"Working\"' job.json && echo still-downloading; "
                  ": > fault; "
                  f"for i in $(seq {OTA_INSTALL_SECONDS * 2}); do {snapshot} > job.json; "
                  "if grep -q '\"Staged\"' job.json; then echo worker-staged; break; fi; "
                  "if grep -q '\"Failed\"' job.json; then cat job.json; break; fi; sleep .5; done")
    output = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS + 30)
    for marker in (b"worker-started", b"worker-downloading", b"/var/lib/gizlet/device/runtime/1/share/alsa",
                   b"still-downloading", b"worker-staged"):
        assert b"\r\n" + marker + b"\r\n" in output, output.decode(errors="replace")


def stage_ota_updates(console, pack_release, ota_fixture):
    start_ota_fixture(console, pack_release, ota_fixture, "v2.0.0")
    console.enter("gizlet network site")
    console.expect(b"\r\nhttps://mirror.test\r\n")
    console.expect(PROMPT)
    for fault, message, action in (
        ("signature", b"Release signature verification failed", "check"),
        ("interrupt", b"Download failed", "install v2.0.0"),
        ("checksum", b"Update file checksum mismatch", "install v2.0.0"),
    ):
        console.enter(f"echo {fault} > fault; gizlet system ota {action}; "
                      "test $? -ne 0 && test ! -L /data/device/ota/pending && echo ota-refused")
        console.expect(message)
        console.expect(b"\r\nota-refused\r\n")
        console.expect(PROMPT)
    # A signed manifest declaring a newer OTA protocol (> 3) reports NeedsReflash
    # and refuses online install without staging anything.
    console.enter(": > fault; echo v3.0.0 > latest; gizlet system ota check; "
                  "gizlet system ota install v3.0.0 2>&1; rc=$?; "
                  "test $rc -ne 0 && test ! -L /data/device/ota/pending && echo ota-reflash-gated; "
                  "echo v2.0.0 > latest")
    console.expect(b"\r\nReflash required: v3.0.0 (OTA protocol 4)\r\n")
    console.expect(b"requires reflashing the card (OTA protocol 4)")
    console.expect(b"\r\nota-reflash-gated\r\n")
    console.expect(PROMPT)
    stage_ota_in_background(console)
    console.enter("gizlet system ota status")
    console.expect(b"\r\nLauncher: factory\r\n")
    console.expect(b"\r\nPending restart: v2.0.0\r\n")
    console.expect(PROMPT)
    console.command("umount /usr/lib/gizlet/launcher/allowed_signers")


def check_ota_after_boot(console, pack_release, ota_fixture):
    console.expect(b"\r\nota-confirmed\r\n")
    console.expect(PROMPT)
    console.enter("status=$(gizlet system ota status) && printf '%s\\n' \"$status\" && "
                  "runtime_id=$(cat /run/gizlet-ota-runtime/runtime-id) && "
                  "printf '%s\\n' \"$runtime_id\" | grep -Eq '^r1-[0-9a-f]{8}$' && "
                  "test ! -e /run/gizlet-ota-runtime/release-tag && "
                  "test \"$(printf '%s\\n' \"$status\" | sed -n 's/^Runtime release: //p')\" = \"$runtime_id\" && "
                  "current=$(readlink /data/device/ota/current) && echo \"${current%.*}\" && "
                  "/run/gizlet-ota-runtime/bin/gizlet-run /run/gizlet-ota-launcher/bin/gizlet-launcher --version && "
                  "mountpoint -q \"/data/device/ota/$current/root\" && gizlet target && "
                  "test \"$(gizlet run dev.gizlet.ota-test ALSA_CONFIG_DIR)\" = "
                  "\"/var/lib/gizlet/device/ota/$current/root/share/alsa\" && "
                  "test \"$(gizlet run dev.gizlet.ota-test GIZLET_FONT_DIR)\" = "
                  "\"/var/lib/gizlet/device/ota/$current/root/share/fonts\" && echo ota-runtime-in-use")
    console.expect(b"\r\nLauncher: v2.0.0\r\n")
    console.expect(b"\r\nv2.0.0\r\ngizlet-launcher v2.0.0\r\naarch64-unknown-linux-gnu lite\r\nota-runtime-in-use\r\n")
    console.expect(PROMPT)
    start_ota_fixture(console, pack_release, ota_fixture, "v2.0.1")
    console.enter("echo unavailable-once > fault; gizlet system ota install v2.0.1 || cat /tmp/ota-server.log")
    output = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
    assert b"\r\nRestart to finish installing v2.0.1\r\n" in output, output.decode(errors="replace")
    console.enter("grep -Fx 'Refused first Runtime transfer' /tmp/ota-server.log")
    console.expect(b"\r\nRefused first Runtime transfer\r\n")
    console.expect(PROMPT)


def ota_scenarios(image, kernel_name, flash, flash_card, pack_release, ota_fixture, work):
    private = work / "ota.img"
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)
    subprocess.run(["bash", flash_card, flash, image, private, str(2 << 30)], check=True)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        manifest = {
            "id": "dev.gizlet.ota-test",
            "name": "Runtime path",
            "version": "1.0.0",
            "runtime": 1,
            "target": "aarch64-unknown-linux-gnu",
            "tier": "lite",
            "entry": "bin/printenv",
        }
        send(console, gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644),
                          "bin/printenv": (b"replaced in the guest", 0o755)}), "/tmp/ota-app.gzl")
        console.command("gizlet install /tmp/ota-app.gzl && cp /usr/bin/printenv /data/device/packages/apps/dev.gizlet.ota-test/bin/printenv")
        console.command("echo persistent-user-file > /home/check && "
                        "mkdir -p /run/gizlet/profile/apps/dev.gizlet.ota-test && "
                        "echo kept > /run/gizlet/profile/apps/dev.gizlet.ota-test/kept && "
                        "/usr/lib/gizlet/gizlet-switch timezone America/New_York")
        stage_ota_updates(console, pack_release, ota_fixture)
        console.stop()
    with boot(private, kernel, root) as console:
        check_ota_after_boot(console, pack_release, ota_fixture)
        console.command("mkdir -p /data/device/bin")
        send(console, b"""#!/bin/sh
set -eu
gizlet system ota status
current=$(readlink /data/device/ota/current)
test "$(gizlet run dev.gizlet.ota-test ALSA_CONFIG_DIR)" = "/var/lib/gizlet/device/ota/$current/root/share/alsa"
test "$(gizlet run dev.gizlet.ota-test GIZLET_FONT_DIR)" = "/var/lib/gizlet/device/ota/$current/root/share/fonts"
test ! -L /data/device/ota/attempt
echo custom-entry-uses-ota
""", "/data/device/bin/ota-check")
        console.command("chmod 755 /data/device/bin/ota-check && "
                        "printf '%s\\n' '[boot]' 'entry=bin/ota-check' > /data/device/boot.ini")
        console.stop()
    with boot(private, kernel, root) as console:
        console.expect(b"\r\nLauncher: v2.0.0\r\n")
        console.expect(b"\r\nPending restart: v2.0.1\r\ncustom-entry-uses-ota\r\n")
        console.expect(PROMPT)
        # This boot restored the confirmed generation, holding the Launcher
        # release lock, and warms its runtime in the background: the warmers
        # must not keep the lock, or an update staged right after boot waits for
        # them. They have often finished by the prompt (their count is printed),
        # so rootfs_test checks that each closes the lock's descriptor.
        expect_lines(console, "pgrep -c -x cat; flock -n /run/gizlet-launcher.lock true && echo release-lock-free",
                     b"release-lock-free")
        console.command("rm /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"ota-launch-failed")
        console.expect(b"update v2.0.1 rolled back")
        console.expect(b"ota-confirmed")
        console.expect(PROMPT)
        console.enter("gizlet system ota status; current=$(readlink /data/device/ota/current); echo \"${current%.*}\"; "
                      "cat /home/check /run/gizlet/profile/apps/dev.gizlet.ota-test/kept; "
                      "/usr/lib/gizlet/gizlet-switch timezone; "
                      "test \"$(gizlet run dev.gizlet.ota-test ALSA_CONFIG_DIR)\" = "
                      "\"/var/lib/gizlet/device/ota/$current/root/share/alsa\" && "
                      "test \"$(gizlet run dev.gizlet.ota-test GIZLET_FONT_DIR)\" = "
                      "\"/var/lib/gizlet/device/ota/$current/root/share/fonts\" && echo ota-runtime-in-use")
        console.expect(b"\r\nLauncher: v2.0.0\r\n")
        console.expect(b"\r\nRolled back: v2.0.1\r\nv2.0.0\r\npersistent-user-file\r\nkept\r\n"
                       b"America/New_York\r\nota-runtime-in-use\r\n")
        console.expect(PROMPT)
        console.command("store=/data/device/ota && set -- \"$store\"/v2.0.1.* && "
                        "candidate=${1##*/} && test -d \"$1\" && "
                        "ln -s \"$candidate\" \"$store/pending\" && "
                        "ln -s \"$candidate\" \"$store/attempt\" && "
                        "ln -s \"$candidate\" /run/gizlet-ota-trial")
        console.enter("exit")
        console.expect(b"update v2.0.1 rolled back")
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        console.enter("/usr/lib/gizlet/gizlet-ota-boot restore 2.1.0 && "
                      "test ! -L /run/gizlet-ota-launcher && test -L /run/gizlet-ota-runtime && "
                      "echo newer-factory-launcher-selected")
        console.expect(b"\r\nnewer-factory-launcher-selected\r\n")
        console.expect(PROMPT)
        console.stop()
    ota_channel_scenarios(private, kernel, root, pack_release, ota_fixture)
    print("signed OTA verifies HTTPS downloads, activates a matching runtime, Launcher and CLI, and preserves user data after rollback")


def ota_channel_scenarios(private, kernel, root, pack_release, ota_fixture):
    """The system update channel: dev installs vMAJOR.MINOR.PATCH-dev.N releases; switching
    back to stable never downgrades locally at boot and instead offers the latest stable
    release to roll onto via standard OTA."""
    with boot(private, kernel, root) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        start_ota_fixture(console, pack_release, ota_fixture, "v2.0.0", "v2.0.2-dev.5")
        # On stable the newer dev release is not offered.
        expect_lines(console, "gizlet system ota channel; gizlet system ota check",
                     b"stable", b"No update available")
        console.enter("gizlet system ota channel dev && "
                      "check=$(gizlet system ota check) && printf '%s\\n' \"$check\" && "
                      "printf '%s\\n' \"$check\" | grep -q 'Available: v2.0.2-dev.5 (Runtime: false, Launcher: true,' && "
                      "cur_ino=$(stat -c %i \"/data/device/ota/$(readlink /data/device/ota/current)/image.sqfs\") && "
                      "gizlet system ota install v2.0.2-dev.5 && "
                      "pend_ino=$(stat -c %i \"/data/device/ota/$(readlink /data/device/ota/pending)/image.sqfs\") && "
                      "test \"$cur_ino\" = \"$pend_ino\" && "
                      "! grep -q '^Served Runtime ' /tmp/ota-server.log && echo runtime-reused || cat /tmp/ota-server.log")
        output = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.0.2-dev.5\r\n" in output, output.decode(errors="replace")
        assert b"\r\nruntime-reused\r\n" in output, output.decode(errors="replace")
        console.stop()
    with boot(private, kernel, root) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(console, "gizlet system ota status | grep -e '^Launcher:' -e '^Channel:'; "
                              "for p in current previous; do t=$(readlink /data/device/ota/$p); echo \"$p ${t%.*}\"; done",
                     b"Launcher: v2.0.2-dev.5", b"Channel: dev", b"current v2.0.2-dev.5", b"previous v2.0.0")
        channel_in_info = "grep -o '\"system_channel\": *\"[a-z]*\"' /data/device/info.json"
        expect_lines(console, channel_in_info, b'"system_channel": "dev"')
        expect_lines(console, "gizlet system ota channel stable",
                     b"System updates follow the stable channel")
        # A card taken to a computer before the next boot tells the desktop the channel set.
        expect_lines(console, channel_in_info, b'"system_channel": "stable"')
        console.stop()
    with boot(private, kernel, root) as console:
        # Switching back to stable never downgrades locally at boot: v2.0.2-dev.5 keeps running
        # cleanly, and checking stable offers v2.0.0 to roll onto via standard OTA.
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(console, "gizlet system ota status | grep -e '^Launcher:' -e '^Channel:'; "
                              "for p in current previous; do t=$(readlink /data/device/ota/$p); echo \"$p ${t%.*}\"; done",
                     b"Launcher: v2.0.2-dev.5", b"Channel: stable", b"current v2.0.2-dev.5", b"previous v2.0.0")
        start_ota_fixture(console, pack_release, ota_fixture, "v2.0.0", "v2.0.2-dev.6")
        console.enter("check=$(gizlet system ota check) && printf '%s\\n' \"$check\" && "
                      "printf '%s\\n' \"$check\" | grep -q 'Available: v2.0.0 (Runtime: false, Launcher: true,' && "
                      "cur_ino=$(stat -c %i \"/data/device/ota/$(readlink /data/device/ota/current)/image.sqfs\") && "
                      "gizlet system ota install v2.0.0 && "
                      "pend_ino=$(stat -c %i \"/data/device/ota/$(readlink /data/device/ota/pending)/image.sqfs\") && "
                      "test \"$cur_ino\" = \"$pend_ino\" && "
                      "! grep -q '^Served Runtime ' /tmp/ota-server.log && echo runtime-reused || cat /tmp/ota-server.log")
        output = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.0.0\r\n" in output, output.decode(errors="replace")
        assert b"\r\nruntime-reused\r\n" in output, output.decode(errors="replace")
        console.stop()
    with boot(private, kernel, root) as console:
        # After installing the stable release, the device cleanly rolls onto v2.0.0 with v2.0.2-dev.5 as previous.
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(console, "gizlet system ota status | grep -e '^Launcher:' -e '^Channel:'; "
                              "for p in current previous; do t=$(readlink /data/device/ota/$p); echo \"$p ${t%.*}\"; done; "
                              "current=$(readlink /data/device/ota/current); "
                              "test \"$(gizlet run dev.gizlet.ota-test ALSA_CONFIG_DIR)\" = "
                              "\"/var/lib/gizlet/device/ota/$current/root/share/alsa\" && echo stable-runtime-in-use; "
                              "cat /home/check",
                     b"Launcher: v2.0.0", b"Channel: stable", b"current v2.0.0", b"previous v2.0.2-dev.5",
                     b"stable-runtime-in-use", b"persistent-user-file")
        console.stop()
    print("the dev system update channel installs development releases, and back on stable OTA rolls cleanly onto the latest stable release")
