#!/bin/sh
# Runs in the build VM: unpack /in/base.sqfs, add the files under /in/files
# (0644) and /in/executables (0755), and write a read-only SquashFS to /out.
# Usage: overlay_base.sh OUTPUT
set -eu
umask 022
out=$1
root=/tmp/root

unsquashfs -no-progress -quiet -d "$root" /in/base.sqfs

install_tree() {
    [ -d "$1" ] || return 0
    (cd "$1" && find . -type f | LC_ALL=C sort) | while IFS= read -r path; do
        dest="$root/${path#./}"
        if [ -e "$dest" ] || [ -L "$dest" ]; then
            echo "overlay_base: destination already exists in base image: ${path#./}" >&2
            exit 1
        fi
        install -D -m "$2" "$1/$path" "$dest"
    done
}
install_tree /in/files 0644
install_tree /in/executables 0755

epoch=$SOURCE_DATE_EPOCH
unset SOURCE_DATE_EPOCH
mkdir -p "$(dirname "/out/$out")"
mksquashfs "$root" "/out/$out" -comp zstd -noappend -all-time "$epoch" -mkfs-time "$epoch" -no-progress -quiet
