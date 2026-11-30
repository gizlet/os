#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

revision=32218080f3cbed628d1c5f1648eb01fbfcbca9f4
source_sha=763658c2c10ef73579cbc04f6a42e40107fc8d1205e35c377bcdc9951f3ad4fd
project=$PWD
dist=${GIZLET_DIST:-"$project/dist"}
mkdir -p "$dist"
dist=$(cd "$dist" && pwd)
cache="$dist/cache"
source_dir="$cache/Tuxemon-$revision"
python=${PYTHON:-python3.13}
target=aarch64-unknown-linux-gnu

fetch_source() {
    mkdir -p "$cache"
    local archive=${GIZLET_TUXEMON_SOURCE:-"$cache/source-$revision.tar.gz"}
    if [[ ! -f "$archive" && -z "${GIZLET_TUXEMON_SOURCE:-}" ]]; then
        curl --fail --silent --show-error --location --retry 3 \
            "https://codeload.github.com/Tuxemon/Tuxemon/tar.gz/$revision" -o "$archive.part"
        mv "$archive.part" "$archive"
    fi
    "$python" - "$archive" "$source_sha" <<'PY'
import hashlib
import sys
from pathlib import Path

archive = Path(sys.argv[1])
with archive.open("rb") as stream:
    checksum = hashlib.file_digest(stream, "sha256").hexdigest()
if checksum != sys.argv[2]:
    sys.exit(f"Tuxemon: unexpected SHA-256 for {archive}")
PY
    if [[ ! -d "$source_dir" ]]; then
        local extraction
        extraction=$(mktemp -d "$cache/source.XXXXXX")
        tar -xzf "$archive" -C "$extraction"
        mv "$extraction/Tuxemon-$revision" "$source_dir"
        rmdir "$extraction"
    fi
}

build() {
    fetch_source
    "$python" -m venv "$cache/venv"
    "$cache/venv/bin/python" -m pip install --disable-pip-version-check -r requirements.lock
}

test_game() (
    state=$(mktemp -d)
    trap 'rm -rf -- "$state"' EXIT
    export SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy PYTHONDONTWRITEBYTECODE=1
    for language in en zh-CN; do
        mkdir "$state/$language"
        env GIZLET_SAVE_DIR="$state/$language" GIZLET_LANG="$language" \
            timeout 120 "$cache/venv/bin/python" -P "$project/app/gizlet.py" --smoke-test
        test -s "$state/$language/.tuxemon/tuxemon.yaml"
        test -d "$state/$language/.tuxemon/saves"
    done
)

package() (
    if [[ "$(uname -s)/$(uname -m)" != Linux/aarch64 || "$#" -gt 1 || "${1:-$target}" != "$target" ]]; then
        echo "Build the $target package on ARM64 Linux." >&2
        return 2
    fi
    build
    work=$(mktemp -d "$cache/package.XXXXXX")
    trap 'sudo rm -rf -- "$work"' EXIT
    root="$work/root"
    mkdir -p "$work/staging/bin" "$work/game"
    cc -static -O2 -Wall -Wextra -Werror app/entry.c -o "$work/staging/bin/tuxemon"
    install -m 755 app/session "$work/staging/bin/session"
    sudo mmdebstrap --mode=root --variant=minbase --aptopt='Acquire::Retries "3"' \
        --setup-hook='mkdir -p "$1/var/cache/apt/archives"; find /var/cache/apt/archives -maxdepth 1 -name "*.deb" -type f -exec cp -t "$1/var/cache/apt/archives" {} +' \
        --include=python3,ca-certificates,libegl1,libegl-mesa0,libgles2,libgl1-mesa-dri,libgbm1,libdrm2,libudev1,libasound2t64 \
        trixie "$root" 'deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] https://deb.debian.org/debian trixie main'
    cp -R "$source_dir"/{tuxemon,mods,run_tuxemon.py,LICENSE,ATTRIBUTIONS.md,CONTRIBUTORS.md} "$work/game/"
    cp app/gizlet.py "$work/game/"
    "$cache/venv/bin/python" -m pip install --disable-pip-version-check --no-compile \
        --target "$work/game/deps" -r requirements.lock
    sudo mv "$work/game" "$root/opt/tuxemon"
    sudo mkdir -p "$root/save"
    sudo chroot "$root" dpkg-query -W -f='${binary:Package}\t${Version}\t${source:Package}\t${source:Version}\n' \
        > "$work/staging/debian-packages.tsv"
    for language in en zh-CN; do
        sudo mkdir "$root/tmp/$language"
        sudo chroot "$root" /usr/bin/env -i PATH=/usr/bin GIZLET_SAVE_DIR="/tmp/$language" \
            SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy GIZLET_LANG="$language" LANG=C.UTF-8 \
            timeout 120 python3 -B /opt/tuxemon/gizlet.py --smoke-test
        sudo test -s "$root/tmp/$language/.tuxemon/tuxemon.yaml"
        sudo rm -rf -- "$root/tmp/$language"
    done
    sudo mksquashfs "$root" "$work/staging/runtime.sqfs" -noappend -comp zstd -all-root \
        -e var/cache/apt var/lib/apt/lists
    "$python" scripts/pack.py "$work/staging" "$dist"
)

case ${1:-} in
    run) shift; build; cd "$source_dir"; exec "$cache/venv/bin/python" run_tuxemon.py "$@" ;;
    build) build ;;
    test)
        if [[ "$(uname -s)" != Linux ]]; then
            echo 'Run the handheld smoke test on Linux.' >&2
            exit 2
        fi
        build
        export PYTHONPATH="$source_dir"
        test_game
        ;;
    package) shift; package "$@" ;;
    *) echo "Usage: $0 run|build|test|package [TARGET]" >&2; exit 2 ;;
esac
