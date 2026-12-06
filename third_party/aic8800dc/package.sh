#!/bin/sh
set -eu
archive=$1 output=$2 jobs=$3
work=$(mktemp -d)
tar -xf "$archive" --strip-components=1 -C "$work"
release=$(make -s kernelrelease)
source_dir="$work/drivers/aic8800"
root="$work/package"
modules="$root/usr/lib/modules/$release"
make -s -j"$jobs" modules
make -s INSTALL_MOD_PATH="$root/usr" INSTALL_MOD_STRIP=--strip-debug DEPMOD=true modules_install
rm -f "$modules/build" "$modules/source"
make -s -j"$jobs" M="$source_dir" modules
mkdir -p "$modules/extra"
for name in aic_load_fw aic8800_fdrv; do
    install -m 0644 "$source_dir/$name/$name.ko" "$modules/extra/"
    "${CROSS_COMPILE}strip" --strip-debug "$modules/extra/$name.ko"
done
firmware="$root/usr/lib/firmware/aic8800"
mkdir -p "$firmware" "$root/usr/lib/modprobe.d" "$root/usr/share/licenses/aic8800dc"
cp -r "$work/fw/aic8800DC" "$firmware/"
for file in "$firmware/aic8800DC/"*; do
    name=$(basename "$file")
    ln -s "aic8800DC/$name" "$firmware/$name"
done
echo 'options aic_load_fw aic_fw_path=/lib/firmware/aic8800' > "$root/usr/lib/modprobe.d/aic8800dc.conf"
cp "$work/LICENSE" "$root/usr/share/licenses/aic8800dc/LICENSE"
tar --owner=0 --group=0 --sort=name --mtime="@$SOURCE_DATE_EPOCH" -cf "$output" -C "$root" usr
