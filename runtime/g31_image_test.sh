#!/bin/bash
# Exercise the card layout with a local file, including the ext4 journal.
set -euo pipefail
image=$1
unsquashfs -no-progress -d rt "$image" lib/g31 lib/gbm lib/dri/rockchip_dri.so lib/dri/libdril_dri.so bin/gizlet-run
for so in libEGL_mesa.so.0 libgbm.so.1 libgallium-26.0.4.so dri_gbm.so \
    drirc.d/00-gizlet-g31.conf drirc.d/00-mesa-defaults.conf drirc.d/01-zenith-panfrost.conf; do
    test -s "rt/lib/g31/$so" || { echo "Missing $so. Build with --define=gizlet_g31=1" >&2; exit 1; }
done
test -s rt/lib/gbm/dri_gbm.so
test -s rt/lib/dri/rockchip_dri.so
test -x rt/bin/gizlet-run
# Keep these parameters in sync with soc/rockchip/rk3326/sdcard.cfg.in.
truncate -s 128M data.ext4
mke2fs -q -F -t ext4 -b 4096 -i 65536 -O ^resize_inode,meta_bg data.ext4
debugfs -w -R 'mkdir /device' data.ext4
debugfs -w -R 'mkdir /device/runtime' data.ext4
debugfs -w -R "write $image /device/runtime/1.sqfs" data.ext4
debugfs -w -R 'mkdir /profiles' data.ext4
debugfs -R 'dump /device/runtime/1.sqfs check.sqfs' data.ext4
cmp "$image" check.sqfs
debugfs -R 'stat /profiles' data.ext4 | grep -q 'Type: directory'
e2fsck -fn data.ext4
