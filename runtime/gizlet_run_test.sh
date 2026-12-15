#!/bin/bash
# Verify library search order without depending on a GPU or a particular app.
set -euo pipefail
rt=$(mktemp -d)
mkdir -p "$rt/bin" "$rt/lib/gbm" "$rt/home"
export HOME="$rt/home" XDG_CACHE_HOME="$rt/home"
gcc -O2 -Wall -Wextra -Werror "$1" -o "$rt/bin/gizlet-run"
cat > "$rt/lib/ld-linux-aarch64.so.1" <<'LOADER'
#!/bin/bash
set -eu
test "$#" = 4
test "$1" = --library-path
test "$3" = /bin/example
test "$4" = "two words"
# An environment value would override Mesa's app-specific workarounds.
test "${mesa_glthread-unset}" = "${expected_glthread-unset}"
if [[ ${GIZLET_PANFROST_G31:-} == 1 ]]; then
    test "$DRIRC_CONFIGDIR" = "$GBM_BACKENDS_PATH/drirc.d"
    test -z "${R36_GLSYNC+x}"
else
    test "$DRIRC_CONFIGDIR" = original
    test "$R36_GLSYNC" = original
fi
printf '%s\n%s\n' "$2" "$GBM_BACKENDS_PATH"
LOADER
chmod +x "$rt/lib/ld-linux-aarch64.so.1"

run() { "$rt/bin/gizlet-run" /bin/example "two words"; }
normal=$(printf '%s\n%s' "$rt/lib" "$rt/lib/gbm")
unset GIZLET_PANFROST_G31 mesa_glthread expected_glthread
export DRIRC_CONFIGDIR=original R36_GLSYNC=original
test "$(run)" = "$normal"
if GIZLET_PANFROST_G31=1 run 2>"$rt/error"; then
    echo "An explicit G31 request silently ran without the driver" >&2
    exit 1
fi
grep -q 'lacks the optional G31 driver' "$rt/error"
mkdir -p "$rt/lib/g31/drirc.d"
for so in libEGL_mesa.so.0 libgbm.so.1 libgallium-26.0.4.so dri_gbm.so \
    drirc.d/00-gizlet-g31.conf drirc.d/00-mesa-defaults.conf drirc.d/01-zenith-panfrost.conf; do
    echo stub > "$rt/lib/g31/$so"
done
for so in "$rt"/lib/g31/*.so* "$rt"/lib/g31/drirc.d/*.conf; do
    mv "$so" "$rt/held"
    if GIZLET_PANFROST_G31=1 run 2>"$rt/error"; then
        echo "Incomplete G31 stack accepted without $so" >&2
        exit 1
    fi
    grep -q 'required component' "$rt/error"
    test "$(run)" = "$normal"
    mv "$rt/held" "$so"
done
test "$(run)" = "$normal"
test "$(GIZLET_PANFROST_G31=0 run)" = "$normal"
GIZLET_PANFROST_G31=1 mesa_glthread=false expected_glthread=false run >/dev/null
test "$(GIZLET_PANFROST_G31=1 run)" = "$(printf '%s\n%s' "$rt/lib/g31:$rt/lib" "$rt/lib/g31")"
