"""Boot a Gizlet OS card image on QEMU virt and exercise installation and recovery.

Usage: qemu_test.py IMAGE KERNEL_NAME FLASH_SH FLASH_CARD_SH PACK_RELEASE_SH --bun BUN_BIN [OTA_FIXTURE_SH | print | inbox]

KERNEL_NAME is the kernel file on the card's boot partition. The kernel boots
the card's SquashFS partition, which the test finds through the MBR, with
systemd. The build VM's OpenSSH client logs in to the guest's sshd over a
forwarded virtio-net port.
"""

import base64
from contextlib import contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile

sys.path.insert(0, str(Path(__file__).parent))
import card  # noqa: E402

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
SOCK_LISTEN_BIN = None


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


STUN_MOCK_JS = (
    b'const [portStr, ipStr, mappedPortStr] = process.argv.slice(2);\n'
    b'const port = Number(portStr), mappedPort = Number(mappedPortStr);\n'
    b'const ip = ipStr.split(".").map(Number);\n'
    b'const cookie = [0x21, 0x12, 0xa4, 0x42];\n'
    b'await Bun.udpSocket({\n'
    b'  hostname: "127.0.0.1", port,\n'
    b'  socket: {\n'
    b'    data(sock, buf, rport, raddr) {\n'
    b'      if (buf.length < 20) return;\n'
    b'      const out = new Uint8Array(32);\n'
    b'      const v = new DataView(out.buffer);\n'
    b'      v.setUint16(0, 0x0101); v.setUint16(2, 12); v.setUint32(4, 0x2112a442);\n'
    b'      out.set(buf.subarray(8, 20), 8);\n'
    b'      v.setUint16(20, 0x0020); v.setUint16(22, 8); out[24] = 0; out[25] = 1;\n'
    b'      v.setUint16(26, mappedPort ^ 0x2112);\n'
    b'      for (let i = 0; i < 4; i++) out[28 + i] = ip[i] ^ cookie[i];\n'
    b'      sock.send(out, rport, raddr);\n'
    b'    },\n'
    b'  },\n'
    b'});\n'
    b'console.log("stun-ready");\n'
)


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


def set_fat_dirty(disk, offset, dirty):
    """Sets or clears the dirty flag of the FAT file system at byte OFFSET of DISK."""
    with open(disk, "r+b") as f:
        f.seek(offset)
        sector = f.read(90)
        # The state byte Linux uses: after the FAT32 extended fields, or the FAT12/16 ones.
        at = 0x41 if sector[82:90] == b"FAT32   " else 0x25
        state = sector[at] | 1 if dirty else sector[at] & ~1
        f.seek(offset + at)
        f.write(bytes([state]))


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


def check_ssh(private, boot_offset, kernel, root, work):
    """Starts sshd as the launcher will, logs in with a key from authorized_keys on the boot partition and copies a file both ways."""
    key = work / "client_key"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True)
    subprocess.run(["mcopy", "-i", f"{private}@@{boot_offset}", key.with_suffix(".pub"), "::authorized_keys"], check=True)
    # setup.ini saves a Wi-Fi network (an SSID iwd stores as =hex), sets the ssh
    # password and time zone and turns ssh on, once, as the launcher would.
    setup = work / "setup.ini"
    setup.write_bytes(b"wifi_ssid=Test Net!\r\nwifi_passphrase=passphrase-123\r\nssh=on\r\nssh_password=gizlet test\r\n"
                      b"timezone=Asia/Shanghai\r\n")
    subprocess.run(["mcopy", "-i", f"{private}@@{boot_offset}", setup, "::setup.ini"], check=True)
    port = free_port()
    client = work / "ssh"
    client.write_text(
        f'#!/bin/sh\nexec ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null '
        f'-o LogLevel=ERROR -o IdentitiesOnly=yes -o ConnectTimeout=30 -i "{key}" -p {port} "$@"\n'
    )
    client.chmod(0o755)
    with boot(private, kernel, root, ssh_port=port) as console:
        console.expect(PROMPT)
        console.command("ip addr add 10.0.2.15/24 dev eth0 && ip link set eth0 up")
        # gizlet-switches.service imports setup.ini while the console is already up,
        # and starts sshd, whose gizlet-ssh.service writes to the console too.
        console.command("for i in $(seq 60); do [ \"$(systemctl show -P ActiveState gizlet-switches)\" != activating ] && "
                        "systemctl -q is-active ssh && break; sleep 1; done")
        console.enter("cat '/var/lib/iwd/=54657374204e657421.psk'; /usr/lib/gizlet/gizlet-switch wifi; /usr/lib/gizlet/gizlet-switch ssh; echo \"[$(/usr/lib/gizlet/gizlet-switch ssh-password)]\"")
        # Line by line: services such as gizlet-ssh may print to the console in between.
        for line in (b"[Security]\r\nPassphrase=passphrase-123", b"\r\n[Settings]\r\nAutoConnect=true", b"\r\non",
                     b"\r\non", b"\r\n[gizlet test]\r\n"):
            console.expect(line)
        console.expect(PROMPT)
        # setup.ini is imported once: renamed, without the passphrase and password.
        # Under the system's lock, as the late boot log may hold the partition mounted.
        console.enter("flock /run/gizlet-bootfs.lock sh -c 'mount -o ro \"$(/usr/lib/gizlet/gizlet-boot-device)\" /mnt && cat /mnt/setup.ini.done; ls /mnt/setup.ini; umount /mnt'")
        console.expect(b"wifi_ssid=Test Net!\r\nssh=on\r\ntimezone=Asia/Shanghai\r\n")
        console.expect(b"No such file")
        console.expect(PROMPT)
        # The time zone applies at once, to programs already running too.
        console.enter("date +%z; /usr/lib/gizlet/gizlet-switch timezone")
        console.expect(b"\r\n+0800\r\nAsia/Shanghai\r\n")
        console.expect(PROMPT)
        # Only compiled zones under /usr/share/zoneinfo are accepted.
        console.enter("for z in ../../../etc/passwd /etc/passwd zone1970.tab Nowhere/City; do "
                      "/usr/lib/gizlet/gizlet-switch timezone $z 2>/dev/null || echo refused; done")
        console.expect(b"\r\nrefused\r\nrefused\r\nrefused\r\nrefused\r\n")
        console.expect(PROMPT)
        # The first SSH login spawns user@0.service via pam_systemd (including user
        # dbus and evaluating PipeWire/WirePlumber units), which can exceed 30s on a
        # single-vCPU TCG guest under load. Catch TimeoutExpired inside the retry loop
        # so one slow handshake or slirp stall retries instead of aborting early.
        deadline = time.monotonic() + 240
        login = None
        last_err = ""
        while True:
            remaining = max(0.0, deadline - time.monotonic())
            attempt_timeout = max(30.0, min(90.0, remaining))
            try:
                login = subprocess.run(
                    [client, "-o", "BatchMode=yes", "root@127.0.0.1", "ls /; echo ssh-ok"],
                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=attempt_timeout,
                )
                if "ssh-ok" in login.stdout:
                    break
                last_err = login.stderr or f"exit {login.returncode}: {login.stdout!r}"
            except subprocess.TimeoutExpired as exc:
                login = None
                stderr = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
                last_err = f"timed out after {attempt_timeout:.0f}s: {stderr}"
            if time.monotonic() >= deadline:
                break
            time.sleep(1)
        if login is None or "ssh-ok" not in login.stdout or "home" not in login.stdout.split():
            console.dump_state(f"ssh login failed: {last_err}")
            raise AssertionError(f"ssh login failed: {last_err}")

        def run_ssh_retry(desc, fn, attempts=2):
            last_exc = None
            for attempt in range(attempts):
                try:
                    return fn()
                except subprocess.TimeoutExpired as exc:
                    last_exc = exc
                    if attempt + 1 < attempts:
                        time.sleep(2)
            console.dump_state(f"{desc} timed out after {attempts} attempts: {last_exc}")
            raise last_exc

        # An interactive login asks for a pseudo-terminal first. The client
        # gets a terminal of its own, as when a person runs ssh.
        def run_pty():
            local, remote = os.openpty()
            try:
                return subprocess.run([client, "-t", "root@127.0.0.1", "readlink /proc/self/fd/0"],
                                      stdin=remote, capture_output=True, text=True, timeout=90)
            finally:
                os.close(local)
                os.close(remote)

        pty = run_ssh_retry("ssh pty", run_pty)
        # The password logs in too, as typed in the launcher.
        askpass = work / "askpass"
        askpass.write_text("#!/bin/sh\necho 'gizlet test'\n")
        askpass.chmod(0o755)
        by_password = run_ssh_retry(
            "ssh password login",
            lambda: subprocess.run(
                ["setsid", "ssh", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR",
                 "-o", "PubkeyAuthentication=no", "-o", "PreferredAuthentications=password", "-o", "ConnectTimeout=30", "-p", str(port),
                 "root@127.0.0.1", "echo password-ok"],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=90,
                env=os.environ | {"SSH_ASKPASS": str(askpass), "SSH_ASKPASS_REQUIRE": "force", "DISPLAY": ":0"}),
        )
        assert "password-ok" in by_password.stdout, f"password login failed: {by_password.stderr}"
        assert "/dev/pts/" in pty.stdout, f"ssh got no pseudo-terminal: {pty.stdout!r} {pty.stderr!r}"
        # iwd must stay up without a Wi-Fi adapter.
        iwd = run_ssh_retry(
            "ssh iwd check",
            lambda: subprocess.run([client, "root@127.0.0.1", "/usr/lib/gizlet/gizlet-switch wifi on; sleep 3; systemctl is-active iwd; "
                                    "journalctl -b --no-pager -u iwd | tail -n 20"],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=90),
        ).stdout
        assert iwd.startswith("active\n"), f"iwd did not stay up: {iwd}"
        # Without a Wi-Fi adapter the virtio-net adapter's MAC address, QEMU's
        # 52:54:00:12:34:56, names the device, and systemd-resolved, started
        # with iwd, answers for it by mDNS on eth0. Over ssh it takes another
        # name, lowercased; names that are not one DNS label are refused.
        names_ro = run_ssh_retry(
            "ssh hostname inspection",
            lambda: subprocess.run([client, "root@127.0.0.1", "hostname; resolvectl status eth0; ss -ulnH 'sport = :5353' | wc -l; "
                                    "for n in -x x- a_b ''$(printf %064d 0); do /usr/lib/gizlet/gizlet-switch hostname \"$n\" 2>/dev/null || echo refused; done"],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=90),
        ).stdout
        assert names_ro.startswith("gizlet-3456\n"), f"default hostname: {names_ro}"
        assert "mDNS/IPv4" in names_ro, f"no mDNS on eth0: {names_ro}"
        assert names_ro.endswith("refused\n" * 4), f"invalid hostname rejection: {names_ro}"
        assert int(names_ro.split("\n")[-6]) > 0, f"nothing listens on UDP 5353: {names_ro}"
        renamed = run_ssh_retry(
            "ssh hostname rename",
            lambda: subprocess.run([client, "root@127.0.0.1",
                                    "/usr/lib/gizlet/gizlet-switch hostname R36S-Test && hostname && /usr/lib/gizlet/gizlet-switch hostname"],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=90),
        ).stdout
        assert renamed == "r36s-test\nr36s-test\n", f"renaming: {renamed!r}"
        payload = work / "payload"
        payload.write_bytes(os.urandom(65536))
        run_ssh_retry(
            "scp upload",
            lambda: subprocess.run(["scp", "-O", "-S", client, payload, "root@127.0.0.1:/home/payload"],
                                   stdin=subprocess.DEVNULL, check=True, timeout=90),
        )
        back = work / "back"
        run_ssh_retry(
            "scp download",
            lambda: subprocess.run(["scp", "-O", "-S", client, "root@127.0.0.1:/home/payload", back],
                                   stdin=subprocess.DEVNULL, check=True, timeout=90),
        )
        assert back.read_bytes() == payload.read_bytes(), "scp round trip changed the file"
        console.command("rm /home/payload")
        console.enter("/usr/lib/gizlet/launcher-release start --probe")
        console.expect(b"wifi: Ok(WifiState { on: true")
        console.expect(b'ssh: Ok(SshState { on: true, running: true, keys: Some(1), password: Some("gizlet test") })')
        console.expect(b'clock: Ok(ClockState { zone: "Asia/Shanghai", automatic: None, synced: ')
        console.expect(b'hostname: "r36s-test"')
        console.expect(PROMPT)
        # Regression (#374): a custom boot.ini wrapper invoked with an empty environment
        # (no PATH in environ) must still detect Wi-Fi (iwctl) and Power (systemctl).
        console.enter("env -i /usr/lib/gizlet/launcher-release start --probe")
        console.expect(b"wifi: Ok(WifiState { on: true")
        console.expect(b"Reboot, PowerOff]")
        console.expect(PROMPT)
        # Without a manual timezone file, automatic mode is enabled by default
        # and chooses the timezone directly from the STUN public IP's RIR region.
        # Run before check_remote so gizlet-remote's background 15s report retry
        # (which calls sites::current without GIZLET_STUN_SERVERS) cannot race
        # with deleting site-location.json and write an incomplete 30s cache entry.
        mount_test_tools(console)
        console.command("rm -f /data/device/settings/timezone /data/device/settings/timezone-auto "
                        "/data/device/settings/site-location.json /run/gizlet/public-endpoint.json && mkdir -p /tmp/tz-bin")
        send(console, STUN_MOCK_JS, "/tmp/tz-bin/stun.js")
        send(console, b"#!/bin/sh\n"
                      b"for arg do\n"
                      b"    case \"$arg\" in\n"
                      b"        https://223.5.5.5/resolve*|https://1.1.1.1/dns-query*) echo '{\"Status\":0,\"Answer\":[{\"type\":16,"
                      b"\"name\":\"sites.gizlet.io.\",\"data\":\"cn: mirror.test\"}]}'; exit;;\n"
                      b"    esac\n"
                      b"done\n"
                      b"exit 22\n", "/tmp/tz-bin/curl")
        expect_lines(
            console,
            "chmod 755 /tmp/tz-bin/curl && "
            "(bun /tmp/tz-bin/stun.js 13478 202.12.27.33 54321 </dev/null >/tmp/tz-bin/stun.log 2>&1 &) && "
            "if timeout 60 sh -c 'until grep -q stun-ready /tmp/tz-bin/stun.log 2>/dev/null; do sleep 0.2; done'; then "
            "echo stun-ready; "
            "PATH=/tmp/tz-bin:$PATH GIZLET_STUN_SERVERS=127.0.0.1:13478 gizlet network site >/dev/null && echo site-ok; "
            "else echo stun-timeout; cat /tmp/tz-bin/stun.log 2>/dev/null; fi",
            b"stun-ready",
            b"site-ok",
        )
        console.enter("gizlet network endpoint; stat -c %a /run/gizlet/public-endpoint.json")
        console.expect(b"\r\n202.12.27.33:54321\r\n644\r\n")
        console.expect(PROMPT)
        console.enter("/usr/lib/gizlet/launcher-release start --probe")
        console.expect(b'clock: Ok(ClockState { zone: "Asia/Tokyo", automatic: Some(Applied), synced: ')
        console.expect(PROMPT)
        console.enter("date +%Z; /usr/lib/gizlet/gizlet-switch timezone; readlink /data/device/settings/timezone")
        console.expect(b"\r\nJST\r\nAsia/Tokyo\r\ntimezone-auto\r\n")
        console.expect(PROMPT)
        console.command("pkill -f '/tmp/tz-bin/stun.js' || true; "
                        "rm -rf /tmp/tz-bin /data/device/settings/site-location.json /data/device/settings/mirrors.txt "
                        "/run/gizlet/public-endpoint.json /data/device/settings/timezone-auto && "
                        "/usr/lib/gizlet/gizlet-switch timezone Asia/Shanghai")
        check_remote(console)
        console.stop()
    # Both switches survive a reboot, and turning them off stops the services.
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        # gizlet-switches.service starts them without holding up boot; wait for both.
        console.enter("for i in $(seq 60); do systemctl -q is-active ssh && systemctl -q is-active iwd && break; sleep 1; done; "
                      "systemctl is-active ssh iwd systemd-resolved")
        console.expect(b"\r\nactive\r\nactive\r\nactive\r\n")
        console.expect(PROMPT)
        # The chosen name holds after a reboot, here without a network adapter.
        console.enter("for i in $(seq 30); do [ \"$(hostname)\" = r36s-test ] && break; sleep 1; done; echo \"[$(hostname)]\"")
        console.expect(b"\r\n[r36s-test]\r\n")
        console.expect(PROMPT)
        check_remote_after_reboot(console)
        # Once imported, the switches stay as the launcher leaves them.
        console.command("/usr/lib/gizlet/gizlet-switch ssh off && /usr/lib/gizlet/gizlet-switch wifi off")
        console.enter("systemctl is-active ssh iwd; /usr/lib/gizlet/gizlet-switch ssh")
        console.expect(b"\r\ninactive\r\ninactive\r\noff\r\n")
        console.expect(PROMPT)
        console.enter("date +%z; /usr/lib/gizlet/gizlet-switch timezone America/New_York && date +%Z | grep -qx -e EST -e EDT && echo new-york")
        console.expect(b"\r\n+0800\r\nnew-york\r\n")
        console.expect(PROMPT)
        # The Launcher stores its last automatic zone behind the normal settings path,
        # and keeps brightness / audio volume settings on /data/device/settings/.
        console.command("cd /data/device/settings && mv timezone timezone-auto && ln -s timezone-auto timezone && "
                        "printf '35\\n' > brightness && "
                        "printf '{\"version\":1,\"onboard\":{\"level\":40,\"muted\":true},\"usb\":{\"3302:29e3\":{\"level\":65,\"muted\":false}}}\\n' > audio-volumes.json && "
                        "sync")
        console.stop()
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        console.enter("sleep 5; systemctl is-active ssh iwd systemd-resolved; /usr/lib/gizlet/gizlet-switch wifi; /usr/lib/gizlet/gizlet-switch timezone")
        console.expect(b"\r\ninactive\r\ninactive\r\ninactive\r\noff\r\nAmerica/New_York\r\n")
        console.expect(PROMPT)
        # Remote Connection, turned off, stays off.
        expect_lines(console, "systemctl is-active gizlet-remote.service; gizlet remote", b"inactive", b"wi-fi access: off", b"service: not running")
        console.enter("date +%Z | grep -qx -e EST -e EDT && echo restored-zone; /usr/lib/gizlet/launcher-release start --probe")
        console.expect(b"\r\nrestored-zone\r\n")
        console.expect(b'clock: Ok(ClockState { zone: "America/New_York", automatic: Some(Unavailable), synced: ')
        console.expect(PROMPT)
        # Saved brightness and audio volumes survive reboot; without hardware, apply-brightness
        # and --probe succeed without writing per-boot restored stamps.
        console.enter("cat /data/device/settings/brightness; "
                      "grep -q '\"level\":40,\"muted\":true' /data/device/settings/audio-volumes.json && echo vol-persisted; "
                      "/usr/lib/gizlet/gizlet-switch apply-brightness && echo apply-bl-ok; "
                      "test ! -e /run/gizlet-brightness.restored && test ! -e /run/gizlet-volume.restored && echo no-stamps; "
                      "rm -f /data/device/settings/brightness /data/device/settings/audio-volumes.json")
        console.expect(b"\r\n35\r\nvol-persisted\r\napply-bl-ok\r\nno-stamps\r\n")
        console.expect(PROMPT)
        console.enter("/usr/lib/gizlet/gizlet-switch timezone America/New_York && "
                      "test ! -L /data/device/settings/timezone && echo manual-zone")
        console.expect(b"\r\nmanual-zone\r\n")
        console.expect(PROMPT)
        # An empty name goes back to the default: gizlet, without a network adapter.
        console.enter("/usr/lib/gizlet/gizlet-switch hostname '' && echo \"[$(hostname)]\"")
        console.expect(b"\r\n[gizlet]\r\n")
        console.expect(PROMPT)
        console.stop()
    print("setup.ini (imported once) and the launcher's switches start sshd and iwd and set the time zone and hostname, "
          "also after a reboot; mDNS runs with Wi-Fi; key and password logins and scp work")


# Signs Wi-Fi Access tickets as gizlet.io does, with a key the test makes and the handheld trusts
# as one root added (/data/device/settings/lan-keys.json): `init`, then `ticket KEY NONCE KIND`.
LAN_TICKETS = r"""
import { generateKeyPairSync, createPrivateKey, sign } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
const [command, aud, nonce, kind] = process.argv.slice(2);
const b64 = (data) => Buffer.from(data).toString("base64url");
if (command === "init") {
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  writeFileSync("/tmp/lan-key.pem", privateKey.export({ type: "pkcs8", format: "pem" }));
  const x = b64(publicKey.export({ type: "spki", format: "der" }).subarray(-32));
  writeFileSync("/data/device/settings/lan-keys.json", JSON.stringify({ keys: [{ kty: "OKP", crv: "Ed25519", x, kid: "qemu-test", alg: "EdDSA" }] }));
} else {
  const head = b64(JSON.stringify({ alg: "EdDSA", kid: "qemu-test", typ: "JWT" }));
  const body = b64(JSON.stringify({ iss: "gizlet.io", sub: "u-qemu", aud, nonce, client: { kind, name: "QEMU host" }, iat: 1, exp: 2, jti: nonce }));
  const signature = sign(null, Buffer.from(`${head}.${body}`), createPrivateKey(readFileSync("/tmp/lan-key.pem")));
  process.stdout.write(`${head}.${body}.${b64(signature)}\n`);
}
"""


def check_remote(console):
    """Remote Connection's Wi-Fi Access. Signed out, `gizlet remote on` is refused and nothing listens.
    Signed in (a session and account as a sign-in leaves them, and a ticket key trusted as gizlet.io's
    would be), it starts the service as root on port 80 for browsers and 443 for computers, announced by
    DNS-SD, with the LAN key `gizlet remote` shows. Without a session only the sign-in page answers. A
    computer signs in with a ticket over HTTPS whose certificate carries that key, and the same ticket is
    refused again. With its token it lists any folder, is refused a change naming another page, takes an
    upload, installs a package uploaded to be installed and tells the Launcher, uninstalls it, and serves
    its own log. It is left on and signed in for check_remote_after_reboot."""
    mount_test_tools(console)
    status = "-o /dev/null -w '%{http_code}\\n'"
    expect_lines(console, "gizlet remote on || echo refused; systemctl is-active gizlet-remote.service; "
                          "curl -qsS --max-time 5 http://127.0.0.1/ >/dev/null 2>&1 || echo nothing-listens",
                 b"refused", b"inactive", b"nothing-listens")
    send(console, LAN_TICKETS.encode(), "/tmp/lan-tickets.js")
    console.command("mkdir -p /data/device/store /data/device/settings && "
                    "(umask 077 && printf 'authorization: Bearer qemu-test\\n' > /data/device/store/session) && "
                    "printf '%s' '{\"origin\":\"https://gizlet.io\",\"name\":\"Tester\",\"email\":\"tester@example.com\",\"user_id\":\"u-qemu\"}' "
                    "> /data/device/store/account.json && bun /tmp/lan-tickets.js init")
    # Wait for both status and DNS-SD announcement before checking them.
    console.command("gizlet remote on")
    expect_lines(console, "timeout 90 sh -c 'until [ -s /run/gizlet/remote.json ] && [ -s /run/systemd/dnssd/gizlet.dnssd ]; "
                          "do sleep 1; done' && systemctl is-active gizlet-remote.service; "
                          "cat /data/device/settings/remote.json; echo; "
                          "gizlet remote | grep -x -e 'account: Tester' -e 'address: http://10.0.2.15'; "
                          "grep -c -e '^Type=_gizlet._tcp$' -e '^Port=443$' -e '^TxtText=v=1 k=[0-9a-f]\\{16\\}$' /run/systemd/dnssd/gizlet.dnssd",
                 b"active", b'{"enabled":true}', b"account: Tester", b"address: http://10.0.2.15", b"3")
    # The certificate computers get carries the key the handheld reports.
    console.command("K=$(gizlet remote | sed -n 's/^key: //p')")
    expect_lines(console, "printf 'key-%s\\n' ${#K}; "
                          "openssl s_client -connect 10.0.2.15:443 </dev/null 2>/dev/null | openssl x509 -pubkey -noout "
                          "| openssl pkey -pubin -outform der | sha256sum | cut -d' ' -f1 | grep -qx \"$K\" && echo pinned",
                 b"key-64", b"pinned")
    web = "https://10.0.2.15"
    expect_lines(console, f"curl -qsS {status} http://10.0.2.15/; curl -qsS {status} http://10.0.2.15/api/info; "
                          f"curl -qsSk {status} {web}/api/info; curl -qsS {status} -H 'Host: evil.example' http://10.0.2.15/api/info",
                 b"200", b"401", b"401", b"421")
    console.command(f"N=$(curl -qsSk {web}/lan/v1/challenge | sed -n 's/.*\"nonce\":\"\\([^\"]*\\)\".*/\\1/p'); "
                    "J=$(bun /tmp/lan-tickets.js ticket \"$K\" \"$N\" desktop)")
    expect_lines(console, f"T=$(curl -qsSk -H 'Content-Type: application/json' -d '{{\"ticket\":\"'$J'\"}}' {web}/lan/v1/session "
                          "| sed -n 's/.*\"token\":\"\\([^\"]*\\)\".*/\\1/p'); printf 'token-%s\\n' ${#T}; "
                          f"curl -qsSk {status} -H 'Content-Type: application/json' -d '{{\"ticket\":\"'$J'\"}}' {web}/lan/v1/session; "
                          "grep -o '\"event\":\"connected\"' /run/gizlet/remote-notice.json",
                 b"token-43", b"401", b'"event":"connected"')
    curl = "curl -qsSk --max-time 60 -H 'Content-Type: application/json' -H \"Authorization: Bearer $T\""
    expect_lines(console, f"{curl} {status} {web}/api/info; "
                          f"{curl} '{web}/api/list?path=%2Fdata%2Fdevice%2Fsettings' | grep -o '\"name\":\"remote.json\"'; "
                          f"{curl} {status} -H 'Origin: https://evil.example' -d '{{\"path\":\"/home/evil\"}}' {web}/api/mkdir; "
                          f"{curl} '{web}/api/file?path=%2Fproc%2Fcpuinfo' | grep -q '^processor' && echo proc-read",
                 b"200", b'"name":"remote.json"', b"403", b"proc-read")
    manifest = {
        "schema": 1, "id": "dev.gizlet.test-remote", "name": "Remote", "version": "0.1.0", "runtime": 1,
        "target": "aarch64-unknown-linux-gnu", "tier": "lite", "entry": "bin/hello.sh",
    }
    send(console, gzl({"manifest.json": (json.dumps(manifest).encode(), 0o644), "bin/hello.sh": (b"#!/bin/sh\necho remote\n", 0o755)}),
         "/tmp/remote.gzl")
    package = "/data/device/remote-uploads/remote.gzl"
    expect_lines(console, "size=$(stat -c %s /tmp/remote.gzl); "
                          f"id=$({curl} -d '{{\"path\":\"{package}\",\"size\":'$size',\"replace\":true}}' {web}/api/uploads "
                          "| sed -n 's/.*\"id\":\"\\([a-z0-9]*\\)\".*/\\1/p'); "
                          f"{curl} -X PUT -H \"Content-Range: bytes 0-$((size - 1))/$size\" --data-binary @/tmp/remote.gzl {web}/api/uploads/$id "
                          "| grep -o '\"done\":true'; "
                          f"{curl} -d '{{\"path\":\"{package}\"}}' {web}/api/install | grep -o '\"id\":\"dev.gizlet.test-remote\"'; "
                          f"gizlet list | cut -f1 | grep -x dev.gizlet.test-remote; test -e {package} || echo upload-gone; "
                          "grep -o '\"event\":\"installed\"' /run/gizlet/remote-notice.json",
                 b'"done":true', b'"id":"dev.gizlet.test-remote"', b"dev.gizlet.test-remote", b"upload-gone", b'"event":"installed"')
    expect_lines(console, f"{curl} -X POST {web}/api/apps/dev.gizlet.test-remote/uninstall | grep -o '\"removed\":\"Remote\"'; "
                          "gizlet list | grep -c test-remote; "
                          f"{curl} '{web}/api/logs?unit=gizlet-remote.service&download=1' | grep -c 'installed dev.gizlet.test-remote 0.1.0'",
                 b'"removed":"Remote"', b"0", b"1")
    # A folder made and a file uploaded in a profile's home belong to the home user, read-only to apps.
    expect_lines(console, f"{curl} -d '{{\"path\":\"/home/remote-dir\"}}' {web}/api/mkdir >/dev/null; "
                          "printf 'shared\\n' > /tmp/remote.txt; size=$(stat -c %s /tmp/remote.txt); "
                          f"id=$({curl} -d '{{\"path\":\"/home/remote-dir/remote.txt\",\"size\":'$size'}}' {web}/api/uploads "
                          "| sed -n 's/.*\"id\":\"\\([a-z0-9]*\\)\".*/\\1/p'); "
                          f"{curl} -X PUT -H \"Content-Range: bytes 0-$((size - 1))/$size\" --data-binary @/tmp/remote.txt {web}/api/uploads/$id "
                          "| grep -o '\"done\":true'; stat -c '%u:%g %a' /home/remote-dir /home/remote-dir/remote.txt; "
                          "rm -r /home/remote-dir /tmp/remote.txt",
                 b'"done":true', b"1000:1000 750", b"1000:1000 640")
    # In an app's saves they belong to the app's user, which kept its UID after the uninstall.
    saves = "/run/gizlet/profile/apps/dev.gizlet.test-remote"
    expect_lines(console, "uid=$(bun -e 'console.log((await Bun.file(\"/data/device/settings/uids.json\").json()).ids[\"dev.gizlet.test-remote\"])'); "
                          f"install -d -o $uid -g $uid -m 0700 {saves} && "
                          f"{curl} -d '{{\"path\":\"{saves}/slots\"}}' {web}/api/mkdir >/dev/null; "
                          "printf 'save\\n' > /tmp/save.txt; size=$(stat -c %s /tmp/save.txt); "
                          f"id=$({curl} -d '{{\"path\":\"{saves}/slots/save.txt\",\"size\":'$size'}}' {web}/api/uploads "
                          "| sed -n 's/.*\"id\":\"\\([a-z0-9]*\\)\".*/\\1/p'); "
                          f"{curl} -X PUT -H \"Content-Range: bytes 0-$((size - 1))/$size\" --data-binary @/tmp/save.txt {web}/api/uploads/$id "
                          f"| grep -o '\"done\":true'; test \"$(stat -c %u:%g {saves}/slots {saves}/slots/save.txt | sort -u)\" = \"$uid:$uid\" "
                          f"&& echo saves-owned; rm -r {saves} /tmp/save.txt",
                 b'"done":true', b"saves-owned")
    console.command("rm /tmp/remote.gzl; unset K N J T")
    print("Wi-Fi Access serves nothing signed out; signed in, it serves browsers on port 80 and computers with a ticket "
          "over HTTPS with the reported key on 443, and with a session the whole file system, installs a package "
          "uploaded to it, uninstalls it, tells the Launcher and serves its log")


def check_remote_after_reboot(console):
    """Wi-Fi Access was left on and the device signed in, so boot started it again, and the computer's
    session ended with the restart. Turning it off stops it; signing out stops it too, and it cannot
    be turned on again. This boot has no network adapter, so the service is reached on loopback."""
    status = "-o /dev/null -w '%{http_code}'"
    wait = ("for i in $(seq 60); do systemctl -q is-active gizlet-remote.service && [ -s /run/gizlet/remote.json ] && break; "
            "sleep 1; done; systemctl is-active gizlet-remote.service")
    expect_lines(
        console,
        f"{wait}; "
        "systemctl -q is-active gizlet-remote.service && [ -s /run/gizlet/remote.json ] && echo remote-ready || "
        "{ systemctl status --no-pager gizlet-remote.service || true; journalctl -b -u gizlet-remote.service --no-pager | tail -n 40; }",
        b"active", b"remote-ready",
    )
    expect_lines(
        console,
        f"http_code=$(curl -qsS --max-time 30 {status} http://127.0.0.1/api/info); echo \"http-$http_code\"; "
        f"https_code=$(curl -qsSk --max-time 30 {status} https://127.0.0.1/api/info); echo \"https-$https_code\"; "
        "if [ \"$http_code\" != 401 ] || [ \"$https_code\" != 401 ]; then "
        "echo '--- gizlet-remote status ---'; systemctl status --no-pager gizlet-remote.service || true; "
        "echo '--- gizlet-remote journal ---'; journalctl -b -u gizlet-remote.service --no-pager | tail -n 40; fi",
        b"http-401", b"https-401",
    )
    expect_lines(console, "gizlet remote off; systemctl is-active gizlet-remote.service; cat /data/device/settings/remote.json; echo; "
                          "curl -qsS --max-time 5 http://127.0.0.1/ >/dev/null 2>&1 || echo refused",
                 b"wi-fi access: off", b"inactive", b'{"enabled":false}', b"refused")
    # Signed out (as the Launcher does: the session, the account and the LAN key go), the service stops by itself.
    expect_lines(console, f"gizlet remote on >/dev/null; {wait}; "
                          "rm /data/device/store/session /data/device/store/account.json /data/device/store/lan-key; "
                          "for i in $(seq 20); do systemctl -q is-active gizlet-remote.service || break; sleep 1; done; "
                          "systemctl is-active gizlet-remote.service; test -e /run/systemd/dnssd/gizlet.dnssd || echo withdrawn; "
                          "gizlet remote on || echo refused",
                 b"active", b"inactive", b"withdrawn", b"refused")
    console.command("gizlet remote off >/dev/null; rm -f /data/device/settings/lan-keys.json /data/device/store/lan-keys.json /tmp/lan-key.pem")
    print("Wi-Fi Access, left on, starts again at boot, stops when turned off, and stops when the device signs out")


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


def send(console, data, path):
    """Writes DATA to PATH in the guest through the console, in base64 lines."""
    text = base64.b64encode(data).decode()
    console.command(f"rm -f {path}.b64")
    for i in range(0, len(text), 600):
        console.command(f"printf '%s\\n' '{text[i:i + 600]}' >> {path}.b64")
    console.command(f"base64 -d {path}.b64 > {path} && rm {path}.b64")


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
  const client = createConnection("/run/gizlet-store-jobs.sock");
  client.setEncoding("utf8");
  client.end(JSON.stringify(command));
  let response = "";
  for await (const chunk of client) response += chunk;
  return JSON.parse(response);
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


SERVICE = "dev.gizlet.test-service"
KEEP = "dev.gizlet.test-keep"
SERVICE_UNIT = f"gizlet-service-{SERVICE}.service"


# A service's settings program: here it prints what it was given and the service's state.
SETTINGS = (b'#!/bin/sh\n'
            b'echo "settings $GIZLET_SERVICE_ID ${GIZLET_LANG:+lang} $(cat "$GIZLET_STATE_DIR/version" 2>/dev/null)"\n')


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


def console_output(console, command):
    console.enter(command)
    lines = [ANSI.sub(b"", line).strip(b"\r") for line in console.expect(PROMPT).split(b"\n")]
    return lines[1].decode() if len(lines) > 1 else ""


def check_system_ui(console):
    """The system UI service: an app that declares background audio goes to
    the background in a scope of its own, comes back as the same process, is
    restored after the service restarts, and is ended after its idle limit."""
    mount_test_tools(console)
    expect_lines(console, "systemctl is-active gizlet-system-ui; test -S /run/gizlet/app.sock && test -S /run/gizlet/system-ui.sock && echo sockets",
                 b"active", b"sockets")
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


def check_inputd(console):
    """Verifies gizlet-inputd end-to-end against the Linux kernel: active systemd service with
    GIZLET_RUNNING_LAUNCHER tracking, root-only IPC socket and runtime udev rule, hotplug capture
    and 0600 hardening of a synthetic physical gamepad, canonical Xbox 360 virtual gamepad creation
    (gizlet-vpad/slot0, 0660 root:input), live BTN_SOUTH forwarding, CLI status, and clean unplug."""
    expect_lines(
        console,
        "for i in $(seq 30); do systemctl -q is-active gizlet-inputd.service && [ -S /run/gizlet/inputd.sock ] && break; sleep 1; done; "
        "systemctl is-active gizlet-inputd.service; "
        "stat -c '%a' /run/gizlet/inputd.sock; "
        "test -f /run/udev/rules.d/85-gizlet-inputd.rules && echo udev-rule-ok; "
        "tr '\\0' '\\n' < /proc/$(systemctl show -P MainPID gizlet-inputd.service)/environ | grep -c '^GIZLET_RUNNING_LAUNCHER=.'",
        b"active",
        b"600",
        b"udev-rule-ok",
        b"1",
    )
    script = (
        b'use strict;\n'
        b'use warnings;\n'
        b'use Fcntl qw(O_RDONLY O_RDWR O_NONBLOCK);\n'
        b'sub slurp { open(my $f, "<", $_[0]) or return ""; local $/; my $v = <$f>; close($f); $v =~ s/\\s+$//; $v }\n'
        b'sysopen(my $u, "/dev/uinput", O_RDWR | O_NONBLOCK) or die "open /dev/uinput: $!\\n";\n'
        b'my $UI_DEV_CREATE  = 0x5501;\n'
        b'my $UI_DEV_DESTROY = 0x5502;\n'
        b'my $UI_DEV_SETUP   = 0x405c5503;\n'
        b'my $UI_SET_EVBIT   = 0x40045564;\n'
        b'my $UI_SET_KEYBIT  = 0x40045565;\n'
        b'ioctl($u, $UI_SET_EVBIT, 1) or die "UI_SET_EVBIT: $!\\n";\n'
        b'for my $btn (0x130, 0x131, 0x133, 0x134, 0x13a) { ioctl($u, $UI_SET_KEYBIT, $btn) or die "UI_SET_KEYBIT $btn: $!\\n"; }\n'
        b'my $setup = pack("SSSSa80L<", 0x0003, 0x1234, 0x5678, 0x0100, "Test Raw Gamepad", 0);\n'
        b'ioctl($u, $UI_DEV_SETUP, $setup) or die "UI_DEV_SETUP: $!\\n";\n'
        b'ioctl($u, $UI_DEV_CREATE, 0) or die "UI_DEV_CREATE: $!\\n";\n'
        b'my ($phys_ev, $vpad_ev);\n'
        b'for (1..160) {\n'
        b'    for my $nf (glob("/sys/class/input/event*/device/name")) {\n'
        b'        my $ev = ($nf =~ m{/sys/class/input/(event\\d+)/}) ? $1 : next;\n'
        b'        my $nm = slurp($nf);\n'
        b'        my $ph = slurp("/sys/class/input/$ev/device/phys");\n'
        b'        $phys_ev = $ev if $nm eq "Test Raw Gamepad";\n'
        b'        $vpad_ev = $ev if $ph eq "gizlet-vpad/slot0" && $nm eq "Microsoft X-Box 360 pad";\n'
        b'    }\n'
        b'    if (defined $phys_ev && defined $vpad_ev) {\n'
        b'        my @pst = stat("/dev/input/$phys_ev");\n'
        b'        my @vst = stat("/dev/input/$vpad_ev");\n'
        b'        last if @pst && @vst && ($pst[2] & 0777) == 0600 && ($vst[2] & 0777) == 0660;\n'
        b'    }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "inputd did not create vpad/harden phys ($phys_ev / $vpad_ev)\\n" unless defined $phys_ev && defined $vpad_ev;\n'
        b'my @pst = stat("/dev/input/$phys_ev");\n'
        b'my @vst = stat("/dev/input/$vpad_ev");\n'
        b'die sprintf("phys perms %o", $pst[2] & 0777) unless ($pst[2] & 0777) == 0600 && $pst[4] == 0 && $pst[5] == 0;\n'
        b'my $input_gid = getgrnam("input");\n'
        b'die sprintf("vpad perms %o gid %d", $vst[2] & 0777, $vst[5]) unless ($vst[2] & 0777) == 0660 && $vst[4] == 0 && $vst[5] == $input_gid;\n'
        b'print "inputd-perms-ok\\n";\n'
        b'sysopen(my $vfd, "/dev/input/$vpad_ev", O_RDONLY | O_NONBLOCK) or die "open vpad: $!\\n";\n'
        b'my $drain = ""; while (sysread($vfd, $drain, 240)) {}\n'
        b'# Send back-to-back press + SYN_REPORT + release + SYN_REPORT in one write (tests SYN framing),\n'
        b'# plus physical BTN_NORTH (0x133) and BTN_WEST (0x134) to verify canonical Linux xpad X/Y wire order\n'
        b'# on gizlet-vpad (physical North -> BTN_WEST 0x134, physical West -> BTN_NORTH 0x133).\n'
        b'my $ev_tap = pack("q<q<S<S<l<", 0, 0, 1, 0x130, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x130, 0) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x133, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x133, 0) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x134, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x134, 0) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0);\n'
        b'syswrite($u, $ev_tap) == 288 or die "write tap: $!\\n";\n'
        b'my ($saw_down, $saw_up, $saw_xpad_y, $saw_xpad_x) = (0, 0, 0, 0);\n'
        b'my @seq;\n'
        b'for (1..60) {\n'
        b'    my $buf = "";\n'
        b'    while (my $n = sysread($vfd, $buf, 24)) {\n'
        b'        last if $n != 24;\n'
        b'        my ($s, $us, $ty, $cd, $vl) = unpack("q<q<S<S<l<", $buf);\n'
        b'        $saw_down = 1 if $ty == 1 && $cd == 0x130 && $vl == 1;\n'
        b'        $saw_up   = 1 if $ty == 1 && $cd == 0x130 && $vl == 0;\n'
        b'        push @seq, $cd if $ty == 1 && $vl == 1 && ($cd == 0x133 || $cd == 0x134);\n'
        b'    }\n'
        b'    last if $saw_down && $saw_up && @seq >= 2;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'($saw_xpad_y, $saw_xpad_x) = (@seq >= 2 && $seq[0] == 0x134 && $seq[1] == 0x133) ? (1, 1) : (0, 0);\n'
        b'die "vpad did not forward expected taps ($saw_down,$saw_up,@seq)\\n" unless $saw_down && $saw_up && $saw_xpad_y && $saw_xpad_x;\n'
        b'print "inputd-forward-ok\\n";\n'
        b'my $st = `gizlet inputd status --json`;\n'
        b'die "bad status json: $st\\n" unless $st =~ /Test Raw Gamepad/ && $st =~ /"active_slots":\\s*\\[\\s*0\\s*\\]/;\n'
        b'# Verify one-shot IPC reload actually executes even when client closes immediately.\n'
        b'system("mkdir -p /data/device/settings && printf \'{\\"version\\":1,\\"dpad_as_left_stick\\":true}\' > /data/device/settings/input-devices.json") == 0 or die;\n'
        b'system("gizlet inputd reload") == 0 or die "one-shot reload failed\\n";\n'
        b'my $reloaded = 0;\n'
        b'for (1..40) {\n'
        b'    my $s2 = `gizlet inputd status --json`;\n'
        b'    if ($s2 =~ /"dpad_as_left_stick":\\s*true/) { $reloaded = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'system("rm -f /data/device/settings/input-devices.json && gizlet inputd reload");\n'
        b'die "one-shot reload command was not processed by inputd\\n" unless $reloaded;\n'
        b'print "inputd-status-ok\\n";\n'
        b'close($vfd);\n'
        b'# Hold BTN_SELECT and restart gizlet-inputd to verify EVIOCGKEY seeding (boot-escape).\n'
        b'my $sel_down = pack("q<q<S<S<l<", 0, 0, 1, 0x13a, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0);\n'
        b'syswrite($u, $sel_down) == 48 or die "write select down: $!\\n";\n'
        b'system("systemctl restart gizlet-inputd.service") == 0 or die "restart inputd failed\\n";\n'
        b'$vpad_ev = undef;\n'
        b'for (1..160) {\n'
        b'    for my $nf (glob("/sys/class/input/event*/device/name")) {\n'
        b'        my $ev = ($nf =~ m{/sys/class/input/(event\\d+)/}) ? $1 : next;\n'
        b'        my $ph = slurp("/sys/class/input/$ev/device/phys");\n'
        b'        if ($ph eq "gizlet-vpad/slot0") { $vpad_ev = $ev; last; }\n'
        b'    }\n'
        b'    last if defined $vpad_ev;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "vpad did not reappear after restart\\n" unless defined $vpad_ev;\n'
        b'sysopen(my $vfd2, "/dev/input/$vpad_ev", O_RDONLY | O_NONBLOCK) or die "open vpad2: $!\\n";\n'
        b'my $EVIOCGKEY_96 = 0x80604518;\n'
        b'my $kbits = "\\0" x 96;\n'
        b'my $sel_held = 0;\n'
        b'for (1..40) {\n'
        b'    ioctl($vfd2, $EVIOCGKEY_96, $kbits) or die "EVIOCGKEY: $!\\n";\n'
        b'    if ((vec($kbits, 0x13a, 1)) == 1) { $sel_held = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "held BTN_SELECT was not seeded onto vpad on start\\n" unless $sel_held;\n'
        b'print "inputd-seed-ok\\n";\n'
        b'close($vfd2);\n'
        b'ioctl($u, $UI_DEV_DESTROY, 0);\n'
        b'close($u);\n'
        b'my $gone = 0;\n'
        b'for (1..100) {\n'
        b'    if (!-e "/sys/class/input/$vpad_ev") { $gone = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "vpad lingered after physical unplug\\n" unless $gone;\n'
        b'print "inputd-unplug-ok\\n";\n'
    )
    send(console, script, "/tmp/inputd-e2e.pl")
    expect_lines(
        console,
        "perl /tmp/inputd-e2e.pl || journalctl -b -n 30 --no-pager -u gizlet-inputd.service; rm -f /tmp/inputd-e2e.pl",
        b"inputd-perms-ok",
        b"inputd-forward-ok",
        b"inputd-status-ok",
        b"inputd-seed-ok",
        b"inputd-unplug-ok",
    )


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


ASKER = "dev.gizlet.test-asker"
GONE = "dev.gizlet.test-gone"
USER_A = "dev.gizlet.test-user-a"
USER_B = "dev.gizlet.test-user-b"
USER_C = "dev.gizlet.test-user-c"
ROOTFS_APP = "dev.gizlet.test-rootfs"
NET_SERVICE = "dev.gizlet.test-net"
NET_UNIT = f"gizlet-service-{NET_SERVICE}.service"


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


def check_uinput_broker(console):
    """Verifies the per-app GIZLET_UINPUT_SOCK broker end-to-end against the real Linux kernel:
    non-root apps receive a per-UID socket while /dev/uinput stays EACCES, can create a real kernel
    /dev/input/event* device, inject allowed keys (KEY_A), have forbidden system keys
    (KEY_POWER / BTN_MODE / KEY_VOLUMEUP) dropped, and see the kernel device disappear immediately
    upon disconnect/exit."""
    script = (
        b'use strict;\n'
        b'use warnings;\n'
        b'use Socket qw(PF_UNIX SOCK_STREAM sockaddr_un);\n'
        b'use Fcntl qw(O_RDONLY O_RDWR O_NONBLOCK);\n'
        b'use POSIX qw(EACCES);\n'
        b'my $sock = $ENV{GIZLET_UINPUT_SOCK} // die "missing GIZLET_UINPUT_SOCK\\n";\n'
        b'die "bad sock path: $sock\\n" unless $sock =~ m{^/run/gizlet/uinput/[0-9a-f]{16}-\\d+\\.sock$};\n'
        b'my @st = stat($sock) or die "stat sock: $!\\n";\n'
        b'my @dst = stat("/run/gizlet/uinput") or die "stat dir: $!\\n";\n'
        b'die "bad sock owner/mode\\n" unless -S $sock && $st[4] == $< && ($st[2] & 0777) == 0600;\n'
        b'die "bad dir owner/mode\\n" unless $dst[4] == 0 && ($dst[2] & 0777) == 0755;\n'
        b'print "uinput-sock-perms-ok\\n";\n'
        b'if (sysopen(my $raw, "/dev/uinput", O_RDWR)) { die "opened /dev/uinput unexpectedly\\n"; }\n'
        b'die "expected EACCES on /dev/uinput, got $!\\n" unless $! == EACCES;\n'
        b'print "uinput-eacces\\n";\n'
        b'socket(my $s, PF_UNIX, SOCK_STREAM, 0) or die "socket: $!\\n";\n'
        b'connect($s, sockaddr_un($sock)) or die "connect: $!\\n";\n'
        b'sub send_all {\n'
        b'    my ($fh, $buf) = @_;\n'
        b'    my $off = 0;\n'
        b'    while ($off < length($buf)) {\n'
        b'        my $n = syswrite($fh, $buf, length($buf) - $off, $off);\n'
        b'        die "syswrite: $!\\n" unless defined $n;\n'
        b'        $off += $n;\n'
        b'    }\n'
        b'}\n'
        b'sub read_line {\n'
        b'    my ($fh) = @_;\n'
        b'    my $line = "";\n'
        b'    my $deadline = time() + 5;\n'
        b'    while (time() <= $deadline) {\n'
        b'        my $rin = ""; vec($rin, fileno($fh), 1) = 1;\n'
        b'        my $ready = select($rin, undef, undef, 0.2);\n'
        b'        next unless $ready > 0;\n'
        b'        my $ch = "";\n'
        b'        my $n = sysread($fh, $ch, 1);\n'
        b'        die "eof reading line\\n" unless defined($n) && $n > 0;\n'
        b'        $line .= $ch;\n'
        b'        return $line if $ch eq "\\n";\n'
        b'    }\n'
        b'    die "timeout reading line\\n";\n'
        b'}\n'
        b'send_all($s, "PING\\n");\n'
        b'my $pong = read_line($s);\n'
        b'die "bad ping reply: $pong" unless $pong eq "PONG\\n";\n'
        b'send_all($s, "CREATE keyboard gizlet-e2e-kbd\\n");\n'
        b'my $created = read_line($s);\n'
        b'die "bad create reply: $created" unless $created eq "OK\\n";\n'
        b'print "uinput-create-ok\\n";\n'
        b'my ($evname, $evfh);\n'
        b'for (1..100) {\n'
        b'    for my $namefile (glob("/sys/class/input/event*/device/name")) {\n'
        b'        open(my $nf, "<", $namefile) or next;\n'
        b'        my $name = <$nf>;\n'
        b'        close($nf);\n'
        b'        next unless defined($name) && $name eq "gizlet-e2e-kbd\\n";\n'
        b'        if ($namefile =~ m{/sys/class/input/(event\\d+)/device/name$}) {\n'
        b'            my $cand = $1;\n'
        b'            if (sysopen(my $fh, "/dev/input/$cand", O_RDONLY | O_NONBLOCK)) {\n'
        b'                $evname = $cand;\n'
        b'                $evfh = $fh;\n'
        b'                last;\n'
        b'            }\n'
        b'        }\n'
        b'    }\n'
        b'    last if defined $evfh;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "kernel evdev node did not appear or become readable\\n" unless defined $evfh;\n'
        b'sub slurp { open(my $f, "<", $_[0]) or return ""; local $/; my $v = <$f>; close($f); $v =~ s/\\s+$//; $v }\n'
        b'my $bus = slurp("/sys/class/input/$evname/device/id/bustype");\n'
        b'my $ven = slurp("/sys/class/input/$evname/device/id/vendor");\n'
        b'my $prd = slurp("/sys/class/input/$evname/device/id/product");\n'
        b'die "unexpected id $bus:$ven:$prd\\n" unless $bus eq "0006" && $ven eq "475a" && $prd eq "5549";\n'
        b'print "uinput-evdev-ok\\n";\n'
        b'my $drain = "";\n'
        b'while (sysread($evfh, $drain, 240)) {}\n'
        b'send_all($s,\n'
        b'    "EV 1 116 1\\nEV 0 0 0\\nEV 1 116 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 316 1\\nEV 0 0 0\\nEV 1 316 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 115 1\\nEV 0 0 0\\nEV 1 115 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 29 1\\nEV 1 56 1\\nEV 1 111 1\\nEV 1 83 1\\nEV 1 60 1\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 29 0\\nEV 1 56 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 30 1\\nEV 0 0 0\\nEV 1 30 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 111 1\\nEV 0 0 0\\nEV 1 111 0\\nEV 0 0 0\\n" .\n'
        b'    "PING\\n");\n'
        b'my $barrier = read_line($s);\n'
        b'die "bad barrier reply: $barrier" unless $barrier eq "PONG\\n";\n'
        b'my ($saw_a_down, $saw_a_up, $saw_del_standalone, $saw_forbidden, $saw_chord) = (0, 0, 0, 0, 0);\n'
        b'my ($ctrl_down, $alt_down) = (0, 0);\n'
        b'for (1..40) {\n'
        b'    my $buf = "";\n'
        b'    while (my $n = sysread($evfh, $buf, 24)) {\n'
        b'        last if $n != 24;\n'
        b'        my ($sec, $usec, $type, $code, $val) = unpack("q<q<S<S<l<", $buf);\n'
        b'        if ($type == 1) {\n'
        b'            $ctrl_down = ($val != 0) if $code == 29;\n'
        b'            $alt_down = ($val != 0) if $code == 56;\n'
        b'            $saw_a_down = 1 if $code == 30 && $val == 1;\n'
        b'            $saw_a_up = 1 if $code == 30 && $val == 0;\n'
        b'            $saw_forbidden = 1 if $code == 116 || $code == 316 || $code == 115;\n'
        b'            $saw_chord = 1 if $val == 1 && (($ctrl_down && $alt_down && ($code == 111 || $code == 83)) || ($alt_down && $code == 60));\n'
        b'            $saw_del_standalone = 1 if !$ctrl_down && !$alt_down && $code == 111 && $val == 1;\n'
        b'        }\n'
        b'    }\n'
        b'    last if $saw_a_down && $saw_a_up && $saw_del_standalone;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "KEY_A/DEL not observed ($saw_a_down,$saw_a_up,$saw_del_standalone)\\n" unless $saw_a_down && $saw_a_up && $saw_del_standalone;\n'
        b'die "forbidden key leaked to kernel evdev\\n" if $saw_forbidden;\n'
        b'die "console shortcut chord leaked to kernel evdev\\n" if $saw_chord;\n'
        b'print "uinput-events-ok\\n";\n'
        b'close($evfh);\n'
        b'close($s);\n'
        b'my $gone = 0;\n'
        b'for (1..100) {\n'
        b'    if (!-e "/sys/class/input/$evname") { $gone = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "device $evname lingered after disconnect\\n" unless $gone;\n'
        b'print "uinput-gone-ok\\n";\n'
    )
    send(console, script, "/tmp/uinput-e2e.pl")
    expect_lines(
        console,
        f"gizlet run {USER_A} 'perl /tmp/uinput-e2e.pl'; "
        "rm -f /tmp/uinput-e2e.pl; "
        "echo uinput-socks=$(find /run/gizlet/uinput -maxdepth 1 -name '*.sock' | wc -l); "
        "echo uinput-devs=$(grep -rl '^gizlet-e2e-kbd$' /sys/class/input/event*/device/name 2>/dev/null | wc -l)",
        b"uinput-sock-perms-ok",
        b"uinput-eacces",
        b"uinput-create-ok",
        b"uinput-evdev-ok",
        b"uinput-events-ok",
        b"uinput-gone-ok",
        b"uinput-socks=0",
        b"uinput-devs=0",
    )


def check_unprivileged(console, image):
    """Apps and services run as their own users, not root: each app with its own UID, in the home and hardware
    groups, under umask 077 and without new privileges; it cannot read the Store's folder, the device settings or
    another app's saves, and can only read the profile's home. `gizlet` from an app reaches root through
    the broker for what apps may do (listing, printing, opening another app as that app's user) and is refused
    the rest. A service runs as its own user with the capabilities it declares, and one declaring another
    capability is not installed. An app with its own root filesystem finds it mounted and builds on it in a user
    namespace of its own."""
    send(console, shell_app(USER_A), "/tmp/user-a.gzl")
    send(console, shell_app(USER_B), "/tmp/user-b.gzl")
    send(console, rootfs_app(image), "/tmp/rootfs.gzl")
    send(console, service_gzl(NET_SERVICE, "1.0.0", (
        b'/usr/bin/gizlet network site > "$GIZLET_STATE_DIR/site" 2>&1; echo "site-$?" >> "$GIZLET_STATE_DIR/site"\n'
        b'ip tuntap add dev gznet mode tun && ip link del gznet && echo tun-ok > "$GIZLET_STATE_DIR/tun"\n'
        b'exec sleep 4848\n'), capabilities=["CAP_NET_ADMIN"]), "/tmp/net.gzl")
    send(console, service_gzl("dev.gizlet.test-admin", "1.0.0", b"exec sleep 4949\n", capabilities=["CAP_SYS_ADMIN"]),
         "/tmp/admin.gzl")
    console.command(
        "gizlet install /tmp/user-a.gzl >/dev/null && gizlet install /tmp/user-b.gzl >/dev/null && "
        "gizlet install /tmp/rootfs.gzl >/dev/null",
        timeout=UNPRIVILEGED_INSTALL_TIMEOUT_SECONDS,
    )
    a, b = f"gizlet run {USER_A}", f"gizlet run {USER_B}"
    # Each app its own user, recorded for good; the hardware and home groups; umask 077; no new privileges.
    expect_lines(console, f"ua=$({a} 'id -u'); ub=$({b} 'id -u'); "
                          'test "$ua" -ge 20000 && test "$ua" -le 59999 && test "$ub" -ge 20000 && test "$ua" != "$ub" && echo own-users; '
                          f"grep -c '\"{USER_A}\": '\"$ua\" /data/device/settings/uids.json; stat -c %a /data/device/settings/uids.json",
                 b"own-users", b"1", b"600")
    send(console, b'test "$(id -g)" = "$(id -u)" && echo own-group\n'
                  b'id -Gn | tr " " "\\n" | grep -cxE "gizlet-home|input|video|render|audio"\n'
                  b'umask\n'
                  b'awk \'/^NoNewPrivs/ {print "nnp-" $2}\' /proc/self/status\n'
                  b'command -v gizlet\n'
                  b'test "$HOME" = "$GIZLET_SAVE_DIR/.home" && stat -c "home-own %a" "$HOME"\n'
                  b'echo "config=${XDG_CONFIG_HOME-default}"\n', "/tmp/whoami.sh")
    expect_lines(console, f"{a} '. /tmp/whoami.sh'",
                 b"own-group", b"5", b"0077", b"nnp-1", b"/run/gizlet/bin/gizlet", b"home-own 700", b"config=default")
    # Root never takes its configuration from the apps' home, whatever HOME it was started with: what the
    # broker runs for an app (here a nested run) has root's own, which only root may enter.
    # Wait for B to start and keep it alive while reading the broker's child.
    # The outer command mentions B too, but only the child has B as its own argument.
    send(console, b'touch /tmp/nested-ready\n'
                  b'timeout 30 sh -c "until test -f /tmp/nested-done; do sleep 0.1; done"\n', "/tmp/nested-wait.sh")
    expect_lines(console, "rm -f /tmp/nested-ready /tmp/nested-done; "
                          f"(HOME=/home XDG_CONFIG_HOME=/home/.config {a} 'gizlet run {USER_B} \". /tmp/nested-wait.sh\"' "
                          "</dev/null >/tmp/nested-run.log 2>&1 & child=$!; "
                          "timeout 30 sh -c 'until test -f /tmp/nested-ready; do sleep 0.1; done' && echo nested-ready; "
                          f"for p in $(pgrep -u 0 -f 'run {USER_B}'); do "
                          f"tr '\\0' '\\n' < /proc/$p/cmdline | grep -Fxq '{USER_B}' || continue; "
                          "tr '\\0' '\\n' < /proc/$p/environ | grep -E '^(HOME|XDG_CONFIG_HOME)='; done | sort -u; "
                          "stat -c '%U %a' /run/gizlet/root; touch /tmp/nested-done; "
                          "wait $child && echo nested-exited || cat /tmp/nested-run.log)",
                 b"nested-ready", b"HOME=/run/gizlet/root", b"XDG_CONFIG_HOME=/run/gizlet/root/.config", b"root 700", b"nested-exited")
    # Its saves are its own; the Store, the device settings, other profiles, other apps and services are not.
    send(console, f'cat /run/gizlet/profile/apps/{USER_B}/secret 2>/dev/null || echo other-saves-denied\n'
                  'ls /data/device/store >/dev/null 2>&1 || echo store-denied\n'
                  'cat /data/device/settings/uids.json >/dev/null 2>&1 || echo settings-denied\n'
                  'ls /data/profiles >/dev/null 2>&1 || echo profiles-denied\n'
                  f'ls /run/gizlet/profile/services/{SERVICE} >/dev/null 2>&1 || echo service-state-denied\n'
                  'kill -0 1 2>/dev/null || echo init-not-signalled\n'.encode(), "/tmp/isolated.sh")
    expect_lines(console, f"{b} 'echo b-secret > \"$GIZLET_SAVE_DIR/secret\"; "
                          "test \"$(stat -c %u \"$GIZLET_SAVE_DIR\")\" = \"$(id -u)\" && stat -c %a \"$GIZLET_SAVE_DIR\"'; "
                          f"{a} '. /tmp/isolated.sh'",
                 b"700", b"other-saves-denied", b"store-denied", b"settings-denied", b"profiles-denied",
                 b"service-state-denied", b"init-not-signalled")
    # Apps can write presses into a controller, but never make input devices nor reach the overlay the install
    # confirmation shows on: both are root's and 0600 before an app starts, whatever udev made them. QEMU has no
    # overlay, so a stand-in node anyone could open takes its place for this.
    # (`true`, not `:`: a failed redirection on a special built-in ends the shell.)
    expect_lines(console, "rm -f /dev/gizlet-osd && mknod -m 0666 /dev/gizlet-osd c 1 3 && "
                          f"{a} '{{ true >> /dev/uinput; }} 2>/dev/null && echo uinput-open || echo uinput-denied; "
                          "{ true >> /dev/gizlet-osd; } 2>/dev/null && echo osd-open || echo osd-denied; "
                          "{ true < /dev/gizlet-osd; } 2>/dev/null && echo osd-read || echo osd-unreadable'; "
                          "stat -c '%U %a' /dev/uinput /dev/gizlet-osd; rm /dev/gizlet-osd",
                 b"uinput-denied", b"osd-denied", b"osd-unreadable", b"root 600", b"root 600")
    check_uinput_broker(console)
    # Both paths to the profile home must be read-only, even for an old writable file.
    send(console, b'for dir in /home /run/gizlet/profile/home; do\n'
                  b'  cat "$dir/shared.txt"\n'
                  b'  { echo nope > "$dir/from-a"; } 2>/dev/null || echo create-denied\n'
                  b'  { echo nope >> "$dir/shared.txt"; } 2>/dev/null || echo append-denied\n'
                  # /home has the system bind and an app bind stacked on the same path.
                  # Match the open directory's mount ID to its per-mount VFS flags.
                  b'  exec 7< "$dir"\n'
                  b'  mid=$(awk \'$1 == "mnt_id:" {print $2}\' /proc/$$/fdinfo/7)\n'
                  b'  opts=$(awk -v mid="$mid" \'$1 == mid {print $6}\' /proc/$$/mountinfo)\n'
                  b'  exec 7<&-\n'
                  b'  echo "mount $dir $mid $opts"\n'
                  b'  for flag in ro noexec nodev nosuid; do case ",$opts," in *,$flag,*) echo "$flag";; esac; done\n'
                  b'done\n'
                  b'echo private-a > "$HOME/note" && cat "$HOME/note"\n'
                  b'echo own-shared > "$GIZLET_SHARED_DIR/test" && cat "$GIZLET_SHARED_DIR/test"\n', "/tmp/home-perms.sh")
    flags = [b"from-root", b"create-denied", b"append-denied", b"ro", b"noexec", b"nodev", b"nosuid"]
    expect_lines(console, "echo from-root > /home/shared.txt && chown 1000:1000 /home/shared.txt && chmod 0660 /home/shared.txt; "
                          f"{a} '. /tmp/home-perms.sh'; "
                          f"{b} 'cat /run/gizlet/profile/apps/{USER_A}/.home/note 2>/dev/null || echo other-home-denied'; "
                          "rm /tmp/home-perms.sh; chmod 0640 /home/shared.txt; stat -c '%G %a' /home/shared.txt /home",
                 *flags, *flags, b"private-a", b"own-shared", b"other-home-denied", b"gizlet-home 640", b"gizlet-home 750")
    # A newly mounted volume is visible to an already running app. A pair of
    # FIFOs orders the guest mount after namespace setup without timing guesses.
    send(console, b'''set -eu
mkdir -m 755 /media/test-hotplug /tmp/test-card
printf 'card-visible\\n' > /tmp/test-card/marker
chmod 644 /tmp/test-card/marker
mkfifo -m 666 /tmp/test-card/ready /tmp/test-card/insert
exec 8<> /tmp/test-card/ready 9<> /tmp/test-card/insert
gizlet run "$1" 'test ! -e /media/test-hotplug/marker && echo ready > /tmp/test-card/ready && read -r event < /tmp/test-card/insert && cat /media/test-hotplug/marker' </dev/null > /tmp/card-result &
player=$!
read -r -t 30 ready <&8
test "$ready" = ready
mount --bind /tmp/test-card /media/test-hotplug
echo inserted >&9
wait "$player"
umount /media/test-hotplug
rmdir /media/test-hotplug
cat /tmp/card-result
rm /tmp/test-card/ready /tmp/test-card/insert /tmp/test-card/marker /tmp/card-result
rmdir /tmp/test-card
''', "/tmp/check-hotplug.sh")
    expect_lines(console, f"timeout 45 bash /tmp/check-hotplug.sh {USER_A} && rm /tmp/check-hotplug.sh", b"card-visible")
    # gizlet from an app: what it may do goes to root, as the app; another app opens as its own user; services and the rest are refused.
    send(console, b'gizlet list | grep -c test-user\n'
                  b'gizlet print printers; echo printers-$?\n'
                  b'/usr/bin/gizlet network site > /tmp/site\n'
                  b'gizlet target\n'
                  b'gizlet install /tmp/user-a.gzl 2>/tmp/refused; echo install-$?\n'
                  b'gizlet store install /tmp/user-a.gzl 2>>/tmp/refused; echo store-file-$?\n'
                  + f"gizlet run {SERVICE} 2>>/tmp/refused; echo run-service-$?\n".encode()
                  + f"gizlet run {USER_B} 'id -u' > /tmp/nested\n".encode(), "/tmp/broker.sh")
    expect_lines(console, f"{a} '. /tmp/broker.sh'; grep -c 'is not available to apps' /tmp/refused; grep -c 'is a file' /tmp/refused; "
                          "grep -c 'is a service' /tmp/refused; "
                          'test "$(cat /tmp/nested)" = "$ub" && echo nested-as-b; test "$(cat /tmp/site)" = "$(gizlet network site)" && echo same-site',
                 b"2", b"no printers; find one with `gizlet print discover`", b"printers-0",
                 b"aarch64-unknown-linux-gnu lite", b"install-77", b"store-file-77", b"run-service-77", b"1", b"1", b"1", b"nested-as-b", b"same-site")
    # Services run as their own users too, dropped to them by `gizlet service exec`, never by User=: the base's
    # passwd names no such user. One declaring nothing keeps no capabilities and gains no new privileges.
    status = ("pid=$(systemctl show -P MainPID {unit}); "
              "awk '/^(Uid|Gid|Groups|CapPrm|CapEff|CapBnd|CapAmb|NoNewPrivs):/ {{$1 = $1; print}}' /proc/$pid/status "
              "| sed \"s/\\b$(awk '/^Uid:/ {{print $2}}' /proc/$pid/status)\\b/uid/g\"; "
              "test \"$(awk '/^Uid:/ {{print $2}}' /proc/$pid/status)\" -ge 20000 && echo own-uid")
    expect_lines(console, status.format(unit=SERVICE_UNIT) + "; "
                          f"test \"$(stat -c %u /run/gizlet/profile/services/{SERVICE})\" = \"$(awk '/^Uid:/ {{print $2}}' /proc/$pid/status)\" "
                          "&& echo owns-its-state; "
                          f"systemctl cat {SERVICE_UNIT} | grep -cE '^(User|Group|DynamicUser|AmbientCapabilities)='; "
                          f"systemctl cat {SERVICE_UNIT} | grep '^CapabilityBoundingSet='",
                 b"Uid: uid uid uid uid", b"Gid: uid uid uid uid", b"Groups:", b"CapPrm: 0000000000000000",
                 b"CapEff: 0000000000000000", b"CapBnd: 0000000000000000", b"CapAmb: 0000000000000000",
                 b"NoNewPrivs: 1", b"own-uid", b"owns-its-state", b"0",
                 b"CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN")
    # One declaring CAP_NET_ADMIN has it, and nothing else, in every set but none of root's IDs: it makes a TUN device.
    expect_lines(console, "gizlet install /tmp/net.gzl >/dev/null; "
                          f"timeout 30 sh -c 'until test -f /run/gizlet/profile/services/{NET_SERVICE}/tun; do sleep 1; done'; "
                          f"cat /run/gizlet/profile/services/{NET_SERVICE}/tun; "
                          # Without a broker, a service's `gizlet network site` reads the site root published.
                          f"grep -c '^https://' /run/gizlet/profile/services/{NET_SERVICE}/site; "
                          f"tail -n 1 /run/gizlet/profile/services/{NET_SERVICE}/site; stat -c %a /run/gizlet/site; "
                          + status.format(unit=NET_UNIT) + "; "
                          f"systemctl cat {NET_UNIT} | grep '^CapabilityBoundingSet='; "
                          f"gizlet uninstall {NET_SERVICE} >/dev/null && echo net-removed",
                 b"tun-ok", b"1", b"site-0", b"644", b"Uid: uid uid uid uid", b"Gid: uid uid uid uid", b"Groups:",
                 b"CapPrm: 0000000000001000", b"CapEff: 0000000000001000", b"CapBnd: 0000000000001000",
                 b"CapAmb: 0000000000001000", b"NoNewPrivs: 0", b"own-uid",
                 b"CapabilityBoundingSet=CAP_NET_ADMIN CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN", b"net-removed")
    expect_lines(console, "gizlet install /tmp/admin.gzl 2>&1 | grep -c 'declares the capability \"CAP_SYS_ADMIN\"'; "
                          "test -e /data/device/packages/services/dev.gizlet.test-admin || echo admin-not-installed",
                 b"1", b"admin-not-installed")
    # An app's own root filesystem: mounted while it runs, and its to build on in a user namespace.
    expect_lines(console, f"gizlet run {ROOTFS_APP}; mountpoint -q /run/gizlet-rootfs/{ROOTFS_APP} || echo rootfs-unmounted",
                 f"rootfs /run/gizlet-rootfs/{ROOTFS_APP} from-rootfs as-app".encode(), b"rootfs-mounted",
                 b"inside-0 from-rootfs", b"ns-0 1", b"rootfs-unmounted")
    console.command(f"gizlet uninstall {ROOTFS_APP} >/dev/null; rm -f /tmp/refused /tmp/nested /tmp/site /tmp/whoami.sh /tmp/isolated.sh "
                    "/tmp/broker.sh /tmp/user-*.gzl /tmp/rootfs.gzl /tmp/net.gzl /tmp/admin.gzl")
    print("apps and services run as their own users: apps read the profile home and keep private settings, reach root through "
          "the broker for what apps may do, and mount their own root filesystem; services get only the "
          "capabilities they declare, and one declaring CAP_SYS_ADMIN is refused")


def make_layout_old(console):
    """Leaves the card as a rollback to an older Launcher, root copying files in, or a desktop app from before
    apps without root leave it: package folders 0700, one of them left aside by an install cut short, an installed
    app without a user, saves root's and nobody's
    (65534, as RetroArch, PPSSPP and Browser write them there), and the home root's."""
    mount_test_tools(console)
    send(console, shell_app(USER_C), "/tmp/user-c.gzl")
    console.command(f"gizlet install /tmp/user-c.gzl >/dev/null && rm /tmp/user-c.gzl && "
                    f"bun -e 'const f = \"/data/device/settings/uids.json\"; const t = await Bun.file(f).json(); "
                    f"delete t.ids[\"{USER_C}\"]; await Bun.write(f, JSON.stringify(t))' && "
                    f"mkdir -p /var/lib/gizlet/device/packages/apps/dev.gizlet.legacy-mode/bin && "
                    f"chmod 0700 /var/lib/gizlet/device/packages/apps/dev.gizlet.legacy-mode /var/lib/gizlet/device/packages/apps/dev.gizlet.legacy-mode/bin && "
                    # An installer cut short after moving the installed version aside on TF1.
                    f"mv /run/gizlet/tf1-rw/mnt/apps/{USER_C} /run/gizlet/tf1-rw/mnt/apps/.old-{USER_C} && "
                    f"mkdir -p /run/gizlet/profile/apps/{USER_C}/states && echo old-save > /run/gizlet/profile/apps/{USER_C}/old-save && "
                    f"echo nobody-save > /run/gizlet/profile/apps/{USER_C}/states/slot1 && "
                    f"chown -R root:root /run/gizlet/profile/apps/{USER_C} /run/gizlet/profile/apps/{USER_A} /home && "
                    # RetroArch, PPSSPP and Browser write their saves as nobody on the OS before.
                    f"chown -R 65534:65534 /run/gizlet/profile/apps/{USER_C}/states && "
                    f"chmod 0700 /run/gizlet/profile/apps/{USER_C}/states && chmod 0600 /run/gizlet/profile/apps/{USER_C}/states/slot1 && "
                    "chmod 0755 /home /data/device /data/profiles && echo root-file > /home/root-file && chmod 0644 /home/root-file && "
                    "mkdir -m 0700 /home/root-dir && "
                    f"mkdir -p /home/.config/{USER_C} && echo legacy-state > /home/.config/{USER_C}/settings && "
                    # The saves of an app uninstalled before, which the profile keeps: nobody's, never given a user.
                    f"mkdir -p /run/gizlet/profile/apps/{GONE}/deep && echo kept > /run/gizlet/profile/apps/{GONE}/deep/save && "
                    f"chown -R 65534:65534 /run/gizlet/profile/apps/{GONE} && ! grep -q '{GONE}' /data/device/settings/uids.json")


def check_layout_fixed(console):
    """After make_layout_old and a reboot: the boot gave the installed app a user and made every owner and mode
    as apps without root need them."""
    mount_test_tools(console)
    expect_lines(console, f"stat -c %a /var/lib/gizlet/device/packages/apps/dev.gizlet.legacy-mode /var/lib/gizlet/device/packages/apps/dev.gizlet.legacy-mode/bin "
                          "/data/device /data/device/packages /data/profiles; "
                          "rm -rf /var/lib/gizlet/device/packages/apps/dev.gizlet.legacy-mode; "
                          "stat -c '%u:%g %a' /home /home/root-dir /home/root-file; "
                          f"grep -c '\"{USER_C}\"' /data/device/settings/uids.json; "
                          f"gizlet run {USER_C} 'test \"$(stat -c %u \"$GIZLET_SAVE_DIR\")\" = \"$(id -u)\" && cat \"$GIZLET_SAVE_DIR/old-save\" "
                          "\"$GIZLET_SAVE_DIR/states/slot1\" && echo again >> \"$GIZLET_SAVE_DIR/states/slot1\" && "
                          f"cat \"$HOME/.config/{USER_C}/settings\" && echo updated > \"$HOME/.config/{USER_C}/settings\" && "
                          "find \"$GIZLET_SAVE_DIR\" ! -user \"$(id -u)\" | wc -l'; "
                          f"cat /home/.config/{USER_C}/settings; "
                          f"gizlet run {USER_A} 'cat /home/root-file && {{ echo again >> /home/root-file; }} 2>/dev/null && echo home-wrote || echo home-ro; touch \"$GIZLET_SAVE_DIR/again\" && echo saves-writable'",
                 b"755", b"755", b"711", b"711", b"700", b"1000:1000 750", b"1000:1000 750", b"1000:1000 640", b"1",
                 b"old-save", b"nobody-save", b"legacy-state", b"0", b"legacy-state", b"root-file", b"home-ro", b"saves-writable")
    # Saves an uninstalled app left got a user too, down to every file, for when it is installed again.
    status, users = guest_json(console, "cat /data/device/settings/uids.json", timeout=console.timeout)
    assert status == 0, "could not read the boot UID map"
    uid = users["ids"][GONE]
    assert isinstance(uid, int) and uid >= 20000, (GONE, uid)
    saved = f"/run/gizlet/profile/apps/{GONE}"
    owner = str(uid).encode()
    expect_lines(console, f"stat -c %u {saved}/deep/save {saved}/deep", owner, owner)
    console.command(f"rm -r {saved}")
    console.command(f"gizlet uninstall {USER_C} >/dev/null && gizlet uninstall {USER_A} >/dev/null && gizlet uninstall {USER_B} >/dev/null")
    print("a card laid out before apps ran without root is fixed at boot: package folders, a user for an app "
          "installed without one, root's and nobody's saves down to every file, and the home")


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


def check_printing(private, kernel, root, work):
    """Prints over QEMU's user network to two printers this test runs: an IPP
    Everywhere printer that reads only PWG raster and an AirPrint printer that
    reads only Apple raster. Adds both by address, prints the test page and,
    from the installed Print Worksheet app, its worksheet. Then the printer runs
    out of paper and gets it back, a job is canceled while the printer prints
    it, and a job waits for a printer that is off, through a restart, until it is back."""
    import ipp_printer  # Only the print suite declares it and the worksheet.

    everywhere = ipp_printer.Printer(free_port(), "Everywhere", "image/pwg-raster").start()
    airprint = ipp_printer.Printer(free_port(), "AirPrint", "image/urf").start()
    example = Path(__file__).resolve().parents[4] / "examples" / "print-worksheet"
    manifest = json.loads((example / "manifest.json").read_text())
    worksheet = gzl({"manifest.json": ((example / "manifest.json").read_bytes(), 0o644),
                     manifest["entry"]: ((example / "worksheet.js").read_bytes(), 0o755)})
    bun_runtime = test_bun_runtime_gzl(work)
    a4 = [(2480, 3508, 24, 300)]
    with boot(private, kernel, root, ssh_port=free_port()) as console:
        console.expect(PROMPT)
        expect_lines(console, "test ! -e /usr/bin/bun && echo no-rootfs-bun", b"no-rootfs-bun")
        mount_test_tools(console)
        console.command("ip addr add 10.0.2.15/24 dev eth0 && ip link set eth0 up")
        console.enter("test -f /data/device/runtime/1/lib/libpdfium.so && echo pdfium-ok")
        console.expect(b"\r\npdfium-ok\r\n")
        console.expect(PROMPT)
        console.enter(f"gizlet print add ipp://10.0.2.2:{everywhere.port}/ipp/print")
        console.expect(f"\r\nadded Everywhere at ipp://10.0.2.2:{everywhere.port}/ipp/print\r\n".encode())
        console.expect(PROMPT)
        console.enter(f"gizlet print add ipp://10.0.2.2:{airprint.port}/ipp/print --name AirPrint")
        console.expect(b"\r\nadded AirPrint at ")
        console.expect(PROMPT)
        # The first printer added is the profile's default.
        console.enter("gizlet print default; gizlet print printers")
        console.expect(b"\r\nEverywhere\r\n")
        console.expect(b"Everywhere\tready\t")
        console.expect(PROMPT)
        # The test page, drawn by PDFium as PWG raster.
        status, report = guest_json(console, "gizlet print test-page --wait --json")
        assert status == 0 and report["state"] == "completed", report
        assert ipp_printer.raster_pages(everywhere.jobs[1]["document"]) == a4
        assert everywhere.jobs[1]["attributes"]["media"] == ["iso_a4_210x297mm"]
        print(f"test page: sent after {report['sent_after']:.1f} s, printed after {report['done_after']:.1f} s, "
              f"worker peak {report['worker_peak_kib']} KiB")
        # An app prints the worksheet with pictures through the same interface, using Schema 3 runner `gizlet/runtime-bunjs`.
        send(console, bun_runtime, "/tmp/runtime-bunjs.gzl")
        console.command("gizlet install /tmp/runtime-bunjs.gzl && "
                        "printf '{\"repo\":\"github.com/gizlet/runtime-bunjs\"}\\n' > "
                        "/data/device/packages/runtimes/io.gizlet.runtime-bunjs/origin.json")
        send(console, worksheet, "/tmp/worksheet.gzl")
        console.command("gizlet install /tmp/worksheet.gzl")
        console.enter("gizlet run io.gizlet.print-worksheet --printer AirPrint; echo status-$?")
        # It exits with status 0 once its job has printed.
        console.expect(b"\r\nstatus-0\r\n", 600)
        console.expect(PROMPT)
        assert ipp_printer.raster_pages(airprint.jobs[1]["document"]) == a4
        assert airprint.jobs[1]["attributes"]["job-name"] == ["My First Words worksheet"]
        _, report = guest_json(console, "gizlet print status 2 --json")
        assert report["app"] == "io.gizlet.print-worksheet", report
        print(f"worksheet: sent after {report['sent_after']:.1f} s, printed after {report['done_after']:.1f} s, "
              f"worker peak {report['worker_peak_kib']} KiB")
        # Out of paper: the job waits and says why, and prints once there is paper.
        everywhere.reasons = ["media-empty-error"]
        status, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        job_until(console, job, lambda r: r["status"] == "out-of-paper", "reported the empty tray")
        console.enter("gizlet print printers")
        console.expect(b"Everywhere\tout-of-paper\t")
        console.expect(PROMPT)
        everywhere.reasons = []
        job_until(console, job, lambda r: r["state"] == "completed", "printed after the paper came back")
        # Canceled while the printer prints it: the printer cancels it too.
        everywhere.print_seconds = 300
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["printer_job"] is not None, "reached the printer")
        console.enter(f"gizlet print cancel {job}")
        console.expect(f"\r\ncanceled print job {job}\r\n".encode())
        console.expect(PROMPT)
        assert everywhere.canceled == [report["printer_job"]], everywhere.canceled
        # The answer to Print-Job is lost after the printer took the whole job: the
        # printer is asked for its jobs, and prints it once.
        everywhere.print_seconds = 1
        everywhere.drop_answers = 1
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        job_until(console, job, lambda r: r["state"] == "completed", "printed after its answer was lost")
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        # The same with a printer that keeps no job history: the job may have
        # printed, so it is not sent again but ends asking to check the printer.
        everywhere.drop_answers = 1
        everywhere.history = False
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["state"] == "aborted", "ended unresolved")
        assert "check it" in report["message"], report
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        everywhere.history = True
        # The printer forgets the job whose answer was lost but lists others:
        # not finding it is no proof it did not print, so it is not sent again.
        everywhere.drop_answers = 1
        everywhere.forget_dropped = True
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["state"] == "aborted", "ended unresolved")
        assert "check it" in report["message"], report
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        everywhere.forget_dropped = False
        # Canceled while the printer has the whole job but has not answered yet:
        # the worker finds the job on the printer and cancels it there.
        everywhere.print_seconds = 300
        everywhere.answer_delay = 15
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        received = len(everywhere.jobs)
        job_until(console, job, lambda r: r["uncertain"] and len(everywhere.jobs) > received, "reached the printer")
        remote = max(everywhere.jobs)
        console.enter(f"gizlet print cancel {job}")
        console.expect(f"\r\ncanceled print job {job}\r\n".encode(), 60)
        console.expect(PROMPT)
        assert remote in everywhere.canceled, everywhere.canceled
        # The worker stops after the printer took a job but before it answered:
        # the next worker finds the job there and does not send it again.
        everywhere.print_seconds = 1
        _, report = guest_json(console, "gizlet print test-page --json")
        job = report["id"]
        received = len(everywhere.jobs)
        job_until(console, job, lambda r: r["uncertain"] and len(everywhere.jobs) > received, "reached the printer")
        console.command("pkill -9 -f 'cli print worker'")
        everywhere.answer_delay = 0
        guest_json(console, "gizlet print test-page --wait --json")
        job_until(console, job, lambda r: r["state"] == "completed", "printed after its worker stopped")
        copies = [j for j in everywhere.jobs.values() if j["user"].startswith(f"gizlet-{job}-")]
        assert len(copies) == 1, copies
        # An IPP/1.1 printer is added and printed to in IPP/1.1.
        old = ipp_printer.Printer(free_port(), "Old", "image/urf", ipp1=True).start()
        console.enter(f"gizlet print add ipp://10.0.2.2:{old.port}/ipp/print")
        console.expect(b"\r\nadded Old at ")
        console.expect(PROMPT)
        status, report = guest_json(console, "gizlet print test-page Old --wait --json")
        assert status == 0 and report["state"] == "completed", report
        assert old.versions == {(1, 1)} and ipp_printer.raster_pages(old.jobs[1]["document"]) == a4, old.versions
        old.stop()
        # A printer that is off: the job waits as offline, through a restart,
        # and prints once the printer is back.
        airprint.stop()
        _, report = guest_json(console, "gizlet print test-page AirPrint --json")
        job = report["id"]
        report = job_until(console, job, lambda r: r["status"] == "offline", "reported the printer offline")
        assert report["state"] == "pending", report
        console.stop()
    with boot(private, kernel, root, ssh_port=free_port()) as console:
        console.expect(PROMPT)
        console.command("ip addr add 10.0.2.15/24 dev eth0 && ip link set eth0 up")
        # Without a clock of its own the device starts each boot from the same
        # time, so a retry set late in the last boot lies ahead. Set it back
        # further: the job is tried at once, not when the clock gets there.
        console.command("date -s @$(($(date +%s) - 600)) >/dev/null")
        airprint.start()
        job_until(console, job, lambda r: r["state"] == "completed", "printed once the printer was back after a restart")
        console.enter("gizlet print jobs --all")
        console.expect(f"\r\n{job}\tAirPrint\tcompleted\tGizlet OS test page\r\n".encode())
        console.expect(PROMPT)
        # The printer received it once.
        assert len(airprint.jobs) == 2, airprint.jobs.keys()
        console.stop()
    everywhere.stop()
    airprint.stop()
    print("prints to IPP Everywhere and AirPrint raster printers, reports and recovers from faults, cancels and retries")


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


def install_launcher_updates(console, pack_release):
    # Each step signs or verifies a bundle of about 10 MB under QEMU: on a slow runner that takes
    # longer than the usual two minutes.
    usual, console.timeout = console.timeout, 300
    try:
        install_launcher_updates_steps(console, pack_release)
    finally:
        console.timeout = usual


def install_launcher_updates_steps(console, pack_release):
    console.command("set +H; mkdir -p /data/device/launcher-releases /tmp/updates && cd /tmp/updates")
    send(console, pack_release.read_bytes(), "/tmp/updates/pack.sh")
    console.command("cp /usr/lib/gizlet/launcher/start start.sh && ssh-keygen -qt ed25519 -N '' -f test-key")
    console.command("(printf 'launcher '; cat test-key.pub) > /data/device/settings/allowed_signers")
    # Each release's CLI says which release `gizlet` runs. A release's start.sh hands the screen to its
    # CLI's `session` (launcher/src/handoff.rs), which this stand-in leaves to the image's own CLI.
    console.command('pack() { printf "#!/bin/sh\\n[ \\"\\$1\\" != session ] || exec /usr/lib/gizlet/launcher/bin/cli \\"\\$@\\"\\n'
                    'echo cli-%s\\n" "$1" > cli; '
                    'sh pack.sh "$1" test-key /usr/lib/gizlet/launcher/bin/gizlet-launcher cli "$1.gizlet"; }')
    for version in ("1.0.0", "1.1.0", "1.2.0"):
        console.enter(f"pack {version} && gizlet update {version}.gizlet")
        console.expect(f"Installed Launcher release {version}".encode())
        console.expect(PROMPT)
    console.enter("pack 1.10.0 && openssl req -x509 -newkey ed25519 -nodes -days 1 -subj /CN=localhost "
                  "-addext subjectAltName=DNS:localhost -keyout tls.key -out tls.crt && echo tls-ready")
    console.expect(b"\r\ntls-ready\r\n")
    console.expect(PROMPT)
    console.command("openssl s_server -quiet -WWW -accept 8443 -cert tls.crt -key tls.key </dev/null >/tmp/tls.log 2>&1 &")
    console.enter("CURL_CA_BUNDLE=/tmp/updates/tls.crt gizlet update https://localhost:8443/1.10.0.gizlet")
    console.expect(b"Installed Launcher release 1.10.0")
    console.expect(PROMPT)
    console.enter("pack 2.0.0 && printf x >> 2.0.0.gizlet; gizlet update 2.0.0.gizlet; echo status-$?")
    console.expect(b"signature verification failed")
    console.expect(b"\r\nstatus-1\r\n")
    console.expect(PROMPT)
    # Manual bundles roll by SemVer regardless of system-channel: the three newest complete
    # releases stay installed without pruning dev releases on stable.
    console.enter("pack 1.11.0-dev.2 && gizlet update 1.11.0-dev.2.gizlet && LC_ALL=C ls -1 /data/device/launcher-releases")
    console.expect(b"Installed Launcher release 1.11.0-dev.2")
    console.expect(b"\r\n1.10.0\r\n1.11.0-dev.2\r\n1.2.0\r\n")
    console.expect(PROMPT)
    console.command("printf 'stable\\n' > /data/device/settings/system-channel")
    console.command("mkdir -p /data/device/launcher-releases/9.0.0 /data/device/launcher-releases/.install.interrupted")
    console.enter("gizlet target && LC_ALL=C ls -1 /data/device/launcher-releases")
    console.expect(b"\r\naarch64-unknown-linux-gnu lite\r\n1.10.0\r\n1.11.0-dev.2\r\n1.2.0\r\n9.0.0\r\n")
    console.expect(PROMPT)


def check_ai_gateway(console):
    """The AI gateway runs from boot and answers apps on loopback: off until turned on, then asking for the
    handheld's Gizlet sign-in, and never for a page addressed to another host."""
    ask = "curl -qsS --max-time 30 {host}http://127.0.0.1:8766/v1/models | grep -o '\"code\":\"[a-z_]*\"'"
    expect_lines(console, "timeout 60 sh -c 'until systemctl is-active -q gizlet-ai.service; do sleep 1; done'; "
                          "systemctl is-active gizlet-ai.service; " + ask.format(host=""),
                 b"active", b'"code":"ai_disabled"')
    expect_lines(console, "gizlet ai enable && " + ask.format(host="") + "; " + ask.format(host="-H 'Host: evil.example' "),
                 b"apps may use AI: on", b'"code":"account_required"', b'"code":"forbidden_host"')
    expect_lines(console, "gizlet ai disable && cat /data/device/settings/ai.json && echo", b"apps may use AI: off", b'{"enabled":false}')
    print("the AI gateway runs from boot on 127.0.0.1:8766, follows the device's switch and refuses other hosts")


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


def build_os_ota_fixture_image(image, kernel_name, work):
    """Builds a read-only SquashFS disk image holding OS-base OTA artifacts for QEMU tests:
    Image, boot.scr, dtbs.tar, and three distinct rootfs.sqfs builds (slot b, slot a, failing trial)."""
    parts, _ = card.partitions(image)
    boot_ref = f"{image}@@{parts['boot'][1]}"
    assets = work / "os-ota-assets-tree"
    shutil.rmtree(assets, ignore_errors=True)
    assets.mkdir(parents=True)

    subprocess.run(["mcopy", "-i", boot_ref, "::" + kernel_name, assets / "Image"], check=True)
    subprocess.run(["mcopy", "-i", boot_ref, "::boot.scr", assets / "boot.scr"], check=True)
    dtbs_stage = work / "os-ota-dtbs-stage"
    shutil.rmtree(dtbs_stage, ignore_errors=True)
    (dtbs_stage / "dtbs").mkdir(parents=True)
    subprocess.run(["mcopy", "-i", boot_ref, "::features", dtbs_stage / "features"], check=True)
    subprocess.run(["mcopy", "-i", boot_ref, "::dtbs/boards.json", dtbs_stage / "dtbs/boards.json"], check=True)
    dtb_entries = subprocess.run(
        ["mdir", "-b", "-i", boot_ref, "::dtbs"],
        check=True, capture_output=True, text=True,
    ).stdout.splitlines()
    for entry in dtb_entries:
        name = Path(entry.strip().removeprefix("::/").removeprefix("::")).name
        if name.endswith(".dtb"):
            subprocess.run(["mcopy", "-i", boot_ref, f"::dtbs/{name}", dtbs_stage / "dtbs" / name], check=True)
    with tarfile.open(assets / "dtbs.tar", "w", format=tarfile.USTAR_FORMAT) as tf:
        for rel in sorted(p.relative_to(dtbs_stage) for p in dtbs_stage.rglob("*") if p.is_file()):
            info = tarfile.TarInfo(rel.as_posix())
            data = (dtbs_stage / rel).read_bytes()
            info.size = len(data)
            info.mode = 0o644
            info.uid = 0
            info.gid = 0
            info.mtime = 1704067200
            tf.addfile(info, io.BytesIO(data))
    shutil.rmtree(dtbs_stage)

    # Extract factory rootfs.sqfs (trimmed to exact SquashFS bytes_used) and build 3 variants.
    _, root_off, root_sz = parts["root"]
    orig_sqfs = work / "factory-rootfs.sqfs"
    with open(image, "rb") as src:
        src.seek(root_off)
        header = src.read(96)
        assert header[:4] == b"hsqs", "expected SquashFS root partition"
        bytes_used = struct.unpack_from("<Q", header, 40)[0]
        assert 0 < bytes_used <= root_sz
        src.seek(root_off)
        with open(orig_sqfs, "wb") as dst:
            remaining = bytes_used
            while remaining > 0:
                chunk = src.read(min(1 << 22, remaining))
                if not chunk:
                    break
                dst.write(chunk)
                remaining -= len(chunk)

    tree = work / "os-ota-rootfs-tree"
    shutil.rmtree(tree, ignore_errors=True)
    subprocess.run(["unsquashfs", "-no-progress", "-d", tree, orig_sqfs], check=True, stdout=subprocess.DEVNULL)
    orig_sqfs.unlink()
    for out_name, base_id, marker in (
        ("rootfs-b.sqfs", "b1-22222222", "slot-b-v2.1.0"),
        ("rootfs-a.sqfs", "b1-33333333", "slot-a-v2.2.0"),
        ("rootfs-fail.sqfs", "b1-44444444", "slot-b-v2.3.0-fail"),
    ):
        (tree / "usr/lib/gizlet/os-base-id").write_text(base_id + "\n")
        (tree / "usr/lib/gizlet/os-ota-marker").write_text(marker + "\n")
        subprocess.run(
            ["mksquashfs", tree, assets / out_name, "-noappend", "-comp", "zstd",
             "-Xcompression-level", "1", "-no-progress", "-quiet"],
            check=True,
        )
    shutil.rmtree(tree)

    bundle_img = work / "os-ota-assets.sqfs"
    subprocess.run(
        ["mksquashfs", assets, bundle_img, "-noappend", "-all-root", "-noI", "-noD", "-noF", "-noX", "-no-progress", "-quiet"],
        check=True,
    )
    shutil.rmtree(assets)
    return bundle_img


def p1_root_files(disk, boot_offset):
    out = subprocess.run(
        ["mdir", "-b", "-i", f"{disk}@@{boot_offset}", "::"],
        check=True, capture_output=True, text=True,
    ).stdout
    return {Path(line.strip().removeprefix("::/").removeprefix("::")).name.lower() for line in out.splitlines() if line.strip()}


def p1_att_bytes(disk, boot_offset):
    """Returns raw bytes of ::ota_att.flg on p1, or None if absent."""
    res = subprocess.run(["mtype", "-i", f"{disk}@@{boot_offset}", "::ota_att.flg"], capture_output=True)
    return res.stdout if res.returncode == 0 else None


def sim_uboot_boot_ab(disk, boot_offset, work, tag):
    """Mirrors boot.cmd.in A/B selection on p1 (overwriting pre-allocated 1-byte
    ota_att.flg in place before entering a trial) and extracts the chosen kernel Image for QEMU."""
    files = p1_root_files(disk, boot_offset)
    boot_ref = f"{disk}@@{boot_offset}"
    slot = "b" if "ota_curb.flg" in files else ("a" if "ota_cura.flg" in files else "factory")
    trial = 0
    att_bytes = p1_att_bytes(disk, boot_offset)
    if "ota_tryb.flg" in files:
        if att_bytes == b"0":
            att = work / "ota_att.flg"
            att.write_text("slot=b\n")
            subprocess.run(["mcopy", "-o", "-i", boot_ref, att, "::ota_att.flg"], check=True)
            slot = "b"
            trial = 1
    elif "ota_trya.flg" in files:
        if att_bytes == b"0":
            att = work / "ota_att.flg"
            att.write_text("slot=a\n")
            subprocess.run(["mcopy", "-o", "-i", boot_ref, att, "::ota_att.flg"], check=True)
            slot = "a"
            trial = 1

    img_path = "::slot_b/Image" if slot == "b" else "::Image"
    boot_kernel = work / f"boot-kernel-{tag}"
    subprocess.run(["mcopy", "-o", "-i", boot_ref, img_path, boot_kernel], check=True)
    cmdline = f"gizlet.os_slot={slot} gizlet.os_trial={trial}"
    if "gizlet-migrate-v2.req" in files:
        cmdline += " gizlet.os_mig=1"
    return boot_kernel, slot, trial, cmdline


def check_p1_fat_clean(disk, boot_offset, boot_size, work):
    """Extracts the FAT16 boot partition slice and verifies fsck.fat -n reports zero errors."""
    vfat = work / "check-boot.vfat"
    with open(disk, "rb") as src:
        src.seek(boot_offset)
        vfat.write_bytes(src.read(boot_size))
    subprocess.run(["fsck.fat", "-n", vfat], check=True)
    vfat.unlink()


def check_p3_ext4_clean(disk):
    """Asserts partition 3 ext4 superblock has EXT2_VALID_FS (cleanly unmounted) and no EXT2_ERROR_FS."""
    parts, _ = card.partitions(disk)
    _, p3_off, _ = parts["data"]
    with open(disk, "rb") as f:
        f.seek(p3_off + 1024)
        sb = f.read(128)
    magic, state = struct.unpack_from("<HH", sb, 56)
    assert magic == 0xEF53, f"unexpected ext4 magic {magic:#x}"
    assert (state & 3) == 1, f"p3 ext4 was not cleanly unmounted (s_state={state:#x})"


def start_os_ota_server(console, pack_release, latest_tag):
    """Mounts the read-only OS-base fixture disk on /dev/vdb and serves signed OS-base releases
    v2.1.0 (slot b), v2.1.1 (Launcher-only same os-base-id), v2.2.0 (slot a), and v2.3.0 (failing)."""
    mount_test_tools(console)
    console.command(
        "if ! mountpoint -q /tmp/os-ota-assets; then "
        "dev=''; for d in /sys/block/vd*; do "
        "[ \"$(cat \"$d/serial\" 2>/dev/null)\" = os-ota-assets ] && dev=/dev/${d##*/} && break; "
        "done; test -b \"$dev\" && mkdir -p /tmp/os-ota-assets && mount -t squashfs -o ro \"$dev\" /tmp/os-ota-assets; fi"
    )
    srv = "/tmp/os-ota-srv"
    console.command(f"rm -rf {srv} && mkdir -p {srv}/bin && cd {srv} && ssh-keygen -qt ed25519 -N '' -f test-key")
    send(console, pack_release.read_bytes(), f"{srv}/pack.sh")
    setup_script = """#!/bin/sh
set -eu
srv=/tmp/os-ota-srv
assets=/tmp/os-ota-assets
base=/usr/lib/gizlet/launcher
cd "$srv"
printf 'launcher namespaces="gizlet-launcher" %s\\n' "$(cat test-key.pub)" > allowed_signers
mountpoint -q "$base/allowed_signers" 2>/dev/null && umount "$base/allowed_signers" || :
mount --bind "$srv/allowed_signers" "$base/allowed_signers"
printf '%s\\n' 'cn: mirror.test' > /data/device/settings/mirrors.txt
printf '%s\\n' '{"region":"cn"}' > /data/device/settings/site.json
cat > "$srv/bin/curl" <<'CURL'
#!/bin/sh
for arg do
    case "$arg" in
        https://223.5.5.5/resolve*|https://1.1.1.1/dns-query*)
            printf '%s\\n' '{"Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\\"cn: mirror.test\\""}]}'
            exit
            ;;
    esac
done
exec /usr/bin/curl -q --connect-to mirror.test:443:127.0.0.1:8444 --noproxy '*' "$@"
CURL
chmod 755 "$srv/bin/curl"
openssl req -x509 -newkey ed25519 -nodes -days 1 -subj /CN=mirror.test \
    -addext subjectAltName=DNS:mirror.test -keyout tls.key -out tls.crt 2>/dev/null

img_sha=$(sha256sum "$assets/Image" | cut -d' ' -f1)
img_sz=$(stat -c %s "$assets/Image")
scr_sha=$(sha256sum "$assets/boot.scr" | cut -d' ' -f1)
scr_sz=$(stat -c %s "$assets/boot.scr")
dtb_sha=$(sha256sum "$assets/dtbs.tar" | cut -d' ' -f1)
dtb_sz=$(stat -c %s "$assets/dtbs.tar")
rt_src=/data/device/runtime/1.sqfs
rt_sha=$(sha256sum "$rt_src" | cut -d' ' -f1)
rt_sz=$(stat -c %s "$rt_src")

pack_ver() {
    ver=$1 base_id=$2 rootfs_file=$3 fail=$4
    dir="$srv/assets/releases/v$ver"
    mkdir -p "$dir/runtime" "$dir/launcher" "$dir/soc/rockchip/rk3326/ota"
    ln -sf "$rt_src" "$dir/runtime/gizlet-runtime-1.sqfs"
    ln -sf "$assets/Image" "$dir/soc/rockchip/rk3326/ota/Image"
    ln -sf "$assets/boot.scr" "$dir/soc/rockchip/rk3326/ota/boot.scr"
    ln -sf "$assets/dtbs.tar" "$dir/soc/rockchip/rk3326/ota/dtbs.tar"
    ln -sf "$assets/$rootfs_file" "$dir/soc/rockchip/rk3326/ota/rootfs.sqfs"
    if [ "$fail" = yes ]; then
        printf '#!/bin/sh\\n[ $# -eq 0 ] || exec sleep infinity\\necho ota-launch-failed\\nexit 1\\n' > start.sh
    else
        cat > start.sh <<'START'
#!/bin/sh
[ $# -eq 0 ] || exec sleep infinity
if [ -L /run/gizlet-ota-trial ]; then
    /usr/lib/gizlet/gizlet-ota-boot confirm || exit
fi
echo ota-confirmed
START
    fi
    bundle="$dir/launcher/gizlet-launcher-$ver.gizlet"
    sh pack.sh "$ver" test-key "$base/bin/gizlet-launcher" "$base/bin/cli" "$bundle"
    b_sha=$(sha256sum "$bundle" | cut -d' ' -f1)
    b_sz=$(stat -c %s "$bundle")
    r_sha=$(sha256sum "$assets/$rootfs_file" | cut -d' ' -f1)
    r_sz=$(stat -c %s "$assets/$rootfs_file")
    cat > "$dir/manifest.json" <<MANIFEST
{"schema_version":1,"tag":"v$ver","ota":{"protocol":3,"arch":"aarch64","runtime_abi":1,
"runtime":{"path":"runtime/gizlet-runtime-1.sqfs","bytes":$rt_sz,"sha256":"$rt_sha"},
"launcher":{"path":"launcher/gizlet-launcher-$ver.gizlet","bytes":$b_sz,"sha256":"$b_sha"},
"os_base":{"format":1,"socs":{"rockchip/rk3326":{
  "os_base_id":"$base_id",
  "kernel":{"path":"soc/rockchip/rk3326/ota/Image","bytes":$img_sz,"sha256":"$img_sha"},
  "boot_script":{"path":"soc/rockchip/rk3326/ota/boot.scr","bytes":$scr_sz,"sha256":"$scr_sha"},
  "dtbs":{"path":"soc/rockchip/rk3326/ota/dtbs.tar","bytes":$dtb_sz,"sha256":"$dtb_sha"},
  "rootfs":{"path":"soc/rockchip/rk3326/ota/rootfs.sqfs","bytes":$r_sz,"sha256":"$r_sha"},
  "models":["linux,dummy-virt"]
}}}}}
MANIFEST
    ssh-keygen -Y sign -f test-key -n gizlet-launcher "$dir/manifest.json"
}

pack_ver 2.1.0 b1-22222222 rootfs-b.sqfs no
pack_ver 2.1.1 b1-22222222 rootfs-b.sqfs no
pack_ver 2.2.0 b1-33333333 rootfs-a.sqfs no
pack_ver 2.3.0 b1-44444444 rootfs-fail.sqfs yes

cat > serve.js <<'JS'
const server = Bun.serve({
  port: 8444,
  hostname: "127.0.0.1",
  idleTimeout: 0,
  tls: { key: Bun.file("tls.key"), cert: Bun.file("tls.crt") },
  async fetch(request) {
    const path = new URL(request.url).pathname;
    if (path === "/api/v1/os/releases/latest") {
      const tag = (await Bun.file("latest").text()).trim();
      const manifest_url = `https://gizlet.io/assets/releases/${tag}/manifest.json`;
      return Response.json({ tag, manifest_url, signature_url: `${manifest_url}.sig` });
    }
    const file = Bun.file(`.${path}`);
    if (!await file.exists()) return new Response(null, { status: 404 });
    return new Response(file.stream(), { headers: { "content-length": String(file.size) } });
  },
});
console.log(server.url.href);
JS
"""
    send(console, setup_script.encode(), f"{srv}/setup.sh")
    console.enter(f"sh {srv}/setup.sh && echo os-ota-srv-ready")
    console.expect(b"\r\nos-ota-srv-ready\r\n", timeout=OTA_INSTALL_SECONDS)
    console.expect(PROMPT)
    console.command(f"cd {srv} && echo {latest_tag} > latest && (bun serve.js </dev/null >/tmp/os-ota-srv.log 2>&1 &)")
    console.command("export CURL_CA_BUNDLE=$PWD/tls.crt PATH=$PWD/bin:$PATH")
    console.enter("timeout 300 sh -c 'until curl -qfsS --max-time 5 -o /dev/null "
                  "https://mirror.test/api/v1/os/releases/latest; do sleep 1; done' "
                  "&& echo os-ota-https-ready || cat /tmp/os-ota-srv.log")
    out = console.expect(PROMPT, timeout=330)
    assert b"\r\nos-ota-https-ready\r\n" in out, out.decode(errors="replace")


def os_base_ota_scenarios(image, kernel_name, flash, flash_card, pack_release, work):
    """End-to-end A/B whole-system OTA including legacy 3-partition -> 4-partition migration:
    1. Legacy 3-partition card: factory (p2) -> slot b (p3) full OS-base + Launcher OTA
    2. Launcher-only release skips OS-base + schedule 3->4 migration while on A/B slot b
    3. Pending gizlet-migrate-v2.req boots slot b via ramroot (gizlet.os_mig=1), shrinks p3,
       creates p4 GIZLETDATA exFAT, finishes Stage 5, and stages slot a on the 4-partition card
    4. slot b -> slot a second full OS-base OTA round-trip + inactive slot pruning
    5. Failing OS-base trial -> automatic reboot & U-Boot rollback back to slot a + failed tag
    6. PC flash.sh --update cleanly resets card back to factory (p2) while keeping p3+p4."""
    assets_img = build_os_ota_fixture_image(image, kernel_name, work)
    ab_card = work / "os-ota-ab.img"
    # Start from a realistic 4 GiB legacy 3-partition card (p3 fills disk) updated with storage-v2
    # p1+p2, so we exercise BOTH legacy 3-part A/B OTA and offline 3->4 migration while on slot b.
    legacy_img = work / "os-ota-legacy-src.img"
    shutil.copyfile(image, legacy_img)
    legacy_feat = work / "os-ota-legacy-features"
    legacy_feat.write_text("card-inbox\ncard-install\n")
    src_boot_off = card.partitions(image)[0]["boot"][1]
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_img}@@{src_boot_off}", legacy_feat, "::features"], check=True)
    subprocess.run(["bash", flash_card, flash, legacy_img, ab_card, str(4 << 30)], check=True)
    legacy_img.unlink()
    subprocess.run(["bash", flash_card, "--update", flash, image, ab_card], check=True)
    parts, signature = card.partitions(ab_card)
    assert "tf1" not in parts, f"expected legacy 3-part starting card, got {parts}"
    _, boot_off, boot_sz = parts["boot"]
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    factory_kernel = work / "os-ab-factory-kernel"
    subprocess.run(["mcopy", "-i", f"{ab_card}@@{boot_off}", "::" + kernel_name, factory_kernel], check=True)
    factory_image_sha = hashlib.sha256(factory_kernel.read_bytes()).hexdigest()

    # Boot 1: factory (p2) on 3-partition legacy card -> stage v2.1.0 into slot b.
    assets_drive = (assets_img, "os-ota-assets")
    with boot(ab_card, factory_kernel, root, other=assets_drive, extra_cmdline="gizlet.os_slot=factory gizlet.os_trial=0") as console:
        console.expect(PROMPT, timeout=CARD_EXPANSION_TIMEOUT_SECONDS)
        expect_lines(
            console,
            "cat /run/gizlet-os-slot; test ! -e /run/gizlet-tf1.ready && echo legacy-3part; "
            "echo persistent-ab-user > /home/check && cat /home/check",
            b"factory", b"legacy-3part", b"persistent-ab-user",
        )
        start_os_ota_server(console, pack_release, "v2.1.0")
        console.enter("gizlet system ota check")
        chk = console.expect(PROMPT)
        assert b"Available: v2.1.0 (" in chk and b"System: true" in chk, chk.decode(errors="replace")
        console.enter("gizlet system ota install v2.1.0 || cat /tmp/os-ota-srv.log")
        out = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.1.0\r\n" in out, out.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    # Verify p1 bank A Image is untouched, ota_tryb.flg is set, and FAT16 is clean.
    check_p1_fat_clean(ab_card, boot_off, boot_sz, work)
    check_a = work / "check-bank-a"
    subprocess.run(["mcopy", "-o", "-i", f"{ab_card}@@{boot_off}", "::Image", check_a], check=True)
    assert hashlib.sha256(check_a.read_bytes()).hexdigest() == factory_image_sha, "staging slot b modified bank A Image"
    files_after_stage_b = p1_root_files(ab_card, boot_off)
    assert "ota_tryb.flg" in files_after_stage_b and p1_att_bytes(ab_card, boot_off) == b"0", files_after_stage_b

    # Boot 2: simulated U-Boot writes ota_att.flg and boots slot_b/Image with gizlet.os_slot=b gizlet.os_trial=1.
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot2")
    assert (slot, trial) == ("b", 1), (slot, trial)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "test ! -e /run/gizlet-os-trial && echo trial-cleared; "
            "bdev=$(/usr/lib/gizlet/gizlet-boot-device) && test -b \"$bdev\" && test \"$bdev\" = \"$(cat /run/gizlet-boot-disk)1\" && echo boot-dev-ok; "
            "mountpoint -q /run/gizlet-os-backing && ! mountpoint -q /run/gizlet-os-ramroot && echo backing-ok; "
            "cat /home/check",
            b"slot-b-v2.1.0", b"b", b"trial-cleared", b"boot-dev-ok", b"backing-ok", b"persistent-ab-user",
        )
        console.enter("gizlet system ota status")
        st = console.expect(PROMPT)
        assert b"Launcher: v2.1.0" in st and b"OS base: b1-22222222 (slot: b)" in st, st.decode(errors="replace")
        # Launcher-only release (v2.1.1 with same os_base_id) must NOT trigger System download!
        start_os_ota_server(console, pack_release, "v2.1.1")
        console.enter("gizlet system ota check")
        chk_minor = console.expect(PROMPT)
        assert b"Available: v2.1.1 (Runtime: false, Launcher: true," in chk_minor and b"System: true" not in chk_minor, chk_minor.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    # Verify clean ext4 unmount on p3 (despite loop0 backing /) and p1 flags!
    check_p3_ext4_clean(ab_card)
    check_p1_fat_clean(ab_card, boot_off, boot_sz, work)

    # Boot 2b: Schedule 3->4 storage-v2 migration while running A/B slot b -> U-Boot appends
    # gizlet.os_mig=1, initramfs copies slot_b/rootfs.sqfs into ramroot and unmounts p3 so
    # gizlet-mount-data runs offline e2fsck/resize2fs + mkfs.exfat + Stage 5 on slot b!
    mig_req = work / "os-ota-mig.req"
    mig_req.write_text("version=1\ntarget_p3_mib=2048\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n")
    subprocess.run(["mcopy", "-o", "-i", f"{ab_card}@@{boot_off}", mig_req, "::gizlet-migrate-v2.req"], check=True)
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot2b-mig")
    assert (slot, trial) == ("b", 0) and "gizlet.os_mig=1" in cmdline, (slot, trial, cmdline)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n", timeout=300)
        console.expect(PROMPT, timeout=300)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "mountpoint -q /run/gizlet-os-ramroot && ! mountpoint -q /run/gizlet-os-backing && echo ramroot-ok; "
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo mig-done; "
            "mountpoint -q /media/tf1 && echo tf1-mounted; "
            "cat /home/check",
            b"slot-b-v2.1.0", b"b", b"ramroot-ok", b"mig-done", b"tf1-mounted", b"persistent-ab-user",
        )
        # Now stage v2.2.0 (new os_base_id b1-33333333) into slot a on the migrated 4-partition card!
        start_os_ota_server(console, pack_release, "v2.2.0")
        console.enter("gizlet system ota install v2.2.0 || cat /tmp/os-ota-srv.log")
        out = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.2.0\r\n" in out, out.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    check_4part_host_fs(ab_card, work, 2048)
    check_p3_ext4_clean(ab_card)
    check_p1_fat_clean(ab_card, boot_off, boot_sz, work)
    files_after_stage_a = p1_root_files(ab_card, boot_off)
    assert "gizlet-migrate-v2.req" not in files_after_stage_a, files_after_stage_a
    mig_log = subprocess.run(["mtype", "-i", f"{ab_card}@@{boot_off}", "::gizlet-migrate-v2.log"],
                             check=True, capture_output=True, text=True).stdout
    assert "status=ok" in mig_log, mig_log
    assert {"ota_curb.flg", "ota_trya.flg"} <= files_after_stage_a and p1_att_bytes(ab_card, boot_off) == b"0", files_after_stage_a

    # Boot 3: simulated U-Boot boots slot a trial (back to normal p3 loop mount, no ramroot) -> commits ota_cura.flg and prunes slot_b.
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot3")
    assert (slot, trial) == ("a", 1) and "gizlet.os_mig=1" not in cmdline, (slot, trial, cmdline)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "mountpoint -q /run/gizlet-os-backing && ! mountpoint -q /run/gizlet-os-ramroot && echo normal-loop-ok; "
            "mountpoint -q /media/tf1 && echo tf1-mounted; "
            "test ! -e /data/device/os/slot_b && echo slot-b-pruned; cat /home/check",
            b"slot-a-v2.2.0", b"a", b"normal-loop-ok", b"tf1-mounted", b"slot-b-pruned", b"persistent-ab-user",
        )
        console.enter("gizlet system ota status")
        st = console.expect(PROMPT)
        assert b"Launcher: v2.2.0" in st and b"OS base: b1-33333333 (slot: a)" in st, st.decode(errors="replace")
        # Stage failing v2.3.0 into slot b to test automatic OS-base rollback!
        start_os_ota_server(console, pack_release, "v2.3.0")
        console.enter("gizlet system ota install v2.3.0 || cat /tmp/os-ota-srv.log")
        out = console.expect(PROMPT, timeout=OTA_INSTALL_SECONDS)
        assert b"\r\nRestart to finish installing v2.3.0\r\n" in out, out.decode(errors="replace")
        console.command("umount /usr/lib/gizlet/launcher/allowed_signers")
        console.stop(clean=True)

    check_p3_ext4_clean(ab_card)
    files_before_fail = p1_root_files(ab_card, boot_off)
    assert {"ota_cura.flg", "ota_tryb.flg"} <= files_before_fail and "ota_curb.flg" not in files_before_fail, files_before_fail

    # Boot 4: failing slot b trial -> Launcher fails -> gizlet-ota-boot triggers reboot for rollback!
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot4-fail")
    assert (slot, trial) == ("b", 1), (slot, trial)
    with boot(ab_card, boot_k, root, other=assets_drive, extra_cmdline=cmdline) as console:
        console.expect(b"ota-launch-failed")
        console.expect(b"OS update trial failed; rebooting to roll back")
        assert console.guest.wait(timeout=180) == 0, "failing OS trial did not reboot cleanly"

    # Boot 5: U-Boot sees ota_tryb.flg + ota_att.flg -> rolls back to confirmed slot a (v2.2.0)!
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot5-rb")
    assert (slot, trial) == ("a", 0), (slot, trial)
    with boot(ab_card, boot_k, root, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "test ! -e /data/device/os/slot_b && echo failed-slot-cleaned; cat /home/check",
            b"slot-a-v2.2.0", b"a", b"failed-slot-cleaned", b"persistent-ab-user",
        )
        console.enter("gizlet system ota status")
        st = console.expect(PROMPT)
        assert b"Launcher: v2.2.0" in st and b"OS base: b1-33333333 (slot: a)" in st and b"Rolled back: v2.3.0" in st, st.decode(errors="replace")
        console.stop(clean=True)

    check_p3_ext4_clean(ab_card)
    files_after_rb = p1_root_files(ab_card, boot_off)
    assert "ota_cura.flg" in files_after_rb and not ({"ota_tryb.flg", "ota_trya.flg"} & files_after_rb) and p1_att_bytes(ab_card, boot_off) == b"0", files_after_rb

    # Boot 5b: interrupted desktop write clears EXT2_VALID_FS (s_state=0) on p3 without
    # setting EXT2_ERROR_FS -> initramfs must stage slot_a via ro,noload ramroot and leave
    # p3 unmounted so gizlet-mount-data runs full offline e2fsck -p before mounting rw.
    edit_data(ab_card, work, lambda _: None, interrupt=True)
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot5b-fsck")
    assert (slot, trial) == ("a", 0) and "gizlet.os_mig=1" not in cmdline, (slot, trial, cmdline)
    with boot(ab_card, boot_k, root, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /usr/lib/gizlet/os-ota-marker; cat /run/gizlet-os-slot; "
            "mountpoint -q /run/gizlet-os-ramroot && ! mountpoint -q /run/gizlet-os-backing && echo fsck-ramroot-ok; "
            "test -f /run/gizlet-e2fsck.log && echo e2fsck-ran; "
            "cat /home/check",
            b"slot-a-v2.2.0", b"a", b"fsck-ramroot-ok", b"e2fsck-ran", b"persistent-ab-user",
        )
        console.stop(clean=True)
    check_p3_ext4_clean(ab_card)

    # Boot 6: PC flash.sh --update replaces p1+p2, clearing ota_cura.flg -> cleanly returns to factory p2 and prunes stale p3 slots!
    subprocess.run(["bash", flash_card, "--update", flash, image, ab_card], check=True)
    boot_k, slot, trial, cmdline = sim_uboot_boot_ab(ab_card, boot_off, work, "boot6-flash")
    assert (slot, trial) == ("factory", 0), (slot, trial)
    with boot(ab_card, boot_k, root, extra_cmdline=cmdline) as console:
        console.expect(b"\r\nota-confirmed\r\n")
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /run/gizlet-os-slot; test ! -e /usr/lib/gizlet/os-ota-marker && echo factory-rootfs; "
            "test ! -e /data/device/os/slot_a && test ! -e /data/device/os/slot_b && echo stale-slots-pruned; "
            "cat /home/check",
            b"factory", b"factory-rootfs", b"stale-slots-pruned", b"persistent-ab-user",
        )
        console.stop(clean=True)

    ab_card.unlink()
    assets_img.unlink()
    print("A/B whole-system OTA verified end-to-end: factory->B->A, Launcher-only skip, rollback, clean ext4 unmount, and flash.sh --update")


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


CHUNK = 4 << 20


@contextmanager
def data_partition(private, work):
    """The card's data filesystem in a file of its own, written back where it changed. e2fsck
    1.47.0 replays a journal at an offset in a whole card image (`image?offset=N`) but then
    cannot open it again."""
    _, offset, size = card.partitions(private)[0]["data"]
    path = work / "data.ext4"
    with open(private, "rb") as source, open(path, "wb") as copy:
        source.seek(offset)
        for at in range(0, size, CHUNK):
            block = source.read(min(CHUNK, size - at))
            if block.count(0) == len(block):
                copy.seek(at + len(block))
            else:
                copy.write(block)
        copy.truncate(size)
    yield path
    with open(private, "r+b") as target, open(path, "rb") as changed:
        for at in range(0, size, CHUNK):
            block = changed.read(min(CHUNK, size - at))
            target.seek(offset + at)
            if target.read(len(block)) != block:
                target.seek(offset + at)
                target.write(block)
    path.unlink()


def write_inbox(private, work, plan, files=None, dirs=None, results=None, leftovers=(), interrupt=False):
    """Writes device/inbox/ on the powered-off card as gizlet-card stage does on a computer:
    the journal replayed first, then the packages and system update folders, root's and
    private (files 0600, folders 0700), then plan.json. RESULTS stands for an earlier
    apply's results.json, LEFTOVERS for what a write cut short leaves, and INTERRUPT clears
    the superblock's valid bit, as a card pulled out mid-write has it."""
    with data_partition(private, work) as fs:
        write_data(fs, work, plan, files, dirs, results, leftovers, interrupt)


def write_data(fs, work, plan, files, dirs, results, leftovers, interrupt):
    check = subprocess.run(["e2fsck", "-fy", fs], capture_output=True, text=True)
    assert check.returncode <= 1, check.stdout + check.stderr
    host = work / "inbox-files"
    shutil.rmtree(host, ignore_errors=True)
    host.mkdir()
    # `ls -p` lines are /inode/mode/uid/gid/name/size/; the folder exists once it lists "." in it.
    listing = subprocess.run(["debugfs", "-R", "ls -p /device/inbox", fs], capture_output=True, text=True).stdout
    entries = [line.strip("/").split("/")[4] for line in listing.splitlines() if line.count("/") >= 6]
    commands = [f"rm /device/inbox/{name}" for name in entries if name not in (".", "..")]
    if "." not in entries:
        commands += ["mkdir /device/inbox"]
    commands += ["sif /device/inbox mode 040700", "sif /device/inbox uid 0", "sif /device/inbox gid 0"]

    def put(path, data, mode):
        source = host / f"{len(list(host.iterdir()))}.bin"
        source.write_bytes(data)
        commands.extend([f"write {source} {path}", f"sif {path} mode {mode}", f"sif {path} uid 0", f"sif {path} gid 0"])

    for name, data in (files or {}).items():
        put(f"/device/inbox/{name}", data, "0100600")
    for name, members in (dirs or {}).items():
        commands += [f"mkdir /device/inbox/{name}", f"sif /device/inbox/{name} mode 040700", f"sif /device/inbox/{name} uid 0", f"sif /device/inbox/{name} gid 0"]
        for member, data in members.items():
            put(f"/device/inbox/{name}/{member}", data, "0100600")
    for name in leftovers:
        put(f"/device/inbox/{name}", b"cut short", "0100600")
    if results is not None:
        put("/device/inbox/results.json", json.dumps(results).encode(), "0100600")
    if plan is not None:
        put("/device/inbox/plan.json", json.dumps(plan).encode(), "0100600")
    if interrupt:
        commands.append("ssv state 0")
    subprocess.run(["debugfs", "-w", "-f", "-", fs], input="\n".join(commands) + "\n", check=True, capture_output=True, text=True)
    if not interrupt:
        # Every write a computer makes leaves the filesystem clean.
        check = subprocess.run(["e2fsck", "-fn", fs], capture_output=True, text=True)
        assert check.returncode == 0, check.stdout + check.stderr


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


DIRECT_APP = "dev.gizlet.direct-app"
# The handheld's own install of the same files, under an ID of the same length.
DIRECT_REF = "dev.gizlet.direct-ref"
DIRECT_REPO = "github.com/fixture/direct-app"
APPS = "/device/packages/apps"
# The folders of an installed package, as the handheld's installer and card-tool write them: programs without
# root read their package. The folders that hold packages are 0711.
DIR_MODE = 0o755
PACKAGES_MODE = 0o711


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


class DataEdit:
    """debugfs commands that write the data filesystem as gizlet-card writes it: root's, with the modes given."""

    def __init__(self, host):
        self.host = host
        self.commands = []

    def own(self, path, mode):
        self.commands += [f"sif {path} mode 0{mode:o}", f"sif {path} uid 0", f"sif {path} gid 0"]

    def mkdir(self, path, mode=DIR_MODE):
        self.commands.append(f"mkdir {path}")
        self.own(path, 0o040000 | mode)

    def put(self, path, data, mode=0o600):
        source = self.host / f"{len(list(self.host.iterdir()))}.bin"
        source.write_bytes(data)
        self.commands.append(f"write {source} {path}")
        self.own(path, 0o100000 | mode)

    def rename(self, path, to):
        """Within one folder: a second name for the inode, then the first one gone, counts unchanged."""
        self.commands += [f"ln {path} {to}", f"unlink {path}"]

    def unpack(self, package, dest):
        """Unpacks PACKAGE into the new folder DEST as the handheld's installer does: folders DIR_MODE,
        files 0755 when their Unix mode has an execute bit, else 0644, the entry 0755."""
        with zipfile.ZipFile(io.BytesIO(package)) as z:
            entry = json.loads(z.read("manifest.json"))["entry"]
            self.mkdir(dest)
            made = set()
            for info in z.infolist():
                parts = info.filename.rstrip("/").split("/")
                for depth in range(1, len(parts) if not info.is_dir() else len(parts) + 1):
                    folder = "/".join(parts[:depth])
                    if folder not in made:
                        made.add(folder)
                        self.mkdir(f"{dest}/{folder}")
                if info.is_dir():
                    continue
                unix = info.external_attr >> 16 if info.create_system == 3 else 0
                mode = 0o755 if unix & 0o111 or info.filename == entry else 0o644
                self.put(f"{dest}/{info.filename}", z.read(info), mode)


def edit_data(private, work, edit, interrupt=False):
    """Changes the powered-off card's data filesystem with debugfs, as gizlet-card does on a computer:
    the journal replayed first, then EDIT's commands. INTERRUPT leaves the superblock's valid bit
    cleared, as a card pulled out mid-write has it; otherwise e2fsck must find it clean."""
    with data_partition(private, work) as fs:
        check = subprocess.run(["e2fsck", "-fy", fs], capture_output=True, text=True)
        assert check.returncode <= 1, check.stdout + check.stderr
        host = work / "data-files"
        shutil.rmtree(host, ignore_errors=True)
        host.mkdir()
        changes = DataEdit(host)
        edit(changes)
        if interrupt:
            changes.commands.append("ssv state 0")
        done = subprocess.run(["debugfs", "-w", "-f", "-", fs], input="\n".join(changes.commands) + "\n",
                              check=True, capture_output=True, text=True)
        problems = [line for line in done.stderr.splitlines() if line.strip() and not line.startswith("debugfs ")]
        assert not problems, problems
        if not interrupt:
            check = subprocess.run(["e2fsck", "-fn", fs], capture_output=True, text=True)
            assert check.returncode == 0, check.stdout + check.stderr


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


def print_scenarios(image, kernel_name, flash, flash_card, work):
    """Prints on a card written as flash.sh writes it, apart from the other
    scenarios so each test stays within its time on a slow runner."""
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)
    private = work / "private.img"
    subprocess.run(["bash", flash_card, flash, image, private, str(4 << 30)], check=True)
    check_printing(private, kernel, root, work)


def check_pcm_playback(console, log, prefix=""):
    # On single-vCPU TCG aplay occasionally stalls after loading the ALSA plugin.
    # Reopen the stream only on timeout (124 on SIGTERM, or 137 when -k escalates
    # to SIGKILL because aplay's signal handler blocks inside the PipeWire plugin).
    # Each attempt gets its own console deadline and linker trace. Never retry a
    # device, permission or loader error.
    timeout_s = 45
    command = (
        "audio_gid=$(getent group audio | cut -d: -f3); "
        f"timeout -k 2 {timeout_s} setpriv --reuid=20001 --regid=20001 --groups=\"$audio_gid\" "
        "env XDG_RUNTIME_DIR=/tmp/bogus LD_DEBUG=files "
        "/data/device/runtime/1/bin/gizlet-run /usr/bin/aplay "
        "-D default -t raw -f S16_LE -r 48000 -c 2 --samples=4800 /dev/zero "
        f"> {log} 2>&1; rc=$?; echo \"{prefix}aplay-rc=$rc\"; "
        f"[ $rc -eq 0 ] || {{ tail -n 30 {log}; journalctl -b -u pipewire -u wireplumber --no-pager | tail -n 20; }}"
    )
    max_attempts = 3
    for attempt in range(max_attempts):
        started = time.monotonic()
        console.enter(command)
        output = console.expect(PROMPT)
        elapsed = time.monotonic() - started
        codes = re.findall(rb"(?m)^" + prefix.encode() + rb"aplay-rc=(\d+)\r?$", output)
        timed_out = codes == [b"124"] or (
            codes == [b"137"] and (elapsed >= timeout_s - 1 or b"Aborted by signal Terminated" in output)
        )
        if timed_out and attempt + 1 < max_attempts:
            print(
                f"{prefix}aplay timed out (rc={codes[0].decode()} after {elapsed:.1f}s), "
                f"retrying playback ({attempt + 1}/{max_attempts - 1})",
                flush=True,
            )
            continue
        assert codes == [b"0"], f"{prefix}aplay failed: {output!r}"
        return


def scenarios(image, kernel_name, flash, flash_card, pack_release, work):
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)
    # A card written by another tool, larger than the image: the first boot
    # extends the data partition and grows its filesystem before mounting it.
    other = work / "other-tool.img"
    shutil.copyfile(image, other)
    os.truncate(other, 2 << 30)
    with boot(other, kernel, root) as console:
        console.expect(PROMPT, timeout=CARD_EXPANSION_TIMEOUT_SECONDS)
        console.enter("cat /run/gizlet-boot.log; [ $(df -k --output=size /data | tail -n 1) -gt 1500000 ] && echo data-grown")
        console.expect(b"data partition grown to ")
        console.expect(b"data filesystem grown to fill its partition")
        console.expect(b"\r\ndata-grown\r\n")
        console.expect(PROMPT)
        console.stop()
    other.unlink()
    # A larger card, written as flash.sh writes it: partition 3 extended to the
    # card's end and its filesystem grown to fill it, so the first boot grows nothing.
    private = work / "private.img"
    card_bytes = 16 << 30
    subprocess.run(["bash", flash_card, flash, image, private, str(card_bytes)], check=True)
    with boot(private, kernel, root) as console:
        # A fresh card starts the factory launcher. QEMU's machine has no
        # display, so it says so and the recovery shell opens.
        console.expect(b"starting the selected launcher")
        console.expect(b"Gizlet launcher ")
        console.expect(b"Gizlet launcher: no display")
        console.expect(b"boot entry finished with status 1")
        console.expect(PROMPT)
        # A fresh card defaults Wi-Fi to on (gizlet-mount-data writes switches/wifi,
        # gizlet-switches.service starts iwd asynchronously with systemd-resolved).
        console.command("for i in $(seq 60); do systemctl -q is-active iwd && systemctl -q is-active systemd-resolved && break; sleep 1; done")
        # Its device probe runs without a display: no battery, backlight, sound or WiFi adapter here.
        # No Sleep either: gizlet-power, which suspends, needs a backlight.
        console.enter("/usr/lib/gizlet/launcher-release start --probe")
        for line in (b"battery: Err(NoHardware)", b"brightness: Err(NoHardware)", b"volume: Err(NoHardware)",
                     b"wifi: Ok(WifiState { on: true, adapter: false",
                     b"bluetooth: Ok(BtState { adapter: None, audio_ready: true, active_sink: None, devices: [] })",
                     b"ssh: Ok(SshState { on: false, running: false",
                     b'clock: Ok(ClockState { zone: "Etc/UTC", automatic: Some(Unavailable), synced: ',
                     b"power: [Reboot, PowerOff]"):
            console.expect(line)
        console.expect(PROMPT)
        # A fresh card starts in UTC while offline (automatic mode enabled); network time runs without a network.
        # Wi-Fi starts iwd and systemd-resolved on a fresh card, and nothing scrubs ext4.
        # A fresh card also seeds welcome-pending once; clearing it simulates first-boot language confirmation.
        console.enter("date +%Z; /usr/lib/gizlet/gizlet-switch timezone; /usr/lib/gizlet/gizlet-switch wifi; "
                      "systemctl is-active systemd-timesyncd systemd-resolved e2scrub_reap; "
                      "test -f /data/device/settings/welcome-pending && rm -f /data/device/settings/welcome-pending && echo welcome-seeded")
        console.expect(b"\r\nUTC\r\nEtc/UTC\r\non\r\nactive\r\nactive\r\ninactive\r\nwelcome-seeded\r\n")
        console.expect(PROMPT)
        # System-wide PipeWire + WirePlumber unified audio graph starts at boot,
        # persists state under /data/device/settings/wireplumber, exposes the
        # dual sockets with strict privilege isolation, and mounts the LADSPA
        # boost filter-chain (`gizlet_onboard_sink` / `gizlet_boost:gain_db`).
        expect_lines(
            console,
            "for i in $(seq 30); do systemctl -q is-active pipewire.service && "
            "systemctl -q is-active wireplumber.service && [ -S /run/pipewire/pipewire-0 ] && "
            "[ -S /run/pipewire/pipewire-0-manager ] && break; sleep 1; done; "
            "systemctl is-active pipewire.socket pipewire-manager.socket pipewire.service wireplumber.service; "
            "systemctl -q is-active pipewire.service || journalctl -b -u pipewire --no-pager | tail -n 30; "
            "stat -c '%U:%G %a' /run/pipewire/pipewire-0 /run/pipewire/pipewire-0-manager; "
            "findmnt -n -o SOURCE /var/lib/wireplumber | grep -q '\\[/device/settings/wireplumber\\]' && echo wp-state-mounted; "
            "stat -c '%u:%g' /var/lib/wireplumber; "
            "if journalctl -b -u wireplumber --no-pager | grep -qi 'Failed to connect to session bus'; then "
            "journalctl -b -u wireplumber --no-pager | tail -n 20; else echo wp-no-session-bus-err; fi",
            b"active",
            b"active",
            b"active",
            b"active",
            b"_pipewire:audio 660",
            b"_pipewire:root 600",
            b"wp-state-mounted",
            b"988:988",
            b"wp-no-session-bus-err",
        )
        # pw-dump over the manager socket exposes the LADSPA boost sink, its gain_db
        # control, and WirePlumber's default.audio.sink metadata once session policy is live.
        expect_lines(
            console,
            "for i in $(seq 30); do "
            "PIPEWIRE_RUNTIME_DIR=/run/pipewire PIPEWIRE_REMOTE=/run/pipewire/pipewire-0-manager "
            "pw-dump > /tmp/pw-dump.json 2>/dev/null && "
            "grep -q 'gizlet_onboard_sink' /tmp/pw-dump.json && "
            "grep -q 'default.audio.sink' /tmp/pw-dump.json && break; "
            "sleep 0.5; done; "
            "if grep -q 'gizlet_onboard_sink' /tmp/pw-dump.json && grep -q 'default.audio.sink' /tmp/pw-dump.json; then "
            "echo pw-onboard-sink-ok; else "
            "echo '--- pipewire journal ---'; journalctl -b -u pipewire --no-pager | tail -n 30; "
            "echo '--- wireplumber journal ---'; journalctl -b -u wireplumber --no-pager | tail -n 20; "
            "echo '--- pw-dump nodes ---'; grep -E 'node.name|module.name|default.audio.sink' /tmp/pw-dump.json | head -n 30; fi; "
            "grep -q 'gizlet_boost:gain_db' /tmp/pw-dump.json && echo pw-boost-ctrl-ok; "
            "rm -f /tmp/pw-dump.json",
            b"pw-onboard-sink-ok",
            b"pw-boost-ctrl-ok",
        )
        # Unprivileged UID 20001 (in group audio) plays PCM via Runtime 1's self-contained
        # pipewire-alsa plugin even when XDG_RUNTIME_DIR is overridden, never loading host
        # ALSA/PipeWire shared libraries, and is denied access to pipewire-0-manager.
        check_pcm_playback(console, "/tmp/pw-dl.log")
        expect_lines(
            console,
            "audio_gid=$(getent group audio | cut -d: -f3); "
            "grep -Eq '/(data|var/lib/gizlet)/device/runtime/1/lib/alsa-lib/libasound_module_pcm_pipewire.so' /tmp/pw-dl.log && echo rt-pw-alsa-ok; "
            "grep -Eq '/(data|var/lib/gizlet)/device/runtime/1/lib/libpipewire-0.3.so.0' /tmp/pw-dl.log && echo rt-pw-lib-ok; "
            "! grep -q '/usr/lib/aarch64-linux-gnu/alsa-lib/' /tmp/pw-dl.log && echo no-rootfs-alsa-plugin; "
            "! grep -q '/usr/lib/aarch64-linux-gnu/libpipewire' /tmp/pw-dl.log && echo no-rootfs-pw-lib; "
            "timeout -k 2 20 setpriv --reuid=20001 --regid=20001 --groups=\"$audio_gid\" "
            "env PIPEWIRE_RUNTIME_DIR=/run/pipewire PIPEWIRE_REMOTE=/run/pipewire/pipewire-0-manager "
            "pw-dump >/dev/null 2>&1 && echo mgr-unexpected-ok || echo mgr-denied-ok; "
            "rm -f /tmp/pw-dl.log",
            b"rt-pw-alsa-ok",
            b"rt-pw-lib-ok",
            b"no-rootfs-alsa-plugin",
            b"no-rootfs-pw-lib",
            b"mgr-denied-ok",
        )
        # Native libpipewire-0.3.so.0 SPA interface vtable dispatch, LADSPA boost
        # gain_db round-trip, virtual null-sink, virtual ATVV source, and monitor
        # capture stream work identically against both base trixie PipeWire 1.4
        # and Runtime 1 forky PipeWire 1.6.
        expect_lines(
            console,
            "/usr/lib/gizlet/launcher/bin/cli --pw-selftest && echo base-pw-selftest-ok; "
            "/data/device/runtime/1/bin/gizlet-run /usr/lib/gizlet/launcher/bin/cli --pw-selftest && echo rt-pw-selftest-ok",
            b"pw-selftest-ok",
            b"base-pw-selftest-ok",
            b"pw-selftest-ok",
            b"rt-pw-selftest-ok",
        )
        # The Bluetooth core is built in; with no controller plugged in, bluetoothd has
        # not started. Started by hand it runs on the read-only base, keeps pairings
        # on the data partition and answers bluetoothctl; no legacy BlueALSA exists.
        console.enter("systemctl is-active bluetooth; systemctl start bluetooth; "
                      "systemctl is-active bluetooth; "
                      "findmnt -n -o SOURCE /var/lib/bluetooth; "
                      "test ! -e /usr/bin/bluealsa && echo no-bluealsa; "
                      "timeout 30 bluetoothctl show")
        console.expect(b"\r\ninactive\r\nactive\r\n")
        console.expect(b"[/device/settings/bluetooth]\r\n")
        console.expect(b"no-bluealsa\r\n")
        console.expect(b"No default controller available")
        console.expect(PROMPT)
        # The virt guest boots from virtio, so exercise the on-demand drivers
        # and check the installed udev rule without requiring a USB controller.
        expect_lines(console, "udevadm verify --no-style /usr/lib/udev/rules.d/90-gizlet-usb-storage.rules && "
                              "modprobe sd_mod && modprobe usb-storage && modprobe uas && modprobe ntfs3 && "
                              "grep -qw ntfs3 /proc/filesystems && echo usb-storage-ok", b"usb-storage-ok")
        # Out-of-tree ESP-Hosted USB module (ESP32-S31 Wi-Fi + dual-mode Bluetooth) loads cleanly
        # against this kernel and applies modprobe.d's radio_service=bt option.
        console.enter("modprobe esp32_usb && cat /sys/module/esp32_usb/parameters/radio_service && echo esp32-usb-ok")
        console.expect(b"\r\nbt\r\nesp32-usb-ok\r\n")
        console.expect(PROMPT)
        console.enter(
            "test \"$(readlink /data)\" = /var/lib/gizlet && echo data-symlink; "
            "p3_kb=$(df -k --output=size /var/lib/gizlet | tail -n 1); "
            "p4_kb=$(df -k --output=size /media/tf1 | tail -n 1); "
            "[ \"$p3_kb\" -gt 1800000 ] && [ \"$p3_kb\" -lt 2200000 ] && echo p3-2gib; "
            "[ \"$p4_kb\" -gt 13000000 ] && echo p4-full; "
            "test -f /run/gizlet-tf1.ready && test -d /media/tf1/apps && test -d /media/tf1/shared && "
            "[ \"$(stat -c %a /run/gizlet/tf1-rw)\" = 700 ] && echo tf1-ready; "
            "(touch /media/tf1/ro-probe 2>/dev/null && echo tf1-writable || echo tf1-ro); "
            "grep -c grown /run/gizlet-boot.log"
        )
        console.expect(b"\r\ndata-symlink\r\np3-2gib\r\np4-full\r\ntf1-ready\r\ntf1-ro\r\n0\r\n")
        console.expect(PROMPT)
        # The first boot writes little to the card: p3 already grown offline, no inode tables.
        console.enter("boot_dev=$(/usr/lib/gizlet/gizlet-boot-device); card=${boot_dev#/dev/}; card=${card%1}; "
                      "echo written-$(( $(awk '{print $7}' \"/sys/block/$card/stat\") / 2048 ))-MiB")
        console.expect(b"\r\nwritten-")  # the output line, not the echoed command
        written = int(console.expect(b"-MiB\r\n"))
        console.expect(PROMPT)
        print(f"first boot wrote {written} MiB to a 16 GiB card")
        assert written < 64, f"first boot wrote {written} MiB"
        console.enter("cat /proc/mounts")
        for mount in (b" / squashfs ro,", b" /var/lib/gizlet ext4 rw,", b" /run/gizlet/profile ext4 rw,", b" /home ext4 rw,",
                      b" /var/lib/gizlet/device/runtime/1 squashfs ro,",
                      b" /run/gizlet/tf1-rw/mnt exfat rw,", b" /media/tf1 exfat ro,"):
            console.expect(mount)
        console.expect(PROMPT)
        # High-resolution timers keep joypad mux sleeps and frame sleeps off 4 ms jiffies.
        console.enter("head -n 20 /proc/timer_list")
        console.expect(b".resolution: 1 nsecs")
        console.expect(PROMPT)
        # Services that route traffic, such as TailSplit, create a TUN interface and
        # add ip rules into their own table (2022, from preference 9000), for IPv4 and IPv6.
        expect_lines(console, "test -c /dev/net/tun && echo tun-device; "
                              "test -c /dev/uinput && echo uinput-device; "
                              "ip tuntap add dev tstest mode tun && ip link del tstest && echo tun-interface; "
                              "ip rule add pref 9000 lookup 2022 && ip rule del pref 9000 lookup 2022 && echo rule-ipv4; "
                              "ip -6 rule add pref 9000 lookup 2022 && ip -6 rule del pref 9000 lookup 2022 && echo rule-ipv6",
                     b"tun-device", b"uinput-device", b"tun-interface", b"rule-ipv4", b"rule-ipv6")
        # Gizlet runtime 1 creates an ES 3 context with llvmpipe, since QEMU has no GPU.
        console.enter("/data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-gl-info")
        for line in (b"platform: surfaceless", b"renderer: llvmpipe", b"version: OpenGL ES 3.", b"render: ok"):
            console.expect(line)
        console.expect(PROMPT)
        # Runtime 1 exposes Vulkan via Lavapipe in QEMU (no GPU render node).
        console.enter("/data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-vk-info")
        for line in (b"instance: VK_KHR_display=", b"device[0]: llvmpipe", b"type[0]: cpu", b"api[0]: 1.", b"vulkan: ok"):
            console.expect(line)
        console.expect(PROMPT)
        # QEMU can take tens of seconds to load Mesa, beyond the on-device
        # probe deadline. Test the installed CLI and report here. The native
        # Runtime test requires real 1080p frames from both software decoders.
        code, video = guest_json(console, "gizlet diag video --json")
        assert code == 0 and video["runtime_id"].startswith("r1-") and video["system_mpv"] is None, video
        for key in ("media", "opengl_es", "vulkan"):
            assert video[key]["status"] in ("ok", "timeout"), video
        media = video["media"]
        h264 = media["h264_1080p"]
        assert media["hwdec"] == [] and h264["path"] != "hardware", video
        if media["status"] == "timeout":
            assert h264["path"] == "unavailable" and not h264["attempts"], video
        else:
            assert h264["attempts"] and "KMSDRM" in media["sdl_video_drivers"], video
            if h264["path"] == "software":
                assert h264["decoder"] in ("avdec_h264", "openh264dec") and h264["format"] == "I420", video
        if video["opengl_es"]["status"] == "ok":
            assert any("renderer: llvmpipe" in line for line in video["opengl_es"]["lines"]), video
        if video["vulkan"]["status"] == "ok":
            assert "type[0]: cpu" in video["vulkan"]["lines"], video
        # raylib 6.0, raylib 6.2, SDL2, and SDL3 resolve completely against Runtime 1's own libraries.
        expect_lines(
            console,
            "/data/device/runtime/1/lib/ld-linux-aarch64.so.1 --library-path /data/device/runtime/1/lib "
            "--list /data/device/runtime/1/lib/libraylib.so.620 > /tmp/rl62.ldd && "
            "! grep -q 'not found' /tmp/rl62.ldd && grep -q '/data/device/runtime/1/lib/libEGL.so.1' /tmp/rl62.ldd && "
            "echo raylib62-ldd-ok; "
            "/data/device/runtime/1/lib/ld-linux-aarch64.so.1 --library-path /data/device/runtime/1/lib "
            "--list /data/device/runtime/1/lib/libSDL2-2.0.so.0 > /tmp/sdl2.ldd && "
            "! grep -q 'not found' /tmp/sdl2.ldd && grep -q '/data/device/runtime/1/lib/libc.so.6' /tmp/sdl2.ldd && "
            "echo sdl2-ldd-ok; "
            "/data/device/runtime/1/lib/ld-linux-aarch64.so.1 --library-path /data/device/runtime/1/lib "
            "--list /data/device/runtime/1/lib/libSDL3.so.0 > /tmp/sdl3.ldd && "
            "! grep -q 'not found' /tmp/sdl3.ldd && grep -q '/data/device/runtime/1/lib/libc.so.6' /tmp/sdl3.ldd && "
            "echo sdl3-ldd-ok",
            b"raylib62-ldd-ok",
            b"sdl2-ldd-ok",
            b"sdl3-ldd-ok",
        )
        expect_lines(
            console,
            "libdir=/data/device/runtime/1/lib; "
            "for so in libjpeg.so.62 libjpeg.so.8 libpng16.so.16 libfreetype.so.6 "
            "libOpenGL.so.0 libopenal.so.1 libopenal.so; do "
            "\"$libdir/ld-linux-aarch64.so.1\" --inhibit-cache --library-path \"$libdir\" "
            "--list \"$libdir/$so\" > /tmp/shared.ldd && "
            "! grep '=>' /tmp/shared.ldd | grep -v \"=> $libdir/\" || break; echo \"loaded $so\"; done",
            b"loaded libjpeg.so.62",
            b"loaded libjpeg.so.8",
            b"loaded libpng16.so.16",
            b"loaded libfreetype.so.6",
            b"loaded libOpenGL.so.0",
            b"loaded libopenal.so.1",
            b"loaded libopenal.so",
        )
        check_apps(console)
        check_system_ui(console)
        check_inputd(console)
        check_store(console, runner_fixtures(work))
        check_services(console)
        check_unprivileged(console, rootfs_image(work))
        check_ai_gateway(console)
        check_runtime_reload(console)
        make_layout_old(console)
        console.command("mkdir /data/device/bin")
        # The entry also prints 70 lines a moment apart, then says how many of them the session
        # log holds: every one, while it still runs (not once it ends, nor only the first few).
        console.command("printf '%s\\n' '#!/bin/sh' 'echo hello-from-card' "
                        "'for i in $(seq 70); do echo \"hello-line $i\"; sleep 0.01; done' 'sleep 1' "
                        "'echo \"session-log: $(grep -c hello-line /run/gizlet-session.log)\"' "
                        "> /data/device/bin/hello && chmod 755 /data/device/bin/hello")
        console.command("printf '%s\\n' '[boot]' 'entry=bin/hello' > /data/device/boot.ini")
        console.command("echo persistent-user-file > /home/check")
        console.command("while [ ! -e /run/gizlet-late.done ]; do sleep 1; done")
        # The timer takes its snapshot 15 s after the kernel starts, which on an emulated board, on
        # a busy runner, can come before the Launcher prints its first lines. Written again now, it
        # holds what the session printed, as a device's quicker boot has it by then.
        console.command("/usr/lib/gizlet/save-boot-log late")
        console.command("systemctl stop gizlet-shutdown-log.service")
        console.stop()
    log = subprocess.run(["mtype", "-i", f"{private}@@{parts['boot'][1]}", "::gizlet.log"],
                         check=True, capture_output=True, text=True).stdout
    for marker in ("== Gizlet OS diag summary", "os_version=", "mem_total_kb=",
                   "pmic=", "i2c=", "audio_route=", "battery=", "storage=", "wifi=", "bt=",
                   "== Gizlet OS boot log", "== Gizlet OS services", "data mounts ready", "gizlet-mount-data exit 0", "Linux version",
                   "gizlet-mount-data steps: start="):
        assert marker in log, f"gizlet.log lacks {marker!r}"
    print(next(line for line in log.splitlines() if line.startswith("gizlet-mount-data steps:")))
    late = subprocess.run(["mtype", "-i", f"{private}@@{parts['boot'][1]}", "::gizlet-late.log"],
                          check=True, capture_output=True, text=True).stdout
    # The late log carries the launcher's own output, captured by boot-session.
    for marker in ("15 s after boot", "== usb devices", "== regulators", "== network", "-- routes",
                   "== session output", "Gizlet launcher: no display", "== processes", "== dmesg"):
        assert marker in late, f"gizlet-late.log lacks {marker!r}"
    shutdown = subprocess.run(["mtype", "-i", f"{private}@@{parts['boot'][1]}", "::gizlet-shutdown.log"],
                              check=True, capture_output=True, text=True).stdout
    for marker in ("== Gizlet OS shutdown diagnostic log", "== usb devices", "== network", "-- routes", "-- listening sockets",
                   "== services", "== unit logs", "== dmesg"):
        assert marker in shutdown, f"gizlet-shutdown.log lacks {marker!r}"
    print("gizlet.log, gizlet-late.log and gizlet-shutdown.log saved on the boot partition")
    # A card powered off while the boot partition was mounted keeps FAT's dirty
    # flag; the first mount of the next boot checks and clears it.
    set_fat_dirty(private, parts["boot"][1], True)
    with boot(private, kernel, root) as console:
        console.expect(b"starting /var/lib/gizlet/device/bin/hello")
        console.expect(b"\r\nhello-from-card\r\n")
        console.expect(b"session-log: 70\r\n")
        console.expect(b"boot entry finished with status 0")
        console.expect(PROMPT)
        check_runtime_after_reboot(console)
        check_layout_fixed(console)
        check_services_after_reboot(console)
        console.enter("cat /home/check; test ! -e /data/device/settings/welcome-pending && echo welcome-not-reseeded")
        console.expect(b"\r\npersistent-user-file\r\nwelcome-not-reseeded\r\n")
        console.expect(PROMPT)
        console.enter("dmesg | grep -c 'not properly unmounted'")
        console.expect(b"\r\n0\r\n")
        console.expect(PROMPT)
        console.command(f"printf '%s\\n' '#!{TEST_TOOLS_DIR}/bun' 'console.log(\"js-from-card\");' > /data/device/bin/hello.js "
                        "&& chmod 755 /data/device/bin/hello.js "
                        "&& printf '%s\\n' '[boot]' 'entry=bin/hello.js' > /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"starting /var/lib/gizlet/device/bin/hello.js")
        console.expect(b"\r\njs-from-card\r\n")
        console.expect(b"boot entry finished with status 0")
        console.expect(PROMPT)
        # Exercise invalid configuration, a symlink and an executable rejected by the kernel.
        console.command("printf '%s\\n' '[boot]' 'entry=bin/hello' 'entry=again' > /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"invalid boot.ini")
        console.expect(PROMPT)
        console.command("printf '%s\\n' '[boot]' 'entry=../bad' > /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"cannot open configured entry")
        console.expect(PROMPT)
        console.command("ln -s /bin/true /data/device/bin/link")
        console.command("printf '%s\\n' '[boot]' 'entry=bin/link' > /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"cannot open configured entry")
        console.expect(PROMPT)
        console.command("echo bad-format > /data/device/bin/bad && chmod 755 /data/device/bin/bad")
        console.command("printf '%s\\n' '[boot]' 'entry=bin/bad' > /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"execute entry: Exec format error")
        console.expect(PROMPT)
        console.enter("cat /home/check")
        console.expect(b"\r\npersistent-user-file\r\n")
        console.expect(PROMPT)
        console.stop()
    check_profiles(private, kernel, root)
    check_ssh(private, parts["boot"][1], kernel, root, work)
    with boot(private, kernel, root) as console:
        console.expect(PROMPT)
        check_services_gone(console)
        install_launcher_updates(console, pack_release)
        console.command("printf '%s\\n' '[boot]' 'entry=bin/hello' > /data/device/boot.ini")
        console.stop()
    # The SD-card update keeps releases, settings and custom boot entries.
    subprocess.run(["bash", flash_card, "--update", flash, image, private], check=True)
    with boot(private, kernel, root) as console:
        console.expect(b"starting /var/lib/gizlet/device/bin/hello")
        console.expect(b"\r\nhello-from-card\r\n")
        console.expect(PROMPT)
        console.enter("gizlet target; cat /home/check; /usr/lib/gizlet/gizlet-switch timezone; /usr/lib/gizlet/gizlet-switch wifi; "
                      "test ! -e /data/device/launcher-releases/.install.interrupted && echo staging-cleaned; "
                      "test -d /data/device/launcher-releases/1.11.0-dev.2 && echo dev-release-kept")
        console.expect(b"\r\ncli-1.11.0-dev.2\r\npersistent-user-file\r\nAmerica/New_York\r\noff\r\nstaging-cleaned\r\n"
                       b"dev-release-kept\r\n")
        console.expect(PROMPT)
        # A boot.ini written with CRLF line ends, as on Windows, still names its entry.
        console.command("printf '%s\\r\\n' '[boot]' 'entry=bin/hello' > /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"starting /var/lib/gizlet/device/bin/hello")
        console.expect(b"\r\nhello-from-card\r\n")
        console.expect(PROMPT)
        # Without boot.ini the selected Launcher starts: the newest release.
        console.command("rm /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"using Launcher from /var/lib/gizlet/device/launcher-releases/1.11.0-dev.2")
        console.expect(b"\r\nGizlet launcher v1.11.0-dev.2\r\n")
        console.expect(b"Gizlet launcher: no display")
        console.expect(PROMPT)
        # A boot.ini that is a FIFO is refused without blocking the session.
        console.command("mkfifo /data/device/boot.ini")
        console.enter("exit")
        console.expect(b"invalid boot.ini")
        console.expect(PROMPT)
        console.command("rm /data/device/boot.ini")
        console.stop()
    print("signed updates select a matching Launcher and CLI and keep custom entries and user data")
    # Simulate upgrading an existing pre-PipeWire card via `flash.sh --update`:
    # partition 3 keeps an older Runtime 1 SquashFS lacking pipewire-alsa and
    # the new gizlet-run, while partitions 1 & 2 are updated to this image.
    # At boot, gizlet-mount-data and gizlet-runtime must layer rootfs's
    # /usr/lib/gizlet/runtime-1-pw read-only via overlayfs so PipeWire audio works
    # offline on first boot without modifying /data.
    migrated = work / "migrated-pre-pw.img"
    subprocess.run(["bash", flash_card, flash, image, migrated, str(1536 << 20)], check=True)
    legacy_sqfs = work / "legacy-rt-1.sqfs"
    legacy_tree = work / "legacy-rt-1-tree"
    with data_partition(migrated, work) as fs:
        orig_sqfs = work / "orig-rt-1.sqfs"
        subprocess.run(["debugfs", "-R", f"dump /device/runtime/1.sqfs {orig_sqfs}", fs], check=True)
        shutil.rmtree(legacy_tree, ignore_errors=True)
        subprocess.run(["unsquashfs", "-no-progress", "-d", legacy_tree, orig_sqfs], check=True, stdout=subprocess.DEVNULL)
        orig_sqfs.unlink()
        for p in list((legacy_tree / "lib").glob("libpipewire-0.3.so*")):
            p.unlink()
        for rel in (
            "lib/alsa-lib",
            "lib/pipewire-0.3",
            "lib/spa-0.2",
            "share/pipewire",
            "share/alsa/alsa.conf.d/50-pipewire.conf",
        ):
            target = legacy_tree / rel
            if target.is_dir():
                shutil.rmtree(target)
            elif target.exists() or target.is_symlink():
                target.unlink()
        # Replace bin/gizlet-run with a failing stub to prove the overlay supplies the new gizlet-run.
        stub_run = legacy_tree / "bin/gizlet-run"
        stub_run.write_text("#!/bin/sh\necho pre-pipewire-gizlet-run-should-be-overlaid >&2\nexit 99\n")
        stub_run.chmod(0o755)
        subprocess.run(
            ["mksquashfs", legacy_tree, legacy_sqfs, "-noappend", "-all-root", "-noI", "-noD", "-noF", "-noX", "-no-progress", "-quiet"],
            check=True,
        )
        shutil.rmtree(legacy_tree)
        cmds = "\n".join([
            "rm /device/runtime/1.sqfs",
            f"write {legacy_sqfs} /device/runtime/1.sqfs",
            "sif /device/runtime/1.sqfs mode 0100644",
            "sif /device/runtime/1.sqfs uid 0",
            "sif /device/runtime/1.sqfs gid 0",
        ]) + "\n"
        done = subprocess.run(["debugfs", "-w", "-f", "-", fs], input=cmds, check=True, capture_output=True, text=True)
        problems = [line for line in done.stderr.splitlines() if line.strip() and not line.startswith("debugfs ")]
        assert not problems, problems
        legacy_sqfs.unlink()
    subprocess.run(["bash", flash_card, "--update", flash, image, migrated], check=True)
    with boot(migrated, kernel, root) as console:
        # The first boot with the legacy runtime can take over two minutes
        # under emulation while the PipeWire overlay and session come up.
        console.expect(b"starting the selected launcher", timeout=180)
        console.expect(PROMPT)
        expect_lines(
            console,
            "for i in $(seq 30); do systemctl -q is-active pipewire.service && "
            "systemctl -q is-active wireplumber.service && [ -S /run/pipewire/pipewire-0 ] && "
            "PIPEWIRE_RUNTIME_DIR=/run/pipewire PIPEWIRE_REMOTE=/run/pipewire/pipewire-0-manager "
            "pw-dump 2>/dev/null | grep -q 'default.audio.sink' && break; sleep 1; done; "
            "grep -q 'layered PipeWire client onto pre-PipeWire runtime 1' /run/gizlet-boot.log && echo boot-layered-ok; "
            "findmnt -n -o FSTYPE /data/device/runtime/1; "
            "/usr/lib/gizlet/launcher-release start --probe | grep -q 'audio_ready: true' && echo probe-audio-ready-ok",
            b"boot-layered-ok",
            b"overlay",
            b"probe-audio-ready-ok",
        )
        check_pcm_playback(console, "/tmp/pw-migrated.log", "migrated-")
        expect_lines(
            console,
            "grep -Eq '/(data|var/lib/gizlet)/device/runtime/1/lib/alsa-lib/libasound_module_pcm_pipewire.so' /tmp/pw-migrated.log && echo migrated-pw-alsa-ok; "
            "! grep -q '/usr/lib/aarch64-linux-gnu/alsa-lib/' /tmp/pw-migrated.log && echo migrated-no-rootfs-alsa; "
            "! grep -q '/usr/lib/aarch64-linux-gnu/libpipewire' /tmp/pw-migrated.log && echo migrated-no-rootfs-pw; "
            "/data/device/runtime/1/bin/gizlet-run /usr/lib/gizlet/launcher/bin/cli --pw-selftest && echo migrated-selftest-ok; "
            "gizlet system reload-runtime /data/device/runtime/1.sqfs && "
            "findmnt -n -o FSTYPE \"$(readlink -e /data/device/runtime/1-current)\" && "
            "/data/device/runtime/1-current/bin/gizlet-run /usr/lib/gizlet/launcher/bin/cli --pw-selftest && echo reload-overlay-ok; "
            "rm -f /tmp/pw-migrated.log",
            b"migrated-pw-alsa-ok",
            b"migrated-no-rootfs-alsa",
            b"migrated-no-rootfs-pw",
            b"pw-selftest-ok",
            b"migrated-selftest-ok",
            b"overlay",
            b"pw-selftest-ok",
            b"reload-overlay-ok",
        )
        console.stop()
    migrated.unlink()
    print("flash.sh --update migrates retained pre-PipeWire Runtime 1 via read-only overlayfs")
    # A card missing its data partition must not pick a valid data volume on another disk.
    # The second disk is the real, populated data partition as a standalone virtual disk.
    index, offset, size = parts["data"]
    decoy = work / "other.img"
    with private.open("rb") as source, decoy.open("wb") as output:
        source.seek(offset)
        output.write(source.read(size))
    before = hashlib.sha256(decoy.read_bytes()).digest()
    with private.open("r+b") as data:
        data.seek(446 + (index - 1) * 16)
        data.write(bytes(16))
    with boot(private, kernel, root, decoy, tools=False) as console:
        console.expect(b"data partition missing")
        console.expect(PROMPT)
        console.command("echo local-console-ok")
        console.stop()
    assert hashlib.sha256(decoy.read_bytes()).digest() == before, "other disk was changed"


def extract_sparse_partition(disk_path, offset, size, out_path):
    """Extracts a potentially multi-GiB sparse partition into OUT_PATH preserving holes."""
    with open(disk_path, "rb") as source, open(out_path, "wb") as target:
        target.truncate(size)
        position = offset
        while position < offset + size:
            try:
                begin = os.lseek(source.fileno(), position, os.SEEK_DATA)
            except OSError:
                break
            if begin >= offset + size:
                break
            end = min(os.lseek(source.fileno(), begin, os.SEEK_HOLE), offset + size)
            source.seek(begin)
            target.seek(begin - offset)
            while begin < end:
                chunk = source.read(min(1 << 22, end - begin))
                target.write(chunk)
                begin += len(chunk)
            position = end


def check_4part_host_fs(card_path, work, expected_p3_mib):
    """Verifies on the host that a powered-off 4-partition card has valid p3 ext4 (GIZLETVAR)
    and valid p4 exFAT (GIZLETDATA) via e2fsck -fn and fsck.exfat -n."""
    parts, _ = card.partitions(card_path)
    assert "tf1" in parts, f"expected 4-partition card with tf1 p4, got {sorted(parts)}"
    _, p3_off, p3_sz = parts["data"]
    _, p4_off, p4_sz = parts["tf1"]
    assert p3_sz == expected_p3_mib << 20, f"expected p3={expected_p3_mib} MiB, got {p3_sz >> 20} MiB"
    assert p4_off == p3_off + p3_sz, f"p4 offset {p4_off} != p3 end {p3_off + p3_sz}"
    assert p4_sz >= (512 << 20), f"p4 too small: {p4_sz}"

    p3_img = work / "check-p3.ext4"
    p4_img = work / "check-p4.exfat"
    try:
        extract_sparse_partition(card_path, p3_off, p3_sz, p3_img)
        chk3 = subprocess.run(["e2fsck", "-fn", p3_img], capture_output=True, text=True)
        assert chk3.returncode == 0, f"e2fsck -fn failed on p3:\n{chk3.stdout}\n{chk3.stderr}"
        lbl3 = subprocess.run(["blkid", "-p", "-s", "LABEL", "-o", "value", p3_img],
                              check=True, capture_output=True, text=True).stdout.strip()
        assert lbl3 == "GIZLETVAR", f"expected p3 label GIZLETVAR, got {lbl3!r}"
        extract_sparse_partition(card_path, p4_off, p4_sz, p4_img)
        chk4 = subprocess.run(["fsck.exfat", "-n", p4_img], capture_output=True, text=True)
        assert chk4.returncode == 0, f"fsck.exfat -n failed on p4:\n{chk4.stdout}\n{chk4.stderr}"
        lbl4 = subprocess.run(["blkid", "-p", "-s", "LABEL", "-o", "value", p4_img],
                              check=True, capture_output=True, text=True).stdout.strip()
        assert lbl4 == "GIZLETDATA", f"expected p4 label GIZLETDATA, got {lbl4!r}"
    finally:
        p3_img.unlink(missing_ok=True)
        p4_img.unlink(missing_ok=True)
    return parts


def migrate_v2_scenarios(image, kernel_name, flash, flash_card, work):
    """Exercises all TF1 4-partition storage-v2 boot paths and offline 3->4 migration in QEMU:
      1. Path A: Raw 464 MiB image cold-booted on 16 GiB (p3=2 GiB) and 64 GiB (p3=4 GiB) cards.
      2. Path D: Legacy 3-partition 16 GiB card (meta_bg,^resize_inode) without .req stays 3-partition.
      3. Path C pre-flight gate: insufficient p4 space aborts cleanly, deletes .req, logs error, 0 changes.
      4. Path C offline 3->4 migration: shrinks ext4, relabels GIZLETVAR, atomic MBR, mkfs.exfat,
         dual-layer RO /media/tf1 + 0700 /run/gizlet/tf1-rw sandbox enforcement, preserves data & SSH key.
      5. Path B crash recovery: power loss after MBR write before mkfs.exfat recovers cleanly on reboot.
      6. flash.sh --update on a 4-partition card preserves both p3 and p4 completely intact.
    """
    parts, signature = card.partitions(image)
    root = f"PARTUUID={signature:08x}-{parts['root'][0]:02x}"
    kernel = work / "kernel"
    subprocess.run(["mcopy", "-i", f"{image}@@{parts['boot'][1]}", "::" + kernel_name, kernel], check=True)

    # 1. Path A: raw compact 464 MiB image on 16 GiB and 64 GiB sparse disks.
    for gib, expected_p3_mib in ((16, 2048), (64, 4096)):
        fresh = work / f"fresh-{gib}g.img"
        shutil.copyfile(image, fresh)
        os.truncate(fresh, gib << 30)
        with boot(fresh, kernel, root, tools=False) as console:
            console.expect(PROMPT)
            expect_lines(
                console,
                "test \"$(readlink /data)\" = /var/lib/gizlet && echo symlink-ok; "
                "test -f /run/gizlet-tf1.ready && test -d /media/tf1/apps && test -d /media/tf1/shared && echo tf1-ok; "
                "test -f /media/tf1/apps/README.md && cmp -s /usr/lib/gizlet/apps-README.md /media/tf1/apps/README.md && echo apps-readme-ok; "
                "test -f /media/tf1/shared/launcher/README.md && cmp -s /usr/lib/gizlet/launcher-audio-readme.md /media/tf1/shared/launcher/README.md && echo launcher-readme-ok; "
                "test \"$(stat -c %a /run/gizlet/tf1-rw)\" = 700 && echo guard-0700; "
                "(touch /media/tf1/nope 2>/dev/null && echo bad-rw || echo ro-enforced); "
                "printf 'fresh-ok\\n' > /run/gizlet/tf1-rw/mnt/shared/probe.txt && cat /media/tf1/shared/probe.txt",
                b"symlink-ok", b"tf1-ok", b"apps-readme-ok", b"launcher-readme-ok", b"guard-0700", b"ro-enforced", b"fresh-ok",
            )
            console.stop(clean=True)
        check_4part_host_fs(fresh, work, expected_p3_mib)
        if gib == 16:
            # 1b. Path A fresh-card interruption recovery: zero p4 header + leave
            #     gizlet-init-v2.pending on p1 (simulating power loss after MBR write
            #     before mkfs.exfat) and verify next boot recovers without .req.
            fresh_parts, _ = card.partitions(fresh)
            fresh_boot_off = fresh_parts["boot"][1]
            fresh_p4_off = fresh_parts["tf1"][1]
            with fresh.open("r+b") as target:
                target.seek(fresh_p4_off)
                target.write(bytes(65536))
            init_marker = work / "init.pending"
            init_marker.write_text("")
            subprocess.run(["mcopy", "-o", "-i", f"{fresh}@@{fresh_boot_off}", init_marker, "::gizlet-init-v2.pending"], check=True)
            with boot(fresh, kernel, root, tools=False) as console:
                console.expect(PROMPT, timeout=180)
                expect_lines(
                    console,
                    "grep -q 'recovered interrupted fresh-card init: formatted GIZLETDATA' /run/gizlet-boot.log && echo init-recovered; "
                    "test -f /run/gizlet-tf1.ready && test -d /media/tf1/apps && test -d /media/tf1/shared && echo tf1-ready",
                    b"init-recovered", b"tf1-ready",
                )
                console.stop(clean=True)
            check_4part_host_fs(fresh, work, expected_p3_mib)
            fresh_listing = subprocess.run(["mdir", "-b", "-i", f"{fresh}@@{fresh_boot_off}", "::"],
                                           check=True, capture_output=True, text=True).stdout.lower()
            assert "gizlet-init-v2.pending" not in fresh_listing, f"init marker still present: {fresh_listing}"
            print("Path A interruption recovery: unformatted p4 recovered via gizlet-init-v2.pending")
        fresh.unlink()
        print(f"Path A ({gib} GiB raw image): initialized p3={expected_p3_mib} MiB GIZLETVAR + p4 GIZLETDATA exFAT")

    # 2. Construct a realistic legacy 3-partition 16 GiB card (p3 fills all 16 GiB, label GIZLETDATA,
    #    built with the real sdcard.cfg ext4 layout meta_bg,^resize_inode) by flashing a copy of image
    #    with storage-v2 stripped from p1/features so flash.sh stretches p3 to the full 16 GiB.
    legacy_img = work / "legacy-v1-src.img"
    shutil.copyfile(image, legacy_img)
    legacy_feat = work / "legacy-features"
    legacy_feat.write_text("card-inbox\ncard-install\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_img}@@{parts['boot'][1]}", legacy_feat, "::features"], check=True)
    legacy_card = work / "legacy-16g.img"
    subprocess.run(["bash", flash_card, flash, legacy_img, legacy_card, str(16 << 30)], check=True)
    legacy_img.unlink()
    # Now update the card's p1+p2 to the new storage-v2 image (Step 1 of the upgrade flow),
    # leaving p3 stretched across the full 16 GiB as a legacy 3-partition card.
    subprocess.run(["bash", flash_card, "--update", flash, image, legacy_card], check=True)

    # Boot Path D (no .req): verify 3-partition layout is untouched, seed test files & 0600 SSH key.
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT)
        expect_lines(
            console,
            "test ! -e /run/gizlet-tf1.ready && echo no-tf1; "
            "e2label \"$(findmnt -n -o SOURCE /var/lib/gizlet)\" GIZLETDATA && "
            "mkdir -p /var/lib/gizlet/device/settings/ssh /var/lib/gizlet/device/shared/dev.test.app && "
            "printf 'keep-settings\\n' > /var/lib/gizlet/device/settings/keep.txt && "
            "printf 'secret-key\\n' > /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key && "
            "chmod 0600 /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key && "
            "printf 'shared-payload\\n' > /var/lib/gizlet/device/shared/dev.test.app/data.bin && "
            "printf 'profile-save\\n' > /home/save.txt && sync && echo legacy-seeded",
            b"no-tf1", b"legacy-seeded",
        )
        console.stop()
    legacy_parts, _ = card.partitions(legacy_card)
    assert "tf1" not in legacy_parts, f"Path D must not create p4: {legacy_parts}"
    print("Path D: legacy 3-partition 16 GiB card boots untouched without .req")

    # 3. Path C negative pre-flight gate: target_p3_mib=16000 leaves < 512 MiB for p4.
    boot_off = legacy_parts["boot"][1]
    bad_req = work / "bad.req"
    bad_req.write_text("version=1\ntarget_p3_mib=16000\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", bad_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT)
        expect_lines(
            console,
            "test ! -e /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo gate-aborted-cleanly",
            b"gate-aborted-cleanly",
        )
        console.stop()
    assert "tf1" not in card.partitions(legacy_card)[0], "aborted migration must not modify MBR"
    req_listing = subprocess.run(["mdir", "-b", "-i", f"{legacy_card}@@{boot_off}", "::"],
                                 check=True, capture_output=True, text=True).stdout.lower()
    assert "gizlet-migrate-v2.req" not in req_listing, f"aborted .req still present: {req_listing}"
    mig_log = subprocess.run(["mtype", "-i", f"{legacy_card}@@{boot_off}", "::gizlet-migrate-v2.log"],
                             check=True, capture_output=True, text=True).stdout
    assert "status=error" in mig_log and "reason=insufficient_disk_space" in mig_log, mig_log
    print("Path C gate: insufficient p4 space rejected cleanly with 0 modifications")

    # 4. Path C happy path: offline shrink p3 (16 GiB -> 2 GiB), atomic MBR, mkfs.exfat, Stage 5 migration, sandbox checks.
    good_req = work / "good.req"
    good_req.write_text("version=1\ntarget_p3_mib=2048\nuuid=cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", good_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT, timeout=300)
        expect_lines(
            console,
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo stage5-done; "
            "cat /media/tf1/shared/dev.test.app/data.bin; "
            "test ! -e /var/lib/gizlet/device/shared/dev.test.app && echo old-shared-removed; "
            "cat /var/lib/gizlet/device/settings/keep.txt; "
            "cat /home/save.txt; "
            "test \"$(stat -c %a /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key)\" = 600 && "
            "cat /var/lib/gizlet/device/settings/ssh/ssh_host_ed25519_key; "
            "test -x /var/lib/gizlet/device/runtime/1/bin/gizlet-run && echo rt1-ok; "
            "setpriv --reuid=20000 --regid=1000 --clear-groups sh -c "
            "'ls /run/gizlet/tf1-rw/mnt 2>/dev/null && echo leak-rw || echo tf1-rw-denied; "
            "touch /media/tf1/evil 2>/dev/null && echo leak-root || echo root-ro; "
            "touch /media/tf1/apps/evil 2>/dev/null && echo leak-apps || echo apps-ro'",
            b"stage5-done", b"shared-payload", b"old-shared-removed",
            b"keep-settings", b"profile-save", b"secret-key", b"rt1-ok",
            b"tf1-rw-denied", b"root-ro", b"apps-ro",
        )
        console.stop(clean=True)
    migrated_parts = check_4part_host_fs(legacy_card, work, 2048)
    post_mig_listing = subprocess.run(["mdir", "-b", "-i", f"{legacy_card}@@{boot_off}", "::"],
                                      check=True, capture_output=True, text=True).stdout.lower()
    assert "gizlet-migrate-v2.req" not in post_mig_listing, f"completed .req still present: {post_mig_listing}"
    post_mig_log = subprocess.run(["mtype", "-i", f"{legacy_card}@@{boot_off}", "::gizlet-migrate-v2.log"],
                                  check=True, capture_output=True, text=True).stdout
    assert "status=ok" in post_mig_log, post_mig_log
    print("Path C (16 GiB legacy -> 4-part): shrunk p3 to 2048 MiB, formatted p4 exFAT, Stage 5+6 & sandbox verified")

    # 5a. Path B crash recovery (dirty existing exFAT during Stage 5): NEVER reformat!
    #     Flip VolumeFlags dirty bit (0x0002 at offset 0x6A) in the main exFAT boot sector
    #     and update the 11-sector boot checksum so fsck.exfat -n flags the volume dirty,
    #     restore status=stage4_ok + .req, and verify fsck.exfat -p repairs WITHOUT wiping
    #     already-migrated files on p4!
    p4_off = migrated_parts["tf1"][1]
    with legacy_card.open("r+b") as target:
        target.seek(p4_off)
        boot_region = bytearray(target.read(12 * 512))
        flags = int.from_bytes(boot_region[0x6A:0x6C], "little") | 0x0002
        boot_region[0x6A:0x6C] = flags.to_bytes(2, "little")
        # Recompute exFAT 11-sector boot checksum (skipping VolumeFlags 0x6A..0x6B & PercentInUse 0x70).
        checksum = 0
        for idx in range(11 * 512):
            if idx in (0x6A, 0x6B, 0x70):
                continue
            checksum = ((((checksum & 1) << 31) | (checksum >> 1)) + boot_region[idx]) & 0xFFFFFFFF
        ck_bytes = checksum.to_bytes(4, "little")
        boot_region[11 * 512 : 12 * 512] = ck_bytes * (512 // 4)
        target.seek(p4_off)
        target.write(boot_region)
    stage4_log = work / "stage4.log"
    stage4_log.write_text("status=stage4_ok\ntarget_p3_mib=2048\n")
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", stage4_log, "::gizlet-migrate-v2.log"], check=True)
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", good_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT, timeout=180)
        expect_lines(
            console,
            "(grep -q 'formatted GIZLETDATA' /run/gizlet-boot.log && echo bad-reformat || echo preserved-exfat); "
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo stage5-resumed; "
            "cat /media/tf1/shared/dev.test.app/data.bin",
            b"preserved-exfat", b"stage5-resumed", b"shared-payload",
        )
        console.stop(clean=True)
    check_4part_host_fs(legacy_card, work, 2048)
    print("Path B dirty exFAT recovery: preserved migrated files without reformatting")

    # 5b. Path B crash recovery (truly unformatted p4 before mkfs.exfat): zero p4 header,
    #     remove gizlet-migrate-v2.log (no status=stage4_ok), keep .req -> formats cleanly.
    with legacy_card.open("r+b") as target:
        target.seek(p4_off)
        target.write(bytes(65536))
    subprocess.run(["mdel", "-i", f"{legacy_card}@@{boot_off}", "::gizlet-migrate-v2.log"], check=True)
    subprocess.run(["mcopy", "-o", "-i", f"{legacy_card}@@{boot_off}", good_req, "::gizlet-migrate-v2.req"], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT, timeout=180)
        expect_lines(
            console,
            "grep -q 'recovered interrupted storage-v2 migration: formatted GIZLETDATA' /run/gizlet-boot.log && echo recovered; "
            "test -f /run/gizlet-tf1.ready && test ! -e /run/gizlet-migrate-v2.stage5 && echo stage5-finished; "
            "printf 'survives-update\\n' > /run/gizlet/tf1-rw/mnt/shared/keep.txt && "
            "printf 'stale-apps-readme\\n' > /run/gizlet/tf1-rw/mnt/apps/README.md && "
            "printf 'stale-readme\\n' > /run/gizlet/tf1-rw/mnt/shared/launcher/README.md && "
            "printf 'custom-bgm\\n' > /run/gizlet/tf1-rw/mnt/shared/launcher/bgm.mp3 && "
            "sync && cat /media/tf1/shared/keep.txt",
            b"recovered", b"stage5-finished", b"survives-update",
        )
        console.stop(clean=True)
    check_4part_host_fs(legacy_card, work, 2048)
    print("Path B crash recovery: interrupted post-MBR boot recovered mkfs.exfat cleanly")

    # 6. flash.sh --update on the 4-partition card keeps both p3 and p4 intact,
    #    force-updates shared/launcher/README.md and leaves user files in shared/launcher/ untouched.
    subprocess.run(["bash", flash_card, "--update", flash, image, legacy_card], check=True)
    with boot(legacy_card, kernel, root, tools=False) as console:
        console.expect(PROMPT)
        expect_lines(
            console,
            "cat /var/lib/gizlet/device/settings/keep.txt; cat /media/tf1/shared/keep.txt; "
            "cmp -s /usr/lib/gizlet/apps-README.md /media/tf1/apps/README.md && echo apps-readme-refreshed; "
            "cmp -s /usr/lib/gizlet/launcher-audio-readme.md /media/tf1/shared/launcher/README.md && echo readme-refreshed; "
            "cat /media/tf1/shared/launcher/bgm.mp3",
            b"keep-settings", b"survives-update", b"apps-readme-refreshed", b"readme-refreshed", b"custom-bgm",
        )
        console.stop(clean=True)
    check_4part_host_fs(legacy_card, work, 2048)
    legacy_card.unlink()
    print("4-partition flash.sh --update preserved both p3 and p4 intact")


if __name__ == "__main__":
    bun_bin = None
    positional = []
    idx = 1
    while idx < len(sys.argv):
        if sys.argv[idx] == "--bun" and idx + 1 < len(sys.argv):
            bun_bin = Path(sys.argv[idx + 1]).resolve()
            idx += 2
        else:
            positional.append(sys.argv[idx])
            idx += 1
    assert bun_bin is not None and bun_bin.is_file(), "missing --bun path"
    with tempfile.TemporaryDirectory(dir=os.environ.get("TEST_TMPDIR")) as temp:
        temp_path = Path(temp)
        TEST_TOOLS_IMAGE = build_test_tools_image(bun_bin, temp_path)
        common = (Path(positional[0]).resolve(), positional[1], positional[2], positional[3], Path(positional[4]))
        if len(positional) == 6 and positional[5] == "print":
            print_scenarios(*common[:4], temp_path)
        elif len(positional) == 6 and positional[5] == "inbox":
            inbox_scenarios(*common, temp_path)
            direct_install_scenarios(*common[:4], temp_path)
        elif len(positional) == 6 and positional[5] == "migrate_v2":
            migrate_v2_scenarios(*common[:4], temp_path)
        elif len(positional) == 6 and positional[5] == "os_ota":
            os_base_ota_scenarios(*common, temp_path)
        elif len(positional) == 6:
            ota_scenarios(*common, Path(positional[5]), temp_path)
        else:
            # Only the boot suite's services listen on the socket helper.
            SOCK_LISTEN_BIN = build_sock_listen_bin(temp_path)
            scenarios(*common, temp_path)
