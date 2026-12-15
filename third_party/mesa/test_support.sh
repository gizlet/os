#!/bin/sh
# Build upstream's no-op DRM driver in isolation. Never install it in Runtime 1.
set -eu
export HOME=/tmp PATH=/usr/lib/llvm-19/bin:$PATH
mkdir src
tar -xJf /in/mesa.tar.xz --strip-components=1 -C src
meson setup build src --buildtype=release -Dplatforms= -Dglx=disabled \
    -Degl=disabled -Dgbm=disabled -Dgallium-drivers=panfrost -Dvulkan-drivers= \
    -Dtools=drm-shim -Dllvm=enabled -Dvideo-codecs= -Dvalgrind=disabled \
    -Dgallium-va=disabled > configure.log 2>&1 || { tail -50 configure.log >&2; exit 1; }
shim=src/panfrost/drm-shim/libpanfrost_noop_drm_shim.so
ninja -C build -j4 "$shim" > compile.log 2>&1 || { tail -30 compile.log >&2; exit 1; }
cp "build/$shim" .
cp src/src/gbm/main/gbm.h src/include/
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -cf "/out/$1" libpanfrost_noop_drm_shim.so -C src include/EGL include/GLES2 include/KHR include/gbm.h
