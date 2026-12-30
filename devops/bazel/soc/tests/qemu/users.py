"""Apps and services running as their own users, and the owners and modes that depend on it."""


from .guest import UNPRIVILEGED_INSTALL_TIMEOUT_SECONDS, expect_lines, guest_json, mount_test_tools, send
from .packages import ROOTFS_APP, rootfs_app, service_gzl, shell_app
from .inputs import USER_A, check_uinput_broker
from .services import SERVICE, SERVICE_UNIT

GONE = "dev.gizlet.test-gone"

USER_B = "dev.gizlet.test-user-b"
USER_C = "dev.gizlet.test-user-c"

NET_SERVICE = "dev.gizlet.test-net"
NET_UNIT = f"gizlet-service-{NET_SERVICE}.service"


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
