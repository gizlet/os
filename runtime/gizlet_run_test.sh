#!/bin/bash
# Verify the same loader path on stock and G31 runtimes.
set -euo pipefail
rt=$(cd "$(mktemp -d)" && pwd -P)
mkdir -p "$rt/bin" "$rt/lib/gbm" "$rt/home"
export HOME="$rt/home" XDG_CACHE_HOME="$rt/home"
gcc -O2 -Wall -Wextra -Werror "$1" -o "$rt/bin/gizlet-run"
cat > "$rt/lib/ld-linux-aarch64.so.1" <<'LOADER'
#!/bin/bash
set -eu
test "$#" = 4
test "$1" = --library-path
test "$2" = "$expected_libpath"
test "$3" = /bin/example
test "$4" = "two words"
test "${GBM_BACKENDS_PATH-unset}" = "${expected_gbm-unset}"
test "$__EGL_VENDOR_LIBRARY_DIRS" = "$expected_egl"
test "$VK_DRIVER_FILES" = "$expected_vk"
test "$GIZLET_GPU_DRIVER_ACTIVE" = "$expected_driver"
test "${G31_DIAGNOSTIC-unset}" = "${expected_g31_diag-unset}"
test "${G31_RENDER_NODE-unset}" = "${expected_g31_node-unset}"
test "${DRIRC_CONFIGDIR-unset}" = "${expected_config-unset}"
test "$SPA_PLUGIN_DIR" = "$expected/lib/spa-0.2"
test "$PIPEWIRE_MODULE_DIR" = "$expected/lib/pipewire-0.3"
test "$PIPEWIRE_CONFIG_DIR" = "$expected/share/pipewire"
test "$PIPEWIRE_RUNTIME_DIR" = "$expected_pw_runtime"
test "${LOCPATH-unset}" = "${expected_locpath-unset}"
test "${LANG-unset}" = "${expected_lang-unset}"
test "${mesa_glthread-unset}" = "${expected_glthread-unset}"
LOADER
chmod +x "$rt/lib/ld-linux-aarch64.so.1"

run() { "$rt/bin/gizlet-run" /bin/example "two words"; }
unset mesa_glthread expected_glthread PIPEWIRE_RUNTIME_DIR LD_LIBRARY_PATH LOCPATH expected_locpath LANG expected_lang GIZLET_GPU_DRIVER LIBGL_ALWAYS_SOFTWARE VK_DRIVER_FILES __GLX_VENDOR_LIBRARY_NAME G31_DIAGNOSTIC G31_RENDER_NODE expected_g31_diag expected_g31_node
export expected="$rt" expected_libpath="$rt/lib" DRIRC_CONFIGDIR=original expected_config=original expected_pw_runtime=/run/pipewire
export expected_gbm="$rt/lib/gbm"
export expected_egl="$rt/share/glvnd/egl_vendor.d"
export expected_vk="$rt/share/vulkan/icd.d/panfrost_icd.json:$rt/share/vulkan/icd.d/powervr_mesa_icd.json:$rt/share/vulkan/icd.d/lvp_icd.json"
export expected_driver="mesa"
run
LD_LIBRARY_PATH="" run
LD_LIBRARY_PATH="/opt/app/lib:/run/gizlet/mnt/extra/lib" expected_libpath="$rt/lib:/opt/app/lib:/run/gizlet/mnt/extra/lib" run
mkdir -p "$rt/share/drirc.d"
export expected_config="$rt/share/drirc.d"
run
mkdir -p "$rt/lib/locale/C.utf8"
export expected_locpath="$rt/lib/locale"
expected_lang="C.UTF-8" run
LANG="" expected_lang="C.UTF-8" run
LANG="zh_CN.UTF-8" expected_lang="zh_CN.UTF-8" run
export LANG="C.UTF-8" expected_lang="C.UTF-8"
PIPEWIRE_RUNTIME_DIR=/tmp/custom-pw expected_pw_runtime=/tmp/custom-pw run
mesa_glthread=false expected_glthread=false run

# Without a staged drivers/g31 bundle, requesting G31 safely falls back to Mesa.
GIZLET_GPU_DRIVER=g31 run

# With drivers/g31 staged, GIZLET_GPU_DRIVER=g31 prepends drivers/g31/lib and switches EGL/Vulkan.
mkdir -p "$rt/drivers/g31/lib" "$rt/drivers/g31/share/glvnd/egl_vendor.d" "$rt/drivers/g31/share/vulkan/icd.d"
touch "$rt/drivers/g31/lib/libg31_core.so.1" \
      "$rt/drivers/g31/lib/libEGL_g31.so.0" \
      "$rt/drivers/g31/lib/libgbm.so.1" \
      "$rt/drivers/g31/share/glvnd/egl_vendor.d/50_g31.json" \
      "$rt/drivers/g31/share/vulkan/icd.d/g31_icd.json"
GIZLET_GPU_DRIVER=g31 \
  expected_driver="g31" \
  expected_g31_diag="1" \
  expected_g31_node="/dev/dri/renderD128" \
  expected_config="original" \
  expected_libpath="$rt/drivers/g31/lib:$rt/lib" \
  expected_gbm="unset" \
  expected_egl="$rt/drivers/g31/share/glvnd/egl_vendor.d" \
  expected_vk="$rt/drivers/g31/share/vulkan/icd.d/g31_icd.json:$rt/share/vulkan/icd.d/lvp_icd.json" \
  run

# Caller LD_LIBRARY_PATH is preserved after drivers/g31/lib and lib.
GIZLET_GPU_DRIVER=g31 \
  LD_LIBRARY_PATH="/opt/app/lib" \
  expected_driver="g31" \
  expected_g31_diag="1" \
  expected_g31_node="/dev/dri/renderD128" \
  expected_config="original" \
  expected_libpath="$rt/drivers/g31/lib:$rt/lib:/opt/app/lib" \
  expected_gbm="unset" \
  expected_egl="$rt/drivers/g31/share/glvnd/egl_vendor.d" \
  expected_vk="$rt/drivers/g31/share/vulkan/icd.d/g31_icd.json:$rt/share/vulkan/icd.d/lvp_icd.json" \
  run

# LIBGL_ALWAYS_SOFTWARE=1 forces Mesa software rendering even if G31 was requested.
GIZLET_GPU_DRIVER=g31 LIBGL_ALWAYS_SOFTWARE=1 run

# Explicit GIZLET_GPU_DRIVER=mesa overrides an inherited G31 Vulkan ICD path.
GIZLET_GPU_DRIVER=mesa \
  VK_DRIVER_FILES="$rt/drivers/g31/share/vulkan/icd.d/g31_icd.json:$rt/share/vulkan/icd.d/lvp_icd.json" \
  __GLX_VENDOR_LIBRARY_NAME=g31 \
  run
