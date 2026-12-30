"""Installing apps from files and from a Store, and running them."""

import json
import os
import re

from .guest import PROMPT, expect_lines, mount_test_tools, send
from .packages import gzl, service_gzl, shell_app


def check_apps(console):
    """Installs, lists, runs and removes an app with the gizlet command, and refuses a tampered package."""
    console.enter("gizlet")
    console.expect(b"usage: gizlet <command>")
    console.expect(PROMPT)
    console.enter("/usr/lib/gizlet/launcher/bin/cli target")
    console.expect(b"\r\naarch64-unknown-linux-gnu lite\r\n")
    console.expect(PROMPT)
    console.enter("eval \"$(GIZLET_SWAP_AB=1 gizlet input resolve --sh)\" && echo \"input=$GIZLET_SWAP_AB_RESOLVED:$GIZLET_GAMEPAD_A:$GIZLET_GAMEPAD_B\"")
    console.expect(b"\r\ninput=1:south:east\r\n")
    console.expect(PROMPT)
    manifest = {
        "schema": 1,
        "id": "dev.gizlet.test-hello",
        "name": "Hello",
        "names": {"zh-CN": "你好"},
        "version": "0.1.0",
        "runtime": 1,
        "target": "aarch64-unknown-linux-gnu",
        "tier": "lite",
        "entry": "bin/hello.sh",
    }
    hello = (b'#!/bin/sh\n'
             b'printf \'hello-app %s %s %s\\n\' "$GIZLET_SWAP_AB" "$PWD" "$GIZLET_SAVE_DIR"\n'
             b'printf \'kept\\n\' > "$GIZLET_SAVE_DIR/kept"\n')
    files = {"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/hello.sh": (hello, 0o755), "assets/a.txt": (b"asset\n", 0o644)}
    send(console, gzl(files), "/tmp/hello.gzl")
    # A file changed after packing no longer matches CHECKSUMS.
    send(console, gzl(dict(files, **{"assets/a.txt": (b"other\n", 0o644)}), listed=files), "/tmp/bad.gzl")
    console.enter("gizlet install /tmp/bad.gzl; echo status-$?")
    console.expect(b"does not match its checksum")
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    console.enter("gizlet install /tmp/hello.gzl")
    console.expect(b"\r\ninstalled dev.gizlet.test-hello 0.1.0 (Hello) in /media/tf1/apps/dev.gizlet.test-hello")
    console.expect(PROMPT)
    console.enter("gizlet list")
    console.expect(b"\r\ndev.gizlet.test-hello\t0.1.0\tHello\r\n")
    console.expect(PROMPT)
    # The kernel keeps all but critical messages off the console the LCD shows between apps.
    console.enter("cat /proc/sys/kernel/printk")
    console.expect(b"\r\n3\t4\t1\t7\r\n")
    console.expect(PROMPT)
    # The kernel provides /dev/fb*, which the boot splash draws on (QEMU's virt machine has no display).
    expect_lines(console, "awk '$2 == \"fb\" { print \"fb-major-\" $1 }' /proc/devices", b"fb-major-29")
    # Without a framebuffer the boot splash exits at once, stays active (exited) so
    # later sysinit.target transactions never re-run it, and stopping it does nothing.
    expect_lines(console, "printf 'splash=%s:%s:%s\\n' \"$(systemctl show -P ActiveState gizlet-splash)\" "
                          "\"$(systemctl show -P SubState gizlet-splash)\" \"$(systemctl show -P Result gizlet-splash)\"; "
                          "test -f /run/gizlet-splash.done && echo splash-stamp; "
                          "printf 'splash-lines=%s\\n' \"$(journalctl -b -o cat -u gizlet-splash | grep -cx 'gizlet-splash: no framebuffer; nothing to show')\"; "
                          "[ -e /run/gizlet-splash.sock ] || echo no-socket; /usr/lib/gizlet/gizlet-splash stop; echo status-$?",
                 b"splash=active:exited:success", b"splash-stamp", b"splash-lines=1", b"no-socket", b"status-0")
    # Early-boot power guard exits 0 cleanly without a battery (QEMU), stays active (exited)
    # so udev/sysinit.target transactions never re-activate offline charging on top of
    # gizlet-splash, enforces both the per-boot stamp and /run/gizlet-splash.lock, and
    # handles charger, warm-reboot, low-battery, and healthy states against a mock sysfs tree.
    expect_lines(
        console,
        "printf 'guard=%s:%s:%s\\n' \"$(systemctl show -P ActiveState gizlet-boot-guard)\" "
        "\"$(systemctl show -P SubState gizlet-boot-guard)\" \"$(systemctl show -P Result gizlet-boot-guard)\"; "
        "test -f /run/gizlet-boot-guard.done && echo guard-stamp; "
        "bg_ts=$(systemctl show -P ExecMainStartTimestampMonotonic gizlet-boot-guard); "
        "sp_ts=$(systemctl show -P ExecMainStartTimestampMonotonic gizlet-splash); "
        "[ \"$bg_ts\" -gt 0 ] && [ \"$sp_ts\" -gt 0 ] && systemctl start sysinit.target && "
        "[ \"$(systemctl show -P ExecMainStartTimestampMonotonic gizlet-boot-guard)\" = \"$bg_ts\" ] && echo guard-once; "
        "[ \"$(systemctl show -P ExecMainStartTimestampMonotonic gizlet-splash)\" = \"$sp_ts\" ] && echo splash-once; "
        "rm -rf /tmp/bg-sys && mkdir -p /tmp/bg-sys/usb /tmp/bg-sys/bat && "
        "printf 'USB\\n' > /tmp/bg-sys/usb/type && printf '1\\n' > /tmp/bg-sys/usb/online && "
        "printf 'Battery\\n' > /tmp/bg-sys/bat/type && printf '1\\n' > /tmp/bg-sys/bat/present && "
        "printf 'Charging\\n' > /tmp/bg-sys/bat/status && printf '42\\n' > /tmp/bg-sys/bat/capacity && "
        "printf '3900000\\n' > /tmp/bg-sys/bat/voltage_now && "
        "GIZLET_POWER_SYSFS=/tmp/bg-sys GIZLET_BOOT_CMDLINE='gizlet.boot_reason=charger' /usr/lib/gizlet/gizlet-splash --boot-guard 2>&1 | grep -qx 'gizlet-boot-guard: already completed this boot; skipping' && echo stamp-skipped && "
        "rm -f /tmp/bg-stamp /tmp/bg-lock && "
        "flock /tmp/bg-lock sh -c 'GIZLET_BOOT_GUARD_STAMP=/tmp/bg-stamp GIZLET_SPLASH_LOCK=/tmp/bg-lock GIZLET_POWER_SYSFS=/tmp/bg-sys GIZLET_BOOT_CMDLINE=gizlet.boot_reason=charger /usr/lib/gizlet/gizlet-splash --boot-guard' 2>&1 | grep -qx 'gizlet-boot-guard: framebuffer busy (boot splash active); skipping' && "
        "test ! -e /tmp/bg-stamp && echo lock-skipped && rm -f /tmp/bg-stamp /tmp/bg-lock && "
        "GIZLET_POWER_SYSFS=/tmp/bg-sys GIZLET_BOOT_CMDLINE='gizlet.boot_reason=charger' /usr/lib/gizlet/gizlet-splash --boot-guard --check && "
        "GIZLET_POWER_SYSFS=/tmp/bg-sys GIZLET_BOOT_CMDLINE='gizlet.boot_reason=reboot' /usr/lib/gizlet/gizlet-splash --boot-guard --check && "
        "printf '0\\n' > /tmp/bg-sys/usb/online && printf 'Discharging\\n' > /tmp/bg-sys/bat/status && "
        "printf '2\\n' > /tmp/bg-sys/bat/capacity && printf '3320000\\n' > /tmp/bg-sys/bat/voltage_now && "
        "GIZLET_POWER_SYSFS=/tmp/bg-sys GIZLET_BOOT_LOW_UV=3450000 GIZLET_BOOT_CMDLINE='gizlet.boot_reason=button' /usr/lib/gizlet/gizlet-splash --boot-guard --check && "
        "printf '50\\n' > /tmp/bg-sys/bat/capacity && printf '3920000\\n' > /tmp/bg-sys/bat/voltage_now && "
        "GIZLET_POWER_SYSFS=/tmp/bg-sys GIZLET_BOOT_LOW_UV=3450000 GIZLET_BOOT_CMDLINE='gizlet.boot_reason=button' /usr/lib/gizlet/gizlet-splash --boot-guard --check && "
        "rm -rf /tmp/bg-sys && "
        "/usr/lib/gizlet/save-boot-log reboot-flag && "
        "flock /run/gizlet-bootfs.lock sh -c 'mount -o ro \"$(/usr/lib/gizlet/gizlet-boot-device)\" /mnt && test -f /mnt/gizlet-reboot.flag && echo flag-set; umount /mnt' && "
        "/usr/lib/gizlet/save-boot-log clear-reboot-flag && "
        "flock /run/gizlet-bootfs.lock sh -c 'mount -o ro \"$(/usr/lib/gizlet/gizlet-boot-device)\" /mnt && test ! -e /mnt/gizlet-reboot.flag && echo flag-cleared; umount /mnt'",
        b"guard=active:exited:success",
        b"guard-stamp",
        b"guard-once",
        b"splash-once",
        b"stamp-skipped",
        b"lock-skipped",
        b"boot_guard mode=charging reason=charger present=1 ext=1 pct=42 uv=3900000",
        b"boot_guard mode=normal reason=reboot present=1 ext=1 pct=42 uv=3900000",
        b"boot_guard mode=low_battery reason=button present=1 ext=0 pct=2 uv=3320000",
        b"boot_guard mode=normal reason=button present=1 ext=0 pct=50 uv=3920000",
        b"flag-set",
        b"flag-cleared",
    )
    # Production rootfs does not ship /usr/bin/bun; JS/TS apps use gizlet/runtime-bunjs.
    expect_lines(
        console,
        "test ! -e /usr/bin/bun && test ! -e /usr/share/licenses/bun/LICENSE.md && echo no-rootfs-bun",
        b"no-rootfs-bun",
    )
    console.enter("gizlet run dev.gizlet.test-hello")
    out = console.expect(PROMPT)
    assert re.search(
        rb"\r\nhello-app 0 /run/gizlet/mnt/native-dev\.gizlet\.test-hello-\d+ /run/gizlet/profile/apps/dev\.gizlet\.test-hello\r\n",
        out,
    ), out.decode(errors="replace")
    # Without a launcher on a screen, start says to use run.
    console.enter("gizlet start dev.gizlet.test-hello; echo status-$?")
    console.expect(b"no launcher is on the screen")
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    # Manifest schema 2 names its kind: an app installs and runs like a schema 1 one.
    # Services are checked by check_services.
    v2 = (b'#!/bin/sh\necho "hello-v2 $GIZLET_APP_ID"\n', 0o755)
    v2_manifest = dict(manifest, schema=2, kind="app", id="dev.gizlet.test-v2", entry="bin/hello.sh")
    send(console, gzl({"manifest.json": (json.dumps(v2_manifest).encode(), 0o644), "bin/hello.sh": v2}), "/tmp/app.gzl")
    console.enter("gizlet install /tmp/app.gzl")
    console.expect(b"\r\ninstalled dev.gizlet.test-v2 0.1.0 (Hello) in /media/tf1/apps/dev.gizlet.test-v2")
    console.expect(PROMPT)
    console.enter("gizlet run dev.gizlet.test-v2")
    console.expect(b"\r\nhello-v2 dev.gizlet.test-v2\r\n")
    console.expect(PROMPT)
    console.enter("gizlet list | cut -f1 | sort | tr '\\n' ' '; echo")
    console.expect(b"\r\ndev.gizlet.test-hello dev.gizlet.test-v2 \r\n")
    console.expect(PROMPT)
    console.command("gizlet uninstall dev.gizlet.test-v2")
    console.enter("gizlet uninstall dev.gizlet.test-hello && cat /run/gizlet/profile/apps/dev.gizlet.test-hello/kept")
    console.expect(b"\r\nremoved dev.gizlet.test-hello; each profile keeps its files")
    console.expect(b"\r\nkept\r\n")
    console.expect(PROMPT)
    console.enter("gizlet list | wc -l; { ls -A /data/device/packages/apps; [ -d /media/tf1/apps ] && ls -A /media/tf1/apps; } | grep -vxE 'README[.]md|[.](lock|running-.*)' | wc -l")
    # Nothing is left but the lock files and managed apps/README.md: no staging, removal or backup folders.
    console.expect(b"\r\n0\r\n0\r\n")
    console.expect(PROMPT)
    print("gizlet installs, lists, runs and removes schema 1 and 2 .gzl apps, and refuses one that fails its checksums")


STORE_APP = "dev.gizlet.test-store"

# HTTPS fixture for the Store API and download paths.
# `version` holds the release the API offers; `fault` set to `drop` cuts the next download in half;
# `renamed` makes another GitHub repository hold the store test's path.
STORE_SERVER = r"""
import { appendFileSync } from "node:fs";
import { createHash } from "node:crypto";
const root = "/tmp/store";
const REPO = "github.com/fixture/store-test";
const CLOCK = "github.com/fixture/clock";
const TARGET = "aarch64-unknown-linux-gnu";
const state = async (name) => (await Bun.file(`${root}/${name}`).text().catch(() => "")).trim();
const json = (body, status = 200) => Response.json(body, { status });
const error = (status, code, message) => json({ error: { code, message } }, status);
async function pkg(file) {
  const bytes = new Uint8Array(await Bun.file(`${root}/pkg/${file}`).arrayBuffer());
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  return { file, target: TARGET, tier: "lite", entry: "bin/hello.sh", size: bytes.length, sha256, url: `https://gizlet.io/assets/pkg/${file}?sha256=${sha256}` };
}
const summary = (version) => ({
  repo: REPO, id: "dev.gizlet.test-store", name: "Store Test", names: { "zh-CN": "商店测试" },
  description: "An app the Store installs.", kind: "app", category: "game", color: "#7b4dff",
  device_icon_url: null, device_cover_url: null, version, visibility: "listed", rating: { average: 4.5, count: 2 },
});
const others = {
  [CLOCK]: { id: "dev.gizlet.test-clock", name: "Clock", kind: "service", version: "1.0.0", file: "clock-1.0.0.gzl" },
  "github.com/fixture/impostor": { id: "dev.gizlet.test-store", name: "Impostor", kind: "app", version: "2.0.0", file: "impostor-2.0.0.gzl" },
  // Only a static musl build, which the device runs; the API matches targets exactly.
  "github.com/fixture/static": { id: "dev.gizlet.test-static", name: "Static", kind: "app", version: "1.0.0", file: "static-1.0.0.gzl", target: "aarch64-unknown-linux-musl" },
  "github.com/fixture/runner-a": {
    id: "dev.gizlet.runner-a", name: "Runner A", kind: "app", version: "1.0.0", file: "runner-a-1.0.0.gzl",
    runtimes: [
      { repo: "github.com/fixture/test-runner", id: "io.gizlet.test-runner", version: "1.0.0", file: "test-runner-1.0.0.gzl" },
      { repo: "github.com/fixture/test-rt", id: "io.gizlet.test-rt", version: "1.0.0", file: "test-rt-1.0.0.gzl" },
    ],
  },
  "github.com/fixture/runner-b": {
    id: "dev.gizlet.runner-b", name: "Runner B", kind: "app", version: "1.0.0", file: "runner-b-1.0.0.gzl",
    runtimes: [
      { repo: "github.com/fixture/test-runner", id: "io.gizlet.test-runner", version: "1.0.0", file: "test-runner-1.0.0.gzl" },
      { repo: "github.com/fixture/test-rt", id: "io.gizlet.test-rt", version: "1.0.0", file: "test-rt-1.0.0.gzl" },
    ],
  },
};
const MUSL = "aarch64-unknown-linux-musl";
Bun.serve({
  port: 443,
  hostname: "127.0.0.1",
  idleTimeout: 0,
  tls: { key: Bun.file(`${root}/tls.key`), cert: Bun.file(`${root}/tls.crt`) },
  async fetch(req) {
    const url = new URL(req.url);
    const host = (req.headers.get("host") ?? "").split(":")[0];
    const path = url.pathname;
    appendFileSync(`${root}/requests.log`, `${req.method} ${host}${path} range=${req.headers.get("range") ?? "-"}\n`);
    const version = await state("version");
    if (path === "/healthz") return new Response("ready");
    if (host !== "gizlet.io" && host !== "mirror.test") return new Response("Not found", { status: 404 });
    if (path.startsWith("/assets/pkg/")) {
      const file = Bun.file(`${root}${path.slice("/assets".length)}`);
      if (!(await file.exists())) return new Response("Not found", { status: 404 });
      const range = /^bytes=(\d+)-$/.exec(req.headers.get("range") ?? "");
      if (range) {
        const start = Number(range[1]);
        return new Response(file.slice(start), { status: 206, headers: { "content-range": `bytes ${start}-${file.size - 1}/${file.size}` } });
      }
      if ((await state("fault")) === "hold") {
        const bytes = new Uint8Array(await file.arrayBuffer());
        let sent = 0;
        return new Response(new ReadableStream({
          async pull(controller) {
            if (!sent) {
              sent = bytes.length >> 1;
              controller.enqueue(bytes.slice(0, sent));
              return;
            }
            while ((await state("fault")) === "hold") await Bun.sleep(25);
            controller.enqueue(bytes.slice(sent));
            controller.close();
          },
        }), { headers: { "content-length": String(bytes.length) } });
      }
      if ((await state("fault")) === "drop") {
        await Bun.write(`${root}/fault`, "");
        const bytes = new Uint8Array(await file.arrayBuffer());
        return new Response(new ReadableStream({
          start(c) {
            c.enqueue(bytes.slice(0, bytes.length >> 1));
            setTimeout(() => c.error(new Error("dropped")), 50);
          },
        }), { headers: { "content-length": String(bytes.length) } });
      }
      return new Response(file);
    }
    const device = url.searchParams.get("target") === TARGET && url.searchParams.get("tier") === "lite";
    const asked = url.searchParams.get("target");
    if (path === "/api/v1/featured" || path === "/api/v1/gizlets") {
      if (!device) return error(400, "bad_request", "the Store asks for this device");
      const app = summary(version);
      const { id, name, kind, version: clockVersion } = others[CLOCK];
      const clock = { repo: CLOCK, id, name, kind, version: clockVersion, visibility: "listed" };
      if (path === "/api/v1/featured") {
        return json({ hero: [app], sections: [
          { id: "new", title: "New", titles: { "zh-CN": "最新" }, layout: "row", gizlets: [app] },
          { id: "services", title: "Services", titles: { "zh-CN": "服务" }, layout: "row", gizlets: [clock] },
        ] });
      }
      const kindFilter = url.searchParams.get("kind");
      const q = (url.searchParams.get("q") ?? "").toLowerCase();
      let list = [app, clock];
      if (kindFilter) list = list.filter(gizlet => gizlet.kind === kindFilter);
      if (q) list = list.filter(gizlet => gizlet.name.toLowerCase().includes(q));
      return json({ gizlets: list, next_cursor: null });
    }
    if (path === "/api/v1/resolve") {
      const link = url.searchParams.get("url");
      const github = /github\.com\/([^/]+)\/([^/?#]+)/i.exec(link);
      const named = github ? `github.com/${github[1]}/${github[2]}`.toLowerCase() : null;
      const repo = link === "gizlet.io/storetest" ? REPO : named === REPO || others[named] ? named : null;
      return repo ? json({ repo }) : error(404, "not_found", `${link} leads nowhere`);
    }
    if (path === `/api/v1/gizlets/${REPO}`) {
      return json({ ...summary(version), owner: "fixture", device_screenshots: [], controls: [{ button: "a", action: "Jump", actions: {} }], packages: [await pkg(`store-${version}.gzl`)] });
    }
    // The other repositories' pages, as an app asking for one through the broker reads them.
    const other = /^\/api\/v1\/gizlets\/(github\.com\/fixture\/[^/]+)$/.exec(path);
    if (other && others[other[1]]) {
      const g = others[other[1]];
      return json({ repo: other[1], id: g.id, name: g.name, kind: g.kind, version: g.version, visibility: "listed", owner: "fixture",
                    device_screenshots: [], controls: [], packages: g.target ? [] : [await pkg(g.file)] });
    }
    const install = /^\/api\/v1\/gizlets\/(.+)\/install$/.exec(path);
    if (install && (device || (asked === MUSL && url.searchParams.get("tier") === "lite"))) {
      const repo = install[1];
      if (repo === REPO) return json({ repo, repository_id: (await state("renamed")) ? 9999 : 4242, id: "dev.gizlet.test-store", name: "Store Test", kind: "app", version, tag: `v${version}`, package: await pkg(`store-${version}.gzl`) });
      const g = others[repo];
      if (g?.target && g.target !== asked) return error(404, "no_compatible_package", `${g.name} has no package for ${asked} (lite)`);
      if (g) {
        const runtimes = g.runtimes ? await Promise.all(g.runtimes.map(async (rt) => ({
          repo: rt.repo, repository_id: 6161, id: rt.id, version: rt.version, tag: `v${rt.version}`, ...(await pkg(rt.file)),
        }))) : [];
        return json({ repo, repository_id: 5150, id: g.id, name: g.name, kind: g.kind, version: g.version, tag: `v${g.version}`, package: await pkg(g.file), runtimes });
      }
    }
    if (path === "/api/v1/updates" && req.method === "POST") {
      const body = await req.json();
      const gizlets = [];
      for (const one of body.installed) {
        if (one.repo === "github.com/fixture/static") {
          if (body.target !== MUSL) gizlets.push({ ...one, installed: one.version, status: "no_package" });
          else if (one.version === "1.0.1") gizlets.push({ ...one, installed: one.version, status: "current", version: "1.0.1" });
          else gizlets.push({ ...one, installed: one.version, status: "update", version: "1.0.1", tag: "v1.0.1", kind: "app", name: "Static", package: await pkg("static-1.0.1.gzl") });
          continue;
        }
        if (one.repo !== REPO || one.id !== "dev.gizlet.test-store") {
          gizlets.push({ ...one, installed: one.version, status: "not_found" });
        } else if (one.repository_id !== 4242) {
          gizlets.push({ ...one, installed: one.version, status: "repository_changed" });
        } else if (one.version === version) {
          gizlets.push({ ...one, installed: one.version, status: "current", version, name: "Store Test" });
        } else {
          gizlets.push({ ...one, installed: one.version, status: "update", version, tag: `v${version}`, kind: "app", name: "Store Test", package: await pkg(`store-${version}.gzl`) });
        }
      }
      return json({ gizlets });
    }
    return error(404, "not_found", `no route for ${req.method} ${path}`);
  },
});
console.log("store-server-up");
"""


def store_app(app_id, version, pad=16 << 10, target="aarch64-unknown-linux-gnu"):
    """An app package for the Store test; PAD random bytes make a download worth cutting in half."""
    manifest = {"schema": 2, "kind": "app", "id": app_id, "name": "Store Test", "names": {"zh-CN": "商店测试"},
                "version": version, "runtime": 1, "target": target, "tier": "lite",
                "entry": "bin/hello.sh"}
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644),
                "bin/hello.sh": (f'#!/bin/sh\necho "store-app {version}"\n'.encode(), 0o755),
                "assets/pad.bin": (os.urandom(pad), 0o644)})


def check_background_store(console):
    # Snapshot drains finished jobs. Collect both results across snapshots and
    # poll in one process per phase instead of starting Bun for every sample.
    send(console, b"""import { createConnection } from "node:net";
import { writeFileSync } from "node:fs";
import { setTimeout as pause } from "node:timers/promises";

async function request(command) {
  for (let attempt = 1; ; attempt++) {
    try {
      const client = createConnection("/run/gizlet-store-jobs.sock");
      client.setEncoding("utf8");
      client.end(JSON.stringify(command));
      let response = "";
      for await (const chunk of client) response += chunk;
      return JSON.parse(response);
    } catch (error) {
      // The worker hangs up when it waits 750 ms for a command, which a busy
      // test machine can take. It has not seen this one, so ask again.
      if (error.syscall !== "connect" || attempt === 10) throw error;
    }
  }
}

const app = "dev.gizlet.test-static", clock = "dev.gizlet.test-clock";
const downloading = ({ active, waiting }) => active?.id === app && active.progress?.Downloading?.[0] > 0
  && waiting.some(job => job.id === clock);
const completed = new Map();
async function waitFor(predicate, seconds) {
  const until = performance.now() + seconds * 1000;
  let last;
  do {
    last = await request("Snapshot");
    for (const { job, result } of last.finished) {
      if (!result.Ok) throw new Error(`Store job ${job.id} failed: ${JSON.stringify(result)}`);
      completed.set(job.id, result.Ok);
    }
    if (predicate(last)) return;
    await pause(200);
  } while (performance.now() < until);
  throw new Error(`Store queue stalled: ${JSON.stringify({last, completed: [...completed]})}`);
}

if (process.argv[2]) {
  const accepted = await request(JSON.parse(process.argv[2]));
  console.log(accepted.length);
  await waitFor(downloading, 30);
  console.log("download-active");
} else {
  const held = await request("Snapshot");
  if (!downloading(held)) throw new Error(`Download did not stay active: ${JSON.stringify(held)}`);
  console.log("still-downloading");
  writeFileSync("fault", "");
  await waitFor(() => completed.get(app) === "App" && completed.get(clock) === "Service", 90);
  console.log("background-queue-finished");
}
""", "/tmp/store/jobs.js")
    console.command("echo hold > fault && systemd-run --quiet --unit=gizlet-store-jobs --service-type=exec "
                    "--socket-property=ListenStream=/run/gizlet-store-jobs.sock --socket-property=SocketMode=0600 "
                    "--socket-property=RemoveOnStop=yes "
                    "--setenv=PATH=/tmp/store/bin:/usr/bin:/usr/sbin --setenv=CURL_CA_BUNDLE=/tmp/store/ca.crt "
                    "--setenv=SSL_CERT_FILE=/tmp/store/ca.crt "
                    "/usr/bin/gizlet store worker")
    requests = {"Submit": [
        {"repo": "github.com/fixture/static", "id": "dev.gizlet.test-static", "name": "Static",
         "operation": {"Install": "App"}},
        {"repo": "github.com/fixture/clock", "id": "dev.gizlet.test-clock", "name": "Clock",
         "operation": {"Install": "Service"}},
    ]}
    expect_lines(console, f"bun jobs.js '{json.dumps(requests)}' && gizlet run {STORE_APP}",
                 b"2", b"download-active", b"store-app 1.1.0")
    expect_lines(console, "bun jobs.js && gizlet run dev.gizlet.test-static && "
                 "systemctl is-active gizlet-service-dev.gizlet.test-clock.service",
                 b"still-downloading", b"background-queue-finished", b"store-app 1.0.0", b"active")
    console.command("systemctl stop gizlet-store-jobs.socket gizlet-store-jobs.service && "
                    "gizlet uninstall dev.gizlet.test-static && gizlet uninstall dev.gizlet.test-clock")


def check_store(console, runners):
    """`gizlet store` against the default and regional sites: search, a page, installing an app and a service
    by short link or GitHub repository, replacing it with the same app ID from another repository or a
    new repository at the old path (saves kept), concurrent installs, an update whose download is cut and resumed,
    uninstalling, and no network."""
    mount_test_tools(console)
    console.command("mkdir -p /tmp/store/pkg /tmp/store/bin && cd /tmp/store && "
                    "openssl req -x509 -newkey ed25519 -nodes -days 1 -subj /CN=gizlet-test-ca "
                    "-addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign "
                    "-keyout ca.key -out ca.crt 2>/dev/null && "
                    "openssl req -newkey ed25519 -nodes -subj /CN=gizlet.io "
                    "-keyout tls.key -out tls.csr 2>/dev/null && "
                    "printf 'basicConstraints=CA:FALSE\\nkeyUsage=critical,digitalSignature\\n"
                    "extendedKeyUsage=serverAuth\\nsubjectAltName=DNS:gizlet.io,DNS:mirror.test\\n' > tls.ext && "
                    "openssl x509 -req -in tls.csr -CA ca.crt -CAkey ca.key -CAcreateserial "
                    "-days 1 -extfile tls.ext -out tls.crt 2>/dev/null && "
                    "{ cat /etc/hosts; printf '127.0.0.1 gizlet.io mirror.test\\n'; } > /tmp/store/hosts && "
                    "mount --bind /tmp/store/hosts /etc/hosts")
    send(console, STORE_SERVER.encode(), "/tmp/store/serve.js")
    send(console, store_app(STORE_APP, "1.0.0"), "/tmp/store/pkg/store-1.0.0.gzl")
    send(console, store_app(STORE_APP, "1.1.0"), "/tmp/store/pkg/store-1.1.0.gzl")
    send(console, store_app(STORE_APP, "2.0.0", pad=16), "/tmp/store/pkg/impostor-2.0.0.gzl")
    send(console, service_gzl("dev.gizlet.test-clock", "1.0.0", b"exec sleep 4545\n"), "/tmp/store/pkg/clock-1.0.0.gzl")
    send(console, runners["runner"], "/tmp/store/pkg/test-runner-1.0.0.gzl")
    send(console, runners["rt"], "/tmp/store/pkg/test-rt-1.0.0.gzl")
    send(console, runners["app_a"], "/tmp/store/pkg/runner-a-1.0.0.gzl")
    send(console, runners["app_b"], "/tmp/store/pkg/runner-b-1.0.0.gzl")
    for version in ("1.0.0", "1.0.1"):
        send(console, store_app("dev.gizlet.test-static", version, target="aarch64-unknown-linux-musl"),
             f"/tmp/store/pkg/static-{version}.gzl")
    # The offline Store boot has no network interface, so Store requests use the default hostname.
    send(console, b"#!/bin/sh\n"
                  b"for arg do\n"
                  b"    case \"$arg\" in\n"
                  b"        https://223.5.5.5/resolve*|https://1.1.1.1/dns-query*) echo '{\"Status\":0,\"Answer\":[{\"type\":16,"
                  b"\"name\":\"sites.gizlet.io.\",\"data\":\"cn: mirror.test\"}]}'; exit;;\n"
                  b"    esac\n"
                  b"done\n"
                  b"exec /usr/bin/curl --connect-to gizlet.io:443:127.0.0.1:443 "
                  b"--connect-to mirror.test:443:127.0.0.1:443 "
                  b"--noproxy '*' \"$@\"\n", "/tmp/store/bin/curl")
    send(console, b"#!/bin/sh\nPATH=/tmp/store/bin:$PATH CURL_CA_BUNDLE=/tmp/store/ca.crt SSL_CERT_FILE=/tmp/store/ca.crt exec gizlet \"$@\"\n", "/tmp/store/gz")
    console.command("chmod 755 /tmp/store/bin/curl /tmp/store/gz && echo 1.0.0 > version && : > fault && "
                    "(bun serve.js </dev/null >/tmp/store/server.log 2>&1 &)")
    expect_lines(
        console,
        "if timeout 60 sh -c 'until /tmp/store/bin/curl --cacert ca.crt -qfsS https://gizlet.io/healthz; do sleep 1; done'; then "
        "echo; echo store-https-ready; else echo store-https-timeout; cat /tmp/store/server.log 2>/dev/null; fi",
        b"ready",
        b"store-https-ready",
    )
    console.enter("./gz network site")
    console.expect(b"\r\nhttps://gizlet.io\r\n")
    console.expect(PROMPT)
    console.enter("./gz store search store")
    console.expect(b"\r\ngithub.com/fixture/store-test\t1.0.0\tStore Test\r\n")
    console.expect(PROMPT)
    console.enter("./gz store search clock")
    console.expect(b"\r\ngithub.com/fixture/clock\t1.0.0\tClock\r\n")
    console.expect(PROMPT)
    console.enter("./gz store info storetest")
    console.expect(b"\r\nStore Test 1.0.0 (dev.gizlet.test-store)\r\nrepository: github.com/fixture/store-test\r\n")
    console.expect(b"\r\npackage: store-1.0.0.gzl (")
    console.expect(PROMPT)
    console.enter("./gz store info nowhere; echo status-$?")
    console.expect(b"gizlet.io/nowhere leads nowhere")
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    # Installing by link is for apps and services alike.
    console.enter("./gz store install https://github.com/Fixture/clock")
    console.expect(b"installed the service dev.gizlet.test-clock 1.0.0 (Test Service) from github.com/fixture/clock: ")
    console.expect(PROMPT)
    console.enter("systemctl is-active gizlet-service-dev.gizlet.test-clock.service; grep -c test-clock /data/device/store/origins.json")
    console.expect(b"\r\nactive\r\n1\r\n")
    console.expect(PROMPT)
    console.enter("gizlet uninstall dev.gizlet.test-clock && grep -c test-clock /data/device/store/origins.json")
    console.expect(b"removed the service dev.gizlet.test-clock")
    console.expect(b"\r\n0\r\n")
    console.expect(PROMPT)
    # A release with only a static musl build installs and updates: the device runs it, and the
    # Store asks for it when nothing is built for the device's own target.
    console.enter("./gz store install github.com/fixture/static && ./gz store updates")
    console.expect(b"installed dev.gizlet.test-static 1.0.0 (Store Test) from github.com/fixture/static\r\n"
                   b"dev.gizlet.test-static\t1.0.0 -> 1.0.1\tStatic\r\n")
    console.expect(PROMPT)
    console.enter("./gz store upgrade dev.gizlet.test-static && gizlet run dev.gizlet.test-static && gizlet uninstall dev.gizlet.test-static")
    console.expect(b"updated dev.gizlet.test-static 1.0.0 -> 1.0.1\r\nstore-app 1.0.1\r\n")
    console.expect(PROMPT)
    # Two installs at once take turns; neither removes the other's download.
    console.enter("(./gz store install storetest >one.log 2>&1 &) ; ./gz store install github.com/fixture/store-test >two.log 2>&1; "
                  "sleep 2; while pgrep -f 'store install' >/dev/null; do sleep 1; done; "
                  "grep -h '^installed' one.log two.log | sort | uniq -c | sed 's/^ *//'")
    console.expect(b"\r\n2 installed dev.gizlet.test-store 1.0.0 (Store Test) from github.com/fixture/store-test\r\n")
    console.expect(PROMPT)
    console.enter("grep -c '\"repository_id\": 4242' /data/device/store/origins.json && gizlet run dev.gizlet.test-store && ./gz store updates")
    console.expect(b"\r\n1\r\nstore-app 1.0.0\r\neverything from the Store is up to date\r\n")
    console.expect(PROMPT)
    # Another repository naming the same app ID replaces it and its record; the profile keeps its saves.
    saves = f"/run/gizlet/profile/apps/{STORE_APP}"
    console.command(f"mkdir -p {saves} && echo kept > {saves}/save.txt")
    console.enter("./gz store install github.com/fixture/impostor; echo status-$?")
    console.expect(b"installed dev.gizlet.test-store 2.0.0 (Store Test) from github.com/fixture/impostor\r\nstatus-0\r\n")
    console.expect(PROMPT)
    expect_lines(console, "grep -c '\"repo\": \"github.com/fixture/impostor\"' /data/device/store/origins.json; "
                 f"gizlet run {STORE_APP}; cat {saves}/save.txt",
                 b"1", b"store-app 2.0.0", b"kept")
    # The repository was renamed and another one took its path: it replaces the app too, under its own id.
    console.command("echo 1 > renamed")
    console.enter("./gz store install storetest; echo status-$?")
    console.expect(b"installed dev.gizlet.test-store 1.0.0 (Store Test) from github.com/fixture/store-test\r\nstatus-0\r\n")
    console.expect(PROMPT)
    expect_lines(console, "grep -c '\"repository_id\": 9999' /data/device/store/origins.json; "
                 f"grep -c impostor /data/device/store/origins.json; cat {saves}/save.txt",
                 b"1", b"0", b"kept")
    # And the repository it came from first takes it back.
    console.command(": > renamed")
    console.enter("./gz store install storetest && grep -c '\"repository_id\": 4242' /data/device/store/origins.json")
    console.expect(b"installed dev.gizlet.test-store 1.0.0 (Store Test) from github.com/fixture/store-test\r\n1\r\n")
    console.expect(PROMPT)
    # A new release, and the connection drops halfway through its download.
    console.command("""printf '%s\\n' 'cn: mirror.test' > /data/device/settings/mirrors.txt && """
                    """printf '%s\\n' '{"region":"cn"}' > /data/device/settings/site.json && """
                    "echo 1.1.0 > version && echo drop > fault && : > requests.log")
    console.enter("./gz network site")
    console.expect(b"\r\nhttps://mirror.test\r\n")
    console.expect(PROMPT)
    console.enter("./gz store updates")
    console.expect(b"\r\ndev.gizlet.test-store\t1.0.0 -> 1.1.0\tStore Test\r\n")
    console.expect(PROMPT)
    console.enter("./gz store upgrade")
    console.expect(b"updated dev.gizlet.test-store 1.0.0 -> 1.1.0\r\n")
    console.expect(PROMPT)
    console.enter("grep -q 'POST mirror.test/api/v1/updates ' requests.log && echo mirror-api-used; "
                  "grep -c 'GET mirror.test/assets/pkg/store-1.1.0.gzl range=-' requests.log; "
                  "grep -c 'GET mirror.test/assets/pkg/store-1.1.0.gzl range=bytes=[1-9]' requests.log; "
                  "gizlet run dev.gizlet.test-store; "
                  "dl=/run/gizlet/tf1-rw/mnt/apps/.gizlet-staging/store-downloads; "
                  "[ -d \"$dl\" ] || dl=/data/device/store/downloads; ls \"$dl\" 2>/dev/null | wc -l")
    console.expect(b"\r\nmirror-api-used\r\n1\r\n1\r\nstore-app 1.1.0\r\n0\r\n")
    console.expect(PROMPT)
    console.enter("./gz store upgrade")
    console.expect(b"\r\neverything from the Store is up to date\r\n")
    console.expect(PROMPT)
    console.command("rm /data/device/settings/site.json")
    check_background_store(console)
    # An app asks for installs through the broker. A service is refused before anyone is asked. An app
    # waits for the Launcher's dialog, as there is no overlay here: exit 75, and the request in the queue the
    # Launcher reads, root's alone, with /run/gizlet still open to apps.
    send(console, shell_app(ASKER), "/tmp/store/asker.gzl")
    expect_lines(console, "gizlet install /tmp/store/asker.gzl >/dev/null && "
                          f"./gz run {ASKER} 'gizlet store install github.com/fixture/clock 2>&1 | grep -c is.a.service; "
                          "gizlet store install github.com/fixture/static; echo app-$?' 2>&1; "
                          "ls /run/gizlet/confirm; stat -c '%U %a' /run/gizlet /run/gizlet/confirm /run/gizlet/confirm/1.json; "
                          "bun -e 'const r = await Bun.file(\"/run/gizlet/confirm/1.json\").json(); "
                          "console.log(r.schema, r.requester_id, r.target_key, r.target_name, r.version)'",
                 b"1", b"gizlet: installing Static 1.0.0 waits for confirmation in the Launcher", b"app-75", b"1.json",
                 b"root 755", b"root 700", b"root 600", f"1 {ASKER} github.com/fixture/static Static 1.0.0".encode())
    # QEMU has no input devices, so an app writing presses into a controller (apps may: flutter-pi needs
    # them O_RDWR) is covered by the unit tests, where an injected A alone declines and locks the app out.
    # An app that answered with a wrong sequence this boot is refused before anything is asked.
    expect_lines(console, f"install -d -m 0700 /run/gizlet/confirm-locked && touch /run/gizlet/confirm-locked/{ASKER} && "
                          f"./gz run {ASKER} 'gizlet store install storetest; echo locked-$?' 2>&1 | grep -o 'until the handheld restarts\|locked-1'; "
                          "ls /run/gizlet/confirm",
                 b"until the handheld restarts", b"locked-1", b"1.json")
    expect_lines(console, "ls /media/tf1/apps /data/device/packages/apps 2>/dev/null | grep -c test-static; "
                          f"rm -r /run/gizlet/confirm /run/gizlet/confirm-locked && gizlet uninstall {ASKER} >/dev/null && "
                          "rm /tmp/store/asker.gzl && echo asked",
                 b"0", b"asked")
    # Host proxy `store.install` without /dev/gizlet-osd defers the full batch to /run/gizlet/confirm
    # and writes a `--open confirm` handoff returning to the calling app.
    send(console, host_store_asker(HOST_ASKER), "/tmp/store/host-asker.gzl")
    expect_lines(
        console,
        "gizlet install /tmp/store/host-asker.gzl >/dev/null && "
        "mkdir -p /run/gizlet/profile/launcher && "
        f"printf '{{\"schema\":1,\"apps\":{{\"{HOST_ASKER}\":{{\"granted\":[\"store.install\"],\"reviewed_version\":\"0.1.0\"}}}}}}\\n' "
        "> /run/gizlet/profile/launcher/permissions.json && chmod 600 /run/gizlet/profile/launcher/permissions.json && "
        f"./gz run {HOST_ASKER} 'gizlet host store install --json github.com/fixture/static github.com/fixture/runner-a; echo host-$?' 2>&1; "
        "bun -e 'const c = await Bun.file(\"/run/gizlet/confirm/1.json\").json(); "
        "const h = await Bun.file(\"/run/gizlet-handoff.json\").json(); "
        "console.log(\"confirm\", c.schema, c.requester_id, c.items.length, c.items.map(i => i.repo).join(\",\")); "
        "console.log(\"handoff\", h.next.kind, h.next.target, h.return_to.kind, h.return_to.id)'; "
        f"rm -rf /run/gizlet/confirm /run/gizlet-handoff.json /tmp/store/host-asker.gzl && gizlet uninstall {HOST_ASKER} >/dev/null && echo host-asked",
        b'{"accepted":false,"already_installed":[],"deferred":true,"handoff":"exit_to_system","queued":[],"rejected":[]}',
        b"host-0",
        f"confirm 1 {HOST_ASKER} 2 github.com/fixture/static,github.com/fixture/runner-a".encode(),
        f"handoff system confirm app {HOST_ASKER}".encode(),
        b"host-asked",
    )
    # Uninstalling forgets where it came from.
    console.enter("gizlet uninstall dev.gizlet.test-store && grep -c test-store /data/device/store/origins.json")
    console.expect(b"\r\n0\r\n")
    console.expect(PROMPT)
    # Schema 3 runtime dependency auto-install, shared SquashFS mounting, env injection, and refcount GC.
    console.enter("./gz store install github.com/fixture/runner-a")
    console.expect(b"installed dev.gizlet.runner-a 1.0.0 (Runner A) from github.com/fixture/runner-a\r\n")
    console.expect(PROMPT)
    expect_lines(
        console,
        "test -f /data/device/packages/runtimes/io.gizlet.test-runner/origin.json && "
        "test -f /data/device/packages/runtimes/io.gizlet.test-rt/origin.json && echo rt-origins-ok; "
        "gizlet list | grep -c 'io.gizlet.test-' || true; "
        "gizlet run dev.gizlet.runner-a; "
        "mountpoint -q /run/gizlet/mnt/io.gizlet.test-runner || echo runner-unmounted; "
        "mountpoint -q /run/gizlet/mnt/io.gizlet.test-rt || echo rt-unmounted; "
        "ls /run/gizlet/mnt/payload-* 2>/dev/null | wc -l",
        b"rt-origins-ok",
        b"0",
        b"runner-app-id=dev.gizlet.runner-a",
        b"runner-args-ok",
        b"runner-rt1-ok",
        b"runner-rtjson-ok",
        b"runner-dir-file=from-payload",
        b"runner-rt-file=from-rt",
        b"runner-mounted",
        b"payload-mounted",
        b"runner-unprivileged",
        b"runner-unmounted",
        b"rt-unmounted",
        b"0",
    )
    expect_lines(
        console,
        "./gz store install github.com/fixture/runner-b >/dev/null; "
        "gizlet uninstall io.gizlet.test-runner 2>&1 | grep -c 'is required by'; "
        "gizlet uninstall dev.gizlet.runner-a >/dev/null && "
        "test -d /data/device/packages/runtimes/io.gizlet.test-runner && echo kept-while-b-exists; "
        "gizlet uninstall dev.gizlet.runner-b >/dev/null && "
        "test -d /data/device/packages/runtimes/io.gizlet.test-runner && "
        "test -d /data/device/packages/runtimes/io.gizlet.test-rt && echo kept-until-explicit; "
        "gizlet uninstall io.gizlet.test-runner >/dev/null && "
        "gizlet uninstall io.gizlet.test-rt >/dev/null && "
        "test ! -e /data/device/packages/runtimes/io.gizlet.test-runner && "
        "test ! -e /data/device/packages/runtimes/io.gizlet.test-rt && echo removed-explicitly",
        b"1",
        b"kept-while-b-exists",
        b"kept-until-explicit",
        b"removed-explicitly",
    )
    console.command("pkill -f 'bun serve.js'; sleep 1")
    console.enter("./gz store search; echo status-$?")
    console.expect(b"cannot reach gizlet.io; check the network")
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    console.command("cd / && umount /etc/hosts && rm -rf /tmp/store")
    print("gizlet store searches, installs apps and services by short link or GitHub repository over HTTPS, "
          "updates them and resumes a cut download, lets another repository's app with the same ID replace it, saves kept, "
          "serializes concurrent installs, and reports no network")


ASKER = "dev.gizlet.test-asker"
HOST_ASKER = "dev.gizlet.test-host-asker"


def host_store_asker(app_id):
    """An app declaring `store.install` that runs its first argument as a shell command."""
    manifest = {
        "schema": 2,
        "kind": "app",
        "id": app_id,
        "name": "Host Store Test",
        "version": "0.1.0",
        "runtime": 1,
        "target": "aarch64-unknown-linux-gnu",
        "tier": "lite",
        "entry": "bin/run",
        "permissions": ["store.install"],
    }
    return gzl({
        "manifest.json": (json.dumps(manifest).encode(), 0o644),
        "bin/run": (b'#!/bin/sh\neval "$1"\n', 0o755),
    })
