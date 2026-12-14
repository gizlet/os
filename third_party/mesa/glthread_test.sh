#!/bin/bash
# Check dispatch and indexed draws with the packaged libraries. The test VM
# has an older libc. Link and load the shim with the runtime's libc and loader.
set -euo pipefail
tar -xf "$1"
rt=$PWD/runtime
unsquashfs -no-progress -d "$rt" "$2"
test ! -e "$rt/lib/g31/libpanfrost_noop_drm_shim.so"
# Resolve the graphics DSOs' newer libc dependencies at load time. Objects in
# the test itself are still checked by ld. Bind every symbol at startup.
gcc -O2 -Wall -Wextra -Werror -Iinclude "$3" -L"$rt/lib" -Wl,--allow-shlib-undefined \
    -l:libEGL.so.1 -l:libGLESv2.so.2 -o draw
export HOME=$PWD MESA_SHADER_CACHE_DISABLE=true PAN_GPU_ID=7093
export __EGL_VENDOR_LIBRARY_DIRS="$rt/share/glvnd/egl_vendor.d" GBM_BACKENDS_PATH="$rt/lib/g31"
run() {
    LD_BIND_NOW=1 "$rt/lib/ld-linux-aarch64.so.1" --library-path "$rt/lib/g31:$rt/lib" \
        --preload "$PWD/libpanfrost_noop_drm_shim.so" "$PWD/draw" "$1"
}
run 1
mesa_glthread=false run 0
PAN_GLTHREAD=false mesa_glthread=true run 0
PAN_OPT=0 PAN_BO_KEEP_MAX=0 PAN_RB_CACHED=0 PAN_THROTTLE_DEPTH=1 run 1
PAN_OPT=264120 PAN_BO_MADVISE=1 run 1
