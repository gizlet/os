"""ssh, Remote Connection's Wi-Fi Access and what of them survives a reboot."""

import json
import os
import subprocess
import time

from .guest import PROMPT, boot, expect_lines, free_port, mount_test_tools, send
from .packages import gzl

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
        # sshd tears down dead peers (~90 s), gizlet-ssh-inhibit holds a standard
        # systemd-logind `sleep` inhibitor while an SSH session is open, and
        # explicit `systemd-inhibit --what=idle` is exposed on BlockInhibited.
        inhibit_check = run_ssh_retry(
            "ssh logind inhibitor check",
            lambda: subprocess.run(
                [
                    client,
                    "root@127.0.0.1",
                    "sshd -T | grep -E '^(clientaliveinterval|clientalivecountmax) ' | sort; "
                    "for i in $(seq 30); do "
                    "systemctl -q is-active gizlet-ssh-inhibit.service && "
                    "busctl get-property org.freedesktop.login1 /org/freedesktop/login1 "
                    "org.freedesktop.login1.Manager BlockInhibited | grep -q sleep && break; "
                    "sleep 0.5; done; "
                    "systemctl is-active gizlet-ssh-inhibit.service; "
                    "busctl get-property org.freedesktop.login1 /org/freedesktop/login1 "
                    "org.freedesktop.login1.Manager BlockInhibited; "
                    "busctl call org.freedesktop.login1 /org/freedesktop/login1 "
                    "org.freedesktop.login1.Manager ListInhibitors; "
                    "systemd-inhibit --what=idle --who=qemu-test --why=idle-check -- "
                    "busctl get-property org.freedesktop.login1 /org/freedesktop/login1 "
                    "org.freedesktop.login1.Manager BlockInhibited",
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=90,
            ),
        )
        assert "clientalivecountmax 3\n" in inhibit_check.stdout, inhibit_check.stdout + inhibit_check.stderr
        assert "clientaliveinterval 30\n" in inhibit_check.stdout, inhibit_check.stdout + inhibit_check.stderr
        assert "\nactive\n" in inhibit_check.stdout, f"gizlet-ssh-inhibit inactive: {inhibit_check.stdout!r} {inhibit_check.stderr!r}"
        assert "Active SSH session" in inhibit_check.stdout and "sleep" in inhibit_check.stdout, inhibit_check.stdout
        assert "idle" in inhibit_check.stdout.splitlines()[-1], inhibit_check.stdout
        console.command("rm /home/payload")
        # Once all SSH sessions close, gizlet-ssh-inhibit releases its sleep lock
        # while remaining active alongside ssh.service.
        expect_lines(
            console,
            "for i in $(seq 30); do "
            "busctl call org.freedesktop.login1 /org/freedesktop/login1 "
            "org.freedesktop.login1.Manager ListInhibitors | grep -q 'Active SSH session' || break; "
            "sleep 0.5; done; "
            "systemctl is-active gizlet-ssh-inhibit.service; "
            "busctl call org.freedesktop.login1 /org/freedesktop/login1 "
            "org.freedesktop.login1.Manager ListInhibitors | grep -F 'Active SSH session' || echo no-ssh-lock",
            b"active",
            b"no-ssh-lock",
        )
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
        console.enter("systemctl is-active ssh gizlet-ssh-inhibit iwd; /usr/lib/gizlet/gizlet-switch ssh")
        console.expect(b"\r\ninactive\r\ninactive\r\ninactive\r\noff\r\n")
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
        console.enter("sleep 5; systemctl is-active ssh gizlet-ssh-inhibit iwd systemd-resolved; /usr/lib/gizlet/gizlet-switch wifi; /usr/lib/gizlet/gizlet-switch timezone")
        console.expect(b"\r\ninactive\r\ninactive\r\ninactive\r\ninactive\r\noff\r\nAmerica/New_York\r\n")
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
