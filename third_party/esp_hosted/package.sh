#!/bin/sh
set -eu
archive=$1 root=$2 release=$3 jobs=$4
work=/tmp/esp-hosted
mkdir "$work"
trap 'rm -rf "$work"' EXIT
tar -xf "$archive" --strip-components=1 -C "$work"
source_dir="$work/host"
modules="$root/usr/lib/modules/$release/extra"
make -s -j"$jobs" M="$source_dir" target=usb modules
mkdir -p "$modules" "$root/usr/lib/modprobe.d" "$root/usr/share/licenses/esp-hosted"
install -m 0644 "$source_dir/esp32_usb.ko" "$modules/esp32_usb.ko"
"${CROSS_COMPILE}strip" --strip-debug "$modules/esp32_usb.ko"
echo 'options esp32_usb radio_service=bt' > "$root/usr/lib/modprobe.d/esp-hosted.conf"
cp "$source_dir/LICENSE" "$root/usr/share/licenses/esp-hosted/LICENSE"
