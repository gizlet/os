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
patch -d src -p1 --batch --fuzz=0 < /in/g31-batch.patch
# The initial data filesystem has one 128 MiB ext4 group. Optimize the GL,
# Gallium and G31 draw paths for speed and the remaining code for size.
patch -d src -p1 --batch --fuzz=0 < /in/g31-size.patch
meson setup build src --prefix=/usr --libdir=lib --buildtype=release \
    -Doptimization=s -Db_ndebug=true -Dplatforms= -Degl-native-platform=surfaceless \
    -Degl=enabled -Dgbm=enabled -Dglvnd=enabled -Dglx=disabled \
    -Dgallium-drivers=panfrost -Dvulkan-drivers= -Dllvm=enabled \
    -Ddraw-use-llvm=false -Dvalgrind=disabled -Dvideo-codecs= \
    -Dgallium-va=disabled -Dopengl=true -Dgles1=disabled -Dgles2=enabled \
    -Dbuild-tests=false -Dteflon=false > configure.log 2>&1 || {
    tail -60 configure.log >&2
    exit 1
}
ninja -C build -j6 > compile.log 2>&1 || {
    tail -60 compile.log >&2
    exit 1
}
DESTDIR=/tmp/install meson install --no-rebuild -C build --strip
cd /tmp/install/usr/lib
mkdir -p /tmp/driver/gbm
for so in libEGL_mesa.so.0 libgbm.so.1 libgallium-*.so gbm/dri_gbm.so; do
    install -m 0644 "$so" "/tmp/driver/$so"
done
cd /tmp/driver
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -cf "/out/$1" libEGL_mesa.so.0 libgbm.so.1 libgallium-*.so gbm/dri_gbm.so
