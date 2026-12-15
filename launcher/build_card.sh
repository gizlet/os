#!/bin/sh
# Builds the launcher for Gizlet OS in the build VM (see defs.bzl), with inputs
# under /in: launcher/ (this crate), vendor/ (its crates, rayui among them)
# with cargo-sources.toml (which points its git dependencies at vendor/),
# rust/ (the toolchain) and raylib/libraylib.so, Gizlet runtime 1's raylib for
# DRM with OpenGL ES 3.0. The launcher links that library and runs against the
# runtime through gizlet-run. The CLI uses the base system's libraries.
set -eu
launcher_out=$1
cli_out=$2

# Rust: the three components copied into one tree (rustc finds its sysroot
# from its own path). Each component has its own manifest.in; the last wins.
rust=/tmp/rust
mkdir -p "$rust"
for component in rustc rust-std cargo; do
    cp -RL "/in/rust/$component/." "$rust/"
done
export PATH="$rust/bin:$PATH" CARGO_HOME=/tmp/cargo-home CARGO_TARGET_DIR=/tmp/target
export CC=gcc CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
# bindgen reads raylib.h with libclang.
export LIBCLANG_PATH=/usr/lib/llvm-14/lib

export GIZLET_RAYLIB_LIB=/in/raylib
if [ -f /in/graphics.sha256 ]; then
    test -f "$GIZLET_RAYLIB_LIB/libraylib.a"
    test ! -e "$GIZLET_RAYLIB_LIB/libraylib.so"
    GIZLET_G31_MANIFEST_SHA256=$(cat /in/graphics.sha256)
    export GIZLET_G31_MANIFEST_SHA256
else
    [ -f "$GIZLET_RAYLIB_LIB/libraylib.so" ] || { echo "libraylib.so missing" >&2; exit 1; }
fi

# The crate, with Cargo reading crates from the vendor directory only.
cp -r /in/launcher /tmp/src
mkdir -p /tmp/src/.cargo
cat > /tmp/src/.cargo/config.toml <<EOF
[source.crates-io]
replace-with = "vendored"

[source.vendored]
directory = "/in/vendor"

[net]
offline = true

EOF
cat /in/cargo-sources.toml >> /tmp/src/.cargo/config.toml
cd /tmp/src
export RUSTFLAGS="--remap-path-prefix=/tmp/src=. --remap-path-prefix=/in/vendor=vendor --remap-path-prefix=$CARGO_HOME=cargo"
cargo build --offline --locked --release --features gizlet-os
launcher=/tmp/target/release/gizlet-launcher
cli=/tmp/target/release/gizlet-cli
if [ -f /in/graphics.sha256 ]; then
    dynamic=$(readelf -dW "$launcher")
    for library in libEGL.so.1 libGLESv2.so.2 libgbm.so.1 libdrm.so.2; do
        printf '%s\n' "$dynamic" | grep -Fq "Shared library: [$library]" ||
            { echo "launcher lacks $library" >&2; exit 1; }
    done
    if readelf -dW "$launcher" "$cli" | grep -Fq 'Shared library: [libraylib'; then
        echo "private Launcher must not also load public raylib" >&2
        exit 1
    fi
    grep -aFq "GIZLET-G31-LAUNCHER=$GIZLET_G31_MANIFEST_SHA256" "$launcher"
else
    soname=$(readelf -dW /in/raylib/libraylib.so | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
    readelf -dW "$launcher" | grep -qF "Shared library: [$soname]" || { echo "the launcher does not link $soname" >&2; exit 1; }
    if readelf -dW "$cli" | grep -qF "Shared library: [$soname]"; then
        echo "the CLI must not link $soname" >&2
        exit 1
    fi
fi
cp "$launcher" "/out/$launcher_out"
cp "$cli" "/out/$cli_out"
