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
printf '%s\n%s\n' "$2" "$GBM_BACKENDS_PATH"
LOADER
chmod +x "$rt/lib/ld-linux-aarch64.so.1"

run() { "$rt/bin/gizlet-run" /bin/example "two words"; }
normal=$(printf '%s\n%s' "$rt/lib" "$rt/lib/gbm")
unset GIZLET_PANFROST_G31
test "$(run)" = "$normal"
if GIZLET_PANFROST_G31=1 run 2>"$rt/error"; then
    echo "An explicit G31 request silently ran without the driver" >&2
    exit 1
fi
grep -q 'lacks the optional G31 driver' "$rt/error"
mkdir "$rt/lib/g31"
test "$(run)" = "$normal"
test "$(GIZLET_PANFROST_G31=0 run)" = "$normal"
test "$(GIZLET_PANFROST_G31=1 run)" = "$(printf '%s\n%s' "$rt/lib/g31:$rt/lib" "$rt/lib/g31")"
