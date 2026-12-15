#!/bin/bash
# Verify one GL stack for native apps, direct consumers and software fallback.
set -euo pipefail
if [[ $1 == --g31-dev || $1 == --g31-package ]]; then
    mode=$1
    build=$(realpath "$2")
    manifest=$(realpath "$3")
    archive=$(realpath "$4")
    pin=$(realpath "$5")
    export LC_ALL=C
    sh "$build" --check-g31-dev "$manifest" "$archive" "$pin"
    reject() {
        local reason=$1 input=$2 payload=$3 checksum=$4
        local scratch
        scratch=$(mktemp -d)
        if (cd "$scratch" && sh "$build" --check-g31-dev "$input" "$payload" "$checksum") 2>"$scratch/error"; then
            echo "unexpectedly accepted $reason" >&2
            exit 1
        fi
        grep -F "$reason" "$scratch/error"
    }
    echo invalid > bad-pin
    reject "manifest pin mismatch" "$manifest" "$archive" "$PWD/bad-pin"
    cp "$archive" tampered.tar
    printf x >> tampered.tar
    reject "archive digest mismatch" "$manifest" "$PWD/tampered.tar" "$pin"
    # Re-pin an internally inconsistent manifest to test the per-file and
    # ABI checks independently of the outer SHA-256.
    for field in 'runtime/lib/libgbm.so.1' 'build_id'; do
        sed "s|\(\"$field\"[[:space:]]*:[[:space:]]*\"\)[0-9a-f]*|\1bad|" "$manifest" > changed.json
        sha256sum changed.json | cut -d' ' -f1 > changed-pin
        reason="file digest mismatch"
        if [[ $field == build_id ]]; then reason="build ID"; fi
        reject "$reason" "$PWD/changed.json" "$archive" "$PWD/changed-pin"
    done
    if [[ $mode == --g31-package ]]; then exit 0; fi
    rt=$PWD/runtime
    unsquashfs -no-progress -d "$rt" "$6"
    grep -Eq '^r1-[[:xdigit:]]{8}$' "$rt/runtime-id"
    for file in $(cd g31-stage && find lib share -type f); do
        cmp "g31-stage/$file" "$rt/$file"
    done
    test ! -e "$rt/lib/dri"
    test ! -e "$rt/lib/gbm"
    test "$(find "$rt/share/glvnd/egl_vendor.d" "$rt/share/vulkan/icd.d" -name '*.json' | wc -l)" -eq 2
    test -z "$(find "$rt/lib" -name '*_mesa.so*' -o -name 'libgallium*' -o -name 'libvulkan_lvp*' -o -name 'libvulkan_panfrost*')"
    gcc -DGIZLET_G31_DEV -O2 -Wall -Wextra -Werror "$7" -o probe -ldl
    export HOME=$PWD XDG_CACHE_HOME=$PWD/cache
    "$rt/bin/gizlet-run" "$PWD/probe" > loaded
    for so in libgbm.so.1 libg31_core.so.1 libEGL_g31.so.0 libvulkan_g31.so; do
        grep -Fx "$rt/lib/$so" loaded
    done
    exit 0
fi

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
