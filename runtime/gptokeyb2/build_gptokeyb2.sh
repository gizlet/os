#!/bin/sh
# Builds gptokeyb2 and libinterpose.aarch64.so for Gizlet runtime 1 in the
# build VM (see defs.bzl), linking against Runtime 1's SDL2 and pinned bookworm
# libevdev so the shared bookworm VM rootfs stays untouched.
set -eu
bin_out=$1
interpose_out=$2
copyright_out=$3
archive=$4
sdl2_archive=$5
version=2026.10.05-1355
upstream_url="https://github.com/PortsMaster/gptokeyb2/archive/refs/tags/$version.tar.gz"

src=/tmp/gptokeyb2
mkdir -p "$src" /tmp/evdev /tmp/sdl2-unpack /tmp/lib /tmp/build/lib /tmp/build/obj
tar -xzf "/in/$archive" -C "$src" --strip-components=1

if [ -d /in/patches ]; then
    for patch in /in/patches/*/*; do
        [ -f "$patch" ] || continue
        patch --batch --fuzz=0 -d "$src" -p1 < "$patch"
    done
fi

for deb in /in/libevdev/*.deb; do
    dpkg-deb -x "$deb" /tmp/evdev
done
evdev_inc=/tmp/evdev/usr/include/libevdev-1.0
[ -f "$evdev_inc/libevdev/libevdev.h" ] || { echo "libevdev headers missing" >&2; exit 1; }

# Generate SDL_config.h matching the build VM without rebuilding libSDL2.
tar -xzf "/in/$sdl2_archive" -C /tmp/sdl2-unpack
sdl_src=$(echo /tmp/sdl2-unpack/*)
[ -d "$sdl_src" ] || { echo "SDL2 archive sources missing" >&2; exit 1; }
mv "$sdl_src" /tmp/sdl2
cmake -S /tmp/sdl2 -B /tmp/sdl2-build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=gcc \
    -DSDL_SHARED=ON -DSDL_STATIC=OFF -DSDL_TEST=OFF -DSDL_TESTS=OFF \
    -DSDL_VIDEO=ON -DSDL_AUDIO=ON -DSDL_JOYSTICK=ON -DSDL_HAPTIC=ON \
    -DSDL_VIRTUAL_JOYSTICK=ON -DSDL_LIBUDEV=ON -DSDL_HIDAPI=ON \
    -DSDL_DBUS=OFF -DSDL_IBUS=OFF -DSDL_X11=OFF -DSDL_WAYLAND=OFF \
    -DSDL_PULSEAUDIO=OFF -DSDL_PIPEWIRE=OFF -DSDL_JACK=OFF > /tmp/sdl2-cmake.log 2>&1 || {
    tail -n 60 /tmp/sdl2-cmake.log >&2
    exit 1
}
sdl_cfg_inc=/tmp/sdl2-build/include-config-release/SDL2
[ -f "$sdl_cfg_inc/SDL_config.h" ] || { echo "generated SDL_config.h missing" >&2; exit 1; }
ln -s /in/libSDL2-2.0.so.0 /tmp/lib/libSDL2-2.0.so.0

interpose=/tmp/build/lib/libinterpose.aarch64.so
gcc -O2 -Wall -Wextra -pedantic -fPIC -DPIC -shared \
    -ffile-prefix-map="$src"=gptokeyb2 \
    -Wl,-soname,libinterpose.aarch64.so -Wl,--as-needed \
    -o "$interpose" "$src/interpose/interpose.c" -lpthread -ldl

cflags="-O2 -Wall -Wextra -pedantic -include math.h -ffile-prefix-map=$src=gptokeyb2"
for name in analog config event ini input keyboard keys main state uinput_sock util xbox360; do
    gcc $cflags \
        -I"$src/interpose" -I"$evdev_inc" -I"$sdl_cfg_inc" -I/tmp/sdl2/include \
        -c "$src/src/$name.c" -o "/tmp/build/obj/$name.o"
done

bin=/tmp/build/gptokeyb2
gcc -O2 -o "$bin" /tmp/build/obj/*.o \
    -Wl,-rpath,'$ORIGIN/../lib' \
    -L/tmp/build/lib -Wl,--no-as-needed -l:libinterpose.aarch64.so -Wl,--as-needed \
    -L/tmp/lib -l:libSDL2-2.0.so.0 -lm

# Unit-test the GIZLET_UINPUT_SOCK client against a mock AF_UNIX broker.
cat > /tmp/test_uinput_sock.c <<'EOF'
#define _GNU_SOURCE
#include "uinput_sock.h"

#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <linux/input.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static void write_str(int fd, const char *s) {
    size_t len = strlen(s);
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, s + off, len - off);
        assert(n > 0);
        off += (size_t)n;
    }
}

static int read_line(int fd, char *buf, size_t cap) {
    size_t n = 0;
    while (n + 1 < cap) {
        char ch = 0;
        ssize_t r = read(fd, &ch, 1);
        if (r == 0) {
            if (n == 0) return 0;
            break;
        }
        assert(r == 1);
        if (ch == '\n') break;
        buf[n++] = ch;
    }
    buf[n] = '\0';
    return 1;
}

int main(void) {
    const char *sock_path = "/tmp/test-uinput-sock.sock";
    unlink(sock_path);

    int srv = socket(AF_UNIX, SOCK_STREAM, 0);
    assert(srv >= 0);
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, sock_path);
    assert(bind(srv, (struct sockaddr *)&addr, sizeof(addr)) == 0);
    assert(listen(srv, 4) == 0);

    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        char line[256];

        int c1 = accept(srv, NULL, NULL);
        assert(c1 >= 0);
        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "CREATE combo gptokeyb2") == 0);
        write_str(c1, "OK\n");

        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 1 57 1") == 0);
        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 0 0 0") == 0);

        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 2 0 -5") == 0);
        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 2 1 3") == 0);
        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 0 0 0") == 0);

        assert(read_line(c1, line, sizeof(line)) == 1);
        assert(strcmp(line, "DESTROY") == 0);
        write_str(c1, "OK\n");
        assert(read_line(c1, line, sizeof(line)) == 0);
        close(c1);

        int c2 = accept(srv, NULL, NULL);
        assert(c2 >= 0);
        assert(read_line(c2, line, sizeof(line)) == 1);
        assert(strcmp(line, "CREATE gamepad gptokeyb2-gamepad") == 0);
        write_str(c2, "OK\n");

        assert(read_line(c2, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 3 0 -32768") == 0);
        assert(read_line(c2, line, sizeof(line)) == 1);
        assert(strcmp(line, "EV 0 0 0") == 0);

        assert(read_line(c2, line, sizeof(line)) == 1);
        assert(strcmp(line, "DESTROY") == 0);
        write_str(c2, "OK\n");
        assert(read_line(c2, line, sizeof(line)) == 0);
        close(c2);

        int c3 = accept(srv, NULL, NULL);
        assert(c3 >= 0);
        assert(read_line(c3, line, sizeof(line)) == 1);
        assert(strcmp(line, "CREATE combo gptokeyb2") == 0);
        write_str(c3, "ERR limit exceeded\n");
        close(c3);

        close(srv);
        _exit(0);
    }

    close(srv);
    assert(setenv("GIZLET_UINPUT_SOCK", sock_path, 1) == 0);
    assert(strcmp(uinput_sock_path(), sock_path) == 0);

    int fd1 = uinput_sock_create("combo", "gptokeyb2");
    assert(fd1 >= 0);
    assert(uinput_sock_is_tracked(fd1));
    assert(uinput_sock_emit(fd1, EV_KEY, KEY_SPACE, 1));
    assert(uinput_sock_emit(fd1, EV_SYN, SYN_REPORT, 0));
    assert(uinput_sock_emit(fd1, EV_REL, REL_X, -5));
    assert(uinput_sock_emit(fd1, EV_REL, REL_Y, 3));
    assert(uinput_sock_emit(fd1, EV_SYN, SYN_REPORT, 0));
    assert(!uinput_sock_emit(fd1, -1, 0, 0));
    uinput_sock_destroy(fd1);
    assert(!uinput_sock_is_tracked(fd1));

    int fd2 = uinput_sock_create("gamepad", "gptokeyb2-gamepad");
    assert(fd2 >= 0);
    assert(uinput_sock_emit(fd2, EV_ABS, ABS_X, -32768));
    assert(uinput_sock_emit(fd2, EV_SYN, SYN_REPORT, 0));
    uinput_sock_destroy(fd2);

    assert(uinput_sock_create("combo", "gptokeyb2") == -1);

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    unlink(sock_path);
    return 0;
}
EOF
gcc -Wall -Wextra -Werror -pedantic -O2 -I"$src/src" "$src/src/uinput_sock.c" /tmp/test_uinput_sock.c -o /tmp/test_uinput_sock
/tmp/test_uinput_sock
rm -f /tmp/test_uinput_sock /tmp/test_uinput_sock.c

# Unit-test legacy mouse_scale handling from gptokeyb2-legacy-mouse.patch.
cat > /tmp/test_mouse.c <<'EOF'
#define main mapper_main
#include "main.c"
#undef main
#undef NDEBUG
#include <assert.h>

int main(int argc, char **argv)
{
    assert(argc == 4);
    string_init();
    state_init();
    config_init();
    assert(config_load(argv[1], false) == 0);
    int horizontal, vertical;
    deadzone_mouse_calc(&horizontal, &vertical, 26214, -16384);
    assert(horizontal == atoi(argv[2]) && vertical == atoi(argv[3]));
    deadzone_mouse_calc(&horizontal, &vertical, 0, 0);
    assert(horizontal == 0 && vertical == 0);
    return 0;
}
EOF
objs=$(find /tmp/build/obj -name '*.o' ! -name main.o | sort)
gcc -O2 -I"$src/src" -I"$src/interpose" -I"$evdev_inc" -I"$sdl_cfg_inc" -I/tmp/sdl2/include \
    /tmp/test_mouse.c $objs \
    -L/tmp/build/lib -l:libinterpose.aarch64.so \
    -L/tmp/lib -l:libSDL2-2.0.so.0 -lm -o /tmp/test_mouse
check_mouse() {
    printf '%b\n' "$1" > /tmp/test.gptk
    LD_LIBRARY_PATH="/tmp/build/lib:/tmp/lib" /tmp/test_mouse /tmp/test.gptk "$2" "$3"
}
check_mouse 'mouse_scale = 8192' 3 -2
check_mouse 'mouse_scale = 6114\ndeadzone_y = 18000' 4 0
check_mouse 'mouse_scale = 8192\ndeadzone_scale = 7' 5 -3
check_mouse 'deadzone_scale = 7\nmouse_scale = 8192' 5 -3
check_mouse '[config]\nmouse_scale = 7' 5 -3
check_mouse 'mouse_scale = 0' 3 -2
check_mouse 'mouse_scale = invalid' 3 -2
check_mouse 'mouse_scale = 7\ndeadzone_mode = axial' 5 -3

readelf -h "$bin" | grep -q 'Machine:.*AArch64'
bin_dyn=$(readelf -dW "$bin")
for req in libinterpose.aarch64.so libSDL2-2.0.so.0; do
    printf '%s\n' "$bin_dyn" | grep -q "(NEEDED).*\[$req\]" || { echo "gptokeyb2 missing DT_NEEDED $req" >&2; exit 1; }
done
printf '%s\n' "$bin_dyn" | grep -qE '(RPATH|RUNPATH).*\$ORIGIN/\.\./lib' || { echo "gptokeyb2 missing \$ORIGIN/../lib rpath" >&2; exit 1; }
for dep in $(printf '%s\n' "$bin_dyn" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do
    case "$dep" in
    libinterpose.aarch64.so|libSDL2-2.0.so.0|libc.so.6|libm.so.6|libdl.so.2|libpthread.so.0|librt.so.1) ;;
    *) echo "unexpected DT_NEEDED $dep in gptokeyb2" >&2; exit 1 ;;
    esac
done

ip_dyn=$(readelf -dW "$interpose")
ip_soname=$(printf '%s\n' "$ip_dyn" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
[ "$ip_soname" = libinterpose.aarch64.so ] || { echo "unexpected SONAME $ip_soname" >&2; exit 1; }
for dep in $(printf '%s\n' "$ip_dyn" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do
    case "$dep" in
    libc.so.6|libdl.so.2|libpthread.so.0) ;;
    *) echo "unexpected DT_NEEDED $dep in libinterpose.aarch64.so" >&2; exit 1 ;;
    esac
done

mkdir -p "$(dirname "/out/$bin_out")" "$(dirname "/out/$interpose_out")" "$(dirname "/out/$copyright_out")"
strip -o "/out/$bin_out" "$bin"
chmod 0755 "/out/$bin_out"
strip --strip-unneeded -o "/out/$interpose_out" "$interpose"
chmod 0644 "/out/$interpose_out"

[ -f "$src/LICENSE.txt" ] || { echo "gptokeyb2 LICENSE.txt missing" >&2; exit 1; }
[ -f "$src/LICENSE-inih.txt" ] || { echo "gptokeyb2 LICENSE-inih.txt missing" >&2; exit 1; }
{
    echo "gptokeyb2 $version, built from $upstream_url"
    if [ -n "${APPLIED_PATCHES:-}" ]; then
        echo "with $APPLIED_PATCHES"
    fi
    echo "by runtime/gptokeyb2/build_gptokeyb2.sh in https://github.com/gizlet/os:"
    echo
    cat "$src/LICENSE.txt"
    echo
    echo "--- Bundled inih library ---"
    echo
    cat "$src/LICENSE-inih.txt"
} > "/out/$copyright_out"
