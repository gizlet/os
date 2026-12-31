#!/bin/bash
# Check dispatch and indexed draws with the packaged libraries. The test VM
# has an older libc. Link and load the shim with the runtime's libc and loader.
set -euo pipefail
tar -xf "$1"
rt=$PWD/runtime
unsquashfs -no-progress -d "$rt" "$2"
test ! -e "$rt/lib/libpanfrost_noop_drm_shim.so"
# Resolve the graphics DSOs' newer libc dependencies at load time. Objects in
# the test itself are still checked by ld. Bind every symbol at startup.
gcc -O2 -Wall -Wextra -Werror -Iinclude "$3" -L"$rt/lib" -Wl,--allow-shlib-undefined \
    -l:libEGL.so.1 -l:libGLESv2.so.2 -l:libgbm.so.1 -o draw
export HOME=$PWD MESA_SHADER_CACHE_DISABLE=true PAN_GPU_ID=7093
export __EGL_VENDOR_LIBRARY_DIRS="$rt/share/glvnd/egl_vendor.d" GBM_BACKENDS_PATH="$rt/lib/gbm"
export DRIRC_CONFIGDIR="$rt/share/drirc.d"
unset PAN_GLTHREAD mesa_glthread
run() {
    echo "Testing profile $1"
    MESA_PROCESS_NAME="$1" LD_BIND_NOW=1 "$rt/lib/ld-linux-aarch64.so.1" --library-path "$rt/lib" \
        --preload "$PWD/libpanfrost_noop_drm_shim.so" "$PWD/draw" "$2"
}
# Verify the packaged default with no environment override or matching
# Zenith profile. Mesa's texture workaround for pol.exe must still win.
run gbm-window window
run draw 1
run gtasa 1
run pol.exe 0
# RAGE forces synchronized buffer maps, including GLThread uploads.
run Rage64.exe 0
mesa_glthread=true run Rage.exe 0
run retroarch 1
run PPSSPPSDL 1
run ppsspp 1
mesa_glthread=false run retroarch 0
mesa_glthread=false run gtasa 0
mesa_glthread=true run pol.exe 1
# A process override cannot enable a worker if the driver lacks the capability.
PAN_GLTHREAD=false mesa_glthread=true run draw 0
PAN_OPT=0 PAN_BO_KEEP_MAX=0 PAN_BO_MADVISE=1 PAN_THROTTLE_DEPTH=1 run draw 1
PAN_OPT=264120 run draw 1
# Exercise Bifrost spilled-PHI lowering and LCRA scalability under high register
# pressure with both default PAN_OPT and PAN_OPT=0 (and synchronous draw).
run ra-stress ra-stress
PAN_OPT=0 run ra-stress ra-stress
mesa_glthread=false PAN_OPT=0 run ra-stress ra-stress
