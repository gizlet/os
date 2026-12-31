#!/bin/sh
set -eu
archive=$1 root=$2 release=$3 jobs=$4
work=/tmp/rk915
mkdir "$work"
trap 'rm -rf "$work"' EXIT
tar -xf "$archive" --strip-components=1 -C "$work"
make -s -j"$jobs" M="$work" BUSIF=SDIO ROM=true CHIP=RK915 modules
modules="$root/usr/lib/modules/$release/extra"
mkdir -p "$modules" "$root/usr/lib/firmware" "$root/usr/share/licenses/rk915"
install -m 0644 "$work/rk915.ko" "$modules/rk915.ko"
"${CROSS_COMPILE}strip" --strip-debug "$modules/rk915.ko"
install -m 0644 "$work/firmware/rk915_fw.bin" "$work/firmware/rk915_patch.bin" "$root/usr/lib/firmware/"
install -m 0644 "$work/LICENSE" "$root/usr/share/licenses/rk915/LICENSE"
