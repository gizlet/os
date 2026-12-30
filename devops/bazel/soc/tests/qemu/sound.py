"""Sound through PipeWire."""

import re
import time

from .guest import PROMPT


def check_pcm_playback(console, log, prefix=""):
    # On single-vCPU TCG aplay occasionally stalls after loading the ALSA plugin.
    # Reopen the stream only on timeout (124 on SIGTERM, or 137 when -k escalates
    # to SIGKILL because aplay's signal handler blocks inside the PipeWire plugin).
    # Each attempt gets its own console deadline and linker trace. Never retry a
    # device, permission or loader error.
    timeout_s = 45
    command = (
        "audio_gid=$(getent group audio | cut -d: -f3); "
        f"timeout -k 2 {timeout_s} setpriv --reuid=20001 --regid=20001 --groups=\"$audio_gid\" "
        "env XDG_RUNTIME_DIR=/tmp/bogus LD_DEBUG=files "
        "/data/device/runtime/1/bin/gizlet-run /usr/bin/aplay "
        "-D default -t raw -f S16_LE -r 48000 -c 2 --samples=4800 /dev/zero "
        f"> {log} 2>&1; rc=$?; echo \"{prefix}aplay-rc=$rc\"; "
        f"[ $rc -eq 0 ] || {{ tail -n 30 {log}; journalctl -b -u pipewire -u wireplumber --no-pager | tail -n 20; }}"
    )
    max_attempts = 3
    for attempt in range(max_attempts):
        started = time.monotonic()
        console.enter(command)
        output = console.expect(PROMPT)
        elapsed = time.monotonic() - started
        codes = re.findall(rb"(?m)^" + prefix.encode() + rb"aplay-rc=(\d+)\r?$", output)
        timed_out = codes == [b"124"] or (
            codes == [b"137"] and (elapsed >= timeout_s - 1 or b"Aborted by signal Terminated" in output)
        )
        if timed_out and attempt + 1 < max_attempts:
            print(
                f"{prefix}aplay timed out (rc={codes[0].decode()} after {elapsed:.1f}s), "
                f"retrying playback ({attempt + 1}/{max_attempts - 1})",
                flush=True,
            )
            continue
        assert codes == [b"0"], f"{prefix}aplay failed: {output!r}"
        return
