#!/bin/sh
# Disposable app for desktop_guard_test.py. Only runs after the real UID drop.
set -eu
mode="${1:-guarded-launcher}"
echo entry-started
scope="/sys/fs/cgroup/system.slice/gizlet-desktop-${GIZLET_APP_ID}.scope"
[ "$(id -u)" -ge 20000 ] && [ "$(id -u)" -le 59999 ] || exit 11
[ "${GIZLET_DESKTOP_GUARD:-}" = 1 ]
[ "${GIZLET_DESKTOP_CGROUP:-}" = "$scope" ]
[ "${GIZLET_DESKTOP_PRESSURE:-}" = /run/gizlet/desktop-pressure ]
[ "${GIZLET_DESKTOP_MEDIA:-}" = /run/gizlet/desktop-media ]
[ "$(cat /proc/self/cgroup)" = "0::${scope#/sys/fs/cgroup}/desktop" ]
[ "$(cat /run/gizlet/desktop-pressure)" = normal ]
[ -d /run/gizlet/desktop-media/shared ]
if [ "$mode" = guarded-launcher ]; then
    [ -z "${GIZLET_DESKTOP_USERNS_FD:-}" ]
    [ -z "${GIZLET_ROOTFS:-}" ]
else
    [ "$(cat "$GIZLET_ROOTFS/hello.txt")" = from-rootfs ]
    [ -n "${GIZLET_DESKTOP_USERNS_FD:-}" ]
    [ -e "/proc/self/fd/$GIZLET_DESKTOP_USERNS_FD" ]
fi
for key in memory.high memory.max memory.swap.max pids.max cgroup.procs cgroup.kill desktop/cgroup.procs; do
    [ ! -w "$scope/$key" ]
done
high=$(cat "$scope/memory.high")
max=$(cat "$scope/memory.max")
[ "$high" -gt 0 ] && [ "$high" -le 629145600 ] || exit 12
[ "$max" -gt "$high" ] && [ "$max" -le 786432000 ] || exit 13
[ "$(cat "$scope/memory.swap.max")" -le 67108864 ]
[ "$(cat "$scope/pids.max")" -eq 384 ]
[ "$(cat "$scope/memory.oom.group")" -eq 0 ]
# The host checks its own child scopes. Their directories may be mode 0700.
[ "$(cat "$scope/memory.current")" -gt 0 ]
[ "$PWD" = "$GIZLET_APP_DIR" ]
[ "$HOME" = "$GIZLET_SAVE_DIR/.home" ]
[ "$(stat -c %a "$HOME")" = 700 ]
[ "$(umask)" = 0077 ]
for public in /home /run/gizlet/profile/home; do
    [ ! -w "$public" ]
    # /home has stacked mounts. Check the exact one opened by the app.
    exec 7< "$public"
    mid=$(awk '$1 == "mnt_id:" {print $2}' /proc/$$/fdinfo/7)
    options=$(awk -v id="$mid" '$1 == id {print $6}' /proc/$$/mountinfo)
    exec 7<&-
    echo "public-home $public $mid $options"
    for flag in ro nosuid nodev noexec; do
        case ",$options," in *",$flag,"*) ;; *) exit 19 ;; esac
    done
done
cd "$GIZLET_SAVE_DIR"
echo guarded-entry
case "$mode" in
    guarded-launcher)
        [ "$GIZLET_SHARED_DIR" = "/media/tf1/shared/${GIZLET_APP_ID}" ]
        echo guarded-launcher-ok
        ;;
    ordinary)
        echo durable > saved
        echo personal > "$HOME/note"
        [ "$(stat -c %a "$HOME/note")" = 600 ]
        [ "$GIZLET_SHARED_DIR" = "/media/tf1/shared/${GIZLET_APP_ID}" ]
        [ ! -w /media/tf1/shared ]
        [ ! -e /media/tf1/shared/launcher ]
        echo exchange > "$GIZLET_SHARED_DIR/document"
        ;;
    relaunch)
        [ "$(cat saved)" = durable ]
        [ "$(cat "$HOME/note")" = personal ]
        [ "$(cat "$GIZLET_SHARED_DIR/document")" = exchange ]
        echo saved-state-intact
        ;;
    assets)
        [ "$GIZLET_APP_DIR" = "/run/gizlet-app-view/${GIZLET_APP_ID}" ]
        [ "$(cat "$GIZLET_APP_DIR/art/paper.txt")" = hosted ]
        [ "$(cat "$GIZLET_ASSET_ART_PATH/paper.txt")" = hosted ]
        [ "$(cat "$GIZLET_APP_DIR/manual/note.txt")" = manual ]
        [ "$(cat "$GIZLET_ASSET_NOTE_PATH")" = manual ]
        [ ! -w "$GIZLET_ASSET_NOTE_PATH" ]
        [ ! -w "$GIZLET_ASSET_ART_PATH/paper.txt" ]
        [ ! -e /media/.desktop-assets ]
        [ ! -e /media/tf1/note.txt ]
        [ -z "${_GIZLET_MOUNT_SPEC:-}" ]
        [ ! -e /media/tf1/shared/launcher ]
        [ ! -e /media/tf1/apps/README.md ]
        [ "$(cat "$GIZLET_SHARED_DIR/document")" = exchange ]
        [ "$(cat saved)" = durable ]
        [ "$(cat "$HOME/note")" = personal ]
        echo assets-isolated
        ;;
    detached)
        # One independent session must see the TERM request. A different
        # one ignores it, so the test must pass through the 3 s deadline.
        # shellcheck disable=SC2016  # Expand the child shell's own PID and arguments.
        setsid sh -ec '
            trap "echo received > term; exit 0" TERM
            echo ready > listening
            for i in $(seq 14); do sleep 1 || :; done
        ' &
        # A separate session with a child. Mark the root before forking,
        # as an application launcher can do without access to cgroupfs.
        # shellcheck disable=SC2016  # Expand the child shell's own PID and arguments.
        setsid sh -ec '
            trap "" HUP TERM
            printf gzl-work > /proc/self/comm
            for i in $(seq 40); do
                read -r path < /proc/self/cgroup
                case "$path" in
                    0::/system.slice/gizlet-desktop-*.scope/work-*)
                        leaf=/sys/fs/cgroup${path#0::}
                        [ ! -w "$leaf/memory.oom.group" ]
                        [ ! -w "$leaf/memory.max" ]
                        [ "$(cat /proc/self/cgroup)" = "$path" ]
                        sleep 14 &
                        echo "$$ $!" > detached
                        wait
                        exit 0 ;;
                esac
                sleep 0.1
            done
            exit 15
        ' &
        for _ in $(seq 50); do
            if [ -s detached ] && [ -s listening ]; then
                cut -d ' ' -f 1 /proc/uptime > leaving
                echo detached-ready
                # The leader exits first. Its orphaned session must die at
                # the original three-second deadline, not on a second timer.
                exit 0
            fi
            sleep 0.1
        done
        exit 16
        ;;
    clean-logout)
        # Compositor stops right before the native entry exits 0: must report Closed, not Critical.
        sh -ec 'printf weston > /proc/self/comm; sleep 1; exit 0' &
        wait
        sleep 0.4
        exit 0
        ;;
    teardown-race)
        # Compositor stops right before the native entry exits non-zero: must report Failed, not Critical.
        sh -ec 'printf weston > /proc/self/comm; sleep 1; exit 0' &
        wait
        sleep 0.4
        exit 1
        ;;
    display-exit)
        # A short-lived display process and a still-live native entry.
        # Both are unprivileged. The watchdog must stop the latter after the 2 s grace window.
        sh -ec 'printf weston > /proc/self/comm; sleep 2; exit 0' &
        sleep 12
        echo missed-display-exit
        exit 17
        ;;
    *) exit 18 ;;
esac
