"""The boot suite: first boot, recovery, apps, services, profiles and invalid boot entries."""

import hashlib
import os
import shutil
import subprocess

import card

from .guest import CARD_EXPANSION_TIMEOUT_SECONDS, PROMPT, TEST_TOOLS_DIR, boot, expect_lines, guest_json, send
from .card_files import data_partition, set_fat_dirty
from .packages import rootfs_image, runner_fixtures
from .remote import check_ssh
from .store import check_apps, check_store
from .system_ui import check_system_ui
from .inputs import check_inputd
from .services import check_services, check_services_after_reboot, check_services_gone
from .users import check_layout_fixed, check_unprivileged, make_layout_old
from .profiles import check_profiles
from .sound import check_pcm_playback
from .runtime import check_runtime_after_reboot, check_runtime_reload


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
    # CLI's `session` (launcher/crates/session/src/handoff.rs), which this stand-in leaves to the image's own CLI.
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
        expect_lines(console, "udevadm verify --no-style /usr/lib/udev/rules.d/90-gizlet-usb-storage.rules "
                              "/usr/lib/udev/rules.d/91-gizlet-disks.rules /usr/lib/udev/rules.d/90-*-disks.rules && "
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
