#!/bin/bash
# Verify the same loader path on stock and G31 runtimes.
set -euo pipefail
rt=$(mktemp -d)
mkdir -p "$rt/bin" "$rt/lib/gbm" "$rt/home"
export HOME="$rt/home" XDG_CACHE_HOME="$rt/home"
gcc -O2 -Wall -Wextra -Werror "$1" -o "$rt/bin/gizlet-run"
cat > "$rt/lib/ld-linux-aarch64.so.1" <<'LOADER'
#!/bin/bash
set -eu
test "$#" = 4
test "$1" = --library-path
test "$2" = "$expected/lib"
test "$3" = /bin/example
test "$4" = "two words"
if [ "${g31_dev:-no}" = yes ]; then
    if [ "${G31_DIAGNOSTIC:-0}" = 1 ]; then
        test "$VK_DRIVER_FILES" = host
        test "$__EGL_VENDOR_LIBRARY_FILENAMES" = host
        test "$__GLX_VENDOR_LIBRARY_NAME" = mesa
        test "$WRAPPED_PRELOAD" = libm.so.6
        exit 0
    fi
    test "$__EGL_VENDOR_LIBRARY_FILENAMES" = "$expected/share/glvnd/egl_vendor.d/50_g31.json"
    test "$__EGL_VENDOR_LIBRARY_DIRS" = "$expected/share/glvnd/egl_vendor.d"
    test "$VK_DRIVER_FILES" = "$expected/share/vulkan/icd.d/g31_icd.json"
    test -z "${__GLX_VENDOR_LIBRARY_NAME-}"
    test -z "${GBM_BACKENDS_PATH-}${LIBGL_DRIVERS_PATH-}${DRIRC_CONFIGDIR-}"
    test -z "${VK_ICD_FILENAMES-}${VK_ADD_DRIVER_FILES-}${MESA_SHADER_CACHE_DIR-}"
    test -z "${LIBGL_ALWAYS_SOFTWARE-}${MESA_GL_VERSION_OVERRIDE-}${GALLIUM_DRIVER-}${PAN_I_WANT_A_BROKEN_VULKAN_DRIVER-}"
    exit 0
fi
test "$GBM_BACKENDS_PATH" = "$expected/lib/gbm"
test "$DRIRC_CONFIGDIR" = "$expected_config"
test "${mesa_glthread-unset}" = "${expected_glthread-unset}"
LOADER
chmod +x "$rt/lib/ld-linux-aarch64.so.1"

run() { "$rt/bin/gizlet-run" /bin/example "two words"; }
unset mesa_glthread expected_glthread
export expected="$rt" DRIRC_CONFIGDIR=original expected_config=original
run
mkdir -p "$rt/share/drirc.d"
export expected_config="$rt/share/drirc.d"
run
mesa_glthread=false expected_glthread=false run

gcc -DGIZLET_G31_DEV -O2 -Wall -Wextra -Werror "$1" -o "$rt/bin/gizlet-run"
export g31_dev=yes VK_DRIVER_FILES=host VK_ICD_FILENAMES=host VK_ADD_DRIVER_FILES=host
export __EGL_VENDOR_LIBRARY_FILENAMES=host __GLX_VENDOR_LIBRARY_NAME=mesa
export GBM_BACKENDS_PATH=host LIBGL_DRIVERS_PATH=host MESA_SHADER_CACHE_DIR=host
mkdir -p "$rt/share/glvnd/egl_vendor.d" "$rt/share/doc/g31" "$rt/share/vulkan/icd.d"
for entry in lib/libgbm.so.1 lib/libg31_core.so.1 lib/libEGL_g31.so.0 lib/libvulkan_g31.so \
    share/doc/g31/graphics.json share/glvnd/egl_vendor.d/50_g31.json; do
    echo fixture > "$rt/$entry"
done
if run 2> "$rt/error"; then exit 1; fi
grep -F 'incomplete G31 development runtime' "$rt/error"
echo fixture > "$rt/share/vulkan/icd.d/g31_icd.json"
export LIBGL_ALWAYS_SOFTWARE=1 MESA_GL_VERSION_OVERRIDE=3.3 GALLIUM_DRIVER=llvmpipe PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1
if WRAPPED_PRELOAD=libm.so.6 run 2> "$rt/error"; then exit 1; fi
grep -F 'inherited preload requires G31_DIAGNOSTIC=1' "$rt/error"
if LD_PRELOAD=libm.so.6 run 2> "$rt/error"; then exit 1; fi
grep -F 'inherited preload requires G31_DIAGNOSTIC=1' "$rt/error"
G31_DIAGNOSTIC=1 WRAPPED_PRELOAD=libm.so.6 run 2> "$rt/error"
grep -F 'exclude from G31 qualification' "$rt/error"
run
