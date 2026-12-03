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
    systemd-mount) printf '%s\n' "$@"; exit ;;
esac

script=$1
FIXTURE=$(mktemp -d)
export FIXTURE
trap 'rm -rf "$FIXTURE"' EXIT
mkdir -p "$FIXTURE/bin" "$FIXTURE/types"
for tool in readlink findmnt blkid mountpoint systemd-mount; do
    ln -s "$(cd "$(dirname "$0")" && pwd)/${0##*/}" "$FIXTURE/bin/$tool"
done
PATH=$FIXTURE/bin:$PATH
ROOT_PART=mmcblk1p2
export ROOT_PART PATH
for pair in ff370000:mmcblk1 ff380000:mmcblk2 ff390000:mmcblk0; do
    disk=$FIXTURE/controllers/${pair%:*}.mmc/mmc_host/mmc/${pair#*:}
    mkdir -p "$disk"
    echo 8192 > "$disk/size"
    for partition in 1 2; do
        name=${pair#*:}p$partition
        mkdir "$disk/$name"
        echo "$partition" > "$disk/$name/partition"
        echo "$((partition * 1024))" > "$disk/$name/size"
        echo ext4 > "$FIXTURE/types/$name"
    done
done
mount_disk() { /bin/sh "$script" "$1" "$FIXTURE/map" "$FIXTURE/legacy-map"; }
[ -z "$(mount_disk mmcblk1p1)" ]
[ -z "$(mount_disk mmcblk2p1)" ]
mount_disk mmcblk2p2 > "$FIXTURE/args"
grep -qx /media/tf2 "$FIXTURE/args"
grep -qx /dev/mmcblk2p2 "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime' "$FIXTURE/args"
mount_disk mmcblk0p1 > "$FIXTURE/args"
grep -qx /media/emmc/p1 "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,ro,noload' "$FIXTURE/args"
echo 'tf2=/media/previous' > "$FIXTURE/legacy-map"
mount_disk mmcblk2p2 | grep -qx /media/previous
echo 'tf2=/media/games' > "$FIXTURE/map"
echo 'emmc=/media/internal' >> "$FIXTURE/map"
mount_disk mmcblk2p2 | grep -qx /media/games
mount_disk mmcblk0p2 | grep -qx /media/internal/p2
ROOT_PART=mmcblk0p2
[ -z "$(mount_disk mmcblk0p1)" ]
rm "$FIXTURE/types/mmcblk2p1" "$FIXTURE/types/mmcblk2p2"
echo exfat > "$FIXTURE/types/mmcblk2"
mount_disk mmcblk2 | grep -qx /media/games
echo 'tf2=/media/../etc' > "$FIXTURE/map"
if mount_disk mmcblk2; then exit 1; fi
