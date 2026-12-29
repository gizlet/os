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
test "${PAN_I_WANT_A_BROKEN_VULKAN_DRIVER-unset}" = "${expected_pan_vk-unset}"
test "${PVR_I_WANT_A_BROKEN_VULKAN_DRIVER-unset}" = "${expected_pvr_vk-unset}"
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
unset mesa_glthread expected_glthread PIPEWIRE_RUNTIME_DIR LD_LIBRARY_PATH LOCPATH expected_locpath LANG expected_lang GIZLET_GPU_DRIVER LIBGL_ALWAYS_SOFTWARE VK_DRIVER_FILES __GLX_VENDOR_LIBRARY_NAME G31_DIAGNOSTIC G31_RENDER_NODE expected_g31_diag expected_g31_node PAN_I_WANT_A_BROKEN_VULKAN_DRIVER PVR_I_WANT_A_BROKEN_VULKAN_DRIVER expected_pan_vk expected_pvr_vk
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

# In the Linux build VM (root), verify the boot latch created under umask 077
# is world-readable (0644 inside 0755 /run/gizlet) so unprivileged apps read
# the same boot-latched driver even if /var/lib/gizlet/device/settings/gpu-driver.ini
# is root-only (0700) or changes before reboot.
if [ "$(id -u)" -eq 0 ] && [ -e /proc/self/exe ] && command -v setpriv >/dev/null 2>&1; then
  chmod -R a+rX "$rt"
  chmod 0777 "$rt/home"
  mount -t tmpfs tmpfs /run
  mount -t tmpfs tmpfs /var/lib
  rm -rf /run/gizlet
  mkdir -p -m 0711 /var/lib/gizlet /var/lib/gizlet/device
  mkdir -p -m 0700 /var/lib/gizlet/device/settings
  printf 'driver = g31\n' > /var/lib/gizlet/device/settings/gpu-driver.ini
  chmod 0644 /var/lib/gizlet/device/settings/gpu-driver.ini
  (
    umask 077
    run
  )
  test "$(stat -c '%a' /run/gizlet)" = 755
  test "$(stat -c '%a' /run/gizlet/gpu-driver)" = 644
  test "$(cat /run/gizlet/gpu-driver)" = mesa
  # Unprivileged app reads the 0644 latch even though settings/ is 0700 root-only.
  setpriv --reuid=65534 --regid=65534 --clear-groups \
    "$rt/bin/gizlet-run" /bin/example "two words"
  # Simulate a Mali-G31 boot where the latch holds g31 (mode 0644) and the user
  # later changes gpu-driver.ini back to mesa before reboot: unprivileged apps
  # must still read the latched g31 driver until reboot.
  rm -f /run/gizlet/gpu-driver
  (
    umask 077
    printf 'g31\n' > /run/gizlet/gpu-driver
    chmod 0644 /run/gizlet/gpu-driver
  )
  printf 'driver = mesa\n' > /var/lib/gizlet/device/settings/gpu-driver.ini
  expected_driver="g31" \
    expected_g31_diag="1" \
    expected_g31_node="/dev/dri/renderD128" \
    expected_config="original" \
    expected_libpath="$rt/drivers/g31/lib:$rt/lib" \
    expected_gbm="unset" \
    expected_egl="$rt/drivers/g31/share/glvnd/egl_vendor.d" \
    expected_vk="$rt/drivers/g31/share/vulkan/icd.d/g31_icd.json:$rt/share/vulkan/icd.d/lvp_icd.json" \
    setpriv --reuid=65534 --regid=65534 --clear-groups \
    "$rt/bin/gizlet-run" /bin/example "two words"

  # Simulate a Mali-G31 Panfrost render node in a private mount namespace:
  # Mesa auto-enables PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1 and omits Lavapipe;
  # explicit PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=0 is preserved; G31 drops Lavapipe
  # without enabling PanVK; LIBGL_ALWAYS_SOFTWARE=1 restores Lavapipe without PanVK.
  if command -v unshare >/dev/null 2>&1; then
    unshare -m bash -euo pipefail -c '
      rt=$1
      mount -t tmpfs tmpfs /sys
      mkdir -p /sys/class/drm/renderD129/device /sys/module
      printf "DRIVER=panfrost\n" > /sys/class/drm/renderD129/device/uevent
      mkdir -p /dev/dri
      mount -t tmpfs tmpfs /dev/dri
      # Bind-mount /dev/null instead of mknod so unprivileged CI user namespaces
      # (lacking CAP_MKNOD) still expose a real character device at renderD*.
      : > /dev/dri/renderD129
      mount --bind /dev/null /dev/dri/renderD129
      rm -f /run/gizlet/gpu-driver

      expected_driver="mesa" \
        expected_pan_vk="1" \
        expected_vk="$rt/share/vulkan/icd.d/panfrost_icd.json" \
        "$rt/bin/gizlet-run" /bin/example "two words"

      PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=0 \
        expected_driver="mesa" \
        expected_pan_vk="0" \
        expected_vk="$rt/share/vulkan/icd.d/panfrost_icd.json" \
        "$rt/bin/gizlet-run" /bin/example "two words"

      GIZLET_GPU_DRIVER=g31 \
        expected_driver="g31" \
        expected_pan_vk="unset" \
        expected_g31_diag="1" \
        expected_g31_node="/dev/dri/renderD129" \
        expected_config="original" \
        expected_libpath="$rt/drivers/g31/lib:$rt/lib" \
        expected_gbm="unset" \
        expected_egl="$rt/drivers/g31/share/glvnd/egl_vendor.d" \
        expected_vk="$rt/drivers/g31/share/vulkan/icd.d/g31_icd.json" \
        "$rt/bin/gizlet-run" /bin/example "two words"

      LIBGL_ALWAYS_SOFTWARE=1 \
        VK_DRIVER_FILES="$rt/share/vulkan/icd.d/panfrost_icd.json" \
        expected_driver="mesa" \
        expected_pan_vk="unset" \
        expected_vk="$rt/share/vulkan/icd.d/panfrost_icd.json:$rt/share/vulkan/icd.d/powervr_mesa_icd.json:$rt/share/vulkan/icd.d/lvp_icd.json" \
        "$rt/bin/gizlet-run" /bin/example "two words"

      # Simulate PowerVR hardware render node: auto-enable PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1
      # and route VK_DRIVER_FILES strictly to powervr_mesa_icd.json without Lavapipe.
      umount /dev/dri/renderD129
      rm -rf /sys/class/drm/renderD129 /dev/dri/renderD129
      mkdir -p /sys/class/drm/renderD128/device
      printf "DRIVER=powervr\n" > /sys/class/drm/renderD128/device/uevent
      : > /dev/dri/renderD128
      mount --bind /dev/null /dev/dri/renderD128

      expected_driver="mesa" \
        expected_pan_vk="unset" \
        expected_pvr_vk="1" \
        expected_vk="$rt/share/vulkan/icd.d/powervr_mesa_icd.json" \
        "$rt/bin/gizlet-run" /bin/example "two words"
      umount /dev/dri/renderD128
    ' _ "$rt"
  fi
fi
