#!/bin/sh
# The launcher's boot entry: starts bin/gizlet-launcher beside this script
# against Gizlet runtime 1, whose loader, raylib and Mesa it uses.
#
# Apps get the screen in turn, run by `bin/cli session`: to start one, the
# launcher writes its ID to /run/gizlet-launch and quits (so does `gizlet start
# ID` over ssh), and the session runs the app with `bin/cli run ID` and starts
# the launcher again when it exits. A profile may name a launcher of its own
# (launcher = ID in its settings.ini): the built-in Launcher hands it the screen
# at boot, and the apps it opens come back to it (see launcher/crates/session/src/handoff.rs).
# Without a request, the launcher's exit ends the entry (and boot-session opens
# the serial recovery shell). While an app runs, pressing Home (FN) ends it.
# Services are system units, not children of this script, and keep running
# throughout.
#
# Between the two, the LCD shows the kernel's text console. It is cleared
# once here, with its cursor hidden, so a switch shows black rather than old
# boot messages; the kernel prints none there on cards whose boot.scr leaves
# out tty0, and only serious ones after boot on older cards (sysctl.d).
#
# An app that goes to the background from the FN system menu keeps running in
# its own scope; `cli run` returns, and the launcher starts again here. Opening
# it again brings that process forward (see the launcher's README).
# While the boot splash runs (its socket exists) the console is the splash's:
# it clears the console itself when the Launcher asks it to finish.
dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd) || exit 1
# A custom boot.ini wrapper may invoke launcher-release without PATH in environ.
# dash uses an internal non-exported default PATH, so export the standard system
# directories explicitly before executing child binaries (cli / gizlet-launcher).
for sysdir in /usr/sbin /usr/bin /sbin /bin; do
    case ":${PATH-}:" in
        *:"$sysdir":*) ;;
        *) PATH="${PATH:+$PATH:}$sysdir" ;;
    esac
done
export PATH
# Older cards start with HOME=/home. Keep root's configuration separate on every base.
if [ "$(id -u)" -eq 0 ]; then
    root_home=/run/gizlet/root
    [ -d /run/gizlet ] || { mkdir -p /run/gizlet && chmod 0755 /run/gizlet; }
    [ ! -L "$root_home" ] || rm -f "$root_home"
    [ -d "$root_home" ] || mkdir "$root_home"
    chown 0:0 "$root_home" && chmod 0700 "$root_home"
    export HOME=$root_home XDG_CONFIG_HOME=$root_home/.config XDG_DATA_HOME=$root_home/.local/share \
        XDG_STATE_HOME=$root_home/.local/state
    unset XDG_CACHE_HOME XDG_CONFIG_DIRS XDG_DATA_DIRS
fi
launcher=$dir/bin/gizlet-launcher
cli=$dir/bin/cli
if [ -f "$dir/manifest" ]; then
    read -r _ GIZLET_RUNNING_LAUNCHER _ < "$dir/manifest"
else
    GIZLET_RUNNING_LAUNCHER=factory
fi
export GIZLET_RUNNING_LAUNCHER
runtime_runner() {
    readlink -e /run/gizlet-ota-runtime/bin/gizlet-run ||
        readlink -e /var/lib/gizlet/device/runtime/1-current/bin/gizlet-run ||
        readlink -e /data/device/runtime/1-current/bin/gizlet-run ||
        readlink -e /var/lib/gizlet/device/runtime/1/bin/gizlet-run ||
        printf '%s\n' /data/device/runtime/1/bin/gizlet-run
}
# Daemons run through the raylib/Mesa-free CLI while still resolving Runtime 1's
# libasound / GStreamer when needed, saving 15–20 MiB RAM vs mapping Mesa. The
# system UI service draws with raylib's font and image loaders, so the volume
# keys' listener that older base systems start (--volume-keys DEVICE) is the
# Launcher's program, as --system-ui is.
case ${1-} in
    --castd) exec "$(runtime_runner)" "$cli" "$@" ;;
    --inputd) exec "$cli" inputd serve ;;
esac
# Options such as --probe pass straight through.
[ $# -eq 0 ] || exec "$(runtime_runner)" "$launcher" "$@"
# The system UI service (on older base systems, the volume keys' listener)
# starts with the Launcher release the boot selected. The first start after a
# system update runs a newer Launcher, chosen after that service started:
# restart it once to run this release, whose sockets and lines match this
# Launcher's. It tells which release it runs in its environment.
for unit in gizlet-system-ui.service gizlet-inputd.service gizlet-ota-volume-keys.service \
    $(systemctl list-units --plain --no-legend --type=service 'gizlet-volume-keys@*' 2>/dev/null | cut -d ' ' -f 1); do
    pid=$(systemctl show -P MainPID "$unit" 2>/dev/null) || continue
    [ "${pid:-0}" -gt 0 ] 2>/dev/null && [ -r "/proc/$pid/environ" ] || continue
    running=$(tr '\0' '\n' < "/proc/$pid/environ" 2>/dev/null | sed -n 's/^GIZLET_RUNNING_LAUNCHER=//p')
    [ "$running" != "$GIZLET_RUNNING_LAUNCHER" ] || continue
    echo "Gizlet launcher: $unit runs ${running:-an older Launcher}, restarting it for $GIZLET_RUNNING_LAUNCHER"
    case $unit in
        # Started below with this release's path.
        gizlet-ota-volume-keys.service) systemctl stop "$unit" || : ;;
        *) systemctl restart --no-block "$unit" || : ;;
    esac
done
# Base systems from before the system UI service ran the volume keys'
# listener per device; older ones not at all, so it runs here for the session.
if [ ! -e /usr/lib/systemd/system/gizlet-volume-keys@.service ] &&
    [ ! -e /usr/lib/systemd/system/gizlet-system-ui.service ]; then
    for device in /sys/class/input/event*; do
        [ -r "$device/device/name" ] || continue
        read -r name < "$device/device/name"
        [ "$name" = gpio-keys-vol ] || continue
        node=/dev/input/${device##*/}
        if systemctl is-active --quiet gizlet-ota-volume-keys.service ||
            systemd-run --quiet --collect --unit=gizlet-ota-volume-keys \
                --property=Restart=on-failure --property=RestartSec=2 \
                "$dir/start" --volume-keys "$node"; then
            export GIZLET_VOLUME_KEYS_DEVICE="$node"
        fi
        break
    done
fi
if [ ! -S /run/gizlet-splash.sock ]; then
    printf '\033[2J\033[H\033[?25l' 2>/dev/null > /dev/tty1 || :
fi
rm -f /run/gizlet-launcher-return.json
# Pure OTA compatibility: on older cards without baked gizlet-inputd.service in rootfs,
# start gizlet-inputd via transient systemd-run before the Launcher/session launches.
"$cli" inputd ensure || :
# The CLI's session takes the loop from here (launcher/crates/session/src/handoff.rs): each turn it
# resolves gizlet-run again (an update's trial runtime first) and, while a system update
# is on trial, runs the Launcher under gizlet-ota-boot supervise, as this script did.
exec "$cli" session --launcher "$launcher"
