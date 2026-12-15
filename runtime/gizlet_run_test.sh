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
test "$2" = "$expected/lib"
test "$3" = /bin/example
test "$4" = "two words"
test "$GBM_BACKENDS_PATH" = "$expected/lib/gbm"
test "$DRIRC_CONFIGDIR" = "$expected_config"
test "${mesa_glthread-unset}" = "${expected_glthread-unset}"
LOADER
chmod +x "$rt/lib/ld-linux-aarch64.so.1"

run() { "$rt/bin/gizlet-run" /bin/example "two words"; }
unset mesa_glthread expected_glthread
export expected="$rt" DRIRC_CONFIGDIR=original expected_config=original
run
mkdir -p "$rt/share/drirc.d"
export expected_config="$rt/share/drirc.d"
run
mesa_glthread=false expected_glthread=false run
