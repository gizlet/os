"""Replacing Runtime 1 while programs use it."""

import json

from .guest import PROMPT, send
from .packages import gzl


def check_runtime_reload(console):
    """New apps use the active mount and a running process keeps its own runtime path."""
    manifest = {
        "id": "dev.gizlet.test-runtime",
        "name": "Runtime path",
        "version": "1.0.0",
        "runtime": 1,
        "target": "aarch64-unknown-linux-gnu",
        "tier": "lite",
        "entry": "bin/printenv",
    }
    send(console, gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644),
                      "bin/printenv": (b"replaced in the guest", 0o755)}), "/tmp/runtime.gzl")
    console.command(
        "gizlet install /tmp/runtime.gzl && "
        "if [ -f /run/gizlet/tf1-rw/mnt/apps/dev.gizlet.test-runtime/payload.sqfs ]; then "
        "rm -rf /tmp/rt-repack && mkdir -p /tmp/rt-repack/bin && "
        "cp /usr/bin/printenv /tmp/rt-repack/bin/printenv && chmod 755 /tmp/rt-repack/bin/printenv && "
        "mksquashfs /tmp/rt-repack /run/gizlet/tf1-rw/mnt/apps/dev.gizlet.test-runtime/payload.sqfs -noappend -quiet; "
        "else cp /usr/bin/printenv /data/device/packages/apps/dev.gizlet.test-runtime/bin/printenv; fi"
    )
    console.enter("gizlet run dev.gizlet.test-runtime ALSA_CONFIG_DIR")
    console.expect(b"\r\n/var/lib/gizlet/device/runtime/1/share/alsa\r\n")
    console.expect(PROMPT)
    console.enter("gizlet run dev.gizlet.test-runtime GIZLET_FONT_DIR")
    console.expect(b"\r\n/var/lib/gizlet/device/runtime/1/share/fonts\r\n")
    console.expect(PROMPT)
    # An app runs as its own user, with a cache of its own that no other app can change.
    cache = "/var/lib/gizlet/device/cache/apps/dev.gizlet.test-runtime"
    console.enter("gizlet run dev.gizlet.test-runtime XDG_CACHE_HOME")
    console.expect(f"\r\n{cache}\r\n".encode())
    console.expect(PROMPT)
    console.enter("gizlet run dev.gizlet.test-runtime MESA_SHADER_CACHE_DIR")
    console.expect(f"\r\n{cache}/mesa\r\n".encode())
    console.expect(PROMPT)
    console.enter(f"runtime_id=$(cat /data/device/runtime/1/runtime-id) "
                  f"&& printf '%s\\n' \"$runtime_id\" | grep -Eq '^r1-[0-9a-f]{{8}}$' "
                  f"&& test ! -e /data/device/runtime/1/release-tag "
                  f"&& test -d {cache}/mesa && test -d {cache}/gstreamer-1.0 && test \"$(stat -c %a {cache})\" = 700 "
                  f"&& test \"$(gizlet run dev.gizlet.test-runtime GST_REGISTRY_1_0)\" "
                  f"= \"{cache}/gstreamer-1.0/registry-${{runtime_id}}.bin\" && echo cache-ok")
    console.expect(b"\r\ncache-ok\r\n")
    console.expect(PROMPT)
    console.command("runtime=/var/lib/gizlet/device/runtime")
    console.enter('gizlet system reload-runtime "$runtime/1.sqfs"')
    console.expect(b"\r\nRuntime 1 activated.")
    console.expect(PROMPT)
    console.command('first=$(readlink -e "$runtime/1-current")')
    console.command('first_gst=$(gizlet run dev.gizlet.test-runtime GST_REGISTRY_1_0)')
    console.enter('test "$(gizlet run dev.gizlet.test-runtime ALSA_CONFIG_DIR)" = "$first/share/alsa" && echo first-runtime')
    console.expect(b"\r\nfirst-runtime\r\n")
    console.expect(PROMPT)
    console.command('"$runtime/1-current/bin/gizlet-run" /bin/sh -c '
                    '\'touch /tmp/runtime-running; while [ ! -f /tmp/runtime-continue ]; do sleep .1; done; '
                    'test -r "$ALSA_CONFIG_PATH" && test -r "$GIZLET_FONT_DIR/GizletSans-Regular.ttf" '
                    '&& echo "$GIZLET_FONT_DIR" > /tmp/pinned-runtime\' & '
                    'old_runtime_pid=$!')
    console.enter("timeout 60 sh -c 'while [ ! -f /tmp/runtime-running ]; do sleep .1; done' && echo runtime-running")
    console.expect(b"\r\nruntime-running\r\n")
    console.expect(PROMPT)
    console.enter('gizlet system reload-runtime "$runtime/1.sqfs"')
    console.expect(b"\r\nRuntime 1 activated.")
    console.expect(PROMPT)
    console.command('second=$(readlink -e "$runtime/1-current") && touch /tmp/runtime-continue')
    console.enter('wait "$old_runtime_pid" && test "$first" != "$second" && mountpoint -q "$first" '
                  '&& test "$(cat /tmp/pinned-runtime)" = "$first/share/fonts" '
                  '&& test "$(gizlet run dev.gizlet.test-runtime ALSA_CONFIG_DIR)" = "$second/share/alsa" '
                  '&& test "$(gizlet run dev.gizlet.test-runtime GIZLET_FONT_DIR)" = "$second/share/fonts" '
                  '&& test "$first_gst" = "$(gizlet run dev.gizlet.test-runtime GST_REGISTRY_1_0)" '
                  '&& echo runtime-pinned')
    console.expect(b"\r\nruntime-pinned\r\n")
    console.expect(PROMPT)
    console.enter('echo invalid > /tmp/invalid.sqfs; gizlet system reload-runtime /tmp/invalid.sqfs; echo status-$?')
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    console.enter('test "$(readlink -e "$runtime/1-current")" = "$second" '
                  '&& test "$(ls -d "$runtime"/.runtime-1.* | wc -l)" -eq 2 '
                  '&& printf "%s\\n" "$second" > /home/active-runtime && echo reload-rejected')
    console.expect(b"\r\nreload-rejected\r\n")
    console.expect(PROMPT)


def check_runtime_after_reboot(console):
    console.enter('runtime=/var/lib/gizlet/device/runtime; active=$(cat /home/active-runtime) '
                  '&& mountpoint -q "$active" && test "$(ls -d "$runtime"/.runtime-1.* | wc -l)" -eq 1 '
                  '&& test "$(gizlet run dev.gizlet.test-runtime ALSA_CONFIG_DIR)" = "$active/share/alsa" '
                  '&& test "$(gizlet run dev.gizlet.test-runtime GIZLET_FONT_DIR)" = "$active/share/fonts" '
                  '&& echo runtime-restored')
    console.expect(b"\r\nruntime-restored\r\n")
    console.expect(PROMPT)
    console.command("gizlet uninstall dev.gizlet.test-runtime && rm /home/active-runtime")
