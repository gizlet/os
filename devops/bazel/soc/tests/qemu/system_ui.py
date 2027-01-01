"""The system UI service: focus, background audio and media sessions."""

import json

from .guest import console_output, expect_lines, mount_test_tools, send
from .packages import gzl

PLAYER = "dev.gizlet.test-player"

# A player that declares background audio: it reports a session on app.sock,
# reconnecting as the frameworks do, answers background and foreground, and
# logs every line the system sends to /tmp/player.log.
PLAYER_JS = b"""#!/tmp/test-tools/bun
import { appendFileSync } from "node:fs";
const log = (line) => appendFileSync("/tmp/player.log", line + "\\n");
let state = "playing";
function connect() {
  Bun.connect({ unix: "/run/gizlet/app.sock", socket: {
    open(s) { s.write(`commands play pause stop\\ntitle Test radio\\nduration 0\\nstate ${state}\\n`); },
    data(s, data) {
      for (const line of data.toString().split("\\n").filter(Boolean)) {
        log(line);
        if (line === "background") s.write("background ok\\n");
        if (line === "foreground") s.write("foreground ok\\n");
        if (line === "pause" || line === "play") { state = line === "pause" ? "paused" : "playing"; s.write(`state ${state}\\n`); }
      }
    },
    close() { setTimeout(connect, 300); },
    error() {},
  }}).catch(() => setTimeout(connect, 300));
}
log("started " + process.pid);
connect();
setInterval(() => {}, 1 << 30);
"""

# One exchange on system-ui.sock: sends LINE and prints the first line back,
# "none" after MS milliseconds without one.
UI_JS = b"""const [line, ms = "3000"] = process.argv.slice(2);
let done = false;
const finish = (text) => { if (!done) { done = true; console.log(text); process.exit(0); } };
await Bun.connect({ unix: "/run/gizlet/system-ui.sock", socket: {
  open(s) { s.write(line + "\\n"); },
  data(s, data) { finish(data.toString().split("\\n")[0]); },
  close() { finish("closed"); },
}});
setTimeout(() => finish("none"), Number(ms));
"""

SESSIONS = ("bun /tmp/ui.js watch | bun -e 'const t = await Bun.stdin.text(); const j = JSON.parse(t.slice(9)); "
            "console.log(\"bg=\" + j.background + \" \" + j.sessions.map(s => s.id + \":\" + s.state + \":\" + s.title).join(\",\"))'")


def player_pid(console):
    output = console_output(console, "sed -n 's/^started //p' /tmp/player.log | tail -n 1")
    return int(output.strip())


def check_system_ui(console):
    """The system UI service: an app that declares background audio goes to
    the background in a scope of its own, comes back as the same process, is
    restored after the service restarts, and is ended after its idle limit."""
    mount_test_tools(console)
    expect_lines(console, "systemctl is-active gizlet-system-ui; test -S /run/gizlet/app.sock && test -S /run/gizlet/system-ui.sock && echo sockets",
                 b"active", b"sockets")
    # Core interactive services stay protected from OOM (-500), gizlet-session keeps its
    # supervisors alive on child OOM (OOMPolicy=continue), while supervised apps reset to 0.
    expect_lines(
        console,
        "for i in $(seq 30); do systemctl -q is-active gizlet-inputd && break; sleep 1; done; "
        "systemctl show -P OOMPolicy gizlet-session.service; "
        "cat /proc/$$/oom_score_adj; "
        "cat /proc/$(systemctl show -P MainPID gizlet-system-ui)/oom_score_adj; "
        "cat /proc/$(systemctl show -P MainPID gizlet-inputd)/oom_score_adj; "
        "if systemctl -q is-active gizlet-power; then cat /proc/$(systemctl show -P MainPID gizlet-power)/oom_score_adj; else echo -500; fi",
        b"continue", b"-500", b"-500", b"-500", b"-500",
    )
    # It names the Launcher release it runs, which the Launcher's start compares
    # with its own to restart it after a system update.
    expect_lines(console, "tr '\\0' '\\n' < /proc/$(systemctl show -P MainPID gizlet-system-ui)/environ | grep -c '^GIZLET_RUNNING_LAUNCHER=.'", b"1")
    # On PowerVR targets (Allwinner A133), verify system services inherit the Vulkan ICD opt-in.
    expect_lines(console,
                 "if [ -f /usr/lib/systemd/system.conf.d/60-gizlet-powervr.conf ]; then "
                 "tr '\\0' '\\n' < /proc/$(systemctl show -P MainPID gizlet-system-ui)/environ | grep -cx 'PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1'; "
                 "else echo 1; fi",
                 b"1")
    manifest = {"schema": 2, "kind": "app", "id": PLAYER, "name": "Player", "version": "0.1.0", "runtime": 1,
                "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/player.js", "background": ["audio"]}
    send(console, gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/player.js": (PLAYER_JS, 0o755)}), "/tmp/player.gzl")
    send(console, UI_JS, "/tmp/ui.js")
    console.command("gizlet install /tmp/player.gzl >/dev/null")
    run = f"(gizlet run {PLAYER} </dev/null >/tmp/player.out 2>&1; echo run-$? >> /tmp/player.out) &"
    console.command(f"rm -f /tmp/player.log /tmp/player.out; {run}")
    expect_lines(console, "for i in $(seq 60); do grep -q '^started' /tmp/player.log 2>/dev/null && break; sleep 1; done; sleep 2; echo waited", b"waited")
    expect_lines(console, f"systemctl is-active gizlet-app-{PLAYER}.scope", b"active")
    pid = player_pid(console)
    # Even when launched from the -500 session/recovery shell, supervised apps reset to 0.
    expect_lines(console, f"cat /proc/{pid}/oom_score_adj", b"0")
    expect_lines(console, SESSIONS, f"bg=null {PLAYER}:playing:Test radio".encode())
    # Going home: the app hears background, its supervisor returns 0, and it keeps running.
    expect_lines(console, "bun /tmp/ui.js home", b"ok")
    expect_lines(console, "for i in $(seq 20); do grep -q '^run-' /tmp/player.out && break; sleep 1; done; cat /tmp/player.out",
                 f"gizlet: {PLAYER} goes on in the background".encode(), b"run-0")
    expect_lines(console, f"grep -x background /tmp/player.log; cat /run/gizlet/system-ui/background; cat /proc/{pid}/oom_score_adj",
                 b"background", f"{PLAYER} {pid}".encode(), b"900")
    expect_lines(console, SESSIONS, f"bg={PLAYER} {PLAYER}:playing:Test radio".encode())
    # Running it again brings the same process forward.
    console.command(f"rm -f /tmp/player.out; {run}")
    expect_lines(console, "for i in $(seq 20); do grep -qx foreground /tmp/player.log && break; sleep 1; done; sleep 1; "
                          f"pgrep -c -f bin/player.js; cat /proc/{pid}/oom_score_adj; test -e /run/gizlet/system-ui/background || echo no-background",
                 b"1", b"0", b"no-background")
    assert player_pid(console) == pid, "the player was started again"
    # Back to the background, paused; the service restarts with a 3 s idle limit,
    # finds the app again, and ends it.
    expect_lines(console, "bun /tmp/ui.js home", b"ok")
    expect_lines(console, "for i in $(seq 20); do grep -q '^run-' /tmp/player.out && break; sleep 1; done; tail -n 1 /tmp/player.out", b"run-0")
    expect_lines(console, f"bun /tmp/ui.js 'command {PLAYER} pause' 500", b"none")
    console.command("mkdir -p /run/systemd/system/gizlet-system-ui.service.d && "
                    "printf '[Service]\\nEnvironment=GIZLET_BACKGROUND_IDLE_LIMIT=3\\n' > /run/systemd/system/gizlet-system-ui.service.d/test.conf && "
                    "systemctl daemon-reload && systemctl restart gizlet-system-ui")
    expect_lines(console, "for i in $(seq 30); do pgrep -f bin/player.js >/dev/null || break; sleep 1; done; "
                          "pgrep -c -f bin/player.js; test -e /run/gizlet/system-ui/background || echo no-background; "
                          f"systemctl is-active gizlet-app-{PLAYER}.scope",
                 b"0", b"no-background", b"inactive")
    expect_lines(console, "journalctl -b -o cat -u gizlet-system-ui | grep -c 'paused in the background too long'", b"1")
    console.command("rm -r /run/systemd/system/gizlet-system-ui.service.d && systemctl daemon-reload && systemctl restart gizlet-system-ui")
    console.command(f"gizlet uninstall {PLAYER} >/dev/null")
