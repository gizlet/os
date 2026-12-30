"""Packages the scenarios install: apps, services, runners and runtimes."""

import hashlib
import io
import json
import shutil
import subprocess
import zipfile

from .guest import TEST_TOOLS_DIR


def gzl(files, listed=None):
    """A .gzl package as the store's gizlet-cli packs it: FILES (name -> (bytes, mode)) and
    CHECKSUMS, computed from LISTED instead when given."""
    sums = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, (data, _) in sorted((listed or files).items()))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        for name, (data, mode) in [*sorted(files.items()), ("CHECKSUMS", (sums.encode(), 0o644))]:
            info = zipfile.ZipInfo(name, (2024, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = (0o100000 | mode) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, data)
    return out.getvalue()


def runner_fixtures(work):
    """Builds SquashFS runner, runtime dependency, payload and Schema 3 app `.gzl` packages."""
    def sqfs(name, files):
        tree = work / f"{name}-tree"
        shutil.rmtree(tree, ignore_errors=True)
        for rel, data, mode in files:
            p = tree / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(data)
            p.chmod(mode)
        img = work / f"{name}.sqfs"
        subprocess.run(["mksquashfs", tree, img, "-noappend", "-all-root", "-no-progress", "-quiet"], check=True)
        return img.read_bytes()

    runner_script = (
        b"#!/bin/sh\n"
        b'echo "runner-cmd:$*"\n'
        b'echo "runner-app-id=$GIZLET_APP_ID"\n'
        b'echo "runner-runtime1=$GIZLET_RUNTIME_1"\n'
        b'echo "runner-rt-json=$GIZLET_RUNTIMES_JSON"\n'
        b'printf "%s" "$*" | grep -qE "^run --dir=/run/gizlet/mnt/payload-[0-9]+ --entry=[^ ]+ --save=/run/gizlet/profile/apps/[^ ]+ -- (--flag v1|--nes)$" && echo runner-args-ok\n'
        b'test -n "$GIZLET_RUNTIME_1" && echo runner-rt1-ok\n'
        b'case "$GIZLET_RUNTIMES_JSON" in *\'"mount_names":["testrt"]\'*) echo runner-rtjson-ok;; esac\n'
        b'[ -n "$GIZLET_PAYLOAD_ROOT" ] && [ -f "$GIZLET_PAYLOAD_ROOT/hello.txt" ] && echo "runner-dir-file=$(cat "$GIZLET_PAYLOAD_ROOT/hello.txt")"\n'
        b'[ -f /run/gizlet/mnt/io.gizlet.test-rt/rt.txt ] && echo "runner-rt-file=$(cat /run/gizlet/mnt/io.gizlet.test-rt/rt.txt)"\n'
        b'[ -f /run/gizlet/mnt/io.gizlet.inbox-rt/rt.txt ] && echo "runner-rt-file=$(cat /run/gizlet/mnt/io.gizlet.inbox-rt/rt.txt)"\n'
        b'mountpoint -q "$GIZLET_RUNNER_ROOT" && echo runner-mounted\n'
        b'[ -n "$GIZLET_PAYLOAD_ROOT" ] && mountpoint -q "$GIZLET_PAYLOAD_ROOT" && echo payload-mounted\n'
        b'[ "$(id -u)" -ge 20000 ] && echo runner-unprivileged\n'
    )
    runner_sqfs = sqfs("test-runner", [("bin/run-frt", runner_script, 0o755)])
    rt_sqfs = sqfs("test-rt", [("rt.txt", b"from-rt\n", 0o644)])
    payload_sqfs = sqfs("test-payload", [("hello.txt", b"from-payload\n", 0o644)])
    inbox_runner_sqfs = sqfs("inbox-runner", [("bin/run-frt", runner_script, 0o755), ("rt.txt", b"from-inbox-rt\n", 0o644)])

    runner_pkg = gzl({
        "manifest.json": (json.dumps({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.test-runner", "name": "Test Runner",
            "version": "1.0.0", "runtime": 1, "target": "aarch64-unknown-linux-gnu", "tier": "lite",
            "entry": "bin/run-frt", "rootfs": "runner.sqfs",
        }).encode(), 0o644),
        "runner.sqfs": (runner_sqfs, 0o644),
    })
    rt_pkg = gzl({
        "manifest.json": (json.dumps({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.test-rt", "name": "Test Runtime",
            "version": "1.0.0", "runtime": 1, "target": "aarch64-unknown-linux-gnu", "tier": "lite",
            "rootfs": "rt.sqfs", "mount_names": ["testrt"],
        }).encode(), 0o644),
        "rt.sqfs": (rt_sqfs, 0o644),
    })
    app_a = gzl({
        "manifest.json": (json.dumps({
            "schema": 3, "kind": "app", "id": "dev.gizlet.runner-a", "name": "Runner A",
            "category": "game", "platform": "portmaster", "version": "1.0.0", "runtime": 1,
            "target": "aarch64-unknown-linux-gnu", "tier": "lite",
            "runner": "github.com/fixture/test-runner", "runtimes": ["github.com/fixture/test-rt"],
            "payload": "game.sqfs", "entry": "main.pck", "args": ["--flag", "v1"],
        }).encode(), 0o644),
        "game.sqfs": (payload_sqfs, 0o644),
    })
    app_b = gzl({
        "manifest.json": (json.dumps({
            "schema": 3, "kind": "app", "id": "dev.gizlet.runner-b", "name": "Runner B",
            "category": "game", "platform": "native", "version": "1.0.0", "runtime": 1,
            "target": "aarch64-unknown-linux-gnu", "tier": "lite",
            "runner": "github.com/fixture/test-runner", "runtimes": ["github.com/fixture/test-rt"],
            "entry": "bin/game.txt",
        }).encode(), 0o644),
        "bin/game.txt": (b"plain-game\n", 0o644),
    })
    inbox_rt = gzl({
        "manifest.json": (json.dumps({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.inbox-rt", "name": "Inbox Runner",
            "version": "1.0.0", "runtime": 1, "target": "aarch64-unknown-linux-gnu", "tier": "lite",
            "entry": "bin/run-frt", "rootfs": "runner.sqfs",
        }).encode(), 0o644),
        "runner.sqfs": (inbox_runner_sqfs, 0o644),
    })
    inbox_runner_app = gzl({
        "manifest.json": (json.dumps({
            "schema": 3, "kind": "app", "id": "dev.gizlet.inbox-runner", "name": "Inbox Runner App",
            "category": "game", "platform": "nes", "version": "1.0.0", "runtime": 1,
            "target": "aarch64-unknown-linux-gnu", "tier": "lite",
            "runner": "io.gizlet.inbox-rt", "payload": "game.sqfs", "entry": "rom.nes", "args": ["--nes"],
        }).encode(), 0o644),
        "game.sqfs": (payload_sqfs, 0o644),
    })
    return {
        "runner": runner_pkg,
        "rt": rt_pkg,
        "app_a": app_a,
        "app_b": app_b,
        "inbox_rt": inbox_rt,
        "inbox_runner_app": inbox_runner_app,
    }


# A service's settings program: here it prints what it was given and the service's state.
SETTINGS = (b'#!/bin/sh\n'
            b'echo "settings $GIZLET_SERVICE_ID ${GIZLET_LANG:+lang} $(cat "$GIZLET_STATE_DIR/version" 2>/dev/null)"\n')


def service_gzl(service_id, version, body, settings=True, capabilities=None, extra_files=None):
    """A schema 2 service package whose entry is the shell script BODY, with
    the settings program every service provides unless SETTINGS is false,
    declaring CAPABILITIES when given."""
    manifest = {"schema": 2, "kind": "service", "id": service_id, "name": "Test Service", "version": version,
                "runtime": 1, "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/serve"}
    if capabilities is not None:
        manifest["capabilities"] = capabilities
    files = {"bin/serve": (b"#!/bin/sh\n" + body, 0o755)}
    if extra_files:
        files.update(extra_files)
    if settings:
        manifest["settings"] = "bin/settings"
        files["bin/settings"] = (SETTINGS, 0o755)
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), **files})


ROOTFS_APP = "dev.gizlet.test-rootfs"


def shell_app(app_id):
    """An app that runs its first argument as a shell command."""
    manifest = {"schema": 2, "kind": "app", "id": app_id, "name": "User Test", "version": "0.1.0", "runtime": 1,
                "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/run"}
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/run": (b'#!/bin/sh\neval "$1"\n', 0o755)})


def rootfs_image(work):
    """A SquashFS root filesystem for an app, made in the build VM."""
    tree = work / "rootfs-tree"
    (tree / "tmp").mkdir(parents=True)
    (tree / "hello.txt").write_text("from-rootfs\n")
    image = work / "rootfs.sqfs"
    subprocess.run(["mksquashfs", tree, image, "-noappend", "-all-root", "-no-progress", "-quiet"], check=True)
    return image.read_bytes()


def rootfs_app(image):
    """An app with its own root filesystem, which it mounts in a user namespace of its own."""
    manifest = {"schema": 2, "kind": "app", "id": ROOTFS_APP, "name": "Rootfs Test", "version": "0.1.0", "runtime": 1,
                "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/run", "rootfs": "runtime.sqfs"}
    script = (b'#!/bin/sh\n'
              b'[ "$(id -u)" -ge 20000 ] && echo "rootfs $GIZLET_ROOTFS $(cat "$GIZLET_ROOTFS/hello.txt") as-app"\n'
              b'mountpoint -q "$GIZLET_ROOTFS" && echo rootfs-mounted\n'
              b'unshare --user --map-root-user --mount sh -c '
              b'\'mount --rbind "$GIZLET_ROOTFS" /mnt && echo "inside-$(id -u) $(cat /mnt/hello.txt)"\'\n'
              # Root in its own user namespace is no root here: gizlet still asks the broker.
              b'unshare --user --map-root-user sh -c \'echo "ns-$(id -u) $(gizlet list | grep -c test-rootfs)"\'\n')
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/run": (script, 0o755),
                "runtime.sqfs": (image, 0o644)})


def test_bun_runtime_gzl(work):
    """Minimal Schema 3 `io.gizlet.runtime-bunjs` test fixture backed by the read-only test-tools bun."""
    tree = work / "test-bunjs-rt-tree"
    shutil.rmtree(tree, ignore_errors=True)
    runner = tree / "bin" / "gizlet-bun"
    runner.parent.mkdir(parents=True, exist_ok=True)
    runner.write_bytes(
        b"#!/bin/sh\n"
        b"set -eu\n"
        b'[ "${1:-}" = run ] && shift\n'
        b"dir= entry= save=\n"
        b"while [ $# -gt 0 ]; do\n"
        b'    case "$1" in\n'
        b'        --dir=*) dir=${1#--dir=}; shift ;;\n'
        b'        --entry=*) entry=${1#--entry=}; shift ;;\n'
        b'        --save=*) save=${1#--save=}; shift ;;\n'
        b'        --) shift; break ;;\n'
        b'        *) break ;;\n'
        b"    esac\n"
        b"done\n"
        b'mkdir -p "$save/home" "$save/tmp"\n'
        b'export HOME="$save/home" TMPDIR="$save/tmp" BUN_TMPDIR="$save/tmp"\n'
        + f'exec {TEST_TOOLS_DIR}/bun "$dir/$entry" "$@"\n'.encode()
    )
    runner.chmod(0o755)
    sqfs = work / "test-bunjs-rt.sqfs"
    subprocess.run(["mksquashfs", tree, sqfs, "-noappend", "-all-root", "-no-progress", "-quiet"], check=True)
    shutil.rmtree(tree)
    manifest = {
        "schema": 3, "kind": "runtime", "id": "io.gizlet.runtime-bunjs",
        "name": "Bun JS Runtime", "version": "1.4.5", "runtime": 1,
        "target": "aarch64-unknown-linux-gnu", "tier": "lite",
        "entry": "bin/gizlet-bun", "rootfs": "runtime.sqfs",
    }
    return gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644),
                "runtime.sqfs": (sqfs.read_bytes(), 0o644)})
