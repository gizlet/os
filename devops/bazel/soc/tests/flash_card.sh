#!/usr/bin/env bash
# flash_card.sh FLASH_SH IMAGE CARD BYTES: writes IMAGE to the file CARD of
# BYTES bytes as flash.sh writes a card: the image, its partition table with
# the data partition extended to the end, and the data filesystem grown to fill
# it. Prints the number of filesystem blocks written to grow it.
#
# flash_card.sh --update FLASH_SH IMAGE CARD: updates Gizlet OS on the card
# file CARD from IMAGE as flash.sh's update does, keeping its data partition
# and user boot-partition files (authorized_keys, setup.ini, force-*).
set -euo pipefail
update=''
if [ "$1" = --update ]; then update=yes; shift; fi
flash=$1 image=$2 card=$3 bytes=${4:-}
source "${flash}"
work=$(mktemp -d)
trap 'rm -rf "${work}"' EXIT
sudo=''
if [ -n "${update}" ]; then
    raw=${image} target=${card} disk=${card} os=linux
    boot_mode=''
    as_root() { "$@"; }
    mount_boot() {
        boot_mode=$1
        boot_dir="$work/boot"
        rm -rf "$boot_dir"
        mkdir -p "$boot_dir"
        local boot_start entry name
        boot_start=$(u32 "$work/card-mbr" 454)
        while IFS= read -r entry; do
            name=${entry#::/}
            name=${name#::}
            case "$name" in
                gizlet.log | authorized_keys | setup.ini | force-*)
                    mcopy -n -i "$target@@$((boot_start * 512))" "::${name}" "$boot_dir/${name}" 2>/dev/null || :
                    ;;
            esac
        done < <(mdir -b -i "$target@@$((boot_start * 512))" :: 2>/dev/null || :)
    }
    unmount_boot() {
        if [ "${boot_mode}" = rw ]; then
            local boot_start file
            boot_start=$(u32 "$work/mbr" 454)
            for file in ${kept}; do
                mcopy -o -i "$target@@$((boot_start * 512))" "$boot_dir/$file" "::${file}"
            done
        fi
        boot_mode=''
    }
    update_card
    exit 0
fi
rm -f "${card}"
truncate -s "${bytes}" "${card}"
raw=${image} target=${card} disk=${card} os=linux
erase_card 2>/dev/null
[ -z "${FLASH_CARD_KEEP:-}" ] || cp "${work}/list" "${work}/blocks" "${FLASH_CARD_KEEP}"
wc -l < "${work}/list" | tr -d ' '
