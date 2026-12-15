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
#   share/glvnd/         the EGL vendor file naming Mesa
#   share/vulkan/icd.d/  PanVK and Lavapipe ICD manifests (relative library_path)
#   share/alsa/          ALSA's configuration, for libasound
#   share/openal/        OpenAL Soft HRTF and decoder presets
#   share/doc/PACKAGE/   each package's copyright
#   bin/gizlet-run       runs a program against the runtime
#   bin/gizlet-gl-info   prints the OpenGL ES renderer and checks a render
#   bin/gizlet-vk-info   prints Vulkan physical devices and display support
#   runtime-id           content-derived runtime ID (r1-<8hex>)
#
# and written as a read-only SquashFS image, compressed like the base.
set -eu

# Verify the entire candidate in an empty staging tree. Only the four Runtime
# DSOs and their two loader manifests and notice belong in this image. GLX
# remains in the matching Weston package.
stage_g31_dev() {
    python3 -IB - "$@" <<'PY'
import hashlib, json, re, subprocess, sys, tarfile
from pathlib import Path

manifest, archive, pin, stage = map(Path, sys.argv[1:5])
part = sys.argv[5] if len(sys.argv) == 6 else "runtime"
def check(ok, reason):
    if not ok:
        sys.exit("G31 development package: " + reason)

def unique(pairs):
    check(len(dict(pairs)) == len(pairs), "duplicate JSON key")
    return dict(pairs)

def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

check(sha(manifest) == pin.read_text().strip(), "manifest pin mismatch")
doc = json.loads(manifest.read_bytes(), object_pairs_hook=unique)
check(doc["schema"] == 1 and doc["qualification"] == "development" and
      doc["target"] == "aarch64-unknown-linux-gnu", "unexpected target, schema or qualification")
files = doc["files"]
check(sha(archive) == files[f"g31-{part}-aarch64.tar"], "archive digest mismatch")
for field in ["source_sha256", "toolchain_sha256", "lock_sha256"]:
    check(re.fullmatch("[0-9a-f]{64}", doc[field]), field)
libraries = {"libEGL_g31.so.0", "libg31_core.so.1", "libgbm.so.1", "libvulkan_g31.so"}
abi = {entry["soname"]: entry for entry in doc["abi"]}
check(len(abi) == len(doc["abi"]) and set(abi) == libraries | {"libGLX_g31.so.0"}, "ABI list")
egl = "share/glvnd/egl_vendor.d/50_g31.json"
vk = "share/vulkan/icd.d/g31_icd.json"
expected = {"lib/" + name for name in libraries} | {egl, vk, "share/doc/g31/NOTICE"}
if part == "sdk":
    # Only the reviewed headers, examples, notices and link metadata
    # belong in this archive. GL/gl.h and GL/glx.h come from the sysroot.
    modules = {
        "egl": ("EGL", "1", "1.5"), "glesv2": ("GLESv2", "2", "3.2"),
        "opengl": ("OpenGL", "0", "3.3"), "glx": ("GLX", "0", "1.4"),
        "gl": ("GL", "1", "3.3"), "gbm": ("gbm", "1", "0.1.0"),
        "vulkan": ("vulkan", "1", "1.3.281"),
    }
    headers = {
        "EGL": "egl eglext eglplatform", "GL": "glcorearb glext glxext",
        "GLES2": "gl2 gl2ext gl2platform", "GLES3": "gl3 gl31 gl32 gl3platform",
        "KHR": "khrplatform",
        "vulkan": "vk_platform vulkan vulkan_beta vulkan_core vulkan_directfb vulkan_wayland "
                  "vulkan_xcb vulkan_xlib vulkan_xlib_xrandr",
        "vk_video": "vulkan_video_codecs_common vulkan_video_codec_av1std vulkan_video_codec_av1std_decode "
                    "vulkan_video_codec_h264std vulkan_video_codec_h264std_decode vulkan_video_codec_h264std_encode "
                    "vulkan_video_codec_h265std vulkan_video_codec_h265std_decode vulkan_video_codec_h265std_encode",
    }
    locked = {f"include/{api}/{name}.h" for api, names in headers.items() for name in names.split()}
    locked.update("share/doc/g31/Vulkan-Headers/" + name for name in
                  ("LICENSE.md", "LICENSES/Apache-2.0.txt", "LICENSES/MIT.txt"))
    expected = locked | {"README.md", "include/gbm.h", "include/g31_core.h", "include/g31_surface.h",
                         "include/g31_interop.h", "share/doc/g31/NOTICE", "share/doc/g31/headers.lock",
                         "share/doc/g31/registry.lock"}
    examples = {
        "check": ('"g31_core.h"',),
        "egl-gles": ("<EGL/egl.h>", "<GLES2/gl2.h>", "<gbm.h>"),
        "glx": ("<GL/glx.h>", "<X11/Xlib.h>"),
        "vulkan": ("<vulkan/vulkan.h>",),
    }
    expected.update(f"examples/{name}.c" for name in examples)
    expected.update(f"lib/pkgconfig/{name}.pc" for name in modules)
    expected.update(f"lib/lib{lib}.so" for lib, _, _ in modules.values())
check({part + "/" + name for name in expected} ==
      {name for name in files if name.startswith(part + "/")}, part + " file list")
stage.mkdir()
with tarfile.open(archive, "r:") as tar:
    cursor = 0
    for member in tar:
        name = member.name
        check(name in expected and member.type == tarfile.REGTYPE and not member.sparse and
              0 < member.size <= archive.stat().st_size, "unexpected tar entry " + name)
        if part == "sdk":
            check(member.mode == 0o644 and member.uid == member.gid == 0 and
                  member.mtime == 1704067200 and member.offset == cursor and
                  member.offset_data == cursor + 512, "noncanonical SDK entry " + name)
            cursor += 512 + (member.size + 511) // 512 * 512
        expected.remove(name)
        output = stage / name
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(tar.extractfile(member).read())
        check(sha(output) == files[part + "/" + name], "file digest mismatch " + name)
    check(not expected, "missing " + part + " files")
if part == "sdk":
    with archive.open("rb") as f:
        f.seek(cursor)
        check(f.read(1025) == bytes(1024), "invalid SDK tar trailer")

    def pins(name):
        result = {}
        for row in (stage / "share/doc/g31" / name).read_text().splitlines():
            digest, path, url = row.split()
            check(path not in result and re.fullmatch("[0-9a-f]{64}", digest) and
                  url.startswith("https://"), "invalid SDK source lock " + name)
            result[path] = digest
        return result

    sources = pins("headers.lock")
    check(set(sources) == locked, "SDK header inventory")
    sources["include/gbm.h"] = pins("registry.lock")["gbm.h"]
    for name, digest in sources.items():
        check(files["sdk/" + name] == digest, "SDK upstream digest mismatch " + name)
    for module, (lib, major, version) in modules.items():
        script = f"/* GNU ld script */\nINPUT ( lib{lib}.so.{major} )\n"
        check((stage / f"lib/lib{lib}.so").read_bytes() == script.encode(), "SDK link target " + lib)
        pc = "\n".join(["prefix=${pcfiledir}/../..", "includedir=${prefix}/include", "libdir=${prefix}/lib", "",
                        "Name: " + lib, f"Description: {lib} application interface for the Gizlet development sysroot",
                        "Version: " + version, "Libs: -L${libdir} -l" + lib, "Cflags: -I${includedir}", ""])
        check((stage / f"lib/pkgconfig/{module}.pc").read_bytes() == pc.encode(),
              "SDK pkg-config metadata " + module)
    for name, includes in examples.items():
        source = (stage / f"examples/{name}.c").read_text().splitlines()
        check(any(line.startswith("int main(") for line in source) and
              all("#include " + header in source for header in includes), "SDK example " + name)
    sys.exit(0)
for name, icd in [(egl, {"library_path": "libEGL_g31.so.0"}),
                  (vk, {"library_path": "../../../lib/libvulkan_g31.so", "api_version": "1.0.0"})]:
    body = json.loads((stage / name).read_bytes(), object_pairs_hook=unique)
    check(body == {"file_format_version": "1.0.0", "ICD": icd}, "invalid loader manifest " + name)
for name in sorted(libraries):
    path = stage / "lib" / name
    header = path.read_bytes()[:20]
    check(header[:6] == b"\x7fELF\x02\x01" and header[16:] == b"\x03\x00\xb7\x00", name + " is not an AArch64 DSO")
    meta = subprocess.check_output(["readelf", "-dnW", path], text=True)
    check(re.findall(r"\(SONAME\).*\[(.*?)\]", meta) == [name], name + " SONAME")
    check(re.findall(r"Build ID: ([0-9a-f]+)", meta) == [abi[name]["build_id"]], name + " build ID")
    needed = re.findall(r"\(NEEDED\).*\[(.*?)\]", meta)
    check(sorted(needed) == sorted(abi[name]["needed"]) and
          ("libg31_core.so.1" in needed) == (name != "libg31_core.so.1") and
          "(RPATH)" not in meta and "(RUNPATH)" not in meta, name + " dependencies")
    exports = subprocess.check_output(["nm", "-D", "--defined-only", path], text=True)
    check(sorted(line.split()[-1] for line in exports.splitlines()) == sorted(abi[name]["symbols"]),
          name + " exports")
(stage / "share/doc/g31/graphics.json").write_bytes(manifest.read_bytes())
PY
}

# Run the same parser in the package regression test without building an image.
if [ "$1" = --check-g31-sdk ]; then
    [ "$#" = 4 ] || [ "$#" = 5 ]
    stage_g31_dev "$2" "$3" "$4" g31-sdk sdk
    if [ "$#" = 5 ]; then cp "$3" "$5"; fi
    exit
fi
if [ "$1" = --check-g31-dev ]; then
    [ "$#" = 4 ]
    stage_g31_dev "$2" "$3" "$4" g31-stage
    exit
fi
out=$1
driver=${2:-mesa}
case "$driver" in
    mesa) run_flag= ;;
    g31-dev) run_flag=-DGIZLET_G31_DEV ;;
    *) echo "unknown graphics provider: $driver" >&2; exit 1 ;;
esac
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
if [ "$driver" = mesa ]; then
    cp "$unpack"/usr/share/glvnd/egl_vendor.d/*.json "$runtime/share/glvnd/egl_vendor.d/"
fi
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
mkdir -p "$standalone" "$runtime/lib/gstreamer-1.0" "$runtime/lib/gio/modules"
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

# Vulkan ICDs: PanVK for Mali GPUs and Lavapipe for CPU fallback (QEMU).
# Rewrite library_path relative to share/vulkan/icd.d/ so the manifest resolves
# identically at /data/device/runtime/1, /run/gizlet-ota-runtime, or inside app
# mount namespaces (/run/gizlet-runtime).
if [ "$driver" = mesa ]; then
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

# Libraries built or pinned for the runtime (raylib 6.0, raylib 6.2, SDL2,
# FFmpeg and PDFium), under their SONAMEs.
for library in /in/libraries/*/*; do
    [ -f "$library" ] || continue
    soname=$(readelf -dW "$library" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
    [ -n "$soname" ] || { echo "${library##*/} has no SONAME" >&2; exit 1; }
    [ ! -e "$runtime/lib/$soname" ] || { echo "duplicate runtime library SONAME $soname" >&2; exit 1; }
    install -m 0644 "$library" "$runtime/lib/$soname"
done

# Install one matched OpenGL stack at the normal SONAMEs. Both the launcher
# and containers that bypass gizlet-run use these paths. Replace the staged
# Debian GL files, keeping GLVND, the vendor JSON, notices and Vulkan ICDs.
rm -f "$runtime"/lib/libgbm.so.* "$runtime"/lib/libEGL_mesa.so.* "$runtime"/lib/libgallium-*.so
rm -rf "$runtime/lib/gbm" "$runtime/lib/dri"
if [ "$driver" = g31-dev ]; then
    rm -f "$runtime"/lib/libGLX_mesa.so.* "$runtime"/lib/libvulkan_*.so
    stage_g31_dev /in/graphics.json /in/g31.tar /in/graphics.sha256 /tmp/g31-stage
    cp -a /tmp/g31-stage/. "$runtime/"
else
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
fi

# Every library and plugin finds what it needs inside the runtime itself, with
# zero shared-library fallback to the read-only trixie base.
missing=$(find "$runtime/lib" -type f -name '*.so*' | sort | while read -r file; do
    readelf -dW "$file" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | while read -r needed; do
        [ -e "$runtime/lib/$needed" ] || [ -e "${file%/*}/$needed" ] || echo "${file#"$runtime"/lib/} needs $needed"
    done
done)
[ -z "$missing" ] || { echo "runtime lacks libraries:" >&2; echo "$missing" >&2; exit 1; }

for required in \
    ld-linux-aarch64.so.1 libc.so.6 libssl.so.3 libcrypto.so.3 \
    libjpeg.so.62 libjpeg.so.8 libpng16.so.16 libfreetype.so.6 \
    libOpenGL.so.0 libGLdispatch.so.0 libopenal.so.1 libopenal.so \
    libasound.so.2 alsa-lib/libasound_module_pcm_bluealsa.so alsa-lib/libasound_module_ctl_bluealsa.so \
    libEGL.so.1 libGLESv2.so.2 libgbm.so.1 libdrm.so.2 \
    libvulkan.so.1 \
    libraylib.so.600 libraylib.so.620 libSDL2-2.0.so.0 libpdfium.so; do
    [ -e "$runtime/lib/$required" ] || { echo "runtime lacks $required" >&2; exit 1; }
done
for package in libjpeg62-turbo libjpeg-turbo8 libpng16-16t64 libfreetype6 libopengl0 libopenal1 libopenal-data; do
    [ -s "$runtime/share/doc/$package/copyright" ] || { echo "runtime lacks $package copyright" >&2; exit 1; }
done
[ -f "$runtime/share/doc/raylib-6.0/copyright" ] || { echo "runtime lacks share/doc/raylib-6.0/copyright" >&2; exit 1; }
[ -f "$runtime/share/doc/raylib-6.2/copyright" ] || { echo "runtime lacks share/doc/raylib-6.2/copyright" >&2; exit 1; }
[ -f "$runtime/share/doc/sdl2/copyright" ] || { echo "runtime lacks share/doc/sdl2/copyright" >&2; exit 1; }
[ -s "$runtime/share/openal/hrtf/Default HRTF.mhr" ] || { echo "runtime lacks OpenAL HRTF" >&2; exit 1; }
[ -f "$runtime/share/alsa/alsa.conf" ] || { echo "runtime lacks ALSA's alsa.conf" >&2; exit 1; }
if [ "$driver" = mesa ]; then
    for so in libEGL_mesa.so.0 libvulkan_panfrost.so libvulkan_lvp.so; do
        test -s "$runtime/lib/$so"
    done
    [ -f "$runtime/share/vulkan/icd.d/panfrost_icd.json" ] || { echo "runtime lacks panfrost_icd.json" >&2; exit 1; }
    [ -f "$runtime/share/vulkan/icd.d/lvp_icd.json" ] || { echo "runtime lacks lvp_icd.json" >&2; exit 1; }
    ls "$runtime"/lib/dri/*panfrost* > /dev/null || { echo "runtime lacks Mesa's Panfrost driver" >&2; exit 1; }
    # kmsro joins a display-only KMS device (Rockchip's VOP) with the render-only GPU.
    [ -e "$runtime/lib/dri/rockchip_dri.so" ] || { echo "runtime lacks Mesa's rockchip (kmsro) driver" >&2; exit 1; }
fi
# Links must stay inside the image.
absolute=$(find "$runtime" -type l -lname '/*')
[ -z "$absolute" ] || { echo "absolute links: $absolute" >&2; exit 1; }

gcc -O2 -Wall -Wextra -Werror $run_flag -ffile-prefix-map=/in/= -s -o "$runtime/bin/gizlet-run" /in/gizlet-run.c
# The app lifecycle and media session API that Runtime 1's raylib exports.
install -D -m 0644 /in/gizlet_app.h "$runtime/include/gizlet_app.h"
probe_flags=
probe_libs=
if [ "$driver" = g31-dev ]; then
    # Use the Khronos headers from the already pinned SDL2 source archive.
    tar -xzf /in/vulkan-headers.tar.gz -C /tmp --strip-components=3 SDL2-2.32.10/src/video/khronos
    test -s /tmp/khronos/vulkan/vulkan_core.h
    # Bind both probes to the verified generation before hashing the image.
    (
        cd "$runtime"
        for name in share/doc/g31/graphics.json share/doc/g31/NOTICE \
            lib/libg31_core.so.1 lib/libgbm.so.1 lib/libEGL_g31.so.0 lib/libvulkan_g31.so \
            share/glvnd/egl_vendor.d/50_g31.json share/vulkan/icd.d/g31_icd.json; do
            sum=$(sha256sum "$name")
            printf '{"%s", "%s"},\n' "$name" "${sum%% *}"
        done
    ) > /tmp/g31_probe_files.h
    probe_flags="-DGIZLET_G31_DEV -I/tmp -I/tmp/khronos"
    probe_libs=-lcrypto
fi
gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s $probe_flags -o "$runtime/bin/gizlet-gl-info" /in/gl-info.c $probe_libs
gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s $probe_flags -o "$runtime/bin/gizlet-vk-info" /in/vk-info.c $probe_libs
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
    'lib/libelf*.so*' 'lib/libasound.so.2' 'share/glvnd/egl_vendor.d/*' 'share/alsa/alsa.conf'
if [ "$driver" = g31-dev ]; then
    add_sort -900 'lib/libg31_core.so.1'
else
    add_sort -800 \
        'lib/dri/*' 'lib/gbm/*' 'share/drirc.d/*.conf' 'lib/libgallium*.so*' 'lib/libglapi*.so*' 'lib/libLLVM*.so*'
fi
add_sort -700 \
    'share/fonts/*'
# Keep SDL2 ahead of cold assets (PDFium, FFmpeg, GStreamer, docs) without
# perturbing the Launcher boot hot path (-1000..-700).
add_sort -600 \
    'lib/libSDL2*.so*'

epoch=$SOURCE_DATE_EPOCH
find "$runtime" -exec touch -h -d "@$epoch" {} +
# mksquashfs refuses SOURCE_DATE_EPOCH together with explicit times.
# 1 MiB blocks at zstd level 19 compress LLVM 22 and Mesa's Panfrost/PanVK
# binaries well enough to stay inside the 128 MiB initial data.ext4 group
# required by flash.sh's single-group filesystem grower.
unset SOURCE_DATE_EPOCH
mksquashfs "$runtime" "/out/$out" -comp zstd -b 1M -Xcompression-level 19 -sort "$sort_file" -all-root -noappend -no-xattrs -no-progress -quiet \
    -all-time "$epoch" -mkfs-time "$epoch"
