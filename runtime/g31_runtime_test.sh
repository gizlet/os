#!/bin/bash
# The build VM has no Mali hardware. Verify packaging and loader selection.
set -euo pipefail
mkdir expected
tar -xf "$1" -C expected
rt=$PWD/runtime
unsquashfs -no-progress -d "$rt" "$2"
grep -Eq '^r1-[[:xdigit:]]{8}$' "$rt/runtime-id"
test -s "$rt/share/doc/mesa-libgallium/copyright"
for notice in CREDITS.md license.rst MIT; do
    cmp "expected/notices/$notice" "$rt/share/doc/mesa-g31/$notice"
done
for conf in 00-mesa-defaults.conf 01-zenith-panfrost.conf; do
    cmp "expected/drirc.d/$conf" "$rt/lib/g31/drirc.d/$conf"
done
for lib in expected/libEGL_mesa.so.0 expected/libgbm.so.1 expected/libgallium-26.3.2.so expected/gbm/dri_gbm.so; do
    cmp "$lib" "$rt/lib/g31/${lib##*/}"
done

export HOME=$PWD XDG_CACHE_HOME=$PWD/cache
# Exercise the actual launcher and dynamic linker without a render node.
gcc -O2 -Wall -Wextra -Werror -o probe "$3" -ldl
for opt in 0 1; do
    libs=$rt/lib
    gbm=$rt/lib/gbm
    if [[ "$opt" = 1 ]]; then libs=$rt/lib/g31; gbm=$libs; fi
    GIZLET_PANFROST_G31=$opt "$rt/bin/gizlet-run" "$PWD/probe" >loaded
    grep -Fx "$libs/libEGL_mesa.so.0" loaded
    grep -Fx "$libs/libgbm.so.1" loaded
    grep -Fx "$gbm/dri_gbm.so" loaded
    grep -Fx "$libs"/libgallium-*.so loaded
    test "$(grep -c '/libgallium-' loaded)" = 1
done
# Software rendering must still work when the G31 stack is not selected.
LIBGL_ALWAYS_SOFTWARE=1 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info" | grep 'render: ok'
