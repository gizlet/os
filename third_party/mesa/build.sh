#!/bin/sh
# Produce a private EGL/GBM/Gallium set. Only the build-time OpenCL compiler
# uses LLVM. Runtime 1 keeps its own GLVND, PanVK and software renderer.
set -eu
export HOME=/tmp
export PATH=/usr/lib/llvm-19/bin:$PATH
export CFLAGS="-mcpu=cortex-a35 -fno-semantic-interposition -ffile-prefix-map=/tmp=."
export CXXFLAGS="$CFLAGS"

mkdir src
tar -xJf /in/mesa.tar.xz --strip-components=1 -C src
# Both G31 builds consume the adapted G31 001–019 series in lexical order.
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
options=""
case "$2" in
    image)
        # The initial data filesystem has one 128 MiB ext4 group.
        patch -d src -p1 --batch --fuzz=0 < /in/g31-size.patch
        optimization=s
        ;;
    o3)
        optimization=3
        options="-Db_pgo=$3"
        if [ "$3" = generate ]; then
            export CFLAGS="$CFLAGS -fprofile-update=atomic"
            export CXXFLAGS="$CFLAGS"
        elif [ "$3" = use ]; then
            export CFLAGS="$CFLAGS -fprofile-correction -Werror=coverage-mismatch"
            export CXXFLAGS="$CFLAGS"
        fi
        # Mesa explicitly marks LTO unsupported. Require a separate opt-in.
        if [ "$4" = 1 ]; then
            options="$options -Db_lto=true -Db_lto_threads=3 -Dallow-broken-lto=true"
        fi
        ;;
    *) echo "Unknown G31 build profile: $2" >&2; exit 1 ;;
esac
# Only the fixed options above are split into Meson arguments.
# shellcheck disable=SC2086
meson setup build src $options --prefix=/usr --libdir=lib --buildtype=release \
    -Dxmlconfig=enabled -Doptimization="$optimization" -Db_ndebug=true -Dplatforms= -Degl-native-platform=surfaceless \
    -Degl=enabled -Dgbm=enabled -Dglvnd=enabled -Dglx=disabled \
    -Dgallium-drivers=panfrost -Dvulkan-drivers= -Dllvm=enabled \
    -Ddraw-use-llvm=false -Dvalgrind=disabled -Dvideo-codecs= \
    -Dgallium-va=disabled -Dopengl=true -Dgles1=disabled -Dgles2=enabled \
    -Dbuild-tests=false -Dteflon=false > configure.log 2>&1 || {
    tail -60 configure.log >&2
    exit 1
}
if [ "$3" = use ]; then
    # Meson uses GCC's mirrored object layout. Require actual Panfrost
    # counters and fail on stale control-flow graphs.
    test -s /in/pgo/src/gallium/drivers/panfrost/libpanfrost.a.p/pan_shader.c.gcda || {
        echo "Missing pan_shader.c.gcda from the training runtime" >&2
        exit 1
    }
    cp -R /in/pgo/src/. build/src/
fi
if [ "$2" = o3 ]; then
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
fi
ninja -C build -j6 > compile.log 2>&1 || {
    grep -E 'error:|^FAILED:' compile.log | head -30 >&2
    tail -30 compile.log >&2
    exit 1
}
DESTDIR=/tmp/install meson install --no-rebuild -C build --strip
cd /tmp/install/usr/lib
mkdir -p /tmp/driver/gbm
for so in libEGL_mesa.so.0 libgbm.so.1 libgallium-*.so gbm/dri_gbm.so; do
    install -m 0644 "$so" "/tmp/driver/$so"
done
# Bundle only the settings and notices for this stack. The launcher sets
# DRIRC_CONFIGDIR for the selected driver without changing system defaults.
mkdir -p /tmp/driver/drirc.d /tmp/driver/notices
install -m 0644 ../share/drirc.d/00-mesa-defaults.conf /in/01-zenith-panfrost.conf /tmp/driver/drirc.d/
install -m 0644 /in/CREDITS.md /tmp/src/docs/license.rst /tmp/src/licenses/MIT /tmp/driver/notices/
cd /tmp/driver
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -cf "/out/$1" drirc.d notices libEGL_mesa.so.0 libgbm.so.1 libgallium-*.so gbm/dri_gbm.so
