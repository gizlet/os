# Gizlet OS

Gizlet OS builds the Linux base system and TF1 system card for the RK3326 Game Console R36S. Its 640×480 display configuration is selected at boot. The base is a read-only Debian trixie arm64 root with systemd, built from locked packages. It mounts the data partition at `/data`, shared installed software under `/data/device` and the current local profile at `/run/gizlet/profile` and `/home`, and starts the executable named in `boot.ini`. A fresh card installs the Gizlet launcher as that entry. It shows the apps installed from `.gzl` packages with the `gizlet` command and starts them.

The base includes Bun at `/usr/bin/bun`. Run `bun /home/hello.js` from SSH or the recovery shell. A JavaScript file with `#!/usr/bin/bun` and executable permissions can also serve as a `.gzl` app entry or the `boot.ini` entry.

The same TF1 image includes a preview profile for the 1024×768 R36S Max. U-Boot selects the profile using the board-revision ADC. [Display support and validation](boards/gameconsole/r36s/README.md#display-support)

Cards made before local profiles require a full image write. Back up any files you want to keep before flashing the card.

## Features

- **Gamepad-first Launcher.** Browse the app shelf, test buttons and sticks, and adjust brightness, volume, theme, a compact or comfortable layout, language, and A/B mapping from the handheld.
- **System volume keys.** Adjust speaker or headphone volume while playing any game, using an app, or browsing the Launcher. Tap for a 5% step or hold to repeat.
- **Automatic time zone.** Time settings can use the zone for the same public IP shown in Network. The current zone stays in effect while the location is unknown.
- **Network, Wi-Fi and SSH from Settings.** See whether the handheld is online over Wi-Fi, Ethernet or a cellular modem, with its local and public IP. Scan for networks, enter a Wi-Fi password with the on-screen keyboard, and see the SSH login commands for the device's `.local` name and IP address.
- **Apps and background services.** Install `.gzl` packages with `gizlet` and browse them in Apps and Services. Star a package with X to add it to Home. Open a service such as Tailscale to start or stop it, or open its settings: every service brings its own full-screen settings program, such as Tailscale's sign-in with a QR code.
- **Store.** Browse, search, install and update apps and services from [gizlet.io](https://gizlet.io) without an account. Press X to look one up by GitHub repository (`owner/repo`) or Short ID.
- **Local AI gateway.** Install [Gizlet AI](services/ai/README.md) to give apps access to OpenAI chat and speech through a loopback API.
- **Kids mode.** In Settings → Profiles, choose a profile, turn on parental controls and select its apps. The profile gets a dedicated Launcher with its allowed apps. Switching from it to any other profile requires the parent PIN. [Kids mode](launcher/README.md#kids-mode)
- **Handheld power controls.** See battery charge and estimated time remaining, set separate idle sleep timers for battery and charging, and suspend from the Power menu.
- **Local profiles.** Everyone who plays on the handheld can have a profile with their own Launcher settings, favorites, saves, service state and home folder, while installed apps and services are shared. Switch profiles from Settings; the handheld restarts into the new one.
- **Network printing.** Find IPP Everywhere and AirPrint printers on the network from **Settings → Printers**, or add one by its `ipp://` address. Set each profile's default printer and paper, print a test page, follow and cancel jobs, and see when a printer is offline, out of paper or jammed. Apps print PDFs with `gizlet print`.
- **Two-card storage.** The read-only system runs from TF1, and the data partition keeps installed apps, profiles, and settings. TF2 mounts at `/media/tf2` for user files such as games. Settings → Storage shows the capacity and usage of both data volumes.
- **Signed Launcher, Runtime and system updates.** Updates download in the background, even while an app runs. Check the signature, then restart from Settings to try the new pair. If the new Launcher fails to start, the system restores the previous pair.

## Apps and services

Install these from the Launcher's Store, or open a Store page below on gizlet.io. Each repository holds the source, the build and its own README. Every app is a `.gzl` package.

| Name | What it is |
| --- | --- |
| [The Little Prince · 小王子](https://gizlet.io/github.com/li3g/little-prince) ([source](https://github.com/li3g/little-prince)) | A 3D adventure across three tiny planets, built with Rust and raylib |
| [Overeaten · 自助大胃王](https://gizlet.io/github.com/gizlet/overeaten) ([source](https://github.com/gizlet/overeaten)) | A 3D all-you-can-eat game: pay at the door, eat to score, and leave before closing |
| [SuperTux](https://gizlet.io/github.com/gizlet/supertux) ([source](https://github.com/gizlet/supertux)) | The open-source platformer, built from upstream source with a handheld patch |
| [Models Viewer · 模型展馆](https://gizlet.io/github.com/gizlet/models-viewer) ([source](https://github.com/gizlet/models-viewer)) | A pocket gallery of 61 open CC0 and CC BY 3D models, in Rust and raylib |
| [Bud Office · 牛马办公室](https://gizlet.io/github.com/gizlet/bud-office) ([source](https://github.com/gizlet/bud-office)) | A pixel office that shows what the Codex and Claude Code sessions on your paired computer are doing |
| [Gizlet Live](https://gizlet.io/github.com/gizlet/live) ([source](https://github.com/gizlet/live)) | Live TV and radio with preset channels and your own HLS, MP3 or AAC streams. A Flutter example |
| [Browser](https://gizlet.io/github.com/gizlet/browser) ([source](https://github.com/gizlet/browser)) | A single-page WPE WebKit browser with a gamepad-driven pointer and keyboard |
| [Emulation Center](https://gizlet.io/github.com/gizlet/emulation-center) ([source](https://github.com/gizlet/emulation-center)) | Installs, updates and opens the emulators below, and points them at the games on TF2 |
| [RetroArch](https://gizlet.io/github.com/gizlet/retroarch) ([source](https://github.com/gizlet/retroarch)) | RetroArch with free libretro cores. It ships no games or BIOS files |
| [PPSSPP](https://gizlet.io/github.com/gizlet/ppsspp) ([source](https://github.com/gizlet/ppsspp)) | PPSSPP built from upstream source. It ships no games or BIOS files |

Services run in the background and bring their own settings program under **Services**:

| Name | What it is |
| --- | --- |
| [Tailscale](https://gizlet.io/github.com/gizlet/tailscale) ([source](https://github.com/gizlet/tailscale)) | The open-source Tailscale client, so the handheld joins your tailnet for `ssh`, `scp` and Taildrop. An unofficial build |
| [Gizlet AI](services/ai/README.md) | A local, OpenAI-compatible gateway for chat and speech. You enter your API key once; apps only get a local token |

### Related repositories

- [gizlet/gizlet](https://github.com/gizlet/gizlet) — the gizlet.io registry, downloads and accounts, where you share a program by its GitHub link
- [gizlet/skill](https://github.com/gizlet/skill) — an agent skill for preparing a card, installing the desktop Launcher, and building and publishing games and apps
- [gizlet/flutter_gizlet](https://github.com/gizlet/flutter_gizlet) — builds Flutter apps into Store packages
- [gizlet/macos](https://github.com/gizlet/macos) and [gizlet/windows](https://github.com/gizlet/windows) — the desktop Launchers, which play Store apps and write cards
- [gizlet/roms](https://github.com/gizlet/roms) — an empty ROM library template and TF card import tools for Emulation Center

## Screenshots

### Launcher

The bottom row opens **Apps**, **Services**, **Button Test**, **Settings**, and **Power**. **Store** browses, searches, installs and updates apps and services from gizlet.io without an account. Use X in the Apps or Services grid to add or remove a shortcut on Home.

<p align="center">
  <img src="docs/screenshots/launcher-home.png" width="48%" alt="Gizlet Launcher home with three starred apps above the bottom icon row">&nbsp;
  <img src="docs/screenshots/launcher-apps.png" width="48%" alt="Apps arranged in a grid">
  <br><sub>Home and Apps</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-services.png" width="48%" alt="Services arranged in a grid with Tailscale starred">&nbsp;
  <img src="docs/screenshots/launcher-button-test.png" width="48%" alt="Button Test with a controller diagram and stick readings">
  <br><sub>Services and Button Test</sub>
</p>

### Settings

<p align="center">
  <img src="docs/screenshots/launcher-wifi.png" width="48%" alt="Wi-Fi settings with a connected network and nearby networks">&nbsp;
  <img src="docs/screenshots/launcher-wifi-join.png" width="48%" alt="On-screen keyboard for entering a Wi-Fi password">
  <br><sub>Wi-Fi networks and password entry</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-ssh.png" width="48%" alt="SSH enabled with example login commands for the hostname and IP address">&nbsp;
  <img src="docs/screenshots/launcher-display.png" width="48%" alt="Display settings showing the brightness slider and theme">
  <br><sub>SSH and Display</sub>
</p>

### Power

<p align="center">
  <img src="docs/screenshots/launcher-battery.png" width="48%" alt="Battery settings showing power draw, estimated time left, and separate sleep timers">&nbsp;
  <img src="docs/screenshots/launcher-power.png" width="48%" alt="Power menu with Sleep, Restart, and Power Off">
  <br><sub>Battery settings and Power menu</sub>
</p>

### Apps

<p align="center">
  <img src="docs/screenshots/little-prince.png" width="48%" alt="The Little Prince exploring B612">&nbsp;
  <img src="docs/screenshots/emulation-center.png" width="48%" alt="Emulation Center showing RetroArch, PPSSPP, and the games folder">
  <br><sub>The Little Prince and Emulation Center</sub>
</p>

Desktop captures use the R36S's 4:3 layout. The Launcher uses a sample app library and simulated device and service states. See [The Little Prince](https://github.com/li3g/little-prince) and [Emulation Center](https://github.com/gizlet/emulation-center) for more app screenshots, and the repositories above for the other apps.

**Settings → Network → Gizlet services** sets the handheld's region and official site for the Store and system updates. Services can read the effective HTTPS origin with `gizlet network site`. See [Gizlet site settings](launcher/README.md#gizlet-site) for details.

## Repository layout

- `boards/` — Per-device kernel and boot settings, card layout and hardware-specific service configuration
- `rootfs/` — The shared Debian base with its package lock, system configuration and install rules
- `services/` — The session, audio-jack and power programs and their systemd units
- `runtime/` — The versioned environment for running Gizlet apps
- `launcher/` — The Gizlet launcher
- `examples/` — Example apps, such as Print Worksheet, which tests printing
- `targets/` — Card image assembly, service selection and per-image tests
- `third_party/` — Pinned upstream sources and licenses
- `devops/` — Bazel rules and build VM, release scripts and encrypted release credentials

## Build and test

Install Bazel 9.3.3 on an Apple silicon Mac. No other build tools are needed. libkrun also supports AArch64 Linux hosts with `/dev/kvm`; that path is not yet exercised here. Bazel builds a libkrun microVM and its Debian bookworm root from pinned sources, and every native stage and image test runs inside it. [Build VM](devops/bazel/krun/README.md)

```sh
bazel build --config=r36s //targets/sd_image/gameconsole/r36s:gizlet-os-r36s
bazel test --config=r36s --test_output=errors //targets/sd_image/gameconsole/r36s:image_test //targets/sd_image/gameconsole/r36s:rootfs_test //targets/sd_image/gameconsole/r36s:boot_test //targets/sd_image/gameconsole/r36s:print_test
bazel test //devops/bazel/rockchip:runner_test //services/power:idle_test
```

The build produces one card image, `bazel-bin/targets/sd_image/gameconsole/r36s/gizlet-os-r36s.img`. The release workflow compresses this same image for distribution. The board guide covers [local images and display validation](boards/gameconsole/r36s/README.md#local-images-and-display-validation).

Without a serial cable, `uboot.log` and `gizlet.log` on the FAT boot partition show how far the last boot got. The card test reads back the boot stages, both BL31 copies, the partition table and the device tree. The rootfs test checks the root and data filesystems, the license notices and the installed Booter, and has `e2fsck` check the data filesystem as `flash.sh` grows it on cards of 465 MiB, 32 GB and 2 TiB, and that its update keeps the data partition and refuses another card. The QEMU test starts the kernel extracted from the image on a Cortex-A35 `virt` machine. It boots a card written by another tool, whose first boot grows the data partition, then a 16 GiB card written as `flash.sh` writes it, whose first boot grows nothing. It boots that card twice, installs a test executable through the guest console, checks its output and verifies a user file across reboot. It installs, lists, runs and removes schema 1 and schema 2 `.gzl` apps with `gizlet`, and refuses a package whose files fail `CHECKSUMS`. It installs a synthetic schema 2 service under systemd, checks that it outlives a launcher restart, starts and stops it with its child process, updates it, and restores the previous version when an update does not start. After a reboot into a custom entry, the service runs again with its state. Uninstalling it stops its processes and removes its unit, package, socket and runtime folder while the profile keeps its state. A cleanup failure reports what to do, and after another reboot nothing of it is registered and it installs again with that state. On the same card it creates a second profile and switches between the two: each keeps its own saves, favorites, home folder, service state and services started at boot over the shared apps and services, a switch stops the current profile's services before the restart, uninstalling keeps both profiles' data, the current profile cannot be deleted and deleting the other removes it whole. It also exercises recovery from invalid entries, setting the time zone and hostname across a reboot, the default hostname and mDNS on virtio-net, starting bluetoothd without a controller, starting sshd on demand, an ssh login and `scp` in both directions over virtio-net, isolation from a second data disk, and a `flash.sh` update that keeps the user's files, settings and Launcher releases. The QEMU test also installs signed Launcher and CLI bundles over a local file and HTTPS, checks version selection and pruning, and verifies that a custom boot entry still works. The delivered data partition holds `device/` with Gizlet runtime 1 and an empty `profiles/`; the first boot creates the first profile.

`third_party/` pins each upstream once: Linux, Hardkernel U-Boot, Rockchip rkbin, linux-firmware and the `gizlet/rocknix` fork that serves the kernel and U-Boot patches. A board package under `boards/` builds its kernel, device trees and boot chain from those pins. Each image target combines them with the shared rootfs, chooses optional services and their board configuration, and defines tests for the resulting card. [Image rules](devops/bazel/rockchip/README.md) · [R36S board](boards/gameconsole/r36s/BUILD.bazel) · [R36S target](targets/sd_image/gameconsole/r36s/BUILD.bazel)

The board guide covers the storage contract, local recovery and application setup. Keep the original TF1 and back up an existing data partition before writing a full image. A whole-card write replaces all three partitions. Qualification of DDR, TF1, display, UART and physical controls requires a matching handheld. [R36S guide](boards/gameconsole/r36s/README.md) · [Sources and licensing](third_party/README.md)

## CI and code review

Pull requests to `main` must pass two checks. Whenever a pull request from a branch in this repository is opened, pushed to, reopened or marked ready, `.github/workflows/triage.yml` has gizlet-bot comment `/ci` and `/codex-review` for its head, and `build.yml` and `codex-review.yml` start from that comment; drafts wait until they are ready. To run one again, a user with write access comments `/ci`, `/codex-review`, or both on their own lines (👀 on the comment). Fork pull requests are refused and never built.

- `Bazel build and test (R36S)` builds the R36S image and runs the image, boot, OTA and printing tests (`.github/workflows/build.yml`). It runs on the self-hosted ARM64 Linux runner that the `RUNNERS` organization variable maps to `linux-arm64` and uses `BAZEL_CACHE_DIR` for Bazel caches. If `RUNNERS` is unset, it falls back to GitHub's Ubuntu 24.04 ARM64 runner. Triage, Codex review and the check start/finish jobs run on GitHub-hosted runners.
- `Codex Code Review` reviews the diff (`.github/workflows/codex-review.yml`).

Both workflows run from `main` and use the shared [Gizlet workflows](https://github.com/gizlet/.github). Pushes to `main` build directly and refresh the Bazel caches.

## Releases

Push a `vMAJOR.MINOR.PATCH` tag on a commit in `main` to run the Release workflow. A GitHub-hosted ARM64 runner builds and tests the R36S image, runtime, and Launcher, then publishes directly to the private `gizlet-assets` R2 bucket. The R2 publishing step uses the `SOPS_AGE_KEY` organization secret to decrypt `devops/secrets/release.enc.yaml` for Launcher signing and R2 upload.

Each version lives under `releases/<tag>/`. CI uploads `manifest.json` last. All artifact paths in the manifest are relative to the version directory. `boards.gameconsole.r36s.image` gives the compressed image, its `SHA256SUMS` path and, from the next release on, its `sha256` and `bytes`, so the signature covers the image itself, and `flash_scripts` gives the two board-specific writers. The manifest also lists the ARM64 runtime SquashFS and the signed Launcher and CLI bundle.

The release signs `manifest.json` with the same key as the Launcher bundle. Its `ota` field records the protocol, architecture, Runtime ABI, and the exact sizes and SHA-256 hashes of both artifacts. After publishing to R2, CI attaches the same `manifest.json` and `manifest.json.sig` to the matching GitHub Release. `GET https://gizlet.io/api/v1/os/releases/latest` returns the completed release's tag and versioned manifest and signature URLs. Resolve artifact paths against `https://gizlet.io/assets/releases/<tag>/`. The Launcher verifies the detached signature and uses only files from that version.

Use the version directory's `flash.sh` on macOS or Linux with `jq` installed, or `flash.ps1` in an elevated PowerShell on Windows. The entry scripts ask for a language and board, then run the board's writer with that version's image and checksum. Running the scripts from the source checkout discovers the current release through the API. The R36S image configures the supported display at boot. [Writing an R36S card](boards/gameconsole/r36s/README.md#writing-a-card)
