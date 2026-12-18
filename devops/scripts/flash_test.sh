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

# Storage-v2 MBR tests: image_has_feature (pure FAT16 parsing), grown_mbr
# p3 capacity capping, and updated_mbr 3-part/4-part preservation + downgrade rejection.
python3 - "$stub" <<'PY'
import pathlib, struct, sys

stub = pathlib.Path(sys.argv[1])
SECTOR = 512
P1_START = 32768
P1_SECTORS = 131072
P2_START = 163840
P2_SECTORS = 524288
P3_START = 688128
P3_SECTORS = 262144

def make_mbr(p3_sz=P3_SECTORS, p4=None):
    mbr = bytearray(SECTOR)
    struct.pack_into("<I", mbr, 440, 0x36335030)
    struct.pack_into("<B3xB3xII", mbr, 446, 0x80, 0x0e, P1_START, P1_SECTORS)
    struct.pack_into("<B3xB3xII", mbr, 462, 0x00, 0x83, P2_START, P2_SECTORS)
    struct.pack_into("<B3xB3xII", mbr, 478, 0x00, 0x83, P3_START, p3_sz)
    if p4 is not None:
        struct.pack_into("<B3xB3xII", mbr, 494, *p4)
    mbr[510:512] = b"\x55\xaa"
    return bytes(mbr)

def make_super(label=b"GIZLETVAR"):
    sb = bytearray(1024)
    struct.pack_into("<H", sb, 0x38, 0xEF53)
    sb[0x68:0x78] = bytes.fromhex("cef58f4fa7a340ac9cb3bd8d89aab65f")
    sb[0x78:0x78 + len(label)] = label
    return bytes(sb)

def make_fat_img(path, features_bytes):
    # Minimal sparse disk image with MBR + valid FAT16 BPB/root/cluster at P1_START.
    reserved = 1
    fat_count = 2
    fat_sectors = 16
    root_entries = 512
    cluster_sectors = 4
    root_start_sec = P1_START + reserved + fat_count * fat_sectors
    root_secs = (root_entries * 32) // SECTOR
    data_start_sec = root_start_sec + root_secs
    total_bytes = (data_start_sec + cluster_sectors + 4) * SECTOR
    with open(path, "wb") as f:
        f.truncate(total_bytes)
        f.seek(0)
        f.write(make_mbr())
        bpb = bytearray(SECTOR)
        struct.pack_into("<H", bpb, 11, SECTOR)
        bpb[13] = cluster_sectors
        struct.pack_into("<H", bpb, 14, reserved)
        bpb[16] = fat_count
        struct.pack_into("<H", bpb, 17, root_entries)
        struct.pack_into("<H", bpb, 22, fat_sectors)
        bpb[510:512] = b"\x55\xaa"
        f.seek(P1_START * SECTOR)
        f.write(bpb)
        if features_bytes is not None:
            # First entry: volume label (skipped), second entry: FEATURES
            root = bytearray(root_secs * SECTOR)
            root[0:11] = b"GIZLETBOOT "
            root[11] = 0x08
            root[32:43] = b"FEATURES   "
            root[43] = 0x20
            struct.pack_into("<H", root, 32 + 26, 2)
            struct.pack_into("<I", root, 32 + 28, len(features_bytes))
            f.seek(root_start_sec * SECTOR)
            f.write(root)
            f.seek(data_start_sec * SECTOR)
            f.write(features_bytes)

make_fat_img(stub / "img-v2.img", b"card-inbox\ncard-install\nstorage-v2\n")
make_fat_img(stub / "img-v1.img", b"card-inbox\ncard-install\n")
make_fat_img(stub / "img-nofeat.img", None)

(stub / "img-v2.mbr").write_bytes(make_mbr())
(stub / "img-v1.mbr").write_bytes(make_mbr())
(stub / "img-v2.sb").write_bytes(make_super(b"GIZLETVAR"))
(stub / "img-v1.sb").write_bytes(make_super(b"GIZLETDATA"))
(stub / "card-3p.mbr").write_bytes(make_mbr(p3_sz=30_000_000))
(stub / "card-4p.mbr").write_bytes(make_mbr(p3_sz=4194304, p4=(0x00, 0x07, P3_START + 4194304, 26_000_000)))
(stub / "card-4p-badtype.mbr").write_bytes(make_mbr(p3_sz=4194304, p4=(0x00, 0x83, P3_START + 4194304, 26_000_000)))
(stub / "card-4p-overlap.mbr").write_bytes(make_mbr(p3_sz=4194304, p4=(0x00, 0x07, P3_START + 4194304 - 1, 26_000_000)))
(stub / "card-4p-zerosize.mbr").write_bytes(make_mbr(p3_sz=4194304, p4=(0x00, 0x07, P3_START + 4194304, 0)))
PY

image_has_feature "$stub/img-v2.img" storage-v2 || { echo "FAIL: storage-v2 not detected"; exit 1; }
image_has_feature "$stub/img-v2.img" card-inbox || { echo "FAIL: card-inbox not detected"; exit 1; }
! image_has_feature "$stub/img-v1.img" storage-v2 || { echo "FAIL: storage-v2 falsely detected on v1"; exit 1; }
! image_has_feature "$stub/img-nofeat.img" storage-v2 || { echo "FAIL: storage-v2 falsely detected without features"; exit 1; }
echo "ok: image_has_feature parses FAT16 features reliably"

# grown_mbr caps storage-v2 p3 to target_p3_mib (1536 / 2048 / 4096 MiB) when space allows,
# falls back to full disk on tiny disks, and keeps full-disk growth for pre-storage-v2 images.
grown_mbr "$stub/img-v2.img" $((8 * 1024 * 1024 * 1024)) "$stub/g8.mbr"
[ "$(u32 "$stub/g8.mbr" 490)" = $((1536 * 2048)) ] || { echo "FAIL: 8 GiB storage-v2 p3 size"; exit 1; }
grown_mbr "$stub/img-v2.img" $((16 * 1024 * 1024 * 1024)) "$stub/g16.mbr"
[ "$(u32 "$stub/g16.mbr" 490)" = $((2048 * 2048)) ] || { echo "FAIL: 16 GiB storage-v2 p3 size"; exit 1; }
grown_mbr "$stub/img-v2.img" $((32 * 1024 * 1024 * 1024)) "$stub/g32.mbr"
[ "$(u32 "$stub/g32.mbr" 490)" = $((4096 * 2048)) ] || { echo "FAIL: 32 GiB storage-v2 p3 size"; exit 1; }
grown_mbr "$stub/img-v2.img" $((2 * 1024 * 1024 * 1024)) "$stub/g2.mbr"
[ "$(u32 "$stub/g2.mbr" 490)" = $(((2048 - 336) * 2048)) ] || { echo "FAIL: 2 GiB tiny fallback p3 size"; exit 1; }
grown_mbr "$stub/img-v1.img" $((16 * 1024 * 1024 * 1024)) "$stub/g16-v1.mbr"
[ "$(u32 "$stub/g16-v1.mbr" 490)" = $(((16384 - 336) * 2048)) ] || { echo "FAIL: 16 GiB legacy v1 p3 size"; exit 1; }
echo "ok: grown_mbr caps storage-v2 p3 by disk capacity and preserves legacy growth"

# updated_mbr: 3-part card accepted by both v1 and v2; 4-part card accepted ONLY by v2
# (preserving both p3 and p4), rejected on v1 downgrade or invalid p4.
updated_mbr "$stub/img-v2.mbr" "$stub/card-3p.mbr" "$stub/img-v2.sb" "$stub/img-v1.sb" "$stub/u3.mbr" yes
[ "$(mbr_bytes "$stub/u3.mbr" 478 32)" = "$(mbr_bytes "$stub/card-3p.mbr" 478 32)" ] || { echo "FAIL: 3-part p3/p4 not preserved"; exit 1; }
updated_mbr "$stub/img-v2.mbr" "$stub/card-4p.mbr" "$stub/img-v2.sb" "$stub/img-v2.sb" "$stub/u4.mbr" yes
[ "$(mbr_bytes "$stub/u4.mbr" 478 32)" = "$(mbr_bytes "$stub/card-4p.mbr" 478 32)" ] || { echo "FAIL: 4-part p3+p4 not preserved"; exit 1; }
if updated_mbr "$stub/img-v1.mbr" "$stub/card-4p.mbr" "$stub/img-v1.sb" "$stub/img-v2.sb" "$stub/u4-down.mbr" no; then
    echo "FAIL: accepted downgrade of 4-part card with non-storage-v2 image"; exit 1
fi
for bad in card-4p-badtype card-4p-overlap card-4p-zerosize; do
    if updated_mbr "$stub/img-v2.mbr" "$stub/$bad.mbr" "$stub/img-v2.sb" "$stub/img-v2.sb" "$stub/u4-bad.mbr" yes; then
        echo "FAIL: accepted invalid 4-part card $bad"; exit 1
    fi
done
echo "ok: updated_mbr accepts 3-part and valid 4-part cards, preserves p3+p4, and blocks downgrades"
