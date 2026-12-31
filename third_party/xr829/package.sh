#!/bin/sh
set -eu
archive=$1 root=$2 release=$3 jobs=$4
work=/tmp/xr829
mkdir "$work"
trap 'rm -rf "$work"' EXIT
tar -xf "$archive" --strip-components=1 -C "$work"

make -s -j"$jobs" M="$work" modules

modules="$root/usr/lib/modules/$release/extra"
mkdir -p "$modules" "$root/usr/share/licenses/xr829"
install -m 0644 "$work/xradio_wlan.ko" "$modules/xradio_wlan.ko"
"${CROSS_COMPILE}strip" --strip-debug "$modules/xradio_wlan.ko"
cp "$work/LICENSE" "$root/usr/share/licenses/xr829/LICENSE"
