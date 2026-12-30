#!/bin/sh
# Builds a slim libSDL2-2.0.so.0 for Gizlet runtime 1 in the build VM (see
# defs.bzl): KMSDRM + EGL/GLES2/GLES3 + Wayland client + ALSA + evdev/udev,
# without X11, PulseAudio, Jack, PipeWire, OSS, Vulkan, static libs or tests.
set -eu
out=$1
archive=$2
copyright_out=${3:-}
version=2.32.10

mkdir -p /tmp/sdl2-unpack
tar -xzf "/in/$archive" -C /tmp/sdl2-unpack
src=$(echo /tmp/sdl2-unpack/*)
[ -d "$src" ] || { echo "SDL2 archive sources missing" >&2; exit 1; }
mv "$src" /tmp/sdl2

patch_names=${APPLIED_PATCHES:-}
if [ -d /in/patches ]; then
    for patch_file in /in/patches/*/*; do
        [ -f "$patch_file" ] || continue
        patch --batch --fuzz=0 -d /tmp/sdl2 -p1 < "$patch_file"
        if [ -z "${APPLIED_PATCHES:-}" ]; then
            patch_names="${patch_names:+$patch_names, }runtime/${patch_file##*/}"
        fi
    done
fi

cmake -S /tmp/sdl2 -B /tmp/build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=gcc \
    -DCMAKE_C_FLAGS='-ffile-prefix-map=/tmp/sdl2/=sdl2/' \
    -DCMAKE_SHARED_LINKER_FLAGS='-Wl,--as-needed' \
    -DSDL_SHARED=ON -DSDL_STATIC=OFF -DSDL_TEST=OFF -DSDL_TESTS=OFF \
    -DSDL2_DISABLE_SDL2MAIN=ON -DSDL2_DISABLE_INSTALL=ON -DSDL2_DISABLE_UNINSTALL=ON \
    -DSDL_CCACHE=OFF -DSDL_RPATH=OFF \
    -DSDL_VIDEO=ON -DSDL_KMSDRM=ON -DSDL_KMSDRM_SHARED=ON \
    -DSDL_WAYLAND=ON -DSDL_WAYLAND_SHARED=ON -DSDL_WAYLAND_LIBDECOR=OFF -DSDL_WAYLAND_QT_TOUCH=OFF \
    -DSDL_OPENGLES=ON -DSDL_OPENGL=OFF -DSDL_VULKAN=OFF \
    -DSDL_X11=OFF -DSDL_DIRECTFB=OFF -DSDL_RPI=OFF -DSDL_VIVANTE=OFF \
    -DSDL_OFFSCREEN=OFF -DSDL_DUMMYVIDEO=ON \
    -DSDL_AUDIO=ON -DSDL_ALSA=ON -DSDL_ALSA_SHARED=ON \
    -DSDL_PULSEAUDIO=OFF -DSDL_JACK=OFF -DSDL_PIPEWIRE=OFF -DSDL_OSS=OFF \
    -DSDL_ESD=OFF -DSDL_ARTS=OFF -DSDL_NAS=OFF -DSDL_SNDIO=OFF \
    -DSDL_FUSIONSOUND=OFF -DSDL_LIBSAMPLERATE=OFF -DSDL_DISKAUDIO=OFF -DSDL_DUMMYAUDIO=ON \
    -DSDL_LIBUDEV=ON -DSDL_HIDAPI=ON -DSDL_HIDAPI_LIBUSB=OFF -DSDL_HIDAPI_JOYSTICK=ON \
    -DSDL_VIRTUAL_JOYSTICK=ON -DSDL_JOYSTICK=ON -DSDL_HAPTIC=ON -DSDL_SENSOR=ON \
    -DSDL_DBUS=OFF -DSDL_IBUS=OFF > /tmp/cmake.log ||
    { tail -n 60 /tmp/cmake.log >&2; exit 1; }
cmake --build /tmp/build --parallel 4 > /tmp/build.log 2>&1 ||
    { tail -n 60 /tmp/build.log >&2; exit 1; }

config_h=/tmp/build/include-config-release/SDL2/SDL_config.h
[ -f "$config_h" ] || { echo "generated SDL_config.h missing" >&2; exit 1; }
for macro in \
    SDL_VIDEO_DRIVER_KMSDRM \
    SDL_VIDEO_DRIVER_WAYLAND \
    SDL_VIDEO_OPENGL_EGL \
    SDL_VIDEO_OPENGL_ES2 \
    SDL_VIDEO_RENDER_OGL_ES2 \
    SDL_AUDIO_DRIVER_ALSA \
    SDL_INPUT_LINUXEV \
    SDL_JOYSTICK_LINUX \
    HAVE_LIBUDEV_H; do
    grep -Eq "^#define[[:space:]]+${macro}[[:space:]]+1$" "$config_h" || {
        echo "SDL2 missing expected feature $macro" >&2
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
        echo "SDL2 missing dynamic loader define $macro" >&2
        cat /tmp/cmake.log >&2
        exit 1
    }
done
for macro in \
    SDL_VIDEO_DRIVER_X11 \
    SDL_VIDEO_VULKAN \
    SDL_AUDIO_DRIVER_PULSEAUDIO \
    SDL_AUDIO_DRIVER_JACK \
    SDL_AUDIO_DRIVER_PIPEWIRE \
    SDL_AUDIO_DRIVER_OSS; do
    if grep -Eq "^#define[[:space:]]+${macro}([[:space:]]|$)" "$config_h"; then
        echo "SDL2 unexpectedly enabled $macro" >&2
        exit 1
    fi
done

soname=libSDL2-2.0.so.0
library=/tmp/build/$soname
[ -f "$library" ] || { echo "$soname missing" >&2; exit 1; }
dynamic=$(readelf -dW "$library")
actual_soname=$(printf '%s\n' "$dynamic" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
[ "$actual_soname" = "$soname" ] || { echo "expected SONAME $soname, got $actual_soname" >&2; exit 1; }
needed=$(printf '%s\n' "$dynamic" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | sort | tr '\n' ' ')
echo "libSDL2 ($soname) needs: $needed"
for dep in $needed; do
    case "$dep" in
    libc.so.6|libm.so.6|libdl.so.2|libpthread.so.0|librt.so.1) ;;
    *) echo "unexpected DT_NEEDED $dep in $soname" >&2; exit 1 ;;
    esac
done

readelf --dyn-syms -W "$library" > /tmp/dynsyms.txt
for symbol in SDL_Init SDL_CreateWindow SDL_GL_CreateContext SDL_OpenAudioDevice SDL_GameControllerOpen; do
    grep -q " GLOBAL  *DEFAULT  *[0-9][0-9]* $symbol\$" /tmp/dynsyms.txt ||
        { echo "$soname does not export $symbol" >&2; exit 1; }
done

mkdir -p "$(dirname "/out/$out")"
strip --strip-unneeded -o "/out/$out" "$library"

if [ -n "$copyright_out" ]; then
    [ -f /tmp/sdl2/LICENSE.txt ] || { echo "SDL2 LICENSE.txt missing" >&2; exit 1; }
    mkdir -p "$(dirname "/out/$copyright_out")"
    {
        echo "SDL2 $version ($soname), built from https://github.com/libsdl-org/SDL/releases/download/release-$version/SDL2-$version.tar.gz"
        if [ -n "$patch_names" ]; then
            echo "by runtime/sdl/build_sdl2.sh in https://github.com/gizlet/os with $patch_names:"
        else
            echo "by runtime/sdl/build_sdl2.sh in https://github.com/gizlet/os:"
        fi
        echo
        cat /tmp/sdl2/LICENSE.txt
    } > "/out/$copyright_out"
fi
