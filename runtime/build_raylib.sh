#!/bin/sh
# Builds raylib as a shared library for Gizlet runtimes in the build VM (see
# defs.bzl). Sources come either from the vendored raylib-sys crate under
# /in/vendor (for 6.0) or from a pinned upstream archive under /in (for 6.2).
#
# It uses raylib's DRM platform with OpenGL ES 3.0 through EGL and GBM.
# SUPPORT_DRM_CACHE presents frames by flipping scanout buffers.
set -eu
out=$1
soname_suffix=$2
archive=${3:-}
copyright_out=${4:-}

if [ -n "$archive" ]; then
    mkdir -p /tmp/raylib-unpack
    tar -xzf "/in/$archive" -C /tmp/raylib-unpack
    src=$(echo /tmp/raylib-unpack/*)
    [ -d "$src" ] || { echo "raylib archive sources missing" >&2; exit 1; }
    mv "$src" /tmp/raylib
else
    src=$(echo /in/vendor/raylib-sys-*/raylib)
    [ -d "$src" ] || { echo "raylib sources missing" >&2; exit 1; }
    cp -r "$src" /tmp/raylib
fi

patch --batch --fuzz=0 -d /tmp/raylib -p1 < /in/raylib-es3.patch
# The patch includes the Gizlet app client at the end of rcore_drm.c.
cp /in/gizlet_app.c /in/gizlet_app.h /tmp/raylib/src/platforms/
# raylib is C only, but its project() also asks for a C++ compiler, which the build VM lacks.
sed -i 's/^project(raylib)$/project(raylib C)/' /tmp/raylib/CMakeLists.txt
grep -q '^project(raylib C)$' /tmp/raylib/CMakeLists.txt
# Multi-buffer rlgl's dynamic vertex batch (default is 1) so consecutive
# scissor/mode flushes within a frame or across in-flight frames do not call
# glBufferSubData() on a VBO still read by Panfrost, avoiding mid-frame stalls.
cmake -S /tmp/raylib -B /tmp/build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=gcc \
    -DPLATFORM=DRM -DOPENGL_VERSION='ES 3.0' -DBUILD_SHARED_LIBS=ON -DBUILD_EXAMPLES=OFF \
    -DCMAKE_C_FLAGS='-DSUPPORT_DRM_CACHE -DGIZLET_DRM_CARD0 -DSUPPORT_FILEFORMAT_JPG=1 -DRL_DEFAULT_BATCH_BUFFERS=24 -DRL_DEFAULT_BATCH_BUFFER_ELEMENTS=4096 -fdebug-prefix-map=/tmp/raylib/=raylib/' \
    -DCMAKE_SHARED_LINKER_FLAGS='-Wl,--as-needed' > /tmp/cmake.log ||
    { tail -n 40 /tmp/cmake.log >&2; exit 1; }
cmake --build /tmp/build --parallel 4 > /tmp/build.log || { tail -n 40 /tmp/build.log >&2; exit 1; }

soname=${out##*/}.$soname_suffix
library=/tmp/build/raylib/$soname
[ -f "$library" ] || { echo "$soname missing" >&2; exit 1; }
dynamic=$(readelf -dW "$library")
actual_soname=$(printf '%s\n' "$dynamic" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
[ "$actual_soname" = "$soname" ] || { echo "expected SONAME $soname, got $actual_soname" >&2; exit 1; }
needed=$(printf '%s\n' "$dynamic" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | sort | tr '\n' ' ')
echo "libraylib ($soname) needs: $needed"
case " $needed" in *' libEGL.so.1 '*) ;; *) echo "libraylib does not use EGL" >&2; exit 1 ;; esac
# Apps reach Gizlet OS through these (gizlet_app.h), so each must be exported.
exported=$(readelf --dyn-syms -W "$library")
for symbol in GizletMediaSetActions GizletMediaSetInfo GizletMediaSetList GizletMediaSetCurrent \
    GizletMediaSetState GizletMediaEnd GizletMediaPollCommand GizletIsOtherAudioPlaying GizletGetMusicVolume; do
    printf '%s\n' "$exported" | grep -q " GLOBAL  *DEFAULT  *[0-9][0-9]* $symbol\$" ||
        { echo "libraylib does not export $symbol" >&2; exit 1; }
done

mkdir -p "$(dirname "/out/$out")"
strip --strip-unneeded -o "/out/$out" "$library"

if [ -n "$copyright_out" ]; then
    [ -f /tmp/raylib/LICENSE ] || { echo "raylib LICENSE missing" >&2; exit 1; }
    mkdir -p "$(dirname "/out/$copyright_out")"
    {
        echo "raylib 6.2 ($soname), built from https://codeload.github.com/raysan5/raylib/tar.gz/02566453880e06bec97f5b8160fa6fe1e98397ca"
        echo "by runtime/build_raylib.sh in https://github.com/gizlet/os with runtime/raylib62-es3.patch:"
        echo
        cat /tmp/raylib/LICENSE
    } > "/out/$copyright_out"
fi
