"""Profiles, each with its own saves, settings and services."""

import hashlib
import json

from .guest import PROMPT, boot, expect_lines, send, wait_active, wait_restart, wait_text
from .packages import gzl, service_gzl

PROFILE_APP = "dev.gizlet.test-profile"
PROFILE_SERVICE = "dev.gizlet.test-profile-service"
PROFILE_UNIT = f"gizlet-service-{PROFILE_SERVICE}.service"


def profile_app_gzl():
    """An app that counts its runs in its save folder and prints the folder and the count."""
    manifest = {"schema": 2, "kind": "app", "id": PROFILE_APP, "name": "Profile Test", "version": "0.1.0",
                "runtime": 1, "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/count"}
    count = (b'#!/bin/sh\nn=$(cat "$GIZLET_SAVE_DIR/runs" 2>/dev/null || echo 0)\n'
             b'echo $((n + 1)) > "$GIZLET_SAVE_DIR/runs"\necho "profile-app $GIZLET_SAVE_DIR $((n + 1))"\n')
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/count": (count, 0o755)})


def profile_service_gzl():
    """A service that counts its starts in its state folder and writes `stopped` there when it is stopped."""
    return service_gzl(PROFILE_SERVICE, "0.1.0", (
        b'n=$(cat "$GIZLET_STATE_DIR/starts" 2>/dev/null || echo 0)\n'
        b'echo $((n + 1)) > "$GIZLET_STATE_DIR/starts"\n'
        b'rm -f "$GIZLET_STATE_DIR/stopped"\n'
        b'trap \'echo stopped > "$GIZLET_STATE_DIR/stopped"; sync; exit 0\' TERM\n'
        b'while :; do sleep 1 & wait $!; done\n'))


def current_profile(console):
    """The ID of the profile mounted at boot."""
    console.enter("echo profile-$(cat /run/gizlet/profile.id)-")
    console.expect(b"\r\nprofile-")
    profile = console.expect(b"-\r\n").decode()
    console.expect(PROMPT)
    return profile


def check_profiles(disk, kernel, root):
    """Two profiles on one card: each keeps its own saves, favorites, home folder, service state and start at
    boot choice, while installed apps and services are shared. A switch stops the current profile's services
    and restarts into the other one; uninstalling keeps every profile's data; deleting a profile removes it
    whole, and the current one cannot be deleted."""
    # How many times the current profile's service has started, which it writes as it starts.
    starts = f"/run/gizlet/profile/services/{PROFILE_SERVICE}/starts"
    with boot(disk, kernel, root) as console:
        console.expect(PROMPT)
        console.command("printf '%s\\n' '[boot]' 'entry=bin/hello' > /data/device/boot.ini")
        first = current_profile(console)
        # The first boot made one profile without a name.
        expect_lines(console, "gizlet profile list", f"{first}\tDefault\tcurrent".encode())
        send(console, profile_app_gzl(), "/tmp/profile-app.gzl")
        send(console, profile_service_gzl(), "/tmp/profile-service.gzl")
        console.command("gizlet install /tmp/profile-app.gzl && gizlet install /tmp/profile-service.gzl")
        expect_lines(console, f"gizlet run {PROFILE_APP}; gizlet run {PROFILE_APP}",
                     f"profile-app /run/gizlet/profile/apps/{PROFILE_APP} 1".encode(),
                     f"profile-app /run/gizlet/profile/apps/{PROFILE_APP} 2".encode())
        console.command(f"printf 'favorite = {PROFILE_APP}\\n' >> /run/gizlet/profile/launcher/settings.ini")
        expect_lines(console, f"{wait_active(PROFILE_UNIT)}; {wait_text(starts, 1)}; cat /home/check",
                     b"active", b"1", b"persistent-user-file")
        console.enter(f"gizlet profile delete {first} --yes; echo status-$?")
        console.expect(b"is the current profile; switch to another one first")
        console.expect(b"\r\nstatus-1\r\n")
        console.expect(PROMPT)
        console.enter("gizlet profile create Ben")
        console.expect(b"\r\ncreated the profile Ben (")
        console.expect(PROMPT)
        console.enter("gizlet profile switch ben")
        console.expect(b"\r\nstopped the services; restarting into Ben (")
        wait_restart(console)
    with boot(disk, kernel, root) as console:
        # boot.ini is the device's, so the same entry starts.
        console.expect(b"starting /var/lib/gizlet/device/bin/hello")
        console.expect(PROMPT)
        second = current_profile(console)
        assert second != first, "the switch mounted the same profile"
        expect_lines(console, "gizlet profile list", f"{first}\tDefault\t".encode(), f"{second}\tBen\tcurrent".encode())
        # The first profile's service stopped before the restart and wrote that to its own state;
        # this profile starts nothing it did not choose.
        expect_lines(console, f"cat /data/profiles/{first}/services/{PROFILE_SERVICE}/stopped; systemctl is-active {PROFILE_UNIT}; "
                              f"gizlet service list | cut -f1,3,4 | grep {PROFILE_SERVICE}",
                     b"stopped", b"inactive", f"{PROFILE_SERVICE}\tstopped\tdisabled".encode())
        # None of the first profile's saves, favorites, service state or home files are here.
        expect_lines(console, "ls -A /run/gizlet/profile/apps /run/gizlet/profile/services /home | grep -v ':$' | grep -c .; "
                              "test -e /run/gizlet/profile/launcher/settings.ini || echo no-settings",
                     b"0", b"no-settings")
        # The app installed there runs here, with this profile's save folder.
        policy = "/data/device/settings/parental.ini"
        digest = hashlib.sha256(b"test:2468").hexdigest()
        console.command(f"mkdir -p /data/device/settings && printf 'pin = test:{digest}\\nchild = {second}\\n' > {policy}")
        for command in ("run", "start"):
            expect_lines(console, f"gizlet {command} {PROFILE_APP} || echo denied",
                         f"gizlet: {PROFILE_APP} is not allowed in this profile. A parent can allow it in Settings → Profiles.".encode(), b"denied")
        console.command(f"printf 'allow = {second} {PROFILE_APP}\\n' >> {policy}")
        expect_lines(console, f"gizlet run {PROFILE_APP}", f"profile-app /run/gizlet/profile/apps/{PROFILE_APP} 1".encode())
        # Uninstalling removes the packages for everyone and keeps every profile's data.
        console.command(f"gizlet uninstall {PROFILE_APP} && gizlet uninstall {PROFILE_SERVICE}")
        expect_lines(console, f"gizlet list | grep -c {PROFILE_APP}; cat /data/profiles/{first}/apps/{PROFILE_APP}/runs "
                              f"/run/gizlet/profile/apps/{PROFILE_APP}/runs /data/profiles/{first}/services/{PROFILE_SERVICE}/starts",
                     b"0", b"2", b"1", b"1")
        # Installed again here, the service is this profile's to start at boot; the first keeps its own choice.
        send(console, profile_service_gzl(), "/tmp/profile-service.gzl")
        console.command("gizlet install /tmp/profile-service.gzl")
        expect_lines(console, f"{wait_active(PROFILE_UNIT)}; {wait_text(starts, 1)}; "
                              f"cat /run/gizlet/profile/enabled-services; grep -cx {PROFILE_SERVICE} /data/profiles/{first}/enabled-services",
                     b"active", b"1", PROFILE_SERVICE.encode(), b"1")
        console.enter(f"gizlet profile delete Ben --yes; echo status-$?")
        console.expect(b"is the current profile; switch to another one first")
        console.expect(b"\r\nstatus-1\r\n")
        console.expect(PROMPT)
        for switch in (f"gizlet profile switch {first}", f"printf '1111\\n' | gizlet profile switch {first} --pin-stdin"):
            expect_lines(console, f"{switch} || echo refused; cat /data/device/boot-profile; systemctl is-active {PROFILE_UNIT}",
                         b"refused", second.encode(), b"active")
        console.enter(f"printf '2468\\n' | gizlet profile switch {first} --pin-stdin")
        console.expect(b"\r\nstopped the services; restarting into Default (")
        wait_restart(console)
    with boot(disk, kernel, root) as console:
        console.expect(b"starting /var/lib/gizlet/device/bin/hello")
        console.expect(PROMPT)
        assert current_profile(console) == first, "the switch back mounted another profile"
        # The second profile's service stopped with it; this one starts it at boot with its own state.
        expect_lines(console, f"cat /data/profiles/{second}/services/{PROFILE_SERVICE}/stopped; {wait_active(PROFILE_UNIT)}; "
                              f"{wait_text(starts, 2)}",
                     b"stopped", b"active", b"2")
        # Everything the first profile kept is back, and the app installed again goes on from its saves.
        send(console, profile_app_gzl(), "/tmp/profile-app.gzl")
        console.command("gizlet install /tmp/profile-app.gzl")
        expect_lines(console, f"gizlet run {PROFILE_APP}; grep -c favorite /run/gizlet/profile/launcher/settings.ini; "
                              "cat /home/check /run/gizlet/profile/apps/dev.gizlet.test-hello/kept",
                     f"profile-app /run/gizlet/profile/apps/{PROFILE_APP} 3".encode(), b"1", b"persistent-user-file", b"kept")
        # Deleting another profile asks first, then removes all it kept.
        console.enter("gizlet profile delete Ben; echo status-$?")
        console.expect(f"run `gizlet profile delete {second} --yes`".encode())
        console.expect(b"\r\nstatus-1\r\n")
        console.expect(PROMPT)
        expect_lines(console, f"gizlet profile delete Ben --yes; test -e /data/profiles/{second} || echo gone; gizlet profile list | wc -l",
                     f"deleted the profile Ben ({second}) with all its data".encode(), b"gone", b"1")
        console.command(f"gizlet uninstall {PROFILE_APP} && gizlet uninstall {PROFILE_SERVICE}")
        console.stop()
    print("profiles keep their own saves, favorites, home folder, service state and boot choice over shared apps and "
          "services; a switch stops the current profile's services and restarts into the other; uninstalling keeps "
          "every profile's data; deleting removes a profile whole, never the current one")
