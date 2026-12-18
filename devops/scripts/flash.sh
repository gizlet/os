#!/usr/bin/env bash
set -euo pipefail

main() {
    image='' disk='' mode=''
    usage='usage: flash.sh --image FILE --disk DEVICE (--update|--erase)'
    while [ $# -gt 0 ]; do
        case "$1" in
            --image) image=${2:?--image needs a file}; shift 2 ;;
            --disk) disk=${2:?--disk needs a whole disk}; shift 2 ;;
            --update | --erase) [ -z "$mode" ] || die "$usage"; mode=${1#--}; shift ;;
            -h | --help) printf '%s\n' "$usage"; return ;;
            *) die "$usage" ;;
        esac
    done
    [ -n "$image" ] && [ -n "$disk" ] && [ -n "$mode" ] || die "$usage"
    [ -f "$image" ] && [ -r "$image" ] || die "cannot read image: $image"
    case "$(uname -s)" in
        Darwin) os=mac ;;
        Linux) os=linux ;;
        *) die "unsupported system $(uname -s)" ;;
    esac
    check_target
    work=$(mktemp -d)
    trap cleanup EXIT
    get_image
    say "$mode $disk ($bytes bytes) from $image"
    if [ "$mode" = erase ]; then
        say 'All data on the disk will be erased.'
    else
        say 'Boot and system will be replaced. The data partition will be kept.'
    fi
    [ "$(ask "Type $disk to continue: ")" = "$disk" ] || die 'cancelled'
    write_card
}

say() { printf '%s\n' "$*" >&2; }
die() {
    say "error: $*"
    exit 1
}
# cleanup: the EXIT trap, run also on Ctrl-C or a closed terminal. It removes
# the work directory, but first unmounts the boot partition, which Linux mounts
# inside it: rm -rf would delete the card's own files. An update stopped after
# it saved the boot partition's own files says where they are: they stay
# outside the work directory.
cleanup() {
    if [ -z "${boot_mounted:-}" ] || as_root umount "${boot_dir}" 2>/dev/null || as_root umount -l "${boot_dir}" 2>/dev/null; then
        rm -rf "${work}"
    else
        say "Warning: the boot partition is still mounted at ${boot_dir}; unmount it, then remove ${work}"
    fi
    [ -z "${boot_backup:-}" ] || say "The boot partition's own files (authorized_keys, setup.ini) are kept in ${boot_backup}; copy them back after writing the card again."
}
ask() {
    printf '%s' "$1" >&2
    IFS= read -r answer </dev/tty || answer=''
    printf '%s' "${answer}"
}

# disk_bytes DEVICE: the size of a whole disk in bytes.
disk_bytes() {
    if [ "${os}" = mac ]; then
        diskutil info "$1" | info_bytes
    else
        lsblk -dbno SIZE "$1"
    fi
}
# info_bytes: the disk size in bytes from diskutil info's output on stdin.
info_bytes() { sed -n 's/.*Disk Size:.*(\([0-9]*\) Bytes).*/\1/p'; }

# whole_disk DEVICE: succeeds for a whole disk, not one of its partitions.
whole_disk() {
    if [ "${os}" = mac ]; then
        case "$1" in /dev/disk[0-9]*) ;; *) return 1 ;; esac
        [ "$(diskutil info "$1" 2>/dev/null | sed -n 's/^[[:space:]]*Whole:[[:space:]]*//p')" = Yes ]
    else
        [ "$(lsblk -dno TYPE "$1" 2>/dev/null)" = disk ]
    fi
}

# disk_identity DISK: what tells this disk's medium apart from another card of
# the same size put in the same reader: its model, serial and partitions with
# their UUIDs, and on Linux the kernel's media sequence number, which changes
# with every card inserted. Mount state is left out, as the writer unmounts.
# Any field may be missing (an ext4 partition has no Volume UUID on macOS),
# so no lookup may fail the function under set -e.
disk_identity() {
    # grep finding nothing (status 1) is fine; diskutil or lsblk failing is not.
    pick() { grep -E "$1" || [ $? -eq 1 ]; }
    if [ "${os}" = mac ]; then
        info=$(diskutil info "$1") || return 1
        printf '%s\n' "${info}" | pick '^ *(Device / Media Name|Disk Size|Device Location|Protocol|Disk / Partition UUID):'
        list=$(diskutil list "$1") || return 1
        printf '%s\n' "${list}"
        for part in $(printf '%s\n' "${list}" | awk '$NF ~ /^disk[0-9]+s[0-9]+$/ {print $NF}'); do
            info=$(diskutil info "${part}") || return 1
            printf '%s\n' "${info}" | pick '^ *(Volume UUID|Disk / Partition UUID):'
        done
    else
        lsblk -bnpo NAME,SIZE,MODEL,SERIAL,WWN,PTUUID,PARTUUID,UUID "$1" || return 1
        cat "/sys/block/${1##*/}/diskseq" 2>/dev/null || true
    fi
}

# Refuses to go on when the chosen disk now holds another card.
check_same_disk() {
    [ "$(disk_identity "${disk}" 2>/dev/null)" = "${identity}" ] || die "${disk} changed since it was chosen (another card?); cancelled, nothing was written"
}

# The disk that holds the running system, which is never offered.
system_disk() {
    if [ "${os}" = mac ]; then
        local container
        container=$(diskutil info / | awk '/APFS Container:/ {print $NF}') || return 1
        [ -n "$container" ] || return 1
        diskutil apfs list "$container" | sed -n 's/.*APFS Physical Store Disk:[[:space:]]*\(disk[0-9]*\).*/\/dev\/\1/p'
    else
        local mountpoint source
        for mountpoint in / /boot /boot/efi; do
            [ -e "$mountpoint" ] || continue
            source=$(findmnt -nvo SOURCE --target "$mountpoint") || return 1
            lsblk -lnpso NAME,TYPE "${source%%\[*}" | awk '$2 == "disk" {found=1; print $1} END {exit !found}' || return 1
        done
    fi
}

check_target() {
    if [ "$os" = linux ]; then
        disk=$(readlink -f -- "$disk") || die 'cannot resolve the target disk'
    fi
    [ -b "$disk" ] && whole_disk "$disk" || die "expected a whole disk: $disk"
    if [ "$os" = mac ]; then
        diskutil list physical | awk '{print $1}' | grep -Fx "$disk" >/dev/null || die 'expected a physical disk'
        diskutil info "$disk" | grep -E '^[[:space:]]*(Device Location:[[:space:]]+External|Removable Media:[[:space:]]+Removable)' >/dev/null || die 'expected an external or removable disk'
    else
        case "$disk" in /dev/mmcblk*boot* | /dev/mmcblk*rpmb) die 'refusing an eMMC hardware partition' ;; esac
        [ "$(lsblk -dno RM "$disk")" = 1 ] || [ "$(lsblk -dno TRAN "$disk")" = usb ] ||
            [ "$(cat "/sys/class/block/${disk##*/}/device/type" 2>/dev/null)" = SD ] || die 'expected an external or removable disk'
    fi
    local system
    system=$(system_disk) || die 'cannot identify the system disk'
    [ -n "$system" ] || die 'cannot identify the system disk'
    if printf '%s\n' "$system" | grep -Fx "$disk" >/dev/null; then die 'refusing the system disk'; fi
    bytes=$(disk_bytes "$disk")
    disk_name=${disk##*/}
    # The card as it was chosen and confirmed; checked again before writing.
    identity=$(disk_identity "${disk}" 2>/dev/null) && [ -n "${identity}" ] || die "cannot read ${disk}"
}

get_image() {
    case "${image}" in
        *.gz)
            say 'Unpacking the image ...'
            gzip -dc "${image}" > "${work}/card.img" || die 'the image is corrupt'
            raw=${work}/card.img ;;
        *) raw=${image} ;;
    esac
    image_bytes=$(wc -c < "${raw}" | tr -d ' ')
    check_same_disk
    [ "${bytes}" -ge "${image_bytes}" ] || die 'the card is smaller than the image'
}

write_card() {
    if [ "${os}" = mac ]; then
        target=/dev/r${disk_name}
        diskutil unmountDisk "${disk}" >/dev/null || die "cannot unmount ${disk}; close any window or program using the card"
    else
        target=${disk}
    fi
    sudo=sudo
    if [ -w "${target}" ]; then
        sudo=''
    else
        say 'Writing needs administrator rights (sudo); enter your computer password if asked.'
        sudo -v || die 'no administrator rights (wrong password?); nothing was written'
    fi
    if [ "${os}" = linux ]; then
        # Unmounting needs root even when writing the disk does not.
        while read -r part mountpoint; do
            [ -z "${mountpoint}" ] || as_root umount "${part}" || die "cannot unmount ${part}; close any window or program using the card"
        done < <(lsblk -lnpo NAME,MOUNTPOINT "${disk}")
    fi
    # And while the password was asked for.
    check_same_disk
    if [ "${mode}" = update ]; then
        update_card
    else
        erase_card
    fi
    sync
    [ "${os}" != mac ] || diskutil eject "${disk}" >/dev/null 2>&1 || true
    say ''
    if [ "${mode}" = update ]; then
        say 'Done: Gizlet OS is updated and the data partition kept. Put the card in the R36S and switch it on.'
    else
        say 'Done. Put the card in the R36S and switch it on.'
    fi
}

# target_p3_mib_for_bytes DISK_BYTES: fixed p3 size (MiB) for storage-v2 cards.
#   < 10 GiB (10737418240 bytes) -> 1536 MiB
#   < 24 GiB (25769803776 bytes) -> 2048 MiB
#   >= 24 GiB                    -> 4096 MiB
target_p3_mib_for_bytes() {
    if [ "$1" -lt 10737418240 ]; then
        echo 1536
    elif [ "$1" -lt 25769803776 ]; then
        echo 2048
    else
        echo 4096
    fi
}

# image_has_feature IMAGE FEATURE: succeeds when IMAGE's FAT16 boot partition
# (partition 1) has a root file named `features` containing a line equal to FEATURE.
# Parses FAT16 directly with dd, od and POSIX awk (no mtools required).
image_has_feature() {
    local img=$1 feat=$2 tmp p1_start p1_sectors sector_size cluster_sectors reserved
    local fat_count root_entries fat_sectors root_start_sec root_secs data_start_sec
    local entry cluster fsize data_sec read_secs
    tmp=$(mktemp -d)
    dd if="${img}" of="${tmp}/mbr" bs=512 count=1 2>/dev/null || { rm -rf "${tmp}"; return 1; }
    [ "$(mbr_bytes "${tmp}/mbr" 510 2)" = 55aa ] || { rm -rf "${tmp}"; return 1; }
    p1_start=$(u32 "${tmp}/mbr" 454)
    p1_sectors=$(u32 "${tmp}/mbr" 458)
    [ "${p1_start:-0}" -gt 0 ] && [ "${p1_sectors:-0}" -gt 0 ] || { rm -rf "${tmp}"; return 1; }
    dd if="${img}" of="${tmp}/bpb" bs=512 skip="${p1_start}" count=1 2>/dev/null || { rm -rf "${tmp}"; return 1; }
    sector_size=$(u16 "${tmp}/bpb" 11)
    cluster_sectors=$(od -An -tu1 -j 13 -N 1 "${tmp}/bpb" | tr -d ' ')
    reserved=$(u16 "${tmp}/bpb" 14)
    fat_count=$(od -An -tu1 -j 16 -N 1 "${tmp}/bpb" | tr -d ' ')
    root_entries=$(u16 "${tmp}/bpb" 17)
    fat_sectors=$(u16 "${tmp}/bpb" 22)
    if [ "${sector_size:-0}" != 512 ] || [ "${cluster_sectors:-0}" -eq 0 ] ||
       [ "${reserved:-0}" -eq 0 ] || [ "${fat_count:-0}" -eq 0 ] ||
       [ "${root_entries:-0}" -eq 0 ] || [ "${fat_sectors:-0}" -eq 0 ]; then
        rm -rf "${tmp}"
        return 1
    fi
    root_start_sec=$((p1_start + reserved + fat_count * fat_sectors))
    root_secs=$(((root_entries * 32 + 511) / 512))
    data_start_sec=$((root_start_sec + root_secs))
    dd if="${img}" of="${tmp}/root" bs=512 skip="${root_start_sec}" count="${root_secs}" 2>/dev/null || { rm -rf "${tmp}"; return 1; }
    entry=$(od -An -v -tx1 "${tmp}/root" | awk '
        function h(s,   i, d, v) {
            v = 0
            for (i = 1; i <= length(s); i++) {
                d = index("0123456789abcdef", substr(s, i, 1)) - 1
                v = v * 16 + d
            }
            return v
        }
        { for (i = 1; i <= NF; i++) b[n++] = $i }
        END {
            for (off = 0; off + 32 <= n; off += 32) {
                if (b[off] == "00") break
                if (b[off] == "e5") continue
                attr = h(b[off + 11])
                if (attr == 15 || (int(attr / 8) % 2) == 1 || (int(attr / 16) % 2) == 1) continue
                name = ""
                for (j = 0; j < 11; j++) name = name b[off + j]
                if (name == "4645415455524553202020") {
                    cl = h(b[off + 26]) + h(b[off + 27]) * 256
                    sz = h(b[off + 28]) + h(b[off + 29]) * 256 + h(b[off + 30]) * 65536 + h(b[off + 31]) * 16777216
                    printf "%d %d\n", cl, sz
                    exit
                }
            }
        }
    ')
    if [ -z "${entry}" ]; then
        rm -rf "${tmp}"
        return 1
    fi
    cluster=${entry%% *}
    fsize=${entry#* }
    if [ "${cluster}" -lt 2 ] || [ "${fsize}" -eq 0 ] || [ "${fsize}" -gt $((cluster_sectors * 512)) ]; then
        rm -rf "${tmp}"
        return 1
    fi
    data_sec=$((data_start_sec + (cluster - 2) * cluster_sectors))
    read_secs=$(((fsize + 511) / 512))
    dd if="${img}" of="${tmp}/features.raw" bs=512 skip="${data_sec}" count="${read_secs}" 2>/dev/null || { rm -rf "${tmp}"; return 1; }
    head -c "${fsize}" "${tmp}/features.raw" | tr -d '\r' > "${tmp}/features"
    if grep -Fx -- "${feat}" "${tmp}/features" >/dev/null 2>&1; then
        rm -rf "${tmp}"
        return 0
    fi
    rm -rf "${tmp}"
    return 1
}

# grown_mbr IMAGE DISK_BYTES OUT: writes to OUT the image's first sector with
# partition 3 extended for the target card:
#   - For storage-v2 images on cards with room for target_p3_mib + 512 MiB p4,
#     partition 3 is capped to target_p3_mib (1536 / 2048 / 4096 MiB) and
#     partition 4 stays empty so first boot creates and formats exFAT GIZLETDATA.
#   - For older images or tiny cards without room for p4, partition 3 extends to
#     the end of the disk (aligned down to 1 MiB; MBR sizes stop at 2 TiB).
# grown_data then grows the ext4 filesystem inside partition 3, and erase_card writes both.
#
# Only whole small files are read, never a pipe that closes early: under
# pipefail the writer's SIGPIPE would end the script without a word.
grown_mbr() {
    local max_sectors target_p3_mib target_p3_sectors min_p4_sectors
    entry=478 # partition 3 of the four at byte 446
    head -c 512 "$1" > "$3.orig"
    start=$(u32 "$3.orig" $((entry + 8)))
    type=$(od -An -tu1 -j $((entry + 4)) -N 1 "$3.orig" | tr -d ' ')
    max_sectors=$(( ($2 / 512) / 2048 * 2048 - start ))
    [ $((start + max_sectors)) -le 4294967295 ] || max_sectors=$((4294967295 - start))
    [ "${type}" = 131 ] && [ "${start}" -gt 0 ] && [ "${max_sectors}" -gt 0 ] || die 'unexpected partition table in the image'
    sectors=${max_sectors}
    if image_has_feature "$1" storage-v2; then
        target_p3_mib=$(target_p3_mib_for_bytes "$2")
        target_p3_sectors=$((target_p3_mib * 2048))
        min_p4_sectors=$((512 * 2048))
        if [ "${max_sectors}" -ge $((target_p3_sectors + min_p4_sectors)) ]; then
            sectors=${target_p3_sectors}
        fi
    fi
    {
        head -c $((entry + 12)) "$3.orig"
        # The 32-bit little-endian sector count.
        printf "\\$(printf %03o $((sectors & 255)))\\$(printf %03o $((sectors >> 8 & 255)))\\$(printf %03o $((sectors >> 16 & 255)))\\$(printf %03o $((sectors >> 24 & 255)))"
        tail -c $((512 - entry - 16)) "$3.orig"
    } > "$3"
    [ "$(wc -c < "$3" | tr -d ' ')" = 512 ] || die 'cannot prepare the partition table'
}

# erase_card: writes the image ${raw} over the whole card ${target} of
# ${bytes} bytes, with the data partition and its filesystem grown to fill it.
# The grown filesystem's blocks past the image go first; then the image, with
# the grown partition table and the grown blocks inside it patched into a
# copy, in one write. macOS mounts the card's boot partition again once that
# write ends, so nothing may follow it. Until it ends, the card's old table
# stands, and the old filesystem, if any, is erased anyway.
erase_card() {
    local at index image_bytes patched
    grown_mbr "${raw}" "${bytes}" "${work}/mbr"
    grown_data "${raw}" "${work}/mbr" "${work}"
    image_bytes=$(wc -c < "${raw}" | tr -d ' ')
    patched=${work}/card.img
    [ "${raw}" = "${patched}" ] || cp "${raw}" "${patched}" || die 'cannot copy the image'
    dd if="${work}/mbr" of="${patched}" bs=512 count=1 conv=notrunc 2>/dev/null
    : > "${work}/past"
    while read -r at index <&3; do
        if [ $(( (at + 1) * 4096 )) -le "${image_bytes}" ]; then
            dd if="${work}/blocks" of="${patched}" bs=4096 skip="${index}" seek="${at}" count=1 conv=notrunc 2>/dev/null
        else
            echo "${at} ${index}" >> "${work}/past"
        fi
    done 3< "${work}/list"
    while read -r at index <&3; do
        card_dd quiet if="${work}/blocks" of="${target}" bs=4096 skip="${index}" seek="${at}" count=1 conv=notrunc
    done 3< "${work}/past"
    say "Writing ${target}, about a minute ..."
    if [ "${os}" = mac ]; then
        card_dd loud if="${patched}" of="${target}" bs=4194304 conv=notrunc
    else
        card_dd loud if="${patched}" of="${target}" bs=4194304 conv=notrunc,fsync status=progress
        ${sudo} blockdev --rereadpt "${target}" 2>/dev/null || true
    fi
}

# card_dd quiet|loud ARG...: dd onto the card, as root when needed; loud shows
# dd's own output. On macOS the disk is unmounted first each time: macOS
# mounts the card's partitions again when it sees their table change, and then
# refuses to write the disk (Resource busy). A failed write is tried again, up
# to five times, and then stops the writer with dd's error.
card_dd() {
    local loud=$1 try error=''
    shift
    for try in 1 2 3 4 5; do
        [ "${os}" != mac ] || diskutil unmountDisk "${disk}" >/dev/null 2>&1 || true
        if [ "${loud}" = loud ]; then
            ${sudo} dd "$@" && return 0
        else
            error=$(${sudo} dd "$@" 2>&1) && return 0
        fi
        sleep 1
    done
    [ -z "${error}" ] || say "${error}"
    die "cannot write ${target}; write the card again before using it"
}

# update_card: updates Gizlet OS on ${target} from the image ${raw}. It writes
# everything before the data partition, the boot code, U-Boot and the boot and
# system partitions, and keeps the data partition and the card's own
# partition 3 entry. The partition table goes last, so a write cut short
# leaves the old one, and writing again finishes the update. Files of the
# user's own on the boot partition are put back.
update_card() {
    head -c 512 "${raw}" > "${work}/image-mbr"
    start=$(u32 "${work}/image-mbr" 486)
    [ "${start}" -gt 2048 ] && [ $((start % 2048)) = 0 ] || die 'unexpected partition table in the image'
    dd if="${raw}" of="${work}/image-super" bs=512 skip=$((start + 2)) count=2 2>/dev/null
    # The user's shell creates these, so they can read them under any umask.
    ${sudo} dd if="${target}" bs=512 count=1 2>/dev/null > "${work}/card-mbr"
    ${sudo} dd if="${target}" bs=512 skip=$((start + 2)) count=2 2>/dev/null > "${work}/card-super"
    local storage_v2=no
    if image_has_feature "${raw}" storage-v2; then storage_v2=yes; fi
    if ! updated_mbr "${work}/image-mbr" "${work}/card-mbr" "${work}/image-super" "${work}/card-super" "${work}/mbr" "${storage_v2}"; then
        if [ "${storage_v2}" = no ] && [ "$(mbr_bytes "${work}/card-mbr" 494 16)" != 00000000000000000000000000000000 ]; then
            die "${disk} uses the 4-partition storage-v2 layout and cannot be updated with an older image lacking storage-v2; nothing was written. Use a newer image or --erase."
        fi
        die "${disk} does not hold Gizlet OS laid out as this image, so it cannot be updated; nothing was written. Use --erase only to replace the whole card."
    fi
    dd if="${raw}" of="${work}/image-models" bs=512 skip=1 count=1 2>/dev/null
    ${sudo} dd if="${target}" bs=512 skip=1 count=1 2>/dev/null > "${work}/card-models"
    if LC_ALL=C grep -aqx 'GIZLET-UPDATE-MODELS-1' "${work}/image-models" && ! cmp -s "${work}/image-models" "${work}/card-models"; then
        mount_boot ro || die 'Cannot read the installed board model. The card was left untouched.'
        local model
        model=$(LC_ALL=C sed -n 's/^\[[[:space:]]*[0-9.]*\] Machine model: //p' "$boot_dir/gizlet.log") || model=''
        unmount_boot || die 'Cannot unmount the boot partition. The card was left untouched.'
        if [ -z "$model" ] || [[ $model == *$'\n'* ]] || ! tr -d '\000' < "${work}/image-models" | tail -n +2 | grep -Fx -- "$model" >/dev/null; then
            die "Cannot verify that this image supports this card's board and display. Keep this card and use a spare card for a fresh installation."
        fi
    fi
    save_boot_files
    { cat "${work}/mbr"; dd if="${raw}" bs=512 skip=1 count=2047 2>/dev/null; } > "${work}/first"
    say "Updating ${target} ..."
    if [ "${os}" = mac ]; then
        card_dd loud if="${raw}" of="${target}" bs=1048576 skip=1 seek=1 count=$((start / 2048 - 1)) conv=notrunc
        card_dd quiet if="${work}/first" of="${target}" bs=1048576 count=1 conv=notrunc
    else
        card_dd loud if="${raw}" of="${target}" bs=1048576 skip=1 seek=1 count=$((start / 2048 - 1)) conv=notrunc,fsync status=progress
        card_dd quiet if="${work}/first" of="${target}" bs=1048576 count=1 conv=notrunc,fsync
        ${sudo} blockdev --rereadpt "${target}" 2>/dev/null || true
    fi
    restore_boot_files
}

# mbr_bytes FILE OFFSET COUNT: the bytes in hex.
mbr_bytes() { od -An -tx1 -v -j "$2" -N "$3" "$1" | tr -d ' \n'; }
# u16 FILE OFFSET: the 16-bit little-endian number at OFFSET.
u16() { od -An -tu2 -j "$2" -N 2 "$1" | tr -d ' '; }
# u32 FILE OFFSET: the 32-bit little-endian number at OFFSET.
u32() { od -An -tu4 -j "$2" -N 4 "$1" | tr -d ' '; }

# updated_mbr IMAGE_MBR CARD_MBR IMAGE_SUPER CARD_SUPER OUT [STORAGE_V2]:
# writes to OUT the image's first sector with the card's own partition 3 (and
# partition 4 on 4-partition storage-v2 cards), and fails unless the card is
# laid out as the image is. Partitions 1 and 2 must match the image's,
# partition 3 start where the image's does and hold the image's ext4 UUID (of
# any non-zero size). Partition 4 may be empty (3-partition card) or, when the
# image supports storage-v2, a non-overlapping MBR type 0x07 (exFAT) partition.
# Downgrading a 4-partition card with an image lacking storage-v2 is refused.
# The CHS fields are not compared: a first boot's sfdisk rewrites them. The
# SUPER files are the 1 KiB ext4 superblocks of partition 3.
updated_mbr() {
    local entry p3_start p3_size p4_hex p4_type p4_start p4_size storage_v2
    storage_v2=${6:-}
    if [ -z "${storage_v2}" ]; then
        if [ "$(mbr_bytes "$3" 120 10)" = 47495a4c455456415200 ]; then
            storage_v2=yes
        else
            storage_v2=no
        fi
    fi
    [ "$(mbr_bytes "$2" 510 2)" = 55aa ] || return 1
    for entry in 446 462; do
        [ "$(mbr_bytes "$2" $((entry + 4)) 1)" = "$(mbr_bytes "$1" $((entry + 4)) 1)" ] || return 1
        [ "$(mbr_bytes "$2" $((entry + 8)) 8)" = "$(mbr_bytes "$1" $((entry + 8)) 8)" ] || return 1
    done
    [ "$(mbr_bytes "$2" 482 1)" = "$(mbr_bytes "$1" 482 1)" ] || return 1
    [ "$(mbr_bytes "$2" 486 4)" = "$(mbr_bytes "$1" 486 4)" ] || return 1
    p3_start=$(u32 "$2" 486)
    p3_size=$(u32 "$2" 490)
    [ "${p3_start}" -gt 0 ] && [ "${p3_size}" -gt 0 ] || return 1
    p4_hex=$(mbr_bytes "$2" 494 16)
    if [ "${p4_hex}" != 00000000000000000000000000000000 ]; then
        [ "${storage_v2}" = yes ] || return 1
        p4_type=$(mbr_bytes "$2" 498 1)
        p4_start=$(u32 "$2" 502)
        p4_size=$(u32 "$2" 506)
        [ "${p4_type}" = 07 ] || return 1
        [ "${p4_size}" -gt 0 ] || return 1
        [ "${p4_start}" -ge $((p3_start + p3_size)) ] || return 1
        [ $((p4_start + p4_size)) -le 4294967295 ] || return 1
    fi
    [ "$(mbr_bytes "$3" 56 2)" = 53ef ] && [ "$(mbr_bytes "$4" 56 2)" = 53ef ] || return 1
    [ "$(mbr_bytes "$4" 104 16)" = "$(mbr_bytes "$3" 104 16)" ] || return 1
    {
        head -c 478 "$1"
        dd if="$2" bs=1 skip=478 count=32 2>/dev/null
        tail -c 2 "$1"
    } > "$5"
    [ "$(wc -c < "$5" | tr -d ' ')" = 512 ]
}

# Files of the user's own on the boot partition that an update keeps: the ssh
# public keys, a setup file not yet imported, dtbs/selection.txt, and any
# board-selection force-* overrides (Allwinner H700, A133, and future boards).
BOOT_FILES='authorized_keys setup.ini dtbs/selection.txt'

# boot_partition: partition 1 of ${disk}, the FAT boot partition.
boot_partition() {
    if [ "${os}" = mac ]; then echo "${disk}s1"
    else case "${disk}" in *[0-9]) echo "${disk}p1" ;; *) echo "${disk}1" ;; esac
    fi
}

# as_root COMMAND...: runs COMMAND as root. Writing the disk may need no sudo
# (a user with write access to it), but mounting on Linux always does.
as_root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }

# mount_boot ro|rw: mounts the boot partition at ${boot_dir}; unmount_boot.
mount_boot() {
    part=$(boot_partition)
    if [ "${os}" = mac ]; then
        if [ "$1" = ro ]; then diskutil mount readOnly "${part}" >/dev/null 2>&1 || return 1
        else diskutil mount "${part}" >/dev/null 2>&1 || return 1
        fi
        boot_dir=$(diskutil info "${part}" | sed -n 's/^ *Mount Point: *//p')
        [ -d "${boot_dir}" ] || return 1
    else
        [ -b "${part}" ] || return 1
        as_root blockdev --flushbufs "${part}" 2>/dev/null || true
        boot_dir=${work}/boot
        mkdir -p "${boot_dir}"
        # Owned by the user, who reads the files: root's mount would take
        # sudo's umask, which may hide them from the user.
        as_root mount -t vfat -o "$1,uid=$(id -u),gid=$(id -g),umask=077" "${part}" "${boot_dir}" 2>/dev/null || return 1
        boot_mounted=1
    fi
}
unmount_boot() {
    if [ "${os}" = mac ]; then diskutil unmount "${part}" >/dev/null
    else as_root umount "${boot_dir}" || return 1; boot_mounted=''
    fi
}

# save_boot_files: copies the boot partition's own files to ${keep}, a
# directory of its own outside ${work}, which is removed on exit: if a write
# fails after the boot partition is overwritten, they stay there, and cleanup
# and restore_boot_files say where. ${boot_backup} names it once the copy is
# whole.
save_boot_files() {
    local file path base had_nullglob=0
    kept='' kept_dtbs='' boot_backup=''
    keep=$(mktemp -d "${TMPDIR:-/tmp}/gizlet-boot-files.XXXXXX") || die 'cannot create a temporary directory; nothing was written'
    # The update rewrites the boot partition, so its files must be kept first.
    # A partition that cannot be listed would look as if it had none of them.
    { mount_boot ro && [ -r "${boot_dir}" ] && [ -x "${boot_dir}" ]; } || abort_save "cannot read the boot partition ${part} to keep its authorized_keys, setup.ini and force-* files; nothing was written"
    for file in ${BOOT_FILES}; do
        if [ -f "${boot_dir}/${file}" ] && [ ! -L "${boot_dir}/${file}" ]; then
            mkdir -p "${keep}/$(dirname "${file}")" || abort_save "cannot prepare backup directory for ${file}; nothing was written"
            cp "${boot_dir}/${file}" "${keep}/${file}" || abort_save "cannot read ${file} on the boot partition; nothing was written"
            kept="${kept} ${file}"
        fi
    done
    shopt -q nullglob && had_nullglob=1 || shopt -s nullglob
    for path in "${boot_dir}"/[fF][oO][rR][cC][eE]-*; do
        [ -f "${path}" ] && [ ! -L "${path}" ] || continue
        base=${path##*/}
        case "${base}" in
            [fF][oO][rR][cC][eE]- | *[!a-zA-Z0-9._-]*) continue ;;
        esac
        cp "${path}" "${keep}/${base}" || abort_save "cannot read ${base} on the boot partition; nothing was written"
        kept="${kept} ${base}"
    done
    [ "${had_nullglob}" = 1 ] || shopt -u nullglob
    # One-way migration from pre-v0.13.0 force-* root flags (preserving old boot.cmd precedence)
    # when the card has no dtbs/selection.txt yet.
    if [ ! -f "${keep}/dtbs/selection.txt" ]; then
        migrated_dtb=''
        for pair in \
            'force-r36s:r36s-v30.dtb' \
            'force-r36max-1024:r36max-1024.dtb' \
            'force-r36s-v12:r36s-v12.dtb' \
            'force-g80c:g80c.dtb' \
            'force-r36s-v20:r36s-v20.dtb'; do
            flag=${pair%%:*}
            dtb=${pair#*:}
            if [ -f "${boot_dir}/${flag}" ]; then
                migrated_dtb=${dtb}
                break
            fi
        done
        if [ -n "${migrated_dtb}" ]; then
            mkdir -p "${keep}/dtbs" || abort_save 'cannot prepare backup directory for dtbs/selection.txt; nothing was written'
            printf '%s\n' "${migrated_dtb}" > "${keep}/dtbs/selection.txt" || abort_save 'cannot migrate legacy board override; nothing was written'
            kept="${kept} dtbs/selection.txt"
        fi
    fi
    if [ -d "${boot_dir}/dtbs" ]; then
        mkdir -p "${keep}/dtbs-custom" || abort_save 'cannot prepare backup directory for custom DTBs; nothing was written'
        for dtb in "${boot_dir}"/dtbs/*.dtb "${boot_dir}"/dtbs/*.DTB; do
            [ -f "${dtb}" ] || continue
            base=$(basename "${dtb}")
            cp "${dtb}" "${keep}/dtbs-custom/${base}" || abort_save "cannot read dtbs/${base} on the boot partition; nothing was written"
            kept_dtbs="${kept_dtbs}${base}"$'\n'
        done
        [ -n "${kept_dtbs}" ] || rmdir "${keep}/dtbs-custom" 2>/dev/null || true
    fi
    unmount_boot || abort_save "cannot unmount ${part}; nothing was written"
    if [ -n "${kept}" ] || [ -n "${kept_dtbs}" ]; then boot_backup=${keep}; else rmdir "${keep}"; fi
}
# abort_save MESSAGE: removes the partial copy, then stops with MESSAGE.
abort_save() { rm -rf "${keep}"; die "$@"; }

restore_boot_files() {
    [ -n "${kept}" ] || [ -n "${kept_dtbs}" ] || return 0
    # From here on, ${keep} is named by the message below, not by cleanup's.
    boot_backup=''
    # macOS's cp -X leaves out extended attributes, which FAT would keep as ._ files.
    if mount_boot rw; then
        copied=yes
        for file in ${kept}; do
            case "${file}" in
                dtbs/*) [ -d "${boot_dir}/dtbs" ] || continue ;;
            esac
            if [ "${os}" = mac ]; then cp -X "${keep}/${file}" "${boot_dir}/${file}" || copied=''
            else as_root cp "${keep}/${file}" "${boot_dir}/${file}" || copied=''
            fi
        done
        if [ -n "${kept_dtbs}" ] && [ -d "${boot_dir}/dtbs" ]; then
            while IFS= read -r base; do
                [ -n "${base}" ] || continue
                # Never overwrite a DTB shipped in the new image; restore custom ones only.
                [ ! -e "${boot_dir}/dtbs/${base}" ] || continue
                if [ "${os}" = mac ]; then cp -X "${keep}/dtbs-custom/${base}" "${boot_dir}/dtbs/${base}" || copied=''
                else as_root cp "${keep}/dtbs-custom/${base}" "${boot_dir}/dtbs/${base}" || copied=''
                fi
            done <<EOF
${kept_dtbs}
EOF
        fi
        sync
        unmount_boot || true
        if [ -n "${copied}" ]; then
            rm -rf "${keep}"
            return 0
        fi
    fi
    say "Warning: cannot put the boot partition's own files back; copy them from ${keep}"
}

# grown_data IMAGE MBR DIR: grows the image's ext4 data filesystem, offline, to
# fill partition 3 of the grown MBR, as 4 KiB blocks to write over the card
# after the image: DIR/blocks holds them, and each line of DIR/list is
# "CARD_BLOCK INDEX" for block INDEX of DIR/blocks, primary superblock last,
# so a write cut short leaves the image's filesystem as it was. It takes only
# od and dd, no e2fsprogs.
#
# The image builds the filesystem for this (sdcard.cfg): one group of 32768
# 4 KiB blocks with meta_bg, 64-byte group descriptors and metadata_csum. Each
# new group holds its own bitmaps and inode table, marked unused, so none of
# them is written: only the superblock and its backups, the new group
# descriptor blocks and the last group's block bitmap are. Another image
# (an older release) leaves DIR/list empty, and the card's first boot grows
# its filesystem instead.
grown_data() {
    local start sectors base pad i n p g k at ov bb hs gd free flags csum_lo csum_hi
    local seed bpg ipg itb meta groups part last blocks old_blocks free_add over_add bitmap_at
    : > "$3/list"
    : > "$3/blocks"
    grow_n=0
    start=$(u32 "$2" 486)
    sectors=$(u32 "$2" 490)
    [ $((start % 8)) = 0 ] || return 0
    base=$((start / 8))
    dd if="$1" of="$3/head" bs=4096 skip="${base}" count=2 2>/dev/null
    grow_sb=($(od -An -tu1 -v -j 1024 -N 1024 "$3/head"))
    [ "${#grow_sb[@]}" = 1024 ] || return 0
    grow_d=("${grow_sb[@]}")
    # magic, 4 KiB blocks, block and cluster groups, one group, the layout and
    # features above, no reserved descriptor blocks; not mounted since.
    get 0x38 2; [ "${r}" = $((0xEF53)) ] || return 0
    get 0x18 4; [ "${r}" = 2 ] || return 0
    get 0x14 4; [ "${r}" = 0 ] || return 0
    get 0x20 4; bpg=${r}; [ "${bpg}" = 32768 ] || return 0
    get 0x24 4; [ "${r}" = "${bpg}" ] || return 0
    get 0x04 4; old_blocks=${r}; [ "${old_blocks}" = "${bpg}" ] || return 0
    get 0x150 4; [ "${r}" = 0 ] || return 0
    get 0x5C 4; [ $((r & 0x210)) = 0 ] || return 0                         # no resize_inode, sparse_super2
    get 0x60 4; [ $((r & 0x290)) = $((0x290)) ] && [ $((r & ~0x22D2)) = 0 ] || return 0  # meta_bg, 64bit, flex_bg
    p=${r}
    get 0x64 4; [ $((r & 0x401)) = $((0x401)) ] && [ $((r & 0x210)) = 0 ] || return 0  # metadata_csum, sparse_super; no bigalloc, gdt_csum
    get 0xFE 2; [ "${r}" = 64 ] || return 0
    get 0xCE 2; [ "${r}" = 0 ] || return 0
    get 0x3A 2; [ "${r}" = 1 ] || return 0                                  # cleanly unmounted
    get 0x104 4; meta=${r}; [ "${meta}" -le 1 ] || return 0
    get 0x28 4; ipg=${r}
    get 0x58 2; itb=$((ipg * r / 4096))
    [ $((ipg * r % 4096)) = 0 ] && [ "${ipg}" -gt 0 ] && [ "${ipg}" -lt 65536 ] || return 0
    crc_table
    if [ $((p & 0x2000)) != 0 ]; then
        get 0x270 4; seed=${r}
    else
        c=$((0xFFFFFFFF)); crc32c "${grow_sb[@]:104:16}"; seed=${c}
    fi
    # The new size: the partition's whole blocks, less a last group too small
    # to hold its own metadata.
    part=$((sectors / 8))
    groups=$(( (part + bpg - 1) / bpg ))
    [ "${groups}" -gt 1 ] || return 0
    grow_supers='0 1'
    for p in 3 5 7; do
        n=${p}
        while [ "${n}" -lt "${groups}" ]; do grow_supers="${grow_supers} ${n}"; n=$((n * p)); done
    done
    last=$((part - (groups - 1) * bpg))
    group_overhead $((groups - 1)) "${meta}" "${itb}"
    if [ "${last}" -lt $((r + 50)) ]; then groups=$((groups - 1)); last=${bpg}; fi
    [ "${groups}" -gt 1 ] || return 0
    blocks=$(( (groups - 1) * bpg + last ))
    # Group descriptor blocks, 64 descriptors each: the image's group 0, then
    # the new groups.
    free_add=0 over_add=0 n=0
    : > "$3/gdt"
    dd if="$3/head" bs=64 skip=64 count=1 2>/dev/null >> "$3/gdt"
    for ((g = 1; g < groups; g++)); do
        group_overhead "${g}" "${meta}" "${itb}"
        ov=${r} hs=${grow_hs} gd=${grow_gd}
        bb=$((g * bpg + hs + gd))
        if [ "${g}" = $((groups - 1)) ]; then
            free=$((last - ov)) flags=1          # INODE_UNINIT; e2fsck wants the last block bitmap written
            block_bitmap "${ov}" "${last}" "$3/bitmap"
            bitmap_at=${bb}
            c=${seed}; crc32c "${grow_d[@]}"
            csum_lo=$((c & 0xFFFF)) csum_hi=$((c >> 16))
        else
            free=$((bpg - ov)) flags=3 csum_lo=0 csum_hi=0   # INODE_UNINIT | BLOCK_UNINIT
        fi
        free_add=$((free_add + free)) over_add=$((over_add + ov))
        grow_d=(0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)
        put 0 4 "${bb}"; put 4 4 $((bb + 1)); put 8 4 $((bb + 2))
        put 12 2 "${free}"; put 14 2 "${ipg}"; put 18 2 "${flags}"
        put 24 2 "${csum_lo}"; put 28 2 "${ipg}"; put 56 2 "${csum_hi}"
        c=${seed}; crc32c $((g & 255)) $((g >> 8 & 255)) $((g >> 16 & 255)) $((g >> 24 & 255)) "${grow_d[@]}"
        put 30 2 $((c & 0xFFFF))
        printf -v p '\\%03o' "${grow_d[@]}"
        printf "${p}"
    done >> "$3/gdt"
    pad=$(( (64 - groups % 64) % 64 ))
    [ "${pad}" = 0 ] || dd if=/dev/zero bs=64 count="${pad}" 2>/dev/null >> "$3/gdt"
    # Each descriptor block where the groups that hold it keep it.
    for ((k = 0; k * 64 < groups; k++)); do
        if [ "${k}" -lt "${meta}" ]; then
            for g in ${grow_supers}; do
                [ "${g}" -lt "${groups}" ] && [ "${g}" -lt $((meta * 64)) ] || continue
                block_at $((g * bpg + 1 + k)) "$3/gdt" "${k}" "$3"
            done
        else
            for g in $((k * 64)) $((k * 64 + 1)) $((k * 64 + 63)); do
                [ "${g}" -lt "${groups}" ] || continue
                group_overhead "${g}" "${meta}" "${itb}"
                block_at $((g * bpg + grow_hs)) "$3/gdt" "${k}" "$3"
            done
        fi
    done
    # The last group's block bitmap, written in the loop's last pass.
    block_at "${bitmap_at}" "$3/bitmap" 0 "$3"
    # The superblock: sizes and counts, its backups in the groups that keep one.
    grow_d=("${grow_sb[@]}")
    get 0x08 4; put 0x08 4 $((r * blocks / old_blocks)); put 0x154 4 0
    put 0x04 4 "${blocks}"; put 0x150 4 0
    put 0x00 4 $((groups * ipg))
    get 0x10 4; put 0x10 4 $((r + (groups - 1) * ipg))
    get 0x0C 4; put 0x0C 4 $((r + free_add)); put 0x158 4 0
    get 0x248 4; [ "${r}" = 0 ] || put 0x248 4 $((r + over_add))
    for g in ${grow_supers#0 } 0; do
        [ "${g}" -lt "${groups}" ] || continue
        put 0x5A 2 $((g & 0xFFFF))
        c=$((0xFFFFFFFF)); crc32c "${grow_d[@]:0:1020}"
        put 0x3FC 4 "${c}"
        printf -v p '\\%03o' "${grow_d[@]}"
        if [ "${g}" = 0 ]; then
            # The primary superblock sits 1 KiB into block 0.
            dd if="$3/head" bs=1024 count=1 2>/dev/null > "$3/super"
            printf "${p}" >> "$3/super"
            dd if="$3/head" bs=1024 skip=2 count=2 2>/dev/null >> "$3/super"
            block_at 0 "$3/super" 0 "$3"
        else
            printf "${p}" > "$3/super"
            dd if=/dev/zero bs=1024 count=3 2>/dev/null >> "$3/super"
            block_at $((g * bpg)) "$3/super" 0 "$3"
        fi
    done
}

# get OFFSET SIZE: r is the little-endian number at OFFSET of the superblock.
get() { local i; r=0; for ((i = $2 - 1; i >= 0; i--)); do r=$(( r << 8 | grow_sb[$1 + i] )); done; }
# put OFFSET SIZE VALUE: stores VALUE little-endian at OFFSET of grow_d.
put() { local i; for ((i = 0; i < $2; i++)); do grow_d[$1 + i]=$(( $3 >> 8 * i & 255 )); done; }

# group_overhead GROUP FIRST_META_BG INODE_TABLE_BLOCKS: r is the number of
# metadata blocks at the start of GROUP: grow_hs for a superblock backup,
# grow_gd group descriptor blocks, the two bitmaps and the inode table.
group_overhead() {
    grow_hs=0
    case " ${grow_supers} " in *" $1 "*) grow_hs=1 ;; esac
    if [ "$1" -lt $(($2 * 64)) ]; then
        grow_gd=$((grow_hs * $2))
    else
        case $(($1 % 64)) in 0 | 1 | 63) grow_gd=1 ;; *) grow_gd=0 ;; esac
    fi
    r=$((grow_hs + grow_gd + 2 + $3))
}

# block_bitmap USED END FILE: writes to FILE the block bitmap of a group whose
# first USED blocks are metadata and that ends at block END; grow_d is it.
block_bitmap() {
    local i lo v
    grow_d=()
    for ((i = 0; i < 4096; i++)); do
        lo=$((i * 8))
        if [ $((lo + 8)) -le "$1" ] || [ "${lo}" -ge "$2" ]; then v=255
        elif [ "${lo}" -ge "$1" ] && [ $((lo + 8)) -le "$2" ]; then v=0
        else
            v=0
            [ $((lo + 8)) -le "$2" ] || v=$(( 255 & ~((1 << ($2 - lo)) - 1) ))
            [ "${lo}" -ge "$1" ] || v=$(( v | ((1 << ($1 - lo)) - 1) ))
        fi
        grow_d[i]=${v}
    done
    printf -v v '\\%03o' "${grow_d[@]}"
    printf "${v}" > "$3"
}

# block_at FS_BLOCK FILE INDEX DIR: lists block INDEX of FILE for FS_BLOCK, as
# the card block ${base} (grown_data's partition start) blocks further on;
# grow_n counts the blocks in DIR/blocks.
block_at() {
    dd if="$2" bs=4096 skip="$3" count=1 2>/dev/null >> "$4/blocks"
    echo "$((base + $1)) ${grow_n}" >> "$4/list"
    grow_n=$((grow_n + 1))
}

# crc_table: crc_t is the CRC-32C (Castagnoli) table.
crc_table() {
    local i j c
    for ((i = 0; i < 256; i++)); do
        c=${i}
        for ((j = 0; j < 8; j++)); do c=$(( c & 1 ? c >> 1 ^ 0x82F63B78 : c >> 1 )); done
        crc_t[i]=${c}
    done
}
# crc32c BYTE...: continues the CRC-32C in c over the bytes, without the final
# inversion, as ext4 keeps its checksums.
crc32c() { local b; for b in "$@"; do c=$(( crc_t[(c ^ b) & 255] ^ c >> 8 )); done; }


if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
