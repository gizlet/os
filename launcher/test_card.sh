#!/bin/sh
# Runs the tests of the launcher and its crates (`cargo test --workspace`) in
# the build VM (see defs.bzl), built as build_card.sh builds the launcher, with
# the same Rust, crates, features and Gizlet runtime 1's raylib (card_env.sh),
# but unoptimized.
# They run as nobody: like `cargo test` on a computer, the tests that need
# root skip themselves, in the VM and in the namespace (see
# devops/bazel/krun/README.md) alike.
set -eu
. /in/card_env.sh

# nobody reads the crates and the runtime's raylib in /in, which the VM and
# the namespace create for root alone.
chmod 755 /in
# The test programs load the runtime's raylib by its SONAME. Line tables only
# keep the build small while a backtrace still names lines.
mkdir /tmp/lib
ln -s /in/raylib/libraylib.so "/tmp/lib/$soname"
export LD_LIBRARY_PATH=/tmp/lib CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only
# rayui's build script tells the linker where raylib is. The crates that read
# the controls link raylib without rayui, so their own test programs need this.
export RUSTFLAGS="$RUSTFLAGS -L native=$GIZLET_RAYLIB_LIB"
# The build root has no CA certificates, and reqwest's platform verifier will
# not start without one. The tests reach only loopback, over plain HTTP, so a
# throwaway root does.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
    -subj /CN=gizlet-launcher-tests -days 1 -keyout /dev/null -out /tmp/ca.pem
chmod 644 /tmp/ca.pem
export SSL_CERT_FILE=/tmp/ca.pem
# One test at a time: tests in one process otherwise disturb each other's
# sockets, locks and timing now and then. Every test program runs even after
# one fails, so a failing run reports all its failures. Standard input is no
# terminal, in the namespace as in the VM, whose console it would be.
exec setpriv --reuid=65534 --regid=65534 --clear-groups -- \
    cargo test --offline --locked --workspace --features gizlet-os --no-fail-fast -- --test-threads=1 < /dev/null
