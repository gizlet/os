#!/bin/sh
set -eu

case ${0##*/} in
    readlink)
        device=${2##*/}
        if [ "$device" = 179:1 ]; then device=$ROOT_PART; fi
        find "$FIXTURE/controllers" -name "$device" -type d
        exit ;;
    findmnt)
        [ "$1" = -nro ] || exit 1
        echo 179:1
        exit ;;
    blkid)
        for arg do device=${arg##*/}; done
        [ -f "$FIXTURE/types/$device" ] && cat "$FIXTURE/types/$device"
        exit ;;
    mountpoint) exit 1 ;;
    udevadm) cat "$FIXTURE/roles/${5##*/}"; exit ;;
    systemd-mount) printf '%s\n' "$@"; exit ;;
esac

script=$1
FIXTURE=$(mktemp -d "${TEST_TMPDIR:-${TMPDIR:-/tmp}}/gizlet-mount.XXXXXX")
export FIXTURE
trap 'rm -rf "$FIXTURE"' EXIT
mkdir -p "$FIXTURE/bin" "$FIXTURE/types" "$FIXTURE/roles"
for tool in readlink findmnt blkid mountpoint udevadm systemd-mount; do
    ln -s "$(cd "$(dirname "$0")" && pwd)/${0##*/}" "$FIXTURE/bin/$tool"
done
PATH=$FIXTURE/bin:$PATH
ROOT_PART=mmcblk1p2
export ROOT_PART PATH
for pair in system:mmcblk1 tf2:mmcblk2 emmc:mmcblk0; do
    disk=$FIXTURE/controllers/${pair#*:}
    mkdir -p "$disk"
    echo "${pair%:*}" > "$FIXTURE/roles/${pair#*:}"
    echo 8192 > "$disk/size"
    for partition in 1 2; do
        name=${pair#*:}p$partition
        mkdir "$disk/$name"
        echo "$partition" > "$disk/$name/partition"
        echo "$((partition * 1024))" > "$disk/$name/size"
        echo ext4 > "$FIXTURE/types/$name"
        echo "${pair%:*}" > "$FIXTURE/roles/$name"
    done
done
mount_disk() { /bin/sh "$script" "$1" "$FIXTURE/map" "$FIXTURE/legacy-map"; }
[ -z "$(mount_disk mmcblk1p1)" ]
[ -z "$(mount_disk mmcblk2p1)" ]
mount_disk mmcblk2p2 > "$FIXTURE/args"
grep -qx /media/tf2 "$FIXTURE/args"
grep -qx /dev/mmcblk2p2 "$FIXTURE/args"
grep -qx -- '--property=LazyUnmount=yes' "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime' "$FIXTURE/args"
mount_disk mmcblk0p1 > "$FIXTURE/args"
grep -qx /media/emmc/p1 "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,ro,noload' "$FIXTURE/args"
if [ "${script##*/}" = r36-mount-disk ]; then
    echo 'tf2=/media/previous' > "$FIXTURE/legacy-map"
    mount_disk mmcblk2p2 | grep -qx /media/previous
fi
echo 'tf2=/media/games' > "$FIXTURE/map"
echo 'emmc=/media/internal' >> "$FIXTURE/map"
mount_disk mmcblk2p2 | grep -qx /media/games
mount_disk mmcblk0p2 | grep -qx /media/internal/p2
ROOT_PART=mmcblk0p2
[ -z "$(mount_disk mmcblk0p1)" ]
rm "$FIXTURE/types/mmcblk2p1" "$FIXTURE/types/mmcblk2p2"
echo exfat > "$FIXTURE/types/mmcblk2"
mount_disk mmcblk2 > "$FIXTURE/args"
grep -qx /media/games "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,gid=19999,fmask=0113,dmask=0002,iocharset=utf8,errors=remount-ro' "$FIXTURE/args"
# The exchange group must never appear on internal eMMC.
echo vfat > "$FIXTURE/types/mmcblk0p1"
ROOT_PART=mmcblk1p2
mount_disk mmcblk0p1 | grep -qx -- '--options=nosuid,nodev,noexec,noatime,ro,fmask=0022,dmask=0022,utf8,errors=remount-ro'
echo 'tf2=/media/../etc' > "$FIXTURE/map"
if mount_disk mmcblk2; then exit 1; fi
