#!/bin/sh
# Builds a Gizlet runtime in the build VM (see defs.bzl): the locked forky
# libraries in /in/debs, Debian's own builds, chosen GStreamer plugins, Vulkan
# ICDs and modules from the packages in /in/standalone, and the libraries built
# here in /in/libraries (raylib 6.0, raylib 6.2, FFmpeg and PDFium), laid out as
#
#   lib/                 glibc with its loader, OpenSSL 3, libglvnd, Mesa,
#                        PanVK/Lavapipe ICDs, libdrm, ALSA's libasound,
#                        raylib 6.0 & 6.2, GStreamer, FFmpeg, libsoup, PDFium
#                        and their dependencies
#   lib/dri, lib/gbm     Mesa's Gallium drivers and GBM backend
#   lib/ossl-modules/    OpenSSL 3 provider modules
#   lib/gstreamer-1.0/   GStreamer's plugins
#   lib/gio/modules/     GIO's TLS module, GnuTLS
#   lib/alsa-lib/        PipeWire ALSA PCM/CTL plugins
#   lib/pipewire-0.3/    PipeWire native client modules
#   lib/spa-0.2/         SPA support & audio conversion plugins
#   lib/locale/C.utf8/   C.UTF-8 locale data matching Runtime 1's glibc
#   share/glvnd/         the EGL vendor file naming Mesa
#   share/vulkan/icd.d/  PanVK and Lavapipe ICD manifests (relative library_path)
#   share/alsa/          ALSA's configuration, for libasound
#   share/pipewire/      PipeWire client configuration targeting /run/pipewire
#   share/openal/        OpenAL Soft HRTF and decoder presets
#   share/doc/PACKAGE/   each package's copyright
#   bin/gizlet-run       runs a program against the runtime
#   bin/gptokeyb2        gamepad-to-keyboard/mouse mapper (via GIZLET_UINPUT_SOCK)
#   bin/gizlet-gl-info   prints the OpenGL ES renderer and checks a render
#   bin/gizlet-vk-info   prints Vulkan physical devices and display support
#   bin/gizlet-video-info  lists SDL and V4L2 backends and decodes an H.264 frame
#   runtime-id           content-derived runtime ID (r1-<8hex>)
#
# and written as a read-only SquashFS image, compressed like the base.
set -eu
out=$1
unpack=/tmp/unpack
runtime=/tmp/runtime
mkdir -p "$unpack" "$runtime/bin" "$runtime/lib" "$runtime/share/doc" \
    "$runtime/share/glvnd/egl_vendor.d" "$runtime/share/vulkan/icd.d"
for deb in /in/debs/*.deb; do
    dpkg-deb -x "$deb" "$unpack"
done
for dir in "$unpack/usr/lib/aarch64-linux-gnu" "$unpack/lib/aarch64-linux-gnu"; do
    if [ -d "$dir" ]; then cp -a "$dir/." "$runtime/lib/"; fi
done
rm -rf "$runtime/lib/pkgconfig"
cp "$unpack"/usr/share/glvnd/egl_vendor.d/*.json "$runtime/share/glvnd/egl_vendor.d/"
# ALSA's configuration, which gizlet-run points libasound at.
cp -a "$unpack/usr/share/alsa" "$runtime/share/alsa"
cp -a "$unpack/usr/share/openal" "$runtime/share/openal"
# LWJGL 2 also opens the unversioned name with dlopen.
ln -s libopenal.so.1 "$runtime/lib/libopenal.so"

# Packages locked without their dependencies (see packages.json) give only
# these files. GStreamer's plugin packages depend on the libraries of every
# plugin in them, and mesa-vulkan-drivers carries ICDs for every arm64 GPU
# vendor; the runtime carries only the plugins and ICDs it uses.
standalone=/tmp/standalone
multiarch=usr/lib/aarch64-linux-gnu
mkdir -p "$standalone" "$runtime/lib/gstreamer-1.0" "$runtime/lib/gio/modules" \
    "$runtime/lib/alsa-lib" "$runtime/lib/pipewire-0.3" \
    "$runtime/lib/spa-0.2/support" "$runtime/lib/spa-0.2/audioconvert" \
    "$runtime/lib/spa-0.2/control" "$runtime/lib/spa-0.2/audiomixer" \
    "$runtime/share/pipewire/client.conf.d" "$runtime/share/alsa/alsa.conf.d"
for deb in /in/standalone/*.deb; do
    dpkg-deb -x "$deb" "$standalone"
done
# Playback of files and HTTP(S), HLS and DASH streams with MPEG-TS, MP4, Matroska
# and Ogg, decoding through FFmpeg (libav), and encoding to Opus, Vorbis, FLAC,
# MP3, AAC (libav), WebP and H.264 (OpenH264). Sound goes to ALSA. hls and dash
# are the demuxers uridecodebin plugs, which flutter-pi's video player uses;
# adaptivedemux2's serve playbin3 and urisourcebin.
plugins="playback typefindfunctions app audioconvert audioresample audiorate volume
    videoconvertscale videorate deinterlace rawparse pbtypes ogg opus vorbis alsa
    autodetect soup adaptivedemux2 hls dash isomp4 matroska audioparsers icydemux id3demux
    flac lame wavenc wavparse mpegtsdemux mpegtsmux videoparsersbad webp openh264 libav v4l2codecs"
for plugin in $plugins; do
    cp "$standalone/$multiarch/gstreamer-1.0/libgst$plugin.so" "$runtime/lib/gstreamer-1.0/"
done
for library in libgstadaptivedemux-1.0.so.0 libgsturidownloader-1.0.so.0 libgstisoff-1.0.so.0 libgstcodecparsers-1.0.so.0 libgstcodecs-1.0.so.0 \
    libgstmpegts-1.0.so.0 libsoup-3.0.so.0; do
    cp -a "$standalone/$multiarch/$library" "$(readlink -f "$standalone/$multiarch/$library")" "$runtime/lib/"
done
cp "$standalone/$multiarch/gio/modules/libgiognutls.so" "$runtime/lib/gio/modules/"

# C.UTF-8 locale data matching Runtime 1's glibc so callers (Mono, Python,
# Godot, SDL2) do not read the host base's locale directory.
mkdir -p "$runtime/lib/locale"
cp -a "$standalone/usr/lib/locale/C.utf8" "$runtime/lib/locale/C.utf8"

# Minimal self-contained PipeWire client stack for ALSA default -> PipeWire
# playback/capture without pulling desktop/server dependencies (libffado,
# libroc, libavahi, libpulse, libwebrtc) into Runtime 1.
cp -a "$standalone/$multiarch/libpipewire-0.3.so.0" \
    "$(readlink -f "$standalone/$multiarch/libpipewire-0.3.so.0")" "$runtime/lib/"
cp "$standalone/$multiarch/alsa-lib/libasound_module_pcm_pipewire.so" \
    "$standalone/$multiarch/alsa-lib/libasound_module_ctl_pipewire.so" \
    "$runtime/lib/alsa-lib/"
for pw_mod in protocol-native client-node client-device adapter metadata session-manager; do
    cp "$standalone/$multiarch/pipewire-0.3/libpipewire-module-$pw_mod.so" "$runtime/lib/pipewire-0.3/"
done
cp "$standalone/$multiarch/spa-0.2/support/libspa-support.so" "$runtime/lib/spa-0.2/support/"
cp "$standalone/$multiarch/spa-0.2/audioconvert/libspa-audioconvert.so" "$runtime/lib/spa-0.2/audioconvert/"
cp "$standalone/$multiarch/spa-0.2/control/libspa-control.so" "$runtime/lib/spa-0.2/control/"
cp "$standalone/$multiarch/spa-0.2/audiomixer/libspa-audiomixer.so" "$runtime/lib/spa-0.2/audiomixer/"
cp "$standalone/usr/share/pipewire/client.conf" "$runtime/share/pipewire/client.conf"
install -m 0644 /in/10-gizlet-client.conf "$runtime/share/pipewire/client.conf.d/10-gizlet.conf"
cp "$standalone/usr/share/alsa/alsa.conf.d/50-pipewire.conf" "$runtime/share/alsa/alsa.conf.d/50-pipewire.conf"

# Vulkan ICDs: PanVK and Lavapipe from Debian forky; PowerVR Mesa comes from
# the Mesa 26.3.2 build below (which raises maxPerStageDescriptorUniformBuffers
# to 13 so Zink exposes OpenGL ES 3.0 on PowerVR GE8300).
# Rewrite library_path relative to share/vulkan/icd.d/ so the manifest resolves
# identically at /data/device/runtime/1, /run/gizlet-ota-runtime, or inside app
# mount namespaces (/run/gizlet-runtime).
for icd in panfrost lvp; do
    so="libvulkan_${icd}.so"
    json="${icd}_icd.json"
    cp -a "$standalone/$multiarch/$so" "$runtime/lib/$so"
    sed 's#"library_path"[[:space:]]*:[[:space:]]*"\([^"]*/\)\{0,1\}\(libvulkan_[^"]*\)"#"library_path": "../../../lib/\2"#' \
        "$standalone/usr/share/vulkan/icd.d/$json" > "$runtime/share/vulkan/icd.d/$json"
    grep -q "\"library_path\": \"../../../lib/$so\"" "$runtime/share/vulkan/icd.d/$json" ||
        { echo "failed to rewrite library_path in $json" >&2; exit 1; }
done
if grep -q '"library_path"[[:space:]]*:[[:space:]]*"/' "$runtime/share/vulkan/icd.d/"*.json; then
    echo "absolute library_path remains in Vulkan ICD manifest" >&2
    exit 1
fi

for doc in "$unpack"/usr/share/doc/* "$standalone"/usr/share/doc/*; do
    if [ -f "$doc/copyright" ]; then
        mkdir -p "$runtime/share/doc/${doc##*/}"
        cp "$doc/copyright" "$runtime/share/doc/${doc##*/}/"
    fi
done
for notice in /in/notices/*; do
    [ -f "$notice" ] || continue
    mkdir -p "$runtime/share/doc/${notice##*/}"
    cp "$notice" "$runtime/share/doc/${notice##*/}/copyright"
done

# Libraries built or pinned for the runtime (raylib 6.0, raylib 6.2, SDL2, SDL3,
# FFmpeg and PDFium), under their SONAMEs.
for library in /in/libraries/*/*; do
    [ -f "$library" ] || continue
    soname=$(readelf -dW "$library" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
    [ -n "$soname" ] || { echo "${library##*/} has no SONAME" >&2; exit 1; }
    [ ! -e "$runtime/lib/$soname" ] || { echo "duplicate runtime library SONAME $soname" >&2; exit 1; }
    install -m 0644 "$library" "$runtime/lib/$soname"
done
for binary in /in/bins/*; do
    [ -f "$binary" ] || continue
    install -m 0755 "$binary" "$runtime/bin/${binary##*/}"
done

# Install one matched OpenGL stack at the normal SONAMEs. Both the launcher
# and containers that bypass gizlet-run use these paths. Replace the staged
# Debian GL files, keeping GLVND, the vendor JSON, notices and Vulkan ICDs.
rm -f "$runtime"/lib/libgbm.so.* "$runtime"/lib/libEGL_mesa.so.* "$runtime"/lib/libgallium-*.so
rm -rf "$runtime/lib/gbm" "$runtime/lib/dri"
tar -xf /in/g31.tar -C "$runtime"
install -m 0644 /in/00-gizlet-g31.conf "$runtime/share/drirc.d/"
for conf in 00-gizlet-g31.conf 00-mesa-defaults.conf 01-zenith-panfrost.conf; do
    test -s "$runtime/share/drirc.d/$conf"
done
test -s "$runtime/share/doc/mesa-libgallium/copyright"
for notice in CREDITS.md license.rst MIT; do
    test -s "$runtime/share/doc/mesa-g31/$notice"
done
test -s "$runtime/lib/libgallium-26.3.2.so"
test -s "$runtime/lib/gbm/dri_gbm.so"
test -s "$runtime/lib/dri/swrast_dri.so"

test -s "$runtime/lib/libGLX_mesa.so.0"
test -s "$runtime/lib/libvulkan_powervr_mesa.so"
if grep -q '"library_path"[[:space:]]*:[[:space:]]*"/' "$runtime/share/vulkan/icd.d/"*.json; then
    echo "absolute library_path remains in Vulkan ICD manifest" >&2
    exit 1
fi

# Install optional G31 Rust userspace graphics drivers isolated under drivers/g31/
# so default lib/ stays pure Mesa unless opt-in G31 is selected for Mali-G31 boards.
mkdir -p "$runtime/drivers/g31"
tar -xf /in/g31-rust-runtime.tar -C "$runtime/drivers/g31"
tar -xf /in/g31-rust-weston.tar -C "$runtime/drivers/g31"
install -D -m 0644 "$runtime/drivers/g31/share/doc/g31/NOTICE" "$runtime/share/doc/g31/NOTICE"
for g31_file in \
    lib/libg31_core.so.1 lib/libEGL_g31.so.0 lib/libgbm.so.1 \
    lib/libGLX_g31.so.0 lib/libvulkan_g31.so \
    share/glvnd/egl_vendor.d/50_g31.json share/vulkan/icd.d/g31_icd.json \
    share/doc/g31/NOTICE; do
    test -s "$runtime/drivers/g31/$g31_file" || { echo "runtime lacks drivers/g31/$g31_file" >&2; exit 1; }
done
if grep -q '"library_path"[[:space:]]*:[[:space:]]*"/' "$runtime/drivers/g31/share/vulkan/icd.d/"*.json; then
    echo "absolute library_path remains in G31 Vulkan ICD manifest" >&2
    exit 1
fi

# Every library and plugin finds what it needs inside the runtime itself, with
# zero shared-library fallback to the read-only trixie base.
missing=$({ find "$runtime/lib" "$runtime/drivers/g31/lib" -type f -name '*.so*'; echo "$runtime/bin/gptokeyb2"; } | sort | while read -r file; do
    readelf -dW "$file" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | while read -r needed; do
        [ -e "$runtime/lib/$needed" ] || [ -e "${file%/*}/$needed" ] || echo "${file#"$runtime"/} needs $needed"
    done
done)
[ -z "$missing" ] || { echo "runtime lacks libraries:" >&2; echo "$missing" >&2; exit 1; }

for required in \
    ld-linux-aarch64.so.1 libc.so.6 libssl.so.3 libcrypto.so.3 \
    libjpeg.so.62 libjpeg.so.8 libpng16.so.16 libfreetype.so.6 \
    libOpenGL.so.0 libGLdispatch.so.0 libopenal.so.1 libopenal.so \
    libasound.so.2 libpipewire-0.3.so.0 \
    alsa-lib/libasound_module_pcm_pipewire.so alsa-lib/libasound_module_ctl_pipewire.so \
    pipewire-0.3/libpipewire-module-protocol-native.so pipewire-0.3/libpipewire-module-client-node.so \
    pipewire-0.3/libpipewire-module-adapter.so pipewire-0.3/libpipewire-module-metadata.so \
    spa-0.2/support/libspa-support.so spa-0.2/audioconvert/libspa-audioconvert.so \
    libEGL.so.1 libEGL_mesa.so.0 libGLESv2.so.2 libgbm.so.1 libdrm.so.2 \
    libvulkan.so.1 libvulkan_panfrost.so libvulkan_powervr_mesa.so libvulkan_lvp.so \
    libraylib.so.600 libraylib.so.620 libSDL2-2.0.so.0 libSDL3.so.0 libpdfium.so \
    libinterpose.aarch64.so; do
    [ -e "$runtime/lib/$required" ] || { echo "runtime lacks $required" >&2; exit 1; }
done
for package in libc-bin libjpeg62-turbo libjpeg-turbo8 libpng16-16t64 libfreetype6 libopengl0 libopenal1 libopenal-data; do
    [ -s "$runtime/share/doc/$package/copyright" ] || { echo "runtime lacks $package copyright" >&2; exit 1; }
done
[ -x "$runtime/bin/gptokeyb2" ] || { echo "runtime lacks bin/gptokeyb2" >&2; exit 1; }
[ -f "$runtime/lib/locale/C.utf8/LC_CTYPE" ] || { echo "runtime lacks lib/locale/C.utf8/LC_CTYPE" >&2; exit 1; }
[ -f "$runtime/share/doc/gptokeyb2/copyright" ] || { echo "runtime lacks share/doc/gptokeyb2/copyright" >&2; exit 1; }
[ -f "$runtime/share/doc/raylib-6.0/copyright" ] || { echo "runtime lacks share/doc/raylib-6.0/copyright" >&2; exit 1; }
[ -f "$runtime/share/doc/raylib-6.2/copyright" ] || { echo "runtime lacks share/doc/raylib-6.2/copyright" >&2; exit 1; }
[ -f "$runtime/share/doc/sdl2/copyright" ] || { echo "runtime lacks share/doc/sdl2/copyright" >&2; exit 1; }
[ -f "$runtime/share/doc/sdl3/copyright" ] || { echo "runtime lacks share/doc/sdl3/copyright" >&2; exit 1; }
[ -s "$runtime/share/openal/hrtf/Default HRTF.mhr" ] || { echo "runtime lacks OpenAL HRTF" >&2; exit 1; }
[ -f "$runtime/share/alsa/alsa.conf" ] || { echo "runtime lacks ALSA's alsa.conf" >&2; exit 1; }
[ -f "$runtime/share/alsa/alsa.conf.d/50-pipewire.conf" ] || { echo "runtime lacks 50-pipewire.conf" >&2; exit 1; }
[ -f "$runtime/share/pipewire/client.conf" ] || { echo "runtime lacks PipeWire client.conf" >&2; exit 1; }
[ -f "$runtime/share/pipewire/client.conf.d/10-gizlet.conf" ] || { echo "runtime lacks 10-gizlet.conf" >&2; exit 1; }
[ -f "$runtime/share/vulkan/icd.d/panfrost_icd.json" ] || { echo "runtime lacks panfrost_icd.json" >&2; exit 1; }
[ -f "$runtime/share/vulkan/icd.d/powervr_mesa_icd.json" ] || { echo "runtime lacks powervr_mesa_icd.json" >&2; exit 1; }
[ -f "$runtime/share/vulkan/icd.d/lvp_icd.json" ] || { echo "runtime lacks lvp_icd.json" >&2; exit 1; }
ls "$runtime"/lib/dri/*panfrost* > /dev/null || { echo "runtime lacks Mesa's Panfrost driver" >&2; exit 1; }
# kmsro joins a display-only KMS device (Rockchip's VOP or Allwinner's DE) with the render-only GPU.
[ -e "$runtime/lib/dri/rockchip_dri.so" ] || { echo "runtime lacks Mesa's rockchip (kmsro) driver" >&2; exit 1; }
[ -e "$runtime/lib/dri/sun4i-drm_dri.so" ] || { echo "runtime lacks Mesa's sun4i-drm (kmsro) driver" >&2; exit 1; }
[ -e "$runtime/lib/dri/zink_dri.so" ] || { echo "runtime lacks Mesa's zink driver" >&2; exit 1; }
# Links must stay inside the image.
absolute=$(find "$runtime" -type l -lname '/*')
[ -z "$absolute" ] || { echo "absolute links: $absolute" >&2; exit 1; }

gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s -o "$runtime/bin/gizlet-run" /in/gizlet-run.c
# The app lifecycle and media session API that Runtime 1's raylib exports.
install -D -m 0644 /in/gizlet_app.h "$runtime/include/gizlet_app.h"
gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s -o "$runtime/bin/gizlet-gl-info" /in/gl-info.c
gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s -o "$runtime/bin/gizlet-vk-info" /in/vk-info.c
# Link the selected Runtime libraries by SONAME. The build VM has an older libc.
gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s -o "$runtime/bin/gizlet-video-info" /in/video-info.c \
    "$runtime/lib/libgstapp-1.0.so.0" "$runtime/lib/libgstreamer-1.0.so.0" \
    "$runtime/lib/libgobject-2.0.so.0" "$runtime/lib/libglib-2.0.so.0" \
    "$runtime/lib/libSDL2-2.0.so.0" -Wl,--allow-shlib-undefined
install -D -m 0644 /in/video-sample.h264 "$runtime/share/gizlet/video-sample.h264"
python3 -IB /in/build_fonts.py /in/font-inputs "$runtime/share/fonts"

# Stamp the runtime with a deterministic content ID derived from its files,
# modes and symlink targets rather than the release tag, so releases that do
# not change Runtime 1 publish byte-identical SquashFS images and SHA-256s.
rm -f "$runtime/runtime-id" "$runtime/release-tag"
runtime_id=$(python3 -IB - "$runtime" <<'PY'
import hashlib, os, stat, sys

root = sys.argv[1]
digest = hashlib.sha256()
entries = []
for dirpath, dirnames, filenames in os.walk(root):
    dirnames.sort()
    filenames.sort()
    for name in dirnames + filenames:
        full = os.path.join(dirpath, name)
        rel = os.path.relpath(full, root)
        entries.append((rel, full))
entries.sort(key=lambda item: item[0].encode("utf-8", "surrogateescape"))
for rel, full in entries:
    st = os.lstat(full)
    mode = stat.S_IMODE(st.st_mode)
    rel_b = rel.encode("utf-8", "surrogateescape")
    if stat.S_ISLNK(st.st_mode):
        target = os.readlink(full).encode("utf-8", "surrogateescape")
        digest.update(b"L\0" + rel_b + b"\0" + target + b"\0")
    elif stat.S_ISDIR(st.st_mode):
        digest.update(f"D\0{mode:o}\0".encode() + rel_b + b"\0")
    elif stat.S_ISREG(st.st_mode):
        file_digest = hashlib.sha256()
        with open(full, "rb") as stream:
            for chunk in iter(lambda: stream.read(1 << 20), b""):
                file_digest.update(chunk)
        digest.update(f"F\0{mode:o}\0{file_digest.hexdigest()}\0".encode() + rel_b + b"\0")
    else:
        sys.exit(f"unexpected file type in runtime: {rel}")
print(f"r1-{digest.hexdigest()[:8]}")
PY
)
printf '%s\n' "$runtime_id" > "$runtime/runtime-id"
chmod 0644 "$runtime/runtime-id"

# Pack Launcher hot-path binaries, GLES/GBM/DRM/Mesa/LLVM libraries and fonts
# contiguously at the front of the SquashFS (mksquashfs -sort places lower
# numeric priorities first; default is 0). Cold libraries (PDFium, Vulkan ICDs,
# FFmpeg, GStreamer plugins, raylib 6.2, docs) stay at the tail.
sort_file=/tmp/runtime.sort
: > "$sort_file"
add_sort() {
    prio=$1
    shift
    (
        cd "$runtime"
        for pat in "$@"; do
            for f in $pat; do
                [ -e "$f" ] && [ ! -d "$f" ] && printf '%s %s\n' "$f" "$prio"
            done
        done
    ) >> "$sort_file"
}
add_sort -1000 \
    'runtime-id' 'bin/gizlet-run' 'lib/ld-linux-aarch64.so.1' 'lib/libc.so.6' 'lib/libm.so.6' \
    'lib/libgcc_s.so.1' 'lib/libdl.so.2' 'lib/libpthread.so.0' 'lib/librt.so.1'
add_sort -900 \
    'lib/libraylib.so.600' 'lib/libEGL*.so*' 'lib/libGLESv2*.so*' 'lib/libGLdispatch*.so*' \
    'lib/libgbm*.so*' 'lib/libdrm*.so*' 'lib/libexpat*.so*' 'lib/libz*.so*' \
    'lib/libelf*.so*' 'lib/libasound.so.2' 'lib/libpipewire-0.3.so*' \
    'lib/alsa-lib/*' 'lib/pipewire-0.3/*' 'lib/spa-0.2/*/*' \
    'share/glvnd/egl_vendor.d/*' 'share/alsa/alsa.conf' 'share/pipewire/*' 'share/pipewire/client.conf.d/*'
add_sort -800 \
    'lib/dri/*' 'lib/gbm/*' 'share/drirc.d/*.conf' 'lib/libgallium*.so*' 'lib/libglapi*.so*' 'lib/libLLVM*.so*'
add_sort -700 \
    'share/fonts/*'
# Keep SDL2 and SDL3 ahead of cold assets (PDFium, FFmpeg, GStreamer, docs)
# without perturbing the Launcher boot hot path (-1000..-700).
add_sort -600 \
    'lib/libSDL2*.so*' 'lib/libSDL3*.so*'
add_sort -500 \
    'drivers/g31/lib/*' 'drivers/g31/share/*/*/*'

epoch=$SOURCE_DATE_EPOCH
find "$runtime" -exec touch -h -d "@$epoch" {} +
# mksquashfs refuses SOURCE_DATE_EPOCH together with explicit times.
# 1 MiB blocks at zstd level 19 compress LLVM 22 and Mesa's Panfrost/PanVK
# binaries well enough to stay inside the 128 MiB initial data.ext4 group
# required by flash.sh's single-group filesystem grower.
unset SOURCE_DATE_EPOCH
mksquashfs "$runtime" "/out/$out" -comp zstd -b 1M -Xcompression-level 19 -sort "$sort_file" -all-root -noappend -no-xattrs -no-progress -quiet \
    -all-time "$epoch" -mkfs-time "$epoch"
