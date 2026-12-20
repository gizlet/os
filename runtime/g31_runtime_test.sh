#!/bin/bash
# Verify one GL stack for native apps, direct consumers and software fallback.
set -euo pipefail
mkdir expected
tar -xf "$1" -C expected
rt=$PWD/runtime
unsquashfs -no-progress -d "$rt" "$2"
grep -Eq '^r1-[[:xdigit:]]{8}$' "$rt/runtime-id"
test -s "$rt/share/doc/mesa-libgallium/copyright"
test -s "$rt/share/drirc.d/00-gizlet-g31.conf"
test ! -e "$rt/lib/g31"
test ! -e "$rt/lib/stock"
test -s "$rt/lib/dri/zink_dri.so"
for file in $(cd expected && find lib share -type f); do
    cmp "expected/$file" "$rt/$file"
done
for pattern in 'libEGL_mesa.so*' 'libgbm.so*' 'libgallium-*.so' 'dri_gbm.so'; do
    test "$(find "$rt/lib" -name "$pattern" | wc -l)" -eq 1
done

export HOME=$PWD XDG_CACHE_HOME=$PWD/cache
# Check the actual inventory and decoded frames at native ARM64 speed.
# OpenH264 buffers the first picture until it sees the second one.
video_probe=("$rt/bin/gizlet-run" "$rt/bin/gizlet-video-info")
"${video_probe[@]}" >inventory
grep -Fxi 'sdl KMSDRM' inventory
for decoder in avdec_h264 openh264dec; do
    grep -Fx "h264 $decoder" inventory
    "${video_probe[@]}" "$decoder" "$rt/share/gizlet/video-sample.h264" >frame
    grep -Fx 'frame I420' frame
done
if "${video_probe[@]}" avdec_h264 /dev/null; then
    echo 'Empty stream reported a decoded frame' >&2
    exit 1
fi
gcc -O2 -Wall -Wextra -Werror -o probe "$3" -ldl
for mode in launcher direct; do
    echo "Driver selection $mode"
    if [[ $mode == launcher ]]; then
        "$rt/bin/gizlet-run" "$PWD/probe" >loaded
    else
        GBM_BACKENDS_PATH="$rt/lib/gbm" "$rt/lib/ld-linux-aarch64.so.1" --library-path "$rt/lib" "$PWD/probe" >loaded
    fi
    grep -Fx "$rt/lib/libEGL_mesa.so.0" loaded
    grep -Fx "$rt/lib/libgbm.so.1" loaded
    grep -Fx "$rt/lib/libGLX_mesa.so.0" loaded
    grep -Fx "$rt/lib/gbm/dri_gbm.so" loaded
    grep -Fx "$rt/lib/libgallium-26.3.2.so" loaded
    test "$(grep -c '/libgallium-' loaded)" = 1
done
for driver in default llvmpipe softpipe; do
    (
        if [[ $driver != default ]]; then export GALLIUM_DRIVER="$driver"; fi
        LIBGL_ALWAYS_SOFTWARE=1 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info" >software
        grep -F 'Mesa 26.3.2' software
        if [[ $driver == default ]]; then driver=llvmpipe; fi
        grep -F "renderer: $driver" software
        grep -F 'render: ok' software
    )
done
