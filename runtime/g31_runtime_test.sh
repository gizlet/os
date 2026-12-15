#!/bin/bash
# Verify one GL stack for native apps, direct consumers and software fallback.
set -euo pipefail
if [[ $1 == --g31-trial ]]; then
    # Exercise the real pair check and OTA state transitions in a private
    # tree. Neither the display nor the machine's mount table is touched.
    private=$(realpath "$2")
    public=$(realpath "$3")
    work=$(mktemp -d)
    export HOME="$work" XDG_CACHE_HOME="$work/cache"
    mkdir -p "$work"/{run,device/ota,legacy}
    store="$work/device/ota"
    candidate=v2.0.0.aBc123
    previous=v1.0.0.abc123
    next="$store/$candidate"
    prev="$store/$previous"
    rt="$next/root"
    mkdir -p "$next/launcher/bin" "$prev/launcher/bin" "$prev/root"
    ln -s /bin/true "$work/legacy/start"
    ln -s /bin/true "$next/launcher/start"
    ln -s /bin/true "$prev/launcher/start"
    touch "$prev/confirmed" "$prev/legacy-runtime" "$next/legacy-runtime"
    install -m 0755 "$private" "$next/launcher/bin/gizlet-launcher"
    install -m 0755 "$public" "$prev/launcher/bin/gizlet-launcher"
    unsquashfs -no-progress -d "$rt" "$4"
    pin=$(sha256sum "$rt/share/doc/g31/graphics.json" | cut -d' ' -f1)
    "$rt/bin/gizlet-run" --list "$private" > "$work/ldd"
    for lib in libEGL.so.1 libgbm.so.1 libGLESv2.so.2 libdrm.so.2; do
        grep -F "$lib => $rt/lib/$lib" "$work/ldd"
    done
    if grep -F libraylib "$work/ldd"; then exit 1; fi
    # Run the shipped shell functions verbatim against relocated state.
    # Use the already unpacked fixtures instead of mounting anything.
    definitions=$(sed '/^case ${1-} in/,$d' "$5" |
        sed -e "s|/run/gizlet-ota-|$work/run/gizlet-ota-|g" -e "s|/data/device|$work/device|g")
    check=$(sed -n '/^check_graphics() {/,/^}/p' "$6")
    invoke() {
        sh -eu -c "$definitions
$check
"'
            runtime_helper=verify_pair
            verify_pair() { check_graphics "$2/root" "$2/launcher/bin/gizlet-launcher"; }
            mountpoint() { return 0; }
            umount() { return 0; }
            "$@"
        ' test "$@"
    }
    reject_trial() {
        if invoke "$@"; then echo "accepted invalid trial $*" >&2; exit 1; fi
    }
    invoke verify_pair pair "$next"
    invoke verify_pair pair "$prev"
    reject_trial check_graphics "$rt"
    reject_trial check_graphics "$rt" "$public"
    reject_trial check_graphics "$prev/root" "$private"

    ln -s "$previous" "$store/current"
    stage_trial() {
        ln -sfnT "$candidate" "$store/pending"
        ln -sfnT "$candidate" "$store/attempt"
        ln -sfnT "$candidate" "$work/run/gizlet-ota-trial"
        ln -sfnT "$rt" "$work/run/gizlet-ota-runtime"
        ln -sfnT "$next/launcher" "$work/run/gizlet-ota-launcher"
    }
    stage_trial
    reject_trial confirm
    reject_trial confirm "$previous" "$pin" 42
    reject_trial confirm "$candidate" wrong 42
    reject_trial confirm "$candidate" "$pin" 0
    for file in share/doc/g31/graphics.json lib/libvulkan_g31.so share/glvnd/egl_vendor.d/50_g31.json; do
        mv "$rt/$file" "$work/intact"
        echo 'other generation' > "$rt/$file"
        reject_trial confirm "$candidate" "$pin" 42
        mv "$work/intact" "$rt/$file"
    done
    test ! -e "$next/confirmed"
    test "$(readlink "$store/current")" = "$previous"
    # Interrupted prior attempt, then a Launcher that exits without a flip.
    for reason in interrupted no-flip; do
        stage_trial
        if [ "$reason" = no-flip ]; then rm "$store/attempt"; fi
        invoke run "$work/legacy" factory
        test "$(readlink "$store/current")" = "$previous"
        test "$(cat "$store/failed")" = v2.0.0
        test -f "$prev/confirmed" && test ! -e "$next/confirmed"
        test ! -e "$work/run/gizlet-ota-healthy"
        test "$(readlink "$work/run/gizlet-ota-runtime")" = "$prev/root"
        test "$(readlink "$work/run/gizlet-ota-launcher")" = "$prev/launcher"
    done
    # The DRM state and cookie correlation have their own host tests.
    # Supply a valid simulated notification only to the isolated state tree.
    stage_trial
    invoke confirm "$candidate" "$pin" 42
    test "$(readlink "$store/current")" = "$candidate"
    test "$(readlink "$store/previous")" = "$previous"
    test -f "$next/confirmed" && test -f "$work/run/gizlet-ota-healthy"
    test ! -e "$store/pending" && test ! -e "$store/attempt"
    reject_trial confirm "$candidate" "$pin" 42
    exit 0
fi

if [[ $1 == --g31-dev || $1 == --g31-package || $1 == --g31-sdk ]]; then
    mode=$1
    build=$(realpath "$2")
    manifest=$(realpath "$3")
    archive=$(realpath "$4")
    pin=$(realpath "$5")
    export LC_ALL=C
    check=--check-g31-dev
    if [[ $mode == --g31-sdk ]]; then
        check=--check-g31-sdk
        umask 022
    fi
    sh "$build" "$check" "$manifest" "$archive" "$pin"
    reject() {
        local reason=$1 input=$2 payload=$3 checksum=$4
        local scratch
        scratch=$(mktemp -d)
        if (cd "$scratch" && sh "$build" "$check" "$input" "$payload" "$checksum") 2>"$scratch/error"; then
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
    if [[ $mode == --g31-sdk ]]; then
        # The VM already has X11 and GLX development headers. Do not
        # execute samples or install their files into the system sysroot.
        gcc -std=c11 -fsyntax-only -Wall -Wextra -Werror -Ig31-sdk/include g31-sdk/examples/*.c
        PKG_CONFIG_PATH= PKG_CONFIG_LIBDIR="$PWD/g31-sdk/lib/pkgconfig" \
            pkg-config --validate egl glesv2 gl glx opengl gbm vulkan
        tar -tf "$archive" > entries
        sha() { sha256sum "$1" | cut -d' ' -f1; }
        original=$(sha "$archive")
        sed 's|\("sdk/examples/glx.c"[[:space:]]*:[[:space:]]*"\)[0-9a-f]*|\1bad|' "$manifest" > changed.json
        sha changed.json > changed-pin
        reject "file digest mismatch examples/glx.c" "$PWD/changed.json" "$archive" "$PWD/changed-pin"
        # Rebuild and re-pin each invalid candidate, so the inner checks
        # must still work when both outer digests are consistent.
        reject_sdk() {
            local reason=$1 file=$2
            (cd g31-sdk && tar --format=gnu --blocking-factor=1 --owner=0 --group=0 \
                --mtime=@1704067200 -cf ../changed.tar -T ../entries)
            sed -e "s/$original/$(sha changed.tar)/" \
                -e "s|\(\"sdk/$file\"[[:space:]]*:[[:space:]]*\"\)[0-9a-f]*|\1$(sha "g31-sdk/$file")|" \
                "$manifest" > changed.json
            sha changed.json > changed-pin
            reject "$reason" "$PWD/changed.json" "$PWD/changed.tar" "$PWD/changed-pin"
            rm "g31-sdk/$file"
            tar -xf "$archive" -C g31-sdk "$file"
        }
        chmod 755 g31-sdk/include/gbm.h
        reject_sdk "noncanonical SDK entry include/gbm.h" include/gbm.h
        printf '\n' >> g31-sdk/include/EGL/egl.h
        reject_sdk "SDK upstream digest mismatch include/EGL/egl.h" include/EGL/egl.h
        printf 'INPUT ( /usr/lib/libEGL.so.1 )\n' > g31-sdk/lib/libEGL.so
        reject_sdk "SDK link target EGL" lib/libEGL.so
        ln -sf libGL.so g31-sdk/lib/libGLX.so
        reject_sdk "unexpected tar entry lib/libGLX.so" lib/libGLX.so
        printf 'Libs: -lvulkan_g31\n' >> g31-sdk/lib/pkgconfig/vulkan.pc
        reject_sdk "SDK pkg-config metadata vulkan" lib/pkgconfig/vulkan.pc
        printf 'int main(void) { return 0; }\n' > g31-sdk/examples/glx.c
        reject_sdk "SDK example glx" examples/glx.c
        exit 0
    fi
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

    # Negative checks run only in a guest without any render node. Exercise
    # the real loaders in both modes and never grant a hardware result.
    if compgen -G '/dev/dri/renderD*' >/dev/null; then
        echo "G31 loader tests require an isolated guest without GPU devices" >&2
        exit 1
    fi
    reject_readback() {
        local expected=$1 code=0
        shift
        "$rt/bin/gizlet-run" "$@" >readback.log 2>&1 || code=$?
        cat readback.log
        test "$code" = 2
        grep -Fq "$expected" readback.log
        if grep -E 'G31 (diagnostic )?(compute|render) readback: ok' readback.log; then exit 1; fi
    }
    unset G31_DIAGNOSTIC G31_RENDER_NODE
    "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info" --g31-verify-payload >payload.log
    grep -Fx 'G31 payload: ok' payload.log
    if GIZLET_RUNTIME_1="$PWD" "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info" --g31-verify-payload; then
        echo "accepted the wrong runtime mount" >&2
        exit 1
    fi
    reject_readback "EnumeratePhysicalDevices" "$rt/bin/gizlet-vk-info" --g31-compute
    reject_readback "missing DRM render node" "$rt/bin/gizlet-gl-info" --g31-render
    export G31_DIAGNOSTIC=1 G31_RENDER_NODE=/dev/dri/renderD128
    reject_readback "EnumeratePhysicalDevices" "$rt/bin/gizlet-vk-info" --g31-compute --diagnostic
    reject_readback "missing DRM render node" "$rt/bin/gizlet-gl-info" --g31-render --diagnostic
    reject_readback "diagnostic mode mismatch" "$rt/bin/gizlet-vk-info" --g31-compute
    reject_readback "diagnostic mode mismatch" "$rt/bin/gizlet-gl-info" --g31-render
    echo stale >> "$rt/share/doc/g31/graphics.json"
    reject_readback "G31 payload mismatch" "$rt/bin/gizlet-gl-info" --g31-verify-payload
    reject_readback "G31 payload mismatch" "$rt/bin/gizlet-vk-info" --g31-compute --diagnostic
    reject_readback "G31 payload mismatch" "$rt/bin/gizlet-gl-info" --g31-render --diagnostic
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
