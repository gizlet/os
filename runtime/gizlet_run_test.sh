#!/bin/bash
# Verify the same loader path on stock and G31 runtimes.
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
test "$2" = "$expected_libpath"
test "$3" = /bin/example
test "$4" = "two words"
test "$GBM_BACKENDS_PATH" = "$expected/lib/gbm"
test "$DRIRC_CONFIGDIR" = "$expected_config"
test "$SPA_PLUGIN_DIR" = "$expected/lib/spa-0.2"
test "$PIPEWIRE_MODULE_DIR" = "$expected/lib/pipewire-0.3"
test "$PIPEWIRE_CONFIG_DIR" = "$expected/share/pipewire"
test "$PIPEWIRE_RUNTIME_DIR" = "$expected_pw_runtime"
test "${LOCPATH-unset}" = "${expected_locpath-unset}"
test "${LANG-unset}" = "${expected_lang-unset}"
test "${mesa_glthread-unset}" = "${expected_glthread-unset}"
LOADER
chmod +x "$rt/lib/ld-linux-aarch64.so.1"

run() { "$rt/bin/gizlet-run" /bin/example "two words"; }
unset mesa_glthread expected_glthread PIPEWIRE_RUNTIME_DIR LD_LIBRARY_PATH LOCPATH expected_locpath LANG expected_lang
export expected="$rt" expected_libpath="$rt/lib" DRIRC_CONFIGDIR=original expected_config=original expected_pw_runtime=/run/pipewire
run
LD_LIBRARY_PATH="" run
LD_LIBRARY_PATH="/opt/app/lib:/run/gizlet/mnt/extra/lib" expected_libpath="$rt/lib:/opt/app/lib:/run/gizlet/mnt/extra/lib" run
mkdir -p "$rt/share/drirc.d"
export expected_config="$rt/share/drirc.d"
run
mkdir -p "$rt/lib/locale/C.utf8"
export expected_locpath="$rt/lib/locale"
expected_lang="C.UTF-8" run
LANG="" expected_lang="C.UTF-8" run
LANG="zh_CN.UTF-8" expected_lang="zh_CN.UTF-8" run
export LANG="C.UTF-8" expected_lang="C.UTF-8"
PIPEWIRE_RUNTIME_DIR=/tmp/custom-pw expected_pw_runtime=/tmp/custom-pw run
mesa_glthread=false expected_glthread=false run
