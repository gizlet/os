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
export DRIRC_CONFIGDIR="$rt/lib/g31/drirc.d"
unset R36_GLSYNC PAN_GLTHREAD PAN_R36_NO_DEFAULTS mesa_glthread
run() {
    echo "Testing profile $1"
    MESA_PROCESS_NAME="$1" LD_BIND_NOW=1 "$rt/lib/ld-linux-aarch64.so.1" --library-path "$rt/lib/g31:$rt/lib" \
        --preload "$PWD/libpanfrost_noop_drm_shim.so" "$PWD/draw" "$2"
}
# Zenith's app profile names exactly three executables. PAN_GLTHREAD
# advertises a capability, while mesa_glthread controls application dispatch.
run draw 0
run retroarch 1
run PPSSPPSDL 1
run ppsspp 1
mesa_glthread=false run retroarch 0
mesa_glthread=true run draw 1
PAN_R36_NO_DEFAULTS=1 PAN_BO_KEEP_MAX=262144 mesa_glthread=true run draw 0
