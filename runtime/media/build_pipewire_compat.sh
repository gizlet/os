#!/bin/sh
# Builds a minimal read-only PipeWire client overlay tarball for Runtime 1.
# Installed into the base rootfs at /usr/lib/gizlet/runtime-1-pw and layered
# over retained pre-PipeWire Runtime 1 SquashFS images (e.g., after
# `flash.sh --update` replaces rootfs while preserving /data) via overlayfs so
# ALSA default -> PipeWire and native libpipewire work offline on first boot.
set -eu
out=$1
standalone=/tmp/standalone
overlay=/tmp/overlay
multiarch=usr/lib/aarch64-linux-gnu

mkdir -p "$standalone" \
    "$overlay/bin" \
    "$overlay/lib/alsa-lib" \
    "$overlay/lib/pipewire-0.3" \
    "$overlay/lib/spa-0.2/support" \
    "$overlay/lib/spa-0.2/audioconvert" \
    "$overlay/lib/spa-0.2/control" \
    "$overlay/lib/spa-0.2/audiomixer" \
    "$overlay/share/pipewire/client.conf.d" \
    "$overlay/share/alsa/alsa.conf.d"

for deb in /in/standalone/*.deb; do
    dpkg-deb -x "$deb" "$standalone"
done

cp -a "$standalone/$multiarch/libpipewire-0.3.so.0" \
    "$(readlink -f "$standalone/$multiarch/libpipewire-0.3.so.0")" "$overlay/lib/"
cp "$standalone/$multiarch/alsa-lib/libasound_module_pcm_pipewire.so" \
    "$standalone/$multiarch/alsa-lib/libasound_module_ctl_pipewire.so" \
    "$overlay/lib/alsa-lib/"
for pw_mod in protocol-native client-node client-device adapter metadata session-manager; do
    cp "$standalone/$multiarch/pipewire-0.3/libpipewire-module-$pw_mod.so" "$overlay/lib/pipewire-0.3/"
done
cp "$standalone/$multiarch/spa-0.2/support/libspa-support.so" "$overlay/lib/spa-0.2/support/"
cp "$standalone/$multiarch/spa-0.2/audioconvert/libspa-audioconvert.so" "$overlay/lib/spa-0.2/audioconvert/"
cp "$standalone/$multiarch/spa-0.2/control/libspa-control.so" "$overlay/lib/spa-0.2/control/"
cp "$standalone/$multiarch/spa-0.2/audiomixer/libspa-audiomixer.so" "$overlay/lib/spa-0.2/audiomixer/"
cp "$standalone/usr/share/pipewire/client.conf" "$overlay/share/pipewire/client.conf"
install -m 0644 /in/10-gizlet-client.conf "$overlay/share/pipewire/client.conf.d/10-gizlet.conf"
cp "$standalone/usr/share/alsa/alsa.conf.d/50-pipewire.conf" "$overlay/share/alsa/alsa.conf.d/50-pipewire.conf"

# Match Runtime 1's gizlet-run so retained pre-PipeWire runtimes also export
# SPA_PLUGIN_DIR, PIPEWIRE_MODULE_DIR, PIPEWIRE_CONFIG_DIR and PIPEWIRE_RUNTIME_DIR.
gcc -O2 -Wall -Wextra -Werror -ffile-prefix-map=/in/= -s -o "$overlay/bin/gizlet-run" /in/gizlet-run.c

# Verify every shared library in the overlay depends only on itself or libraries
# already present in pre-PipeWire Runtime 1 images.
in_legacy_runtime() {
    case "$1" in
        ld-linux-aarch64.so.1 | libc.so.6 | libm.so.6 | libdl.so.2 | libpthread.so.0 | librt.so.1 | libgcc_s.so.1 | libasound.so.2 | libdbus-1.so.3 | libsystemd.so.0 | libselinux.so.1 | libcap.so.2)
            return 0 ;;
        *)
            return 1 ;;
    esac
}
missing=$(find "$overlay/lib" -type f -name '*.so*' | sort | while read -r file; do
    readelf -dW "$file" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | while read -r needed; do
        in_legacy_runtime "$needed" && continue
        [ -e "$overlay/lib/$needed" ] || [ -e "${file%/*}/$needed" ] || echo "${file#"$overlay"/lib/} needs $needed"
    done
done)
[ -z "$missing" ] || { echo "pipewire overlay has unexpected dependencies:" >&2; echo "$missing" >&2; exit 1; }

absolute=$(find "$overlay" -type l -lname '/*')
[ -z "$absolute" ] || { echo "absolute links in pipewire overlay: $absolute" >&2; exit 1; }

mkdir -p "$(dirname "/out/$out")"
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    -cf "/out/$out" -C "$overlay" .
