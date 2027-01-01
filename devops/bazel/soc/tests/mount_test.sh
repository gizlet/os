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
        if [ -f "$FIXTURE/blkid_rc/$device" ]; then
            read -r rc < "$FIXTURE/blkid_rc/$device"
            exit "$rc"
        fi
        [ -f "$FIXTURE/types/$device" ] && cat "$FIXTURE/types/$device"
        exit ;;
    mountpoint) exit 1 ;;
    udevadm)
        [ "$3" = "--property=GIZLET_DISK_ROLE" ] || exit 2
        cat "$FIXTURE/roles/${5##*/}"
        exit ;;
    systemd-escape)
        for arg do path=$arg; done
        printf '%s.mount\n' "$(printf '%s' "${path#/}" | tr '/' '-')"
        exit ;;
    systemctl)
        printf '%s\n' "$*" >> "$FIXTURE/systemctl.log"
        exit 0 ;;
    systemd-mount)
        if [ -f "$FIXTURE/fail_rw_once" ]; then
            case "$*" in
                *,ro,*|*=ro,*|*,ro) ;;
                *)
                    rm -f "$FIXTURE/fail_rw_once"
                    exit 32 ;;
            esac
        fi
        printf '%s\n' "$@"
        exit ;;
esac

script=$1
FIXTURE=$(mktemp -d "${TEST_TMPDIR:-${TMPDIR:-/tmp}}/gizlet-mount.XXXXXX")
export FIXTURE
trap 'rm -rf "$FIXTURE"' EXIT
mkdir -p "$FIXTURE/bin" "$FIXTURE/types" "$FIXTURE/roles" "$FIXTURE/blkid_rc"
for tool in readlink findmnt blkid mountpoint udevadm systemd-escape systemctl systemd-mount; do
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
mount_disk() {
    /bin/sh "$script" "$1" \
        "$FIXTURE/disks.conf" \
        "$FIXTURE/r36-disks.conf" \
        "$FIXTURE/r36s-disks.conf" \
        "$FIXTURE/rk3566-disks.conf" \
        "$FIXTURE/sunxi-disks.conf"
}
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

# Legacy config names remain supported in priority order until disks.conf is present.
echo 'tf2=/media/sunxi_roms' > "$FIXTURE/sunxi-disks.conf"
mount_disk mmcblk2p2 | grep -qx /media/sunxi_roms
echo 'tf2=/media/rk3566_roms' > "$FIXTURE/rk3566-disks.conf"
mount_disk mmcblk2p2 | grep -qx /media/rk3566_roms
echo 'tf2=/media/previous' > "$FIXTURE/r36s-disks.conf"
mount_disk mmcblk2p2 | grep -qx /media/previous
echo 'tf2=/media/r36_roms' > "$FIXTURE/r36-disks.conf"
mount_disk mmcblk2p2 | grep -qx /media/r36_roms
echo 'tf2=/media/games' > "$FIXTURE/disks.conf"
echo 'emmc=/media/internal' >> "$FIXTURE/disks.conf"
mount_disk mmcblk2p2 | grep -qx /media/games
mount_disk mmcblk0p2 | grep -qx /media/internal/p2

# NTFS on TF2 mounts via ntfs3 read-write with exchange group (never errors=remount-ro or force).
echo exfat > "$FIXTURE/types/mmcblk2p1"
echo ntfs > "$FIXTURE/types/mmcblk2p2"
[ -z "$(mount_disk mmcblk2p1)" ]
mount_disk mmcblk2p2 > "$FIXTURE/args"
grep -qx /media/games "$FIXTURE/args"
grep -qx -- '--type=ntfs3' "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,nosymfollow,gid=19999,fmask=0113,dmask=0002,iocharset=utf8' "$FIXTURE/args"
if grep -qE 'errors=|force' "$FIXTURE/args"; then exit 1; fi

# Dirty NTFS on TF2 falls back cleanly to read-only ntfs3 without force or gid=19999.
: > "$FIXTURE/fail_rw_once"
: > "$FIXTURE/systemctl.log"
mount_disk mmcblk2p2 > "$FIXTURE/args" 2> "$FIXTURE/err"
grep -qx -- '--type=ntfs3' "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,ro,nosymfollow,iocharset=utf8,fmask=0333,dmask=0222' "$FIXTURE/args"
grep -q 'reset-failed media-games.mount' "$FIXTURE/systemctl.log"
grep -q 'retrying read-only' "$FIXTURE/err"

# NTFS on internal eMMC stays strictly read-only without the exchange group.
echo ntfs > "$FIXTURE/types/mmcblk0p2"
mount_disk mmcblk0p2 > "$FIXTURE/args"
grep -qx -- '--type=ntfs3' "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,ro,nosymfollow,iocharset=utf8,fmask=0333,dmask=0222' "$FIXTURE/args"
if grep -q 'gid=19999' "$FIXTURE/args"; then exit 1; fi

# A stale whole-disk signature must never shadow child partitions on a partitioned TF2 card.
echo vfat > "$FIXTURE/types/mmcblk2"
echo exfat > "$FIXTURE/types/mmcblk2p1"
rm -f "$FIXTURE/types/mmcblk2p2"
[ -z "$(mount_disk mmcblk2)" ]
mount_disk mmcblk2p1 > "$FIXTURE/args"
grep -qx /media/games "$FIXTURE/args"
grep -qx /dev/mmcblk2p1 "$FIXTURE/args"
grep -qx -- '--type=exfat' "$FIXTURE/args"

# Ambivalent filesystem signatures (blkid exit 8) refuse to mount and log a diagnostic.
echo 8 > "$FIXTURE/blkid_rc/mmcblk2p1"
[ -z "$(mount_disk mmcblk2p1 2> "$FIXTURE/err")" ]
grep -q 'ambivalent filesystem signatures (blkid exit 8)' "$FIXTURE/err"
rm -f "$FIXTURE/blkid_rc/mmcblk2p1"

ROOT_PART=mmcblk0p2
[ -z "$(mount_disk mmcblk0p1)" ]
rm -rf "$FIXTURE/controllers/mmcblk2/mmcblk2p1" "$FIXTURE/controllers/mmcblk2/mmcblk2p2"
rm -f "$FIXTURE/types/mmcblk2p1" "$FIXTURE/types/mmcblk2p2"
echo exfat > "$FIXTURE/types/mmcblk2"
mount_disk mmcblk2 > "$FIXTURE/args"
grep -qx /media/games "$FIXTURE/args"
grep -qx -- '--options=nosuid,nodev,noexec,noatime,gid=19999,fmask=0113,dmask=0002,iocharset=utf8,errors=remount-ro' "$FIXTURE/args"
# The exchange group must never appear on internal eMMC.
echo vfat > "$FIXTURE/types/mmcblk0p1"
ROOT_PART=mmcblk1p2
mount_disk mmcblk0p1 | grep -qx -- '--options=nosuid,nodev,noexec,noatime,ro,fmask=0022,dmask=0022,utf8,errors=remount-ro'
echo 'tf2=/media/../etc' > "$FIXTURE/disks.conf"
if mount_disk mmcblk2; then exit 1; fi
echo 'emmc=/media/tf2' > "$FIXTURE/disks.conf"
if mount_disk mmcblk2; then exit 1; fi
