#!/bin/sh
# Builds a slim libSDL3.so.0 for Gizlet runtime 1 in the build VM (see
# defs.bzl): KMSDRM + OpenGL/GLES2/GLES3 + Vulkan (dlopen) + Wayland client +
# ALSA + evdev/udev + HIDAPI joystick, without X11, PulseAudio, JACK, PipeWire,
# OSS, D-Bus, static libs or tests.
set -eu
out=$1
archive=$2
copyright_out=${3:-}
version=3.4.22

mkdir -p /tmp/sdl3-unpack
tar -xzf "/in/$archive" -C /tmp/sdl3-unpack
src=$(echo /tmp/sdl3-unpack/*)
[ -d "$src" ] || { echo "SDL3 archive sources missing" >&2; exit 1; }
mv "$src" /tmp/sdl3

patch_names=${APPLIED_PATCHES:-}
if [ -d /in/patches ]; then
    for patch_file in /in/patches/*/*; do
        [ -f "$patch_file" ] || continue
        patch --batch --fuzz=0 -d /tmp/sdl3 -p1 < "$patch_file"
        if [ -z "${APPLIED_PATCHES:-}" ]; then
            patch_names="${patch_names:+$patch_names, }runtime/${patch_file##*/}"
        fi
    done
fi

cmake -S /tmp/sdl3 -B /tmp/build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=gcc \
    -DCMAKE_C_FLAGS='-ffile-prefix-map=/tmp/sdl3/=sdl3/' \
    -DCMAKE_SHARED_LINKER_FLAGS='-Wl,--as-needed' \
    -DSDL_SHARED=ON -DSDL_STATIC=OFF -DSDL_TEST_LIBRARY=OFF -DSDL_TESTS=OFF -DSDL_EXAMPLES=OFF \
    -DSDL_DISABLE_INSTALL=ON -DSDL_DISABLE_UNINSTALL=ON \
    -DSDL_CCACHE=OFF -DSDL_RPATH=OFF -DSDL_DEPS_SHARED=ON \
    -DSDL_VIDEO=ON -DSDL_KMSDRM=ON -DSDL_KMSDRM_SHARED=ON \
    -DSDL_WAYLAND=ON -DSDL_WAYLAND_SHARED=ON -DSDL_WAYLAND_LIBDECOR=OFF \
    -DSDL_OPENGL=ON -DSDL_OPENGLES=ON -DSDL_VULKAN=ON \
    -DSDL_RENDER_VULKAN=ON -DSDL_GPU=ON -DSDL_RENDER_GPU=ON \
    -DSDL_X11=OFF -DSDL_RPI=OFF -DSDL_ROCKCHIP=OFF -DSDL_VIVANTE=OFF \
    -DSDL_OFFSCREEN=ON -DSDL_DUMMYVIDEO=ON \
    -DSDL_AUDIO=ON -DSDL_ALSA=ON -DSDL_ALSA_SHARED=ON \
    -DSDL_PULSEAUDIO=OFF -DSDL_JACK=OFF -DSDL_PIPEWIRE=OFF -DSDL_OSS=OFF -DSDL_SNDIO=OFF \
    -DSDL_DISKAUDIO=OFF -DSDL_DUMMYAUDIO=ON \
    -DSDL_LIBUDEV=ON -DSDL_HIDAPI=ON -DSDL_HIDAPI_LIBUSB=OFF -DSDL_HIDAPI_JOYSTICK=ON \
    -DSDL_VIRTUAL_JOYSTICK=ON -DSDL_JOYSTICK=ON -DSDL_HAPTIC=ON -DSDL_SENSOR=ON \
    -DSDL_DBUS=OFF -DSDL_IBUS=OFF -DSDL_CAMERA=OFF -DSDL_TRAY=OFF -DSDL_DIALOG=OFF \
    -DSDL_LIBURING=OFF > /tmp/cmake.log 2>&1 ||
    { tail -n 80 /tmp/cmake.log >&2; exit 1; }
cmake --build /tmp/build --parallel 4 > /tmp/build.log 2>&1 ||
    { tail -n 80 /tmp/build.log >&2; exit 1; }

config_h=$(find /tmp/build -name 'SDL_build_config.h' -type f | head -n 1)
[ -n "$config_h" ] && [ -f "$config_h" ] || { echo "generated SDL_build_config.h missing" >&2; exit 1; }
for macro in \
    SDL_VIDEO_DRIVER_KMSDRM \
    SDL_VIDEO_DRIVER_WAYLAND \
    SDL_VIDEO_OPENGL \
    SDL_VIDEO_OPENGL_EGL \
    SDL_VIDEO_OPENGL_ES2 \
    SDL_VIDEO_RENDER_OGL_ES2 \
    SDL_VIDEO_VULKAN \
    SDL_AUDIO_DRIVER_ALSA \
    SDL_INPUT_LINUXEV \
    SDL_JOYSTICK_LINUX \
    HAVE_LIBUDEV_H; do
    grep -Eq "^#define[[:space:]]+${macro}[[:space:]]+1$" "$config_h" || {
        echo "SDL3 missing expected feature $macro" >&2
        cat /tmp/cmake.log >&2
        exit 1
    }
done
for macro in \
    SDL_VIDEO_DRIVER_KMSDRM_DYNAMIC \
    SDL_VIDEO_DRIVER_KMSDRM_DYNAMIC_GBM \
    SDL_VIDEO_DRIVER_WAYLAND_DYNAMIC \
    SDL_AUDIO_DRIVER_ALSA_DYNAMIC \
    SDL_UDEV_DYNAMIC; do
    grep -Eq "^#define[[:space:]]+${macro}[[:space:]]+\"" "$config_h" || {
        echo "SDL3 missing dynamic loader define $macro" >&2
        cat /tmp/cmake.log >&2
        exit 1
    }
done
for macro in \
    SDL_VIDEO_DRIVER_X11 \
    SDL_AUDIO_DRIVER_PULSEAUDIO \
    SDL_AUDIO_DRIVER_JACK \
    SDL_AUDIO_DRIVER_PIPEWIRE \
    SDL_AUDIO_DRIVER_OSS; do
    if grep -Eq "^#define[[:space:]]+${macro}([[:space:]]|$)" "$config_h"; then
        echo "SDL3 unexpectedly enabled $macro" >&2
        exit 1
    fi
done

soname=libSDL3.so.0
library=$(readlink -f "/tmp/build/$soname")
[ -f "$library" ] || { echo "$soname missing" >&2; exit 1; }
dynamic=$(readelf -dW "$library")
actual_soname=$(printf '%s\n' "$dynamic" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
[ "$actual_soname" = "$soname" ] || { echo "expected SONAME $soname, got $actual_soname" >&2; exit 1; }
needed=$(printf '%s\n' "$dynamic" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | sort | tr '\n' ' ')
echo "libSDL3 ($soname) needs: $needed"
for dep in $needed; do
    case "$dep" in
    libc.so.6|libm.so.6|libdl.so.2|libpthread.so.0|librt.so.1) ;;
    *) echo "unexpected DT_NEEDED $dep in $soname" >&2; exit 1 ;;
    esac
done

readelf --dyn-syms -W "$library" > /tmp/dynsyms.txt
for symbol in SDL_Init SDL_CreateWindow SDL_GL_CreateContext SDL_Vulkan_LoadLibrary SDL_OpenAudioDevice SDL_OpenGamepad; do
    grep -Eq " GLOBAL +DEFAULT +[0-9]+ ${symbol}(@|$)" /tmp/dynsyms.txt ||
        { echo "$soname does not export $symbol" >&2; exit 1; }
done

mkdir -p "$(dirname "/out/$out")"
strip --strip-unneeded -o "/out/$out" "$library"

if [ -n "$copyright_out" ]; then
    [ -f /tmp/sdl3/LICENSE.txt ] || { echo "SDL3 LICENSE.txt missing" >&2; exit 1; }
    mkdir -p "$(dirname "/out/$copyright_out")"
    {
        echo "SDL3 $version ($soname), built from https://github.com/libsdl-org/SDL/releases/download/release-$version/SDL3-$version.tar.gz"
        if [ -n "$patch_names" ]; then
            echo "by runtime/sdl/build_sdl3.sh in https://github.com/gizlet/os with $patch_names:"
        else
            echo "by runtime/sdl/build_sdl3.sh in https://github.com/gizlet/os:"
        fi
        echo
        cat /tmp/sdl3/LICENSE.txt
    } > "/out/$copyright_out"
fi
