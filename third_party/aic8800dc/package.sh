#!/bin/sh
set -eu
archive=$1 root=$2 release=$3 jobs=$4
work=/tmp/aic8800dc
mkdir "$work"
trap 'rm -rf "$work"' EXIT
tar -xf "$archive" --strip-components=1 -C "$work"
source_dir="$work/drivers/aic8800"
modules="$root/usr/lib/modules/$release/extra"
make -s -j"$jobs" M="$source_dir" modules
mkdir -p "$modules"
for name in aic_load_fw aic8800_fdrv; do
    install -m 0644 "$source_dir/$name/$name.ko" "$modules/$name.ko"
    "${CROSS_COMPILE}strip" --strip-debug "$modules/$name.ko"
done
firmware="$root/usr/lib/firmware/aic8800"
mkdir -p "$firmware" "$root/usr/lib/modprobe.d" "$root/usr/share/licenses/aic8800dc"
cp -r "$work/fw/aic8800DC" "$firmware/"
for file in "$firmware/aic8800DC/"*; do
    name=$(basename "$file")
    ln -s "aic8800DC/$name" "$firmware/$name"
done
cat > "$root/usr/lib/modprobe.d/aic8800dc.conf" <<'EOF'
options aic_load_fw aic_fw_path=/lib/firmware/aic8800
# Disable driver power-save and 2.4 GHz HT40 to prevent periodic TX stalls and TCP RTOs during streaming.
options aic8800_fdrv ps_on=0 use_2040=0
EOF
cp "$work/LICENSE" "$root/usr/share/licenses/aic8800dc/LICENSE"
