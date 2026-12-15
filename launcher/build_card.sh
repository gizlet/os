#!/bin/sh
# Builds the launcher for Gizlet OS and its CLI in the build VM (see
# defs.bzl), with the Rust, crates and Gizlet runtime 1's raylib that
# card_env.sh sets up. The launcher links that library and runs against the
# runtime through gizlet-run. The CLI uses the base system's libraries.
set -eu
launcher_out=$1
cli_out=$2
. /in/card_env.sh
cargo build --offline --locked --release --features gizlet-os
launcher=/tmp/target/release/gizlet-launcher
cli=/tmp/target/release/gizlet-cli
readelf -dW "$launcher" | grep -qF "Shared library: [$soname]" || { echo "the launcher does not link $soname" >&2; exit 1; }
if readelf -dW "$cli" | grep -qF "Shared library: [$soname]"; then
    echo "the CLI must not link $soname" >&2
    exit 1
fi
cp "$launcher" "/out/$launcher_out"
cp "$cli" "/out/$cli_out"
