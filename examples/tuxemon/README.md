# Tuxemon on Gizlet OS

This example packages upstream [Tuxemon v0.5](https://github.com/Tuxemon/Tuxemon/releases/tag/v0.5),
an open-source monster-catching RPG, for the R36S. The `.gzl` includes the game,
assets, Python 3.13, Pygame CE and its native dependencies. Once installed, the
single-player game runs offline.

## Build and install

Use ARM64 Linux with Python 3.13 and its `venv` module, `build-essential`
(including Linux and Python 3.13 headers), `curl`, `mmdebstrap`, the Debian
archive keyring, `squashfs-tools`, and passwordless `sudo` for the Debian image
build. A Debian trixie ARM64 VM also works.

```sh
./scripts/dev.sh build
./scripts/dev.sh test
./scripts/dev.sh package
```

`package` tests the game again with the Python and libraries from the packaged
runtime. `GIZLET_DIST` selects the output directory. The build checks the pinned
upstream archive's SHA-256 and uses the Python versions in `requirements.lock`.
Set `GIZLET_TUXEMON_SOURCE` to use a local copy of that exact archive.

Download the `tuxemon-r36s` artifact from the OS Build workflow or use the file
in `dist/`. Copy the package to the handheld and install it with SSH.

```sh
scp dist/io.gizlet.example.tuxemon-0.5.0-aarch64-unknown-linux-gnu-lite.gzl root@DEVICE:/tmp/
ssh root@DEVICE gizlet install /tmp/io.gizlet.example.tuxemon-0.5.0-aarch64-unknown-linux-gnu-lite.gzl
```

Open **Tuxemon** from **Apps**. Use the D-pad to move, A to confirm or interact,
and B to cancel or open the in-game menu. Use the game's save menu before
pressing FN to return to the Launcher. The example applies the Launcher's
language and A/B settings. Saves and game settings live in
`$GIZLET_SAVE_DIR/.tuxemon`, one directory per player profile.

Use `./scripts/dev.sh run` on a computer with Python 3.13 and a display to
play the upstream game with arrow keys, Enter, and Escape. The `.gzl` targets
ARM64 Linux because its entry uses a Linux mount namespace, KMS/DRM,
and the handheld's evdev input. The upstream game can run on macOS and
Windows using its own desktop installation instructions.

## Package layout

- `app/entry.c` is the ARM64 executable entry. `app/session` mounts the
  bundled runtime in a private mount namespace and exposes the profile's save
  directory.
- `app/gizlet.py` configures the 640×480 display and bridges R36S input to
  Tuxemon's input handler. The game renders with SDL's KMS/DRM backend and
  plays audio through ALSA.
- `gizlet.toml` supplies package metadata. `scripts/pack.py` generates
  `manifest.json` and checksums.

## Checks

The Build workflow runs the `gizlet/skill` checker at revision
`4a040fc1b56f9a246e7ad0d2209de82adb09a60f` through `scripts/check-project.py`.
The checker reports the Store listing and publishing findings as informational
for this example. The workflow produces a sideloadable package as a CI artifact.
The ARM64 smoke test starts Tuxemon in English and Simplified Chinese, renders a
640×480 frame with the dummy video driver, initializes the dummy audio driver,
and checks profile-local state. Real display, controls, audio, and the
save/resume flow require a physical R36S.

See [upstream licenses](LICENSE.md) for the game and bundled dependencies.
