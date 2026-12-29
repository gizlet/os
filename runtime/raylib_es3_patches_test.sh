#!/usr/bin/env bash
# Checks the two raylib ES3 patches: each applies with --fuzz=0 to its own
# pinned raylib, and both make the same Gizlet changes, so the + and - lines of
# one are the + and - lines of the other, in order. A line only one patch
# changes must bring that raylib to what the other one already has upstream (a
# backport, such as raylib 6.2's EGL config count for 6.0): its + line is in
# the other raylib's file and its - line is not. Each patched ClosePlatform()
# calls GizletDrmClose() before it frees anything itself.
#
# Usage: raylib_es3_patches_test.sh RAYLIB_6_0_TAR_GZ PATCH_6_0 RAYLIB_6_2_TAR_GZ PATCH_6_2
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Unpacks the files a patch changes into $work/<name>/orig and applies the patch
# to a copy in $work/<name>/patched.
apply() {
    local name=$1 archive=$2 patch=$3
    local top files
    top=$(tar -tzf "$archive" | sed -n 1p)
    top=${top%%/*}
    files=$(sed -n 's|^+++ b/||p' "$patch")
    mkdir -p "$work/$name/orig"
    # shellcheck disable=SC2086
    tar -xzf "$archive" -C "$work/$name/orig" --strip-components=1 $(printf "$top/%s " $files)
    cp -R "$work/$name/orig" "$work/$name/patched"
    if ! patch --batch --fuzz=0 -p1 -d "$work/$name/patched" < "$patch" > "$work/$name/patch.log"; then
        cat "$work/$name/patch.log" >&2
        echo "FAIL: $patch does not apply to $archive with --fuzz=0" >&2
        exit 1
    fi
}

apply 60 "$1" "$2"
apply 62 "$3" "$4"

python3 -I - "$2" "$work/60/orig" "$4" "$work/62/orig" <<'PY'
import difflib
import re
import sys


def changes(path):
    """The (file, '+'/'-' line) pairs of a unified diff, in order."""
    out = []
    name = None
    lines = open(path, encoding="utf-8").read().split("\n")
    i = 0
    while i < len(lines):
        line = lines[i]
        if line.startswith("+++ b/"):
            name = line[len("+++ b/"):]
        m = re.match(r"@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@", line)
        if not m:
            i += 1
            continue
        old = int(m.group(1) or 1)
        new = int(m.group(2) or 1)
        i += 1
        while old or new:
            line = lines[i]
            i += 1
            if line.startswith("\\"):
                continue
            kind = line[:1] or " "
            if kind in " -":
                old -= 1
            if kind in " +":
                new -= 1
            if kind in "+-":
                out.append((name, line))
    return out


def upstream(root, name):
    return set(open(f"{root}/{name}", encoding="utf-8", errors="surrogateescape").read().split("\n"))


patch_60, root_60, patch_62, root_62 = sys.argv[1:]
a = changes(patch_60)
b = changes(patch_62)
problems = []
backports = {"6.0": 0, "6.2": 0}
matcher = difflib.SequenceMatcher(a=a, b=b, autojunk=False)
for op, a0, a1, b0, b1 in matcher.get_opcodes():
    if op == "equal":
        continue
    for only, this, other, other_root in ((a[a0:a1], "6.0", "6.2", root_62), (b[b0:b1], "6.2", "6.0", root_60)):
        for name, line in only:
            have = upstream(other_root, name)
            backport = line[1:] in have if line[0] == "+" else line[1:] not in have
            if backport:
                backports[this] += 1
            else:
                problems.append(f"{name}: {line}   (only one patch, and raylib {other} does not have it upstream)")
if problems:
    print("The raylib 6.0 and 6.2 ES3 patches no longer make the same changes:", file=sys.stderr)
    for problem in problems:
        print("  " + problem, file=sys.stderr)
    print("Make the change in both patches, or keep it in one only when it backports what the other raylib has upstream.", file=sys.stderr)
    sys.exit(1)
shared = len(a) - backports["6.0"]
note = "".join(f"; the {v} patch also backports {n} lines" for v, n in backports.items() if n)
print(f"PASS: both patches apply with --fuzz=0 and make the same {shared} changed lines{note}")
PY

# raylib's ClosePlatform() frees the GBM device and surface before the EGL
# objects made from them, which crashed programs on their way out with Mesa's
# glthread (see GizletDrmClose in gizlet_drm.c): each patched one hands EGL to
# GizletDrmClose() before any of its own teardown.
for v in 60 62; do
    awk '/^void ClosePlatform\(void\)$/ { body = 1 } body { print } body && /^}/ { exit }' \
        "$work/$v/patched/src/platforms/rcore_drm.c" > "$work/$v/close.c"
    hook=$(grep -n -m1 'GizletDrmClose();' "$work/$v/close.c" | cut -d: -f1 || :)
    teardown=$(grep -n -m1 -E 'gbm_surface_|gbm_device_destroy|drmModeSetCrtc|close\(platform\.fd\)|eglDestroy|eglTerminate' "$work/$v/close.c" | cut -d: -f1 || :)
    if [ -z "$hook" ] || [ -z "$teardown" ] || [ "$hook" -gt "$teardown" ]; then
        echo "FAIL: raylib $v's ClosePlatform() must call GizletDrmClose() before it frees the GBM and EGL objects" >&2
        exit 1
    fi
done
echo "PASS: both ClosePlatform()s take EGL down with GizletDrmClose() before GBM"

# rlLoadRenderBatch() runs while the default shader is active, whose
# RL_SHADER_LOC_VERTEX_NORMAL was reset to -1 by rlglInit(). Both patched
# rlgl.h headers must fall back to RL_DEFAULT_SHADER_ATTRIB_LOCATION_NORMAL
# rather than passing -1 to glEnableVertexAttribArray/glVertexAttribPointer.
for v in 60 62; do
    awk '/^rlRenderBatch rlLoadRenderBatch\(/ { body = 1 } body { print } body && /^}/ { exit }' \
        "$work/$v/patched/src/rlgl.h" > "$work/$v/batch.c"
    if ! grep -q 'RL_DEFAULT_SHADER_ATTRIB_LOCATION_NORMAL' "$work/$v/batch.c"; then
        echo "FAIL: raylib $v's rlLoadRenderBatch() does not fall back to RL_DEFAULT_SHADER_ATTRIB_LOCATION_NORMAL" >&2
        exit 1
    fi
    if grep -qE 'gl(EnableVertexAttribArray|VertexAttribPointer)\(RLGL\.State\.currentShaderLocs\[RL_SHADER_LOC_VERTEX_NORMAL\]' "$work/$v/batch.c"; then
        echo "FAIL: raylib $v's rlLoadRenderBatch() still passes raw currentShaderLocs[RL_SHADER_LOC_VERTEX_NORMAL]" >&2
        exit 1
    fi
done
echo "PASS: both rlLoadRenderBatch()s fall back to default attrib locations when unset"
