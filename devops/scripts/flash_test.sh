#!/usr/bin/env bash
# flash.sh's own functions under its set -euo pipefail. disk_identity, against
# a stub diskutil: a Gizlet card ends in an ext4 partition, for which macOS
# reports no UUID, and that must not stop the script; a failing diskutil must.
set -euo pipefail
script=${1:?usage: flash_test.sh flash.sh}
stub=$(mktemp -d)
trap 'rm -rf "${stub}"' EXIT
cat > "${stub}/diskutil" <<'STUB'
#!/bin/sh
[ -z "${DISKUTIL_FAIL:-}" ] || { echo "diskutil: no such disk" >&2; exit 1; }
case "$1 ${2#/dev/}" in
    "info disk9")
        printf '%s\n' '   Device / Media Name:       MassStorageClass' '   Disk Size:                 53.7 GB' '   Device Location:           External' ;;
    "info disk9s1") printf '%s\n' '   Volume UUID:               168BB977-F806-3D3D-B8F6-37464A97CAAD' ;;
    "info disk9s2" | "info disk9s3") printf '%s\n' '   Volume Name:               Not applicable (no file system)' ;;
    "list disk9")
        printf '%s\n' '/dev/disk9 (external, physical):' \
            '   0:     FDisk_partition_scheme                        *53.7 GB    disk9' \
            '   1:             Windows_FAT_16 GIZLETBOOT              67.1 MB    disk9s1' \
            '   2:                      Linux                         268.4 MB   disk9s2' \
            '   3:                      Linux                         53.4 GB    disk9s3' ;;
    *) exit 1 ;;
esac
STUB
chmod +x "${stub}/diskutil"
source "${script}"
os=mac
export PATH="${stub}:${PATH}"

identity=$(disk_identity /dev/disk9)
case "${identity}" in *disk9s3*168BB977*) ;; *) echo "FAIL: incomplete identity: ${identity}"; exit 1 ;; esac
echo "ok: a card ending in an ext4 partition without a UUID"

if identity=$(DISKUTIL_FAIL=1 disk_identity /dev/disk9); then
    echo "FAIL: a failing diskutil was not reported"
    exit 1
fi
echo "ok: a failing diskutil fails disk_identity"

touch "$stub/local.img"
check_target() { bytes=1024; identity=stub; }
disk_identity() { echo stub; }
write_card() { printf '%s\n' "$mode $raw $disk"; }
ask() { echo "$1" >> "$stub/prompts"; echo "${answer:-}"; }
args=(--image "$stub/local.img" --disk /dev/stub)
for operation in update erase; do
    actual=$(answer=/dev/stub main "${args[@]}" "--$operation")
    [ "$actual" = "$operation $stub/local.img /dev/stub" ]
done
[ "$(wc -l < "$stub/prompts")" -eq 2 ]
for invalid in none both wrong_disk; do
    case $invalid in
        none) options=("${args[@]}") ;;
        both) options=("${args[@]}" --update --erase) ;;
        wrong_disk) options=("${args[@]}" --erase) ;;
    esac
    if (answer=/dev/other main "${options[@]}"); then
        echo "FAIL: accepted $invalid"
        exit 1
    fi
done
echo "ok: update and erase require an explicit mode and the exact target confirmation"

# Verify save_boot_files / restore_boot_files preserve dtbs/selection.txt and
# custom user DTBs without clobbering shipped DTBs in the updated image.
if [ "$(uname -s)" = Darwin ]; then os=mac; else os=linux; fi
fake_boot="$stub/boot"
mkdir -p "$fake_boot/dtbs"
printf 'g80c.dtb\n' > "$fake_boot/dtbs/selection.txt"
printf 'old-shipped' > "$fake_boot/dtbs/g80c.dtb"
printf 'user-custom' > "$fake_boot/dtbs/my-custom.dtb"
printf 'ssh-ed25519 AAAA test\n' > "$fake_boot/authorized_keys"
mount_boot() { boot_dir="$fake_boot"; }
unmount_boot() { :; }
as_root() { "$@"; }
save_boot_files
rm -rf "$fake_boot"
mkdir -p "$fake_boot/dtbs"
printf 'auto\n' > "$fake_boot/dtbs/selection.txt"
printf 'new-shipped' > "$fake_boot/dtbs/g80c.dtb"
restore_boot_files
[ "$(cat "$fake_boot/dtbs/selection.txt")" = 'g80c.dtb' ] || { echo "FAIL: selection.txt not restored"; exit 1; }
[ "$(cat "$fake_boot/dtbs/g80c.dtb")" = 'new-shipped' ] || { echo "FAIL: shipped DTB overwritten"; exit 1; }
[ "$(cat "$fake_boot/dtbs/my-custom.dtb")" = 'user-custom' ] || { echo "FAIL: custom DTB not restored"; exit 1; }
[ -f "$fake_boot/authorized_keys" ] || { echo "FAIL: authorized_keys not restored"; exit 1; }
echo "ok: update preserves dtbs/selection.txt and custom DTBs while keeping newly shipped DTBs"

# Legacy force-* migration during update when dtbs/selection.txt does not yet exist
rm -rf "$fake_boot"
mkdir -p "$fake_boot"
: > "$fake_boot/force-g80c"
: > "$fake_boot/force-r36s-v12"
save_boot_files
rm -rf "$fake_boot"
mkdir -p "$fake_boot/dtbs"
printf 'auto\n' > "$fake_boot/dtbs/selection.txt"
restore_boot_files
[ "$(cat "$fake_boot/dtbs/selection.txt")" = 'r36s-v12.dtb' ] || { echo "FAIL: legacy force-* precedence migration"; exit 1; }

rm -rf "$fake_boot"
mkdir -p "$fake_boot"
: > "$fake_boot/force-r36s"
: > "$fake_boot/force-g80c"
save_boot_files
rm -rf "$fake_boot"
mkdir -p "$fake_boot/dtbs"
printf 'auto\n' > "$fake_boot/dtbs/selection.txt"
restore_boot_files
[ "$(cat "$fake_boot/dtbs/selection.txt")" = 'r36s-v30.dtb' ] || { echo "FAIL: legacy force-r36s migration"; exit 1; }
echo "ok: update migrates legacy force-* overrides to dtbs/selection.txt with old precedence"

# save_boot_files and restore_boot_files preserve authorized_keys, setup.ini,
# and all board-selection force-* overrides (H700, A133) while skipping
# non-override files, directories, symlinks, and invalid filenames.
boot_src="$stub/boot-src"
boot_dst="$stub/boot-dst"
mkdir -p "$boot_src" "$boot_dst" "$boot_src/force-dir"
printf 'ssh-ed25519 AAAA test@gizlet\n' > "$boot_src/authorized_keys"
printf '[wifi]\nssid=test\n' > "$boot_src/setup.ini"
: > "$boot_src/force-r36max-1024"
: > "$boot_src/FORCE-R36S-V12"
: > "$boot_src/force-sun50i-h700-anbernic-rg40xx-h"
: > "$boot_src/force-sun50i-a133-trimui-brick-pro"
: > "$boot_src/force-rg353p"
: > "$boot_src/force-"
: > "$boot_src/force-bad name"
ln -s authorized_keys "$boot_src/force-symlink"
printf 'kernel\n' > "$boot_src/Image"

os=linux
as_root() { "$@"; }
mount_boot() {
    if [ "$1" = ro ]; then boot_dir=$boot_src; else boot_dir=$boot_dst; fi
}
unmount_boot() { :; }
part=/dev/stub1
save_boot_files
restore_boot_files

for expected in authorized_keys setup.ini force-r36max-1024 FORCE-R36S-V12 force-sun50i-h700-anbernic-rg40xx-h force-sun50i-a133-trimui-brick-pro force-rg353p; do
    [ -f "$boot_dst/$expected" ] || { echo "FAIL: missing restored $expected"; exit 1; }
    cmp -s "$boot_src/$expected" "$boot_dst/$expected" || { echo "FAIL: changed $expected"; exit 1; }
done
for unwanted in Image force- "force-bad name" force-symlink force-dir; do
    [ ! -e "$boot_dst/$unwanted" ] && [ ! -L "$boot_dst/$unwanted" ] || { echo "FAIL: unexpectedly restored $unwanted"; exit 1; }
done
[ ! -e "$keep" ] || { echo "FAIL: temporary backup dir $keep was not removed"; exit 1; }
echo "ok: save_boot_files and restore_boot_files keep user files and all force-* board overrides"
