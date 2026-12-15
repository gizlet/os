#!/bin/sh
# Builds raylib as a shared library for Gizlet runtimes in the build VM (see
# defs.bzl) from a pinned upstream archive under /in.
#
# It uses raylib's DRM platform with OpenGL ES 3.0 through EGL and GBM.
# SUPPORT_DRM_CACHE presents frames by flipping scanout buffers.
set -eu
out=$1
soname_suffix=$2
archive=$3
copyright_out=${4:-}
version=${5:-}
upstream_url=${6:-}

mkdir -p /tmp/raylib-unpack
tar -xzf "/in/$archive" -C /tmp/raylib-unpack
src=$(echo /tmp/raylib-unpack/*)
[ -d "$src" ] || { echo "raylib archive sources missing" >&2; exit 1; }
mv "$src" /tmp/raylib

patch_names=""
if [ -d /in/patches ]; then
    for patch_file in /in/patches/*/*; do
        [ -f "$patch_file" ] || continue
        patch --batch --fuzz=0 -d /tmp/raylib -p1 < "$patch_file"
        patch_names="${patch_names:+$patch_names, }runtime/${patch_file##*/}"
    done
fi
# The ES3 patch includes the Gizlet app client at the end of rcore_drm.c.
cp /in/gizlet_app.c /in/gizlet_app.h /tmp/raylib/src/platforms/
# raylib is C only, but its project() also asks for a C++ compiler, which the build VM lacks.
sed -i 's/^project(raylib)$/project(raylib C)/' /tmp/raylib/CMakeLists.txt
grep -q '^project(raylib C)$' /tmp/raylib/CMakeLists.txt
shared=ON
if [ -f /in/launcher_flip.h ]; then
    cp /in/launcher_flip.h /tmp/raylib/src/platforms/
    shared=OFF
fi
# Multi-buffer rlgl's dynamic vertex batch (default is 1) so consecutive
# scissor/mode flushes within a frame or across in-flight frames do not call
# glBufferSubData() on a VBO still read by Panfrost, avoiding mid-frame stalls.
cmake -S /tmp/raylib -B /tmp/build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=gcc \
    -DPLATFORM=DRM -DOPENGL_VERSION='ES 3.0' -DBUILD_SHARED_LIBS="$shared" -DBUILD_EXAMPLES=OFF \
    -DCMAKE_C_FLAGS='-DSUPPORT_DRM_CACHE -DGIZLET_DRM_CARD0 -DSUPPORT_FILEFORMAT_JPG=1 -DRL_DEFAULT_BATCH_BUFFERS=24 -DRL_DEFAULT_BATCH_BUFFER_ELEMENTS=4096 -fdebug-prefix-map=/tmp/raylib/=raylib/' \
    -DCMAKE_SHARED_LINKER_FLAGS='-Wl,--as-needed' > /tmp/cmake.log ||
    { tail -n 40 /tmp/cmake.log >&2; exit 1; }
cmake --build /tmp/build --parallel 4 > /tmp/build.log || { tail -n 40 /tmp/build.log >&2; exit 1; }

if [ "$shared" = OFF ]; then
    archive=/tmp/build/raylib/libraylib.a
    nm -g --defined-only "$archive" | grep -q ' T GizletLauncherRead$' || exit 1
    nm -g --defined-only "$archive" | grep -q ' T GizletLauncherArm$' || exit 1
    install -D -m 0644 "$archive" "/out/$out"
    exit 0
fi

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
    [ -n "$version" ] && [ -n "$upstream_url" ] || { echo "raylib version and upstream_url required for copyright" >&2; exit 1; }
    mkdir -p "$(dirname "/out/$copyright_out")"
    {
        echo "raylib $version ($soname), built from $upstream_url"
        if [ -n "$patch_names" ]; then
            echo "by runtime/build_raylib.sh in https://github.com/gizlet/os with $patch_names:"
        else
            echo "by runtime/build_raylib.sh in https://github.com/gizlet/os:"
        fi
        echo
        cat /tmp/raylib/LICENSE
    } > "/out/$copyright_out"
fi
