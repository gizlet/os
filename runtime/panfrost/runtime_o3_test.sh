#!/bin/bash
# The build VM has no Mali hardware. Verify packaging and loader selection.
set -euo pipefail
mkdir expected
tar -xf "$1" -C expected
rt=$PWD/runtime
unsquashfs -no-progress -d "$rt" "$2"
grep -Eq '^r1-[[:xdigit:]]{8}$' "$rt/runtime-id"
test -s "$rt/share/doc/mesa-libgallium/copyright"
for lib in expected/libEGL_mesa.so.0 expected/libgbm.so.1 expected/libgallium-*.so expected/gbm/dri_gbm.so; do
    cmp "$lib" "$rt/lib/g31/${lib##*/}"
done

export HOME=$PWD XDG_CACHE_HOME=$PWD/cache
# Trace dependencies through the runtime loader without starting a GPU job.
for opt in 0 1; do
    libs=$rt/lib
    if [[ "$opt" = 1 ]]; then libs=$rt/lib/g31; fi
    output=$("$rt/lib/ld-linux-aarch64.so.1" --library-path "$libs:$rt/lib" --list "$libs/libEGL_mesa.so.0")
    grep -Fq "=> $libs/libgallium-" <<< "$output"
    grep -Fq "=> $libs/libgbm.so.1" <<< "$output"
    if grep -q 'not found' <<< "$output"; then
        echo "$output" >&2
        exit 1
    fi
done
# Software rendering must still work when the G31 stack is not selected.
LIBGL_ALWAYS_SOFTWARE=1 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info" | grep 'render: ok'
