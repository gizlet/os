#!/bin/sh
set -eu

case ${0##*/} in
    amixer)
        quiet=0
        card=''
        while [ $# -gt 0 ]; do
            case "$1" in
                -q) quiet=1; shift ;;
                -c) card=$2; shift 2 ;;
                *) break ;;
            esac
        done
        cmd=${1:-}
        ctrl=${2:-}
        val=${3:-}
        case "$cmd" in
            sget)
                [ -f "$FIXTURE/controls/$card/$ctrl" ] && exit 0
                exit 1 ;;
            sset)
                [ -f "$FIXTURE/controls/$card/$ctrl" ] || exit 1
                printf '%s|%s|%s|%s\n' "$quiet" "$card" "$ctrl" "$val" >> "$FIXTURE/sset.log"
                exit 0 ;;
            *) exit 2 ;;
        esac ;;
    gizlet-audio-jack)
        printf '%s|%s|%s|%s\n' "${ALSA_CARD:-}" "$1" "$2" "$3" > "$FIXTURE/exec.log"
        exit 0 ;;
esac

script=$1
FIXTURE=$(mktemp -d "${TEST_TMPDIR:-${TMPDIR:-/tmp}}/gizlet-route-audio.XXXXXX")
export FIXTURE
trap 'rm -rf "$FIXTURE"' EXIT

self_dir=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$FIXTURE/bin"
ln -s "$self_dir/${0##*/}" "$FIXTURE/bin/amixer"
ln -s "$self_dir/${0##*/}" "$FIXTURE/bin/gizlet-audio-jack"

PATH="$FIXTURE/bin:$PATH"
GIZLET_AUDIO_JACK_BIN="$FIXTURE/bin/gizlet-audio-jack"
GIZLET_AUDIO_CONTROL='Playback Mux'
GIZLET_AUDIO_HEADPHONE=HP
GIZLET_AUDIO_SPEAKER=SPK
export PATH GIZLET_AUDIO_JACK_BIN GIZLET_AUDIO_CONTROL GIZLET_AUDIO_HEADPHONE GIZLET_AUDIO_SPEAKER

reset_case() {
    rm -rf "$FIXTURE/asound" "$FIXTURE/controls" "$FIXTURE/sset.log" "$FIXTURE/exec.log" "$FIXTURE/err.log"
    mkdir -p "$FIXTURE/asound" "$FIXTURE/controls"
    GIZLET_ASOUND_DIR="$FIXTURE/asound"
    export GIZLET_ASOUND_DIR
}

add_card() {
    idx=$1
    cid=$2
    shift 2
    mkdir -p "$FIXTURE/asound/card$idx" "$FIXTURE/controls/$cid"
    printf '%s\n' "$cid" > "$FIXTURE/asound/card$idx/id"
    for ctrl in "$@"; do
        : > "$FIXTURE/controls/$cid/$ctrl"
    done
}

# 1. RK3566 horizontal (RG353PS/P/M): HDMI is card0, rk817ext is card1 with Internal Speakers.
reset_case
add_card 0 rockchiphdmi0
add_card 1 rk817ext 'Playback Mux' 'Internal Speakers'
/bin/sh "$script"
[ "$(cat "$FIXTURE/sset.log")" = '1|rk817ext|Playback Mux|HP' ]
[ "$(cat "$FIXTURE/exec.log")" = 'rk817ext|Internal Speakers|off|on' ]

# 2. RK3566 vertical (RG353V/VS): HDMI is card0, rk817int is card1 without Internal Speakers.
reset_case
add_card 0 rockchiphdmi0
add_card 1 rk817int 'Playback Mux'
/bin/sh "$script"
[ ! -e "$FIXTURE/sset.log" ]
[ "$(cat "$FIXTURE/exec.log")" = 'rk817int|Playback Mux|HP|SPK' ]

# 3. RK3326 external amp (R36MAX2) with a USB Audio DAC and Loopback ahead of it.
reset_case
add_card 0 Audio 'Playback Mux' 'Internal Speakers'
printf '3302:29e3\n' > "$FIXTURE/asound/card0/usbid"
add_card 1 Loopback 'Playback Mux'
add_card 2 R36MAX2 'Playback Mux' 'Internal Speakers'
/bin/sh "$script"
[ "$(cat "$FIXTURE/sset.log")" = '1|R36MAX2|Playback Mux|HP' ]
[ "$(cat "$FIXTURE/exec.log")" = 'R36MAX2|Internal Speakers|off|on' ]

# 4. RK3326 SPKO-fed external amp (Kinhank K36): no Internal Speakers pin switch.
reset_case
add_card 0 K36 'Playback Mux'
/bin/sh "$script"
[ ! -e "$FIXTURE/sset.log" ]
[ "$(cat "$FIXTURE/exec.log")" = 'K36|Playback Mux|HP|SPK' ]

# 5. Mixed-case HDMI card and onboard card id without trailing newline.
reset_case
add_card 0 RockchipHDMI0 'Playback Mux'
add_card 1 rk817ext 'Playback Mux' 'Internal Speakers'
printf 'rk817ext' > "$FIXTURE/asound/card1/id"
/bin/sh "$script"
[ "$(cat "$FIXTURE/sset.log")" = '1|rk817ext|Playback Mux|HP' ]
[ "$(cat "$FIXTURE/exec.log")" = 'rk817ext|Internal Speakers|off|on' ]

# 6. HDMI-only boot race: onboard RK817 not yet registered -> exits non-zero for systemd retry.
reset_case
add_card 0 rockchiphdmi0
if /bin/sh "$script" 2>"$FIXTURE/err.log"; then
    echo "expected non-zero exit when only HDMI card is present" >&2
    exit 1
fi
grep -q "no onboard card with 'Playback Mux' found" "$FIXTURE/err.log"
[ ! -e "$FIXTURE/exec.log" ]
