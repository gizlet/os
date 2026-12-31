#!/bin/sh
# Produce the G31 EGL/GBM/Gallium/DRI set. llvmpipe and the existing
# Lavapipe ICD share Runtime 1's libLLVM.
set -eu
export HOME=/tmp
export PATH=/usr/lib/llvm-22/bin:$PATH
export CFLAGS="-mcpu=cortex-a35 -fno-semantic-interposition -ffile-prefix-map=/tmp=."
export CXXFLAGS="$CFLAGS"

mkdir src
tar -xJf /in/mesa.tar.xz --strip-components=1 -C src
# Apply the adapted G31 001–019 series in lexical order.
# Stop if a patch disappears, a number repeats, or a context no longer matches.
index=0
for patch in /in/patches/*.patch; do
    index=$((index + 1))
    file=${patch##*/}
    test "${file%%-*}" = "$(printf '%03d' "$index")"
    echo "Applying $file"
    patch -d src -p1 --batch --forward --fuzz=0 < "$patch"
done
test "$index" -eq 19
pvr_index=0
for patch in /in/powervr_patches/*.patch; do
    pvr_index=$((pvr_index + 1))
    file=${patch##*/}
    test "${file%%-*}" = "$(printf '%03d' "$pvr_index")"
    echo "Applying powervr/$file"
    patch -d src -p1 --batch --forward --fuzz=0 < "$patch"
done
test "$pvr_index" -eq 18
pan_index=0
for patch in /in/panfrost_patches/*.patch; do
    pan_index=$((pan_index + 1))
    file=${patch##*/}
    test "${file%%-*}" = "$(printf '%03d' "$pan_index")"
    echo "Applying panfrost/$file"
    patch -d src -p1 --batch --forward --fuzz=0 < "$patch"
done
test "$pan_index" -eq 2
options="-Db_pgo=$2"
if [ "$2" = generate ]; then
    export CFLAGS="$CFLAGS -fprofile-update=atomic"
    export CXXFLAGS="$CFLAGS"
elif [ "$2" = use ]; then
    export CFLAGS="$CFLAGS -fprofile-correction -Werror=coverage-mismatch"
    export CXXFLAGS="$CFLAGS"
fi
# Mesa explicitly marks LTO unsupported. Require a separate opt-in.
if [ "$3" = 1 ]; then
    options="$options -Db_lto=true -Db_lto_threads=3 -Dallow-broken-lto=true"
fi

# PortMaster mounts the selected runtime here and builds its own environment.
# Its directly executed ports have no DRIRC_CONFIGDIR. Native launches set
# that variable to the actual runtime path, including manual and OTA mounts.
datadir=/data/device/runtime/1/share
# Only the fixed options above are split into Meson arguments.
# shellcheck disable=SC2086
meson setup build src $options --prefix=/usr --libdir=lib --datadir="$datadir" --buildtype=release \
    -Dxmlconfig=enabled -Doptimization=3 -Db_ndebug=true -Dplatforms=x11,wayland -Degl-native-platform=x11 \
    -Degl=enabled -Dgbm=enabled -Dglvnd=enabled -Dglx=dri -Dxlib-lease=disabled \
    -Dgallium-drivers=panfrost,llvmpipe,softpipe,zink -Dvulkan-drivers=imagination -Dllvm=enabled \
    -Dvalgrind=disabled -Dvideo-codecs= \
    -Dgallium-va=disabled -Dopengl=true -Dgles1=enabled -Dgles2=enabled \
    -Dbuild-tests=false -Dteflon=false > configure.log 2>&1 || {
    tail -60 configure.log >&2
    exit 1
}
if [ "$2" = use ]; then
    # Meson uses GCC's mirrored object layout. Require actual Panfrost
    # counters and fail on stale control-flow graphs.
    test -s /in/pgo/src/gallium/drivers/panfrost/libpanfrost.a.p/pan_shader.c.gcda || {
        echo "Missing pan_shader.c.gcda from the training runtime" >&2
        exit 1
    }
    cp -R /in/pgo/src/. build/src/
fi

# Detect per-target overrides, including options appended after Meson's.
python3 -I - <<'PY'
import json, re, shlex
from pathlib import Path

commands = json.loads(Path("build/compile_commands.json").read_text())
units = 0
for row in commands:
    if Path(row["file"]).suffix not in {".c", ".cpp", ".cc", ".cxx"}:
        continue
    args = row.get("arguments") or shlex.split(row["command"])
    levels = [arg for arg in args if re.fullmatch(r"-O(?:[0-9]+|s|z|g|fast)?", arg)]
    if not levels or levels[-1] != "-O3":
        raise SystemExit(f"Expected -O3 for {row['file']}, got {levels}")
    units += 1
if not units:
    raise SystemExit("No Mesa compile commands found")
print(f"Verified -O3 on {units} Mesa C/C++ compile commands")
PY
ninja -C build -j6 > compile.log 2>&1 || {
    grep -E 'error:|^FAILED:' compile.log | head -30 >&2
    tail -30 compile.log >&2
    exit 1
}
DESTDIR=/tmp/install meson install --no-rebuild -C build --strip
cd /tmp/install/usr/lib
mkdir -p /tmp/driver/lib/gbm /tmp/driver/lib/dri /tmp/driver/share/drirc.d /tmp/driver/share/vulkan/icd.d /tmp/driver/share/doc/mesa-g31
for so in libEGL_mesa.so.0 libGLX_mesa.so.0 libgbm.so.1 libgallium-26.3.2.so libvulkan_powervr_mesa.so gbm/dri_gbm.so dri/libdril_dri.so; do
    install -m 0644 "$so" "/tmp/driver/lib/$so"
done
# Keep Mesa's aliases, including KMS render-only display controllers.
for alias in dri/*_dri.so; do
    [ "$alias" = dri/libdril_dri.so ] && continue
    ln -s libdril_dri.so "/tmp/driver/lib/$alias"
done
pvr_icd=""
for candidate in "/tmp/install$datadir/vulkan/icd.d"/powervr_mesa_icd*.json; do
    [ -f "$candidate" ] || continue
    [ -z "$pvr_icd" ] || { echo "multiple PowerVR ICD manifests: $pvr_icd $candidate" >&2; exit 1; }
    pvr_icd=$candidate
done
[ -n "$pvr_icd" ] || { echo "missing PowerVR ICD manifest in /tmp/install$datadir/vulkan/icd.d" >&2; exit 1; }
sed 's#"library_path"[[:space:]]*:[[:space:]]*"\([^"]*/\)\{0,1\}\(libvulkan_[^"]*\)"#"library_path": "../../../lib/\2"#' \
    "$pvr_icd" > /tmp/driver/share/vulkan/icd.d/powervr_mesa_icd.json
grep -q '"library_path": "../../../lib/libvulkan_powervr_mesa.so"' /tmp/driver/share/vulkan/icd.d/powervr_mesa_icd.json || {
    echo "failed to rewrite library_path in powervr_mesa_icd.json" >&2
    exit 1
}
install -m 0644 "/tmp/install$datadir/drirc.d/"*.conf /in/01-zenith-panfrost.conf /tmp/driver/share/drirc.d/
install -m 0644 /in/CREDITS.md /tmp/src/docs/license.rst /tmp/src/licenses/MIT /tmp/driver/share/doc/mesa-g31/
cd /tmp/driver
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -cf "/out/$1" lib share
