"""The guest: QEMU with the card's kernel, its serial console, and running commands on it."""

import base64
from contextlib import contextmanager
import json
import os
import re
import selectors
import shutil
import socket
import subprocess
import sys
import time

PROMPT = b"recovery# "
# The kernel prints its final message before QEMU finishes closing the disk
# and network devices. Allow the same bounded exit time after either message.
QEMU_EXIT_SECONDS = 30
# A busy single-vCPU TCG guest can take longer for these two prompt-returning
# operations. Keep their waits bounded and leave the normal prompt deadline unchanged.
CARD_EXPANSION_TIMEOUT_SECONDS = 180
UNPRIVILEGED_INSTALL_TIMEOUT_SECONDS = 300
# Downloading, verifying and staging a Runtime and Launcher under QEMU's
# emulated CPU takes minutes on GitHub-hosted ARM runners.
OTA_INSTALL_SECONDS = 600
TEST_TOOLS_DIR = "/tmp/test-tools"
TEST_TOOLS_SERIAL = "test-tools"
TEST_TOOLS_IMAGE = None


def build_test_tools_image(bun_path, work):
    """Builds a read-only uncompressed SquashFS disk image carrying only `bun` for QEMU test helpers."""
    tree = work / "test-tools-tree"
    shutil.rmtree(tree, ignore_errors=True)
    tree.mkdir(parents=True)
    tree.chmod(0o755)
    dst = tree / "bun"
    shutil.copyfile(bun_path, dst)
    dst.chmod(0o755)
    img = work / "test-tools.sqfs"
    subprocess.run(
        ["mksquashfs", tree, img, "-noappend", "-all-root", "-noI", "-noD", "-noF", "-noX", "-no-progress", "-quiet"],
        check=True,
    )
    shutil.rmtree(tree)
    return img


def mount_test_tools(console):
    """Mounts the read-only test-tools SquashFS disk at /tmp/test-tools and prepends it to PATH.

    Production rootfs does not ship /usr/bin/bun; QEMU tests mount @bun//:bun on a separate
    read-only virtio-blk device so test helpers work without modifying the card image.
    """
    expect_lines(
        console,
        f"if ! mountpoint -q {TEST_TOOLS_DIR}; then "
        f"dev=''; for d in /sys/block/vd*; do "
        f"[ \"$(cat \"$d/serial\" 2>/dev/null)\" = {TEST_TOOLS_SERIAL} ] && dev=/dev/${{d##*/}} && break; "
        f"done; "
        f"test -b \"$dev\" && mkdir -p {TEST_TOOLS_DIR} && mount -t squashfs -o ro \"$dev\" {TEST_TOOLS_DIR}; "
        f"fi && test -x {TEST_TOOLS_DIR}/bun && "
        f"case \":$PATH:\" in *:{TEST_TOOLS_DIR}:*) ;; *) export PATH={TEST_TOOLS_DIR}:$PATH ;; esac && "
        f"echo test-tools-ready",
        b"test-tools-ready",
    )


class Console:
    def __init__(self, guest, serial):
        self.guest = guest
        self.serial = serial
        self.pending = bytearray()
        # The wait of an expect that names none; a slow scenario raises it for its own steps.
        self.timeout = 120
        # What the guest is doing and since when, for the TIMING lines on standard error:
        # each boot until its first prompt, and each command until the prompt after it.
        self.timed = ("boot", time.monotonic())

    def expect(self, marker, timeout=None):
        """Waits up to TIMEOUT seconds (the console's own wait without one) for MARKER and returns
        what came before it. Running out of time dumps what the guest is doing first."""
        timeout = self.timeout if timeout is None else timeout
        deadline = time.monotonic() + timeout
        while marker not in self.pending:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not self.serial.select(remaining):
                self.dump_state(f"no {marker!r} after {timeout} s")
                raise TimeoutError(f"waiting for {marker!r}")
            chunk = os.read(self.guest.stdout.fileno(), 8192)
            if not chunk:
                raise EOFError(f"guest exited before {marker!r}")
            sys.stdout.buffer.write(chunk)
            sys.stdout.buffer.flush()
            self.pending.extend(chunk)
        at = self.pending.index(marker)
        before = bytes(self.pending[:at])
        del self.pending[:at + len(marker)]
        if marker == PROMPT and self.timed:
            what, since = self.timed
            print(f"TIMING {time.monotonic() - since:8.2f}s {what[:110]}", file=sys.stderr, flush=True)
            self.timed = None
        return before

    def dump_state(self, why):
        """Prints the guest's processes, who holds the Launcher releases' lock and systemd's jobs,
        so a step that hangs reads differently from one that is only slow. The command still
        running is interrupted (Ctrl-C) first, as the console is the only way in."""
        print(f"\n==== guest state: {why} ====", flush=True)
        end = b"guest-state-dumped"
        self.guest.stdin.write(b"\x03\n"
            b"ps -eo pid,ppid,stat,etime,args; "
            b"echo '-- holders of /run/gizlet-launcher.lock:'; "
            b"for f in /proc/[0-9]*/fd/*; do case $(readlink \"$f\" 2>/dev/null) in "
            b"*gizlet-launcher.lock) echo \"$f\";; esac; done; "
            b"echo '-- systemd jobs:'; systemctl list-jobs --no-pager; echo " + end + b"-$((1+1))\n")
        self.guest.stdin.flush()
        deadline = time.monotonic() + 60
        seen = bytearray()
        while end + b"-2" not in seen:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not self.serial.select(remaining):
                print("\n==== the guest did not answer ====", flush=True)
                return
            chunk = os.read(self.guest.stdout.fileno(), 8192)
            if not chunk:
                return
            sys.stdout.buffer.write(chunk)
            sys.stdout.buffer.flush()
            seen.extend(chunk)
        print("\n==== end of guest state ====", flush=True)

    def enter(self, line):
        self.timed = (line.replace("\n", " "), time.monotonic())
        self.guest.stdin.write((line + "\n").encode())
        self.guest.stdin.flush()

    def command(self, line, *, timeout=None):
        self.enter(line)
        self.expect(PROMPT, timeout=timeout)

    def stop(self, *, clean=False):
        # A forced poweroff races writers after sync. Before offline fsck, let
        # systemd stop services and unmount the card so no journal replay is needed.
        self.enter("systemctl --no-block poweroff" if clean else "sync && poweroff -f")
        try:
            self.expect(b"Power down", timeout=180 if clean else self.timeout)
        except EOFError:
            # On clean systemd-shutdown, PSCI SYSTEM_OFF may terminate QEMU cleanly
            # before the PL011 FIFO drains the kernel's final printk line.
            if not clean or self.guest.wait(timeout=QEMU_EXIT_SECONDS) != 0:
                raise
            return
        if self.guest.wait(timeout=QEMU_EXIT_SECONDS) != 0:
            raise RuntimeError("QEMU failed at shutdown")


@contextmanager
def boot(disk, kernel, root, other=None, ssh_port=None, tools=True, extra_cmdline=""):
    append = f"console=ttyAMA0 root={root} rootfstype=squashfs rootwait ro"
    if extra_cmdline:
        append = f"{append} {extra_cmdline}"
    args = ["qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a35", "-m", "512",
            "-display", "none", "-monitor", "none", "-serial", "stdio", "-no-reboot",
            "-kernel", str(kernel), "-append", append]
    if ssh_port is None:
        args += ["-nic", "none"]
    else:
        args += ["-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{ssh_port}-:22", "-device", "virtio-net-device,netdev=n0"]
    drives = [(disk, False, None)]
    if other is not None:
        if isinstance(other, tuple):
            drives.append((other[0], True, other[1]))
        else:
            drives.append((other, False, None))
    if tools and TEST_TOOLS_IMAGE is not None:
        drives.append((TEST_TOOLS_IMAGE, True, TEST_TOOLS_SERIAL))
    for index, (drive, readonly, serial) in enumerate(drives):
        opts = f"if=none,id=d{index},format=raw,file={str(drive).replace(',', ',,')}"
        if readonly:
            opts += ",readonly=on"
        dev_opts = f"virtio-blk-device,drive=d{index}"
        if serial is not None:
            dev_opts += f",serial={serial}"
        args += ["-drive", opts, "-device", dev_opts]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT) as guest, selectors.DefaultSelector() as serial:
        try:
            serial.register(guest.stdout, selectors.EVENT_READ)
            yield Console(guest, serial)
        finally:
            if guest.poll() is None:
                guest.kill()
                guest.wait()


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def send(console, data, path):
    """Writes DATA to PATH in the guest through the console, in base64 lines."""
    text = base64.b64encode(data).decode()
    console.command(f"rm -f {path}.b64")
    for i in range(0, len(text), 600):
        console.command(f"printf '%s\\n' '{text[i:i + 600]}' >> {path}.b64")
    console.command(f"base64 -d {path}.b64 > {path} && rm {path}.b64")


def console_output(console, command):
    console.enter(command)
    lines = [ANSI.sub(b"", line).strip(b"\r") for line in console.expect(PROMPT).split(b"\n")]
    return lines[1].decode() if len(lines) > 1 else ""


ANSI = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]")


def expect_lines(console, command, *lines):
    """Runs COMMAND and expects LINES among its output lines, in order. Other
    lines may come between them: the console is shared with the system."""
    console.enter(command)
    output = [ANSI.sub(b"", line).strip(b"\r") for line in console.expect(PROMPT).split(b"\n")]
    found = 0
    for line in output:
        if found < len(lines) and line == lines[found]:
            found += 1
    assert found == len(lines), f"{command}: expected {lines[found:]!r} in order in {output!r}"


def wait_restart(console):
    """Waits for the guest to restart; QEMU runs with -no-reboot, so it exits instead."""
    console.expect(b"reboot: Restarting system", timeout=180)
    if console.guest.wait(timeout=QEMU_EXIT_SECONDS) != 0:
        raise RuntimeError("QEMU failed at the restart")


def wait_active(unit):
    return f"for i in $(seq 60); do systemctl -q is-active {unit} && break; sleep 1; done; systemctl is-active {unit}"


def wait_text(path, text):
    """Waits up to a minute for the file PATH to read TEXT, then prints it. A service's unit is active once
    `gizlet service exec` runs, a moment before the service's own program has written anything."""
    return f'for i in $(seq 60); do [ "$(cat {path} 2>/dev/null)" = "{text}" ] && break; sleep 1; done; cat {path}'


def guest_json(console, command, timeout=600):
    """Runs COMMAND in the guest and returns its exit status and the JSON it printed."""
    # The format keeps the marker out of the echoed command line.
    console.enter(f"{command} > /tmp/out.json; printf 'J%sN:%s:%s\\n' S $? \"$(base64 -w0 /tmp/out.json)\"")
    console.expect(b"JSN:", timeout)
    status, data = console.expect(b"\r\n").decode().split(":", 1)
    console.expect(PROMPT)
    return int(status), json.loads(base64.b64decode(data)) if data.strip() else None


def job_until(console, job, ready, what, timeout=180):
    """Asks for JOB's status until READY accepts it."""
    deadline = time.monotonic() + timeout
    while True:
        _, report = guest_json(console, f"gizlet print status {job} --json")
        if ready(report):
            return report
        if time.monotonic() > deadline:
            raise AssertionError(f"print job {job} never {what}: {report}")
        time.sleep(2)
