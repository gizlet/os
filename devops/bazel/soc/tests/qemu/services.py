"""Background services under systemd, across updates and reboots."""

import subprocess

from .guest import PROMPT, expect_lines, send
from .packages import service_gzl

SOCK_LISTEN_BIN = None


def build_sock_listen_bin(work):
    """Compiles a tiny static AArch64 helper that listens on a Unix domain socket and waits until killed."""
    src = work / "sock_listen.c"
    out = work / "sock_listen"
    src.write_text(
        "#include <string.h>\n"
        "#include <sys/socket.h>\n"
        "#include <sys/un.h>\n"
        "#include <unistd.h>\n"
        "int main(int argc, char **argv) {\n"
        "    if (argc < 2) return 1;\n"
        "    struct sockaddr_un addr;\n"
        "    memset(&addr, 0, sizeof(addr));\n"
        "    addr.sun_family = AF_UNIX;\n"
        "    if (strlen(argv[1]) >= sizeof(addr.sun_path)) return 1;\n"
        "    strcpy(addr.sun_path, argv[1]);\n"
        "    unlink(addr.sun_path);\n"
        "    int fd = socket(AF_UNIX, SOCK_STREAM, 0);\n"
        "    if (fd < 0 || bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0 || listen(fd, 4) < 0) return 1;\n"
        "    for (;;) pause();\n"
        "}\n"
    )
    subprocess.run(["gcc", "-O2", "-static", "-o", str(out), str(src)], check=True)
    data = out.read_bytes()
    src.unlink()
    out.unlink()
    return data


SERVICE = "dev.gizlet.test-service"
KEEP = "dev.gizlet.test-keep"
SERVICE_UNIT = f"gizlet-service-{SERVICE}.service"


def test_service(version):
    """The synthetic service: counts its starts in its state folder, writes its
    folders and keeps a Unix socket in its runtime folder from a child process,
    and runs until it is stopped."""
    return service_gzl(SERVICE, version, (
        b'n=$(cat "$GIZLET_STATE_DIR/starts" 2>/dev/null || echo 0)\n'
        b'echo $((n + 1)) > "$GIZLET_STATE_DIR/starts"\n'
        b'echo ' + version.encode() + b' > "$GIZLET_STATE_DIR/version"\n'
        b'printf \'%s\\n\' "$GIZLET_SERVICE_DIR" "$GIZLET_STATE_DIR" "$GIZLET_RUNTIME_DIR" "$HOME" "$PWD" > "$GIZLET_RUNTIME_DIR/env"\n'
        b'"$GIZLET_SERVICE_DIR/bin/sock" "$GIZLET_RUNTIME_DIR/control.sock" &\n'
        b'echo "test-service ' + version.encode() + b' running"\n'
        b'exec sleep 4242\n'), extra_files={"bin/sock": (SOCK_LISTEN_BIN, 0o755)})


def wait_for_socket(console):
    expect_lines(console, f"for i in $(seq 100); do [ -S /run/gizlet-services/{SERVICE}/control.sock ] && break; sleep 1; done; "
                          f"test -S /run/gizlet-services/{SERVICE}/control.sock && echo socket-ready", b"socket-ready")


def service_processes(console, count):
    """Checks how many of the synthetic service's processes run: its main process and its child."""
    expect_lines(console, "echo $(pgrep -c -f 'sleep 4242') $(pgrep -c -f control.sock)", f"{count} {count}".encode())


def check_services(console):
    """Installs a schema 2 service, which runs under systemd beside the launcher; starts, stops, updates and
    rolls it back; and leaves it set to start at boot for check_services_after_reboot."""
    send(console, test_service("0.1.0"), "/tmp/service-1.gzl")
    send(console, test_service("0.2.0"), "/tmp/service-2.gzl")
    send(console, service_gzl(SERVICE, "0.3.0", b'echo "test-service 0.3.0 fails"\nexit 3\n'), "/tmp/service-bad.gzl")
    send(console, service_gzl(KEEP, "1.0.0", b'exec sleep 4545\n'), "/tmp/keep.gzl")
    send(console, service_gzl(SERVICE, "0.0.9", b'exec sleep 4646\n', settings=False), "/tmp/service-old.gzl")
    # A service made without a settings program is not installed.
    expect_lines(console, "gizlet install /tmp/service-old.gzl 2>&1 | grep -c 'not compatible with this Gizlet OS'; "
                          f"test -e /data/device/packages/services/{SERVICE} || echo not-installed", b"1", b"not-installed")
    console.enter("gizlet install /tmp/service-1.gzl")
    console.expect(f"\r\ninstalled the service {SERVICE} 0.1.0 (Test Service) in /var/lib/gizlet/device/packages/services/{SERVICE}: "
                   "running, starts at boot\r\n".encode())
    console.expect(PROMPT)
    console.enter("gizlet install /tmp/keep.gzl")
    console.expect(f"\r\ninstalled the service {KEEP} 1.0.0".encode())
    console.expect(PROMPT)
    wait_for_socket(console)
    service_processes(console, 1)
    # A service runs as a system unit with its own folders, never as an app.
    expect_lines(console, f"cat /run/gizlet-services/{SERVICE}/env; systemctl show -P ControlGroup {SERVICE_UNIT}; "
                          f"gizlet list | grep -c {SERVICE}",
                 f"/var/lib/gizlet/device/packages/services/{SERVICE}".encode(), f"/run/gizlet/profile/services/{SERVICE}".encode(),
                 f"/run/gizlet-services/{SERVICE}".encode(), f"/run/gizlet/profile/services/{SERVICE}".encode(),
                 f"/var/lib/gizlet/device/packages/services/{SERVICE}".encode(), f"/system.slice/{SERVICE_UNIT}".encode(), b"0")
    # Running a service runs its settings program in the foreground, as an app, with the service's folders.
    expect_lines(console, f"gizlet run {SERVICE}; gizlet service settings {SERVICE}",
                 f"settings {SERVICE} lang 0.1.0".encode(), f"settings {SERVICE} lang 0.1.0".encode())
    expect_lines(console, "gizlet service list",
                 f"{KEEP}\t1.0.0\trunning\tenabled\tTest Service".encode(),
                 f"{SERVICE}\t0.1.0\trunning\tenabled\tTest Service".encode())
    # The launcher quitting and starting again, as it does around every app, leaves it running.
    console.command(f"systemctl show -P MainPID {SERVICE_UNIT} > /tmp/service-pid")
    console.enter("exit")
    console.expect(b"Gizlet launcher: no display")
    console.expect(PROMPT)
    expect_lines(console, f'test "$(systemctl show -P MainPID {SERVICE_UNIT})" = "$(cat /tmp/service-pid)" && '
                          f'systemctl is-active {SERVICE_UNIT}', b"active")
    # Stopping ends it and its child and removes its runtime folder; starting brings them back.
    expect_lines(console, f"gizlet service stop {SERVICE}; test -e /run/gizlet-services/{SERVICE} || echo runtime-removed",
                 f"{SERVICE}: stopped, starts at boot".encode(), b"runtime-removed")
    service_processes(console, 0)
    expect_lines(console, f"gizlet service start {SERVICE}", f"{SERVICE}: running, starts at boot".encode())
    wait_for_socket(console)
    service_processes(console, 1)
    # An update stops the running version, keeps its state and starts the new one.
    console.enter("gizlet install /tmp/service-2.gzl")
    console.expect(f"\r\ninstalled the service {SERVICE} 0.2.0 (Test Service) in /var/lib/gizlet/device/packages/services/{SERVICE}: "
                   "running, starts at boot\r\n".encode())
    console.expect(PROMPT)
    wait_for_socket(console)
    service_processes(console, 1)
    expect_lines(console, f"cat /run/gizlet/profile/services/{SERVICE}/starts /run/gizlet/profile/services/{SERVICE}/version",
                 b"3", b"0.2.0")
    # A version that does not start is replaced by the one before it.
    console.enter("gizlet install /tmp/service-bad.gzl; echo status-$?")
    console.expect(f"{SERVICE} 0.3.0 did not start".encode())
    console.expect(b"0.2.0 is back and running")
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    wait_for_socket(console)
    expect_lines(console, f"gizlet service status {SERVICE} | sed -n '1p;3p'; gizlet service logs {SERVICE} | grep -q 'test-service 0.3.0 fails' && echo logged",
                 f"{SERVICE} 0.2.0 (Test Service)".encode(), b"starts at boot: yes", b"logged")
    # The other service keeps running but no longer starts at boot.
    expect_lines(console, f"gizlet service disable {KEEP}", f"{KEEP}: running, does not start at boot".encode())
    expect_lines(console, f"ls -A /data/device/packages/services | grep -c '^[.]\\(old\\|install\\|remove\\)-'", b"0")
    print("gizlet installs a schema 2 service under systemd, which outlives the launcher, starts and stops it with its "
          "children, and updates it, keeping its state and restoring the previous version when the new one fails")


def check_services_after_reboot(console):
    """After a reboot into a custom entry, without the launcher: the service set to start at boot
    runs again with its state; uninstalling a running service, and one whose package cannot be deleted."""
    expect_lines(console, f"for i in $(seq 60); do systemctl -q is-active {SERVICE_UNIT} && break; sleep 1; done; "
                          f"systemctl is-active {SERVICE_UNIT} gizlet-service-{KEEP}.service; "
                          f"cat /run/gizlet/profile/services/{SERVICE}/starts",
                 b"active", b"inactive", b"5")
    wait_for_socket(console)
    console.command(f"gizlet service start {KEEP}")
    # Uninstalling the running service started at boot stops it and its child and removes the
    # package, unit and runtime folder; the profile keeps its state.
    console.enter(f"gizlet uninstall {SERVICE}")
    console.expect(f"\r\nremoved the service {SERVICE}: stopped, unregistered and deleted; each profile keeps its state\r\n".encode())
    console.expect(PROMPT)
    service_processes(console, 0)
    expect_lines(console, f"systemctl is-active {SERVICE_UNIT}; systemctl cat {SERVICE_UNIT} >/dev/null 2>&1 || echo no-unit; "
                          f"for path in /data/device/packages/services/{SERVICE} /data/device/packages/services/.running-{SERVICE} "
                          f"/run/gizlet-services/{SERVICE} /run/systemd/system/{SERVICE_UNIT}; do "
                          'test -e "$path" && echo "left: $path"; done; echo checked; '
                          f"cat /run/gizlet/profile/services/{SERVICE}/starts; grep -cx {SERVICE} /run/gizlet/profile/enabled-services",
                 b"inactive", b"no-unit", b"checked", b"5", b"0")
    # Other services, apps' saves and system services stay.
    expect_lines(console, f"systemctl is-active gizlet-service-{KEEP}.service gizlet-data; "
                          "cat /run/gizlet/profile/apps/dev.gizlet.test-hello/kept",
                 b"active", b"active", b"kept")
    # A package file that cannot be deleted stops the uninstall with what to do; it finishes once that is fixed.
    console.command(f"touch /data/device/packages/services/{KEEP}/pinned && chattr +i /data/device/packages/services/{KEEP}/pinned")
    console.enter(f"gizlet uninstall {KEEP}; echo status-$?")
    console.expect(f"{KEEP} is stopped and unregistered, but /var/lib/gizlet/device/packages/services/.uninstall-{KEEP} cannot be deleted".encode())
    console.expect(f"then run `gizlet uninstall {KEEP}` again".encode())
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    expect_lines(console, f"systemctl is-active gizlet-service-{KEEP}.service; pgrep -c -f 'sleep 4545'", b"inactive", b"0")
    console.command(f"chattr -i /data/device/packages/services/.uninstall-{KEEP}/pinned")
    console.enter(f"gizlet uninstall {KEEP}")
    console.expect(f"\r\nremoved the service {KEEP}: stopped".encode())
    console.expect(PROMPT)
    expect_lines(console, "ls -A /data/device/packages/services | grep -v '^[.]lock$' | grep -c .; "
                          "ls /run/systemd/system | grep -c '^gizlet-service-'; "
                          f"test -d /run/gizlet/profile/services/{KEEP} && test -d /run/gizlet/profile/services/{SERVICE} && echo states-kept",
                 b"0", b"0", b"states-kept")
    print("after a reboot without the launcher, the service set to start at boot runs with its state; "
          "uninstalling stops it and its child and removes its unit, package, socket and runtime folder while the "
          "profile keeps its state, and a cleanup failure says what to do")


def check_services_gone(console):
    """A boot after the uninstall: nothing of the services is registered, and the service installs again
    with the state the profile kept."""
    expect_lines(console, "systemctl list-units --all --no-legend 'gizlet-service-*' | grep -c .; "
                          "ls /run/systemd/system | grep -c '^gizlet-service-'; "
                          "ls -A /data/device/packages/services | grep -v '^[.]lock$' | grep -c .; "
                          f"test -e /run/gizlet-services/{SERVICE} || echo no-runtime",
                 b"0", b"0", b"0", b"no-runtime")
    send(console, test_service("0.1.0"), "/tmp/service-1.gzl")
    console.enter("gizlet install /tmp/service-1.gzl")
    console.expect(f"\r\ninstalled the service {SERVICE} 0.1.0 (Test Service) in /var/lib/gizlet/device/packages/services/{SERVICE}: "
                   "running, starts at boot\r\n".encode())
    console.expect(PROMPT)
    wait_for_socket(console)
    # It goes on from the state the profile kept.
    expect_lines(console, f"cat /run/gizlet/profile/services/{SERVICE}/starts", b"6")
    console.enter(f"gizlet uninstall {SERVICE}")
    console.expect(f"\r\nremoved the service {SERVICE}".encode())
    console.expect(PROMPT)
    service_processes(console, 0)
    print("an uninstalled service stays gone after a reboot and installs again with the state its profile kept")
